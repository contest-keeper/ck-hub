//! `ck-hub contest-size`: one run of the job that sets the Hub's size around contests. It reads the
//! contests from the database, asks the judges about the ones not over, and changes the size of the
//! Hub's container app in Azure only when it differs from the size wanted.
//!
//! The database is only read. On any error, or when a contest's times are unknown, the size is left
//! as it is: an error never makes the Hub smaller.

use std::time::Duration as StdDuration;

use serde_json::{Value, json};
use time::Duration;

use crate::contests::{ContestMode, ContestModeError};
use crate::delegation::identity_token;
use crate::hub::Hub;

const ARM: &str = "https://management.azure.com";
const API_VERSION: &str = "2024-03-01";

/// What the job sets on the Hub's container app. Compared as numbers, as Azure writes `1` and `1.0`,
/// `2Gi` and `2.0Gi` alike.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cpu_milli: u32,
    pub memory_mi: u32,
    pub min_replicas: u32,
}

impl Size {
    /// From a cpu such as `0.25` and a memory such as `0.5Gi` (the only unit the Hub uses).
    pub fn parse(cpu: &str, memory: &str, min_replicas: u32) -> Result<Self, String> {
        let gi = memory
            .strip_suffix("Gi")
            .ok_or_else(|| format!("memory {memory:?} must end in Gi"))?;
        Ok(Self {
            cpu_milli: milli(cpu).ok_or_else(|| format!("cpu {cpu:?} is not a number"))?,
            memory_mi: milli(gi)
                .map(|m| m * 1024 / 1000)
                .ok_or_else(|| format!("memory {memory:?} is not a number"))?,
            min_replicas,
        })
    }

    fn memory_text(self) -> String {
        format!("{}Gi", f64::from(self.memory_mi) / 1024.0)
    }
}

/// Thousandths of a decimal number written as text.
// The range check keeps the cast exact.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn milli(text: &str) -> Option<u32> {
    let value: f64 = text.parse().ok()?;
    (value.is_finite() && (0.0..=1000.0).contains(&value)).then(|| (value * 1000.0).round() as u32)
}

/// The size the Hub should have, or `None` to keep the one it has. Only a clear answer from the
/// contest times changes anything: an error or an unknown time is never a reason to resize.
pub(crate) fn wanted(
    mode: &Result<ContestMode, ContestModeError>,
    up: Size,
    down: Size,
) -> Option<Size> {
    match mode {
        Ok(mode) if mode.up => Some(up),
        Ok(_) => Some(down),
        Err(_) => None,
    }
}

/// The size in an Azure container app resource.
fn current(app: &Value) -> Result<Size, String> {
    let template = &app["properties"]["template"];
    let resources = &template["containers"][0]["resources"];
    let cpu = resources["cpu"].as_f64().ok_or("the app has no cpu")?;
    let memory = resources["memory"]
        .as_str()
        .ok_or("the app has no memory")?;
    // A container app that has min replicas 0 may leave the field out.
    let min = template["scale"]["minReplicas"].as_u64().unwrap_or(0);
    Size::parse(
        &cpu.to_string(),
        memory,
        u32::try_from(min).map_err(|_| "min replicas out of range")?,
    )
}

/// The template to send back with the new size; the rest of it stays as Azure gave it.
fn resized(app: &Value, size: Size) -> Value {
    let mut template = app["properties"]["template"].clone();
    template["containers"][0]["resources"]["cpu"] = json!(f64::from(size.cpu_milli) / 1000.0);
    template["containers"][0]["resources"]["memory"] = json!(size.memory_text());
    template["scale"]["minReplicas"] = json!(size.min_replicas);
    json!({ "properties": { "template": template } })
}

pub struct Settings {
    /// The Hub app's Azure resource id, `/subscriptions/.../containerApps/<name>`.
    pub app_id: String,
    pub client_id: Option<String>,
    pub lead: Duration,
    pub grace: Duration,
    pub up: Size,
    pub down: Size,
}

