//! The evidence logs a stick uploaded (W6 6.3), opened for an organization admin. Every line of a log
//! is the base64 of an `age` blob for the organization's data key; the lines chain by hash, so a
//! dropped or changed line shows. A look is written to the activity log.

use std::io::Read;

use base64::Engine;
use ck_protocol::{FIRST_PREV_HASH, StickId};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::accounts::Account;
use crate::hub::Hub;
use crate::recordings::{Kind, LIST_LIMIT, MAX_LOG_BYTES, Recording};
use crate::store::StoreError;

/// How much log one view opens: the reply is built in memory.
const MAX_VIEW_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct EvidenceItem {
    pub at: Value,
    pub kind: String,
    pub item: Value,
    /// The stored picture of a `screenshot` item, when it has arrived; shown by the recordings view.
    pub picture: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct EvidenceLog {
    pub file: String,
    pub chain_ok: bool,
    /// The first thing wrong with the log, in words.
    pub problem: Option<String>,
    pub items: Vec<EvidenceItem>,
}

#[derive(Deserialize)]
struct Line {
    prev_sha256: String,
    at: Value,
    kind: String,
    item: Value,
}

fn open_log(
    bytes: &[u8],
    identity: &age::x25519::Identity,
    pictures: &[Recording],
) -> (Vec<EvidenceItem>, Option<String>) {
    let mut items = Vec::new();
    let mut problem = None;
    let mut prev = FIRST_PREV_HASH.to_owned();
    let Ok(text) = std::str::from_utf8(bytes) else {
        return (items, Some("The file is not text.".to_owned()));
    };
    for (n, line) in text.lines().enumerate() {
        let n = n + 1;
        let opened = base64::engine::general_purpose::STANDARD
            .decode(line)
            .ok()
            .and_then(|blob| age::decrypt(identity, &blob).ok())
            .and_then(|plain| serde_json::from_slice::<Line>(&plain).ok());
        let here = ck_crypto::sha256_hex(line.as_bytes());
        match opened {
            None => {
                problem.get_or_insert(format!(
                    "Line {n} cannot be opened with this organization's key."
                ));
            }
            Some(opened) => {
                if opened.prev_sha256 != prev {
                    problem.get_or_insert(format!("The chain is broken at line {n}."));
                }
                let picture = (opened.kind == "screenshot")
                    .then(|| opened.item["sha256"].as_str())
                    .flatten()
                    .and_then(|sha| pictures.iter().find(|p| p.sha256 == sha))
                    .map(|p| p.id.clone());
                items.push(EvidenceItem {
                    at: opened.at,
                    kind: opened.kind,
                    item: opened.item,
                    picture,
                });
            }
        }
        prev = here;
    }
    (items, problem)
}

impl Hub {
    /// The evidence logs of a stick of the organization, oldest first; `None` for any other stick.
    ///
    /// # Errors
    /// [`StoreError`] when a log cannot be read or decrypted for lack of the key.
    pub fn evidence_of(
        &self,
        organization: &str,
        viewer: &Account,
        stick: &str,
    ) -> Result<Option<Vec<EvidenceLog>>, StoreError> {
        let Ok(id) = StickId::parse(stick) else {
            return Ok(None);
        };
        // Fails closed: keeps one organization from reading another's evidence, and a deleted stick's.
        if !self.is_stick_of(organization, &id)? {
            return Ok(None);
        }
        let mut logs = Vec::new();
        let mut total = 0;
        if let Some((blobs, _)) = &self.recordings {
            let mut list = self
                .store
                .evidence_recordings_of(organization, &id, LIST_LIMIT)?;
            list.retain(Recording::is_complete);
            list.sort_by_key(|r| r.created_at);
            let pictures: Vec<_> = list
                .iter()
                .filter(|r| r.kind == Kind::Snapshot)
                .cloned()
                .collect();
            for recording in list.iter().filter(|r| r.kind == Kind::Log) {
                total += recording.size;
                if total > MAX_VIEW_BYTES {
                    logs.push(EvidenceLog {
                        file: recording.file.clone(),
                        chain_ok: false,
                        problem: Some("Not opened: too many logs for one view.".to_owned()),
                        items: Vec::new(),
                    });
                    continue;
                }
                let mut bytes = Vec::new();
                blobs
                    .open(&recording.blob(organization))
                    .map_err(|_| {
                        StoreError("the evidence log cannot be read from storage".to_owned())
                    })?
                    .take(MAX_LOG_BYTES + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| {
                        StoreError("the evidence log cannot be read from storage".to_owned())
                    })?;
                let (items, problem) = if ck_crypto::sha256_hex(&bytes) == recording.sha256 {
                    let identity = self
                        .sessions
                        .organization_identity(self.store.as_ref(), organization)?;
                    open_log(&bytes, &identity, &pictures)
                } else {
                    (
                        Vec::new(),
                        Some("The file differs from the hash the stick gave.".to_owned()),
                    )
                };
                logs.push(EvidenceLog {
                    file: recording.file.clone(),
                    chain_ok: problem.is_none(),
                    problem,
                    items,
                });
            }
        }
        self.audit_evidence_view(organization, viewer, stick);
        Ok(Some(logs))
    }

    // Who read decrypted evidence is part of the audit log (once per ten minutes per person and stick).
    fn audit_evidence_view(&self, organization: &str, viewer: &Account, stick: &str) {
        let what = format!(
            "viewed the evidence of {}",
            self.stick_name(organization, stick)
        );
        self.note_access(organization, &viewer.email, what, Some(stick));
    }
}
