use std::sync::Mutex;

use axum::http::StatusCode;
use ck_protocol::Timestamp;
use serde::{Deserialize, Serialize};

use super::{Component, Inbox, read, write};
use crate::lock::Locked;

pub(crate) const INCIDENTS_REVISION: &str = "x-ck-incidents-revision";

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
    // Bidirectional overrides and zero-width characters are not control characters but can reverse
    // or hide public text, so they are refused too.
    let spoofing = |c: char| matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    !text.trim().is_empty()
        && text.len() <= max_bytes
        && !text.chars().any(|c| c.is_control() || spoofing(c))
}

fn revision(incidents: &[Incident]) -> Option<String> {
    serde_json::to_vec(incidents)
        .ok()
        .map(|bytes| ck_crypto::sha256_hex(&bytes))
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

    pub(super) fn snapshot(&self) -> (Vec<Incident>, Option<String>) {
        self.kept
            .locked()
            .as_ref()
            .map(|kept| (kept.clone(), revision(kept)))
            .unwrap_or_default()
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

    pub(crate) fn replace(
        &self,
        identity: &Inbox,
        body: &[u8],
        expected_revision: Option<&axum::http::HeaderValue>,
    ) -> StatusCode {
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
        let kept = self.kept.locked();
        let Some(latest) = kept.as_ref() else {
            // An empty public response may mean the incident document is still unreadable.
            return StatusCode::SERVICE_UNAVAILABLE;
        };
        // Do not overwrite another administrator's edit while a whole-list update was in flight. A
        // client that names no revision cannot prove it saw the current list, so it is refused too.
        let Some(expected) = expected_revision else {
            return StatusCode::PRECONDITION_REQUIRED;
        };
        if revision(latest).is_none_or(|revision| expected.as_bytes() != revision.as_bytes()) {
            return StatusCode::PRECONDITION_FAILED;
        }
        drop(kept);
        if let Err(error) = write(url, identity, body) {
            tracing::error!("the public incidents could not be kept: {error}");
            return StatusCode::SERVICE_UNAVAILABLE;
        }
        incidents.sort_by_key(|incident| std::cmp::Reverse(incident.start));
        *self.kept.locked() = Some(incidents);
        StatusCode::NO_CONTENT
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderValue, StatusCode};

    use super::{Incidents, public_text};
    use crate::{Inbox, lock::Locked};

    #[test]
    fn public_text_refuses_bidi_overrides_and_zero_width_characters() {
        assert!(public_text("Hub outage", 100));
        assert!(!public_text("Hub \u{202E}egatuo", 100));
        assert!(!public_text("Hub\u{200B}outage", 100));
        assert!(!public_text("Hub \u{2066}outage", 100));
    }

    #[test]
    fn incident_replacement_refuses_unloaded_and_changed_documents_before_writing() {
        let identity = Inbox::new("unused", String::new(), String::new(), None);
        let incidents = Incidents::new(Some("https://storage.example/status.json"));
        let old = HeaderValue::from_static("stale");
        assert_eq!(
            incidents.replace(&identity, b"[]", Some(&old)),
            StatusCode::SERVICE_UNAVAILABLE
        );
        *incidents.kept.locked() = Some(Vec::new());
        assert!(incidents.snapshot().1.is_some());
        assert_eq!(
            incidents.replace(&identity, b"[]", Some(&old)),
            StatusCode::PRECONDITION_FAILED
        );
        assert_eq!(
            incidents.replace(&identity, b"[]", None),
            StatusCode::PRECONDITION_REQUIRED
        );
    }
}