/// One run, on a blocking thread.
pub fn run_contest_size(hub: &Hub, settings: &Settings) -> Result<(), String> {
    let started = std::time::Instant::now();
    hub.warm_unfinished_rounds(settings.grace)
        .map_err(|e| format!("the contests cannot be read: {e}; size kept"))?;
    let mode = hub.contest_mode(settings.lead, settings.grace);
    let Some(want) = wanted(&mode, settings.up, settings.down) else {
        // A store error is a failed run; unknown times are an ordinary answer.
        return match mode {
            Err(ContestModeError::Unknown) => {
                tracing::info!("a contest window is not known yet: size kept");
                Ok(())
            }
            _ => Err("the contests cannot be read: size kept".to_owned()),
        };
    };
    let (Ok(identity), Ok(header)) = (
        std::env::var("IDENTITY_ENDPOINT"),
        std::env::var("IDENTITY_HEADER"),
    ) else {
        return Err("the job needs a managed identity (IDENTITY_ENDPOINT)".to_owned());
    };
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(StdDuration::from_secs(30)))
        .http_status_as_error(false)
        // A redirect would carry the token elsewhere.
        .max_redirects(0)
        .build()
        .into();
    let token = identity_token(
        &agent,
        &identity,
        &header,
        settings.client_id.as_deref(),
        ARM,
    )?;
    let url = format!("{ARM}{}?api-version={API_VERSION}", settings.app_id);
    let bearer = format!("Bearer {token}");
    let mut response = agent
        .get(&url)
        .header("Authorization", &bearer)
        .call()
        .map_err(|_| "Azure cannot be reached: size kept".to_owned())?;
    if !response.status().is_success() {
        return Err(format!(
            "Azure answered {} reading the app: size kept",
            response.status().as_u16()
        ));
    }
    let app: Value = response
        .body_mut()
        .read_to_string()
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .ok_or("the app cannot be read: size kept")?;
    let have = current(&app).map_err(|e| format!("{e}: size kept"))?;
    if have == want {
        tracing::info!(?have, ms = started.elapsed().as_millis(), "size unchanged");
        return Ok(());
    }
    tracing::info!(?have, ?want, "changing the size");
    let response = agent
        .patch(&url)
        .header("Authorization", &bearer)
        .header("Content-Type", "application/json")
        .send(resized(&app, want).to_string())
        .map_err(|_| "Azure cannot be reached to change the size".to_owned())?;
    match response.status().as_u16() {
        200..=202 => {
            tracing::info!(ms = started.elapsed().as_millis(), "size changed");
            Ok(())
        }
        status => Err(format!("Azure answered {status} changing the size")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up() -> Size {
        Size::parse("1", "2Gi", 1).expect("size")
    }
    fn down() -> Size {
        Size::parse("0.25", "0.5Gi", 0).expect("size")
    }
    fn mode(up: bool) -> ContestMode {
        ContestMode {
            up,
            until: None,
            next_start: None,
        }
    }

    #[test]
    fn a_clear_answer_picks_a_size() {
        assert_eq!(wanted(&Ok(mode(true)), up(), down()), Some(up()));
        assert_eq!(wanted(&Ok(mode(false)), up(), down()), Some(down()));
    }

    #[test]
    fn an_error_or_unknown_times_never_resize() {
        assert_eq!(wanted(&Err(ContestModeError::Unknown), up(), down()), None);
        assert_eq!(wanted(&Err(ContestModeError::Store), up(), down()), None);
    }

    #[test]
    fn sizes_compare_as_numbers() {
        let app = json!({"properties": {"template": {
            "containers": [{"resources": {"cpu": 1.0, "memory": "2.0Gi"}}],
            "scale": {"minReplicas": 1}
        }}});
        assert_eq!(current(&app), Ok(up()));
        // No minReplicas means 0.
        let app = json!({"properties": {"template": {
            "containers": [{"resources": {"cpu": 0.25, "memory": "0.5Gi"}}], "scale": {}
        }}});
        assert_eq!(current(&app), Ok(down()));
        assert_ne!(up(), down());
    }

    #[test]
    fn resizing_changes_only_the_three_fields() {
        let app = json!({"properties": {"template": {
            "containers": [{"name": "hub", "env": [1], "resources": {"cpu": 0.25, "memory": "0.5Gi"}}],
            "scale": {"minReplicas": 0, "maxReplicas": 1}
        }}});
        let body = resized(&app, up());
        let template = &body["properties"]["template"];
        assert_eq!(template["containers"][0]["resources"]["cpu"], json!(1.0));
        assert_eq!(template["containers"][0]["resources"]["memory"], "2Gi");
        assert_eq!(template["scale"]["minReplicas"], 1);
        assert_eq!(template["scale"]["maxReplicas"], 1);
        assert_eq!(template["containers"][0]["name"], "hub");
        assert_eq!(
            resized(&app, down())["properties"]["template"]["containers"][0]["resources"]["memory"],
            "0.5Gi"
        );
    }

    #[test]
    fn bad_sizes_are_refused() {
        assert!(Size::parse("1", "2G", 1).is_err());
        assert!(Size::parse("x", "2Gi", 1).is_err());
        assert!(Size::parse("1", "-1Gi", 1).is_err());
    }
}
