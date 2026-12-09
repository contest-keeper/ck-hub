use std::sync::Mutex;

use axum::http::StatusCode;
use ck_protocol::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Component, Inbox, read, write};
use crate::lock::Locked;

pub(crate) const MAX_INCIDENT_BYTES: usize = 48 * 1024;
const MAX_INCIDENTS: usize = 32;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Incident {
    pub title: String,
    pub start: Timestamp,
    pub end: Option<Timestamp>,
    pub text: String,
    pub components: Vec<Component>,
}

fn valid(incidents: &[Incident]) -> bool {
    incidents.len() <= MAX_INCIDENTS
        && incidents.iter().all(|incident| {
            public_text(&incident.title, 100)
                && public_text(&incident.text, 500)
                && incident.end.is_none_or(|end| end > incident.start)
                && !incident.components.is_empty()
                && incident.components.len() <= Component::ALL.len()
                && incident
                    .components
                    .iter()
                    .enumerate()
                    .all(|(index, component)| !incident.components[..index].contains(component))
        })
}

fn public_text(text: &str, max_bytes: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max_bytes && !text.chars().any(char::is_control)
}

pub(crate) struct Incidents {
    url: Option<String>,
    kept: Mutex<Option<Vec<Incident>>>,
    writing: Mutex<()>,
}

impl Incidents {
    pub(super) fn new(status_url: Option<&str>) -> Self {
        Self {
            url: status_url
                .and_then(|url| url.rsplit_once('/'))
                .map(|(parent, _)| format!("{parent}/incidents.json")),
            kept: Mutex::default(),
            writing: Mutex::default(),
        }
    }

    pub(super) fn shown(&self) -> Vec<Incident> {
        self.kept.locked().clone().unwrap_or_default()
    }

    pub(crate) fn load(&self, identity: &Inbox) {
        let Some(url) = &self.url else { return };
        let _writing = self.writing.locked();
        if self.kept.locked().is_some() {
            return;
        }
        match read::<Vec<Incident>>(url, identity) {
            Ok(loaded) => {
                let mut incidents = loaded.unwrap_or_default();
                if valid(&incidents) {
                    incidents.sort_by_key(|incident| std::cmp::Reverse(incident.start));
                    *self.kept.locked() = Some(incidents);
                } else {
                    tracing::error!("the stored incidents are outside the public status limits");
                }
            }
            Err(error) => tracing::error!("the public incidents cannot be read: {error}"),
        }
    }

    pub(crate) fn replace(&self, identity: &Inbox, body: &[u8]) -> StatusCode {
        let Some(url) = &self.url else {
            return StatusCode::SERVICE_UNAVAILABLE;
        };
        let Ok(mut incidents) = serde_json::from_slice::<Vec<Incident>>(body) else {
            return StatusCode::BAD_REQUEST;
        };
        // The entire public response must fit in an older agent's one MiB read limit.
        if !valid(&incidents) {
            return StatusCode::BAD_REQUEST;
        }
        let _writing = self.writing.locked();
        if let Err(error) = write(url, identity, body) {
            tracing::error!("the public incidents could not be kept: {error}");
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        incidents.sort_by_key(|incident| std::cmp::Reverse(incident.start));
        *self.kept.locked() = Some(incidents);
        StatusCode::NO_CONTENT
    }
}
