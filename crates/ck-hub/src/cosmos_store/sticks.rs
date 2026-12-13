//! Sticks, enrolment codes, hardware and expected configs.
//!
//! A stick is the document `stick:<id>` in the shared partition ([`GLOBAL`]) with its owning
//! organization inside, so `stick(id)` is one point read and one id belongs to one organization.
//! A deleted stick leaves a tombstone with the same id, so the id stays taken. Enrolment codes are
//! `code:<hash>` documents there too: redeeming one and creating its stick is one batch.
//! Hardware (`hw:<fingerprint>`) and expected configs (`cfg:<stick>`) live in the partition of
//! the organization.

use azure_data_cosmos::TransactionalBatch;
use azure_data_cosmos::options::{BatchReplaceOptions, Precondition};
use ck_protocol::{StickId, Token};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::docs::GLOBAL;
use super::{ATTEMPTS, CosmosStore, failed, from_micros, micros};
use crate::enrol::{CLAIM_RECOVERY, EnrolledStick, NewEnrolmentCode, Redemption};
use crate::store::{Hardware, Stick, StickHardware, StoreError};

#[derive(Serialize, Deserialize, Clone)]
struct ScopeDoc {
    contest_id: String,
    from_us: i64,
    until_us: i64,
}

fn scope_doc(scope: &crate::CredentialScope) -> ScopeDoc {
    ScopeDoc {
        contest_id: scope.contest_id.clone(),
        from_us: micros(scope.valid_from),
        until_us: micros(scope.valid_until),
    }
}

fn scope_from(doc: ScopeDoc) -> Result<crate::CredentialScope, StoreError> {
    Ok(crate::CredentialScope {
        contest_id: doc.contest_id,
        valid_from: from_micros(doc.from_us)?,
        valid_until: from_micros(doc.until_us)?,
    })
}

/// Id `stick:<id>`, in the shared partition.
#[derive(Serialize, Deserialize)]
struct StickDoc {
    id: String,
    pk: String,
    kind: String,
    /// The owning organization.
    org: String,
    stick: String,
    token: String,
    #[serde(default)]
    sessions: crate::StickSessions,
    scope: Option<ScopeDoc>,
    retired_us: Option<i64>,
    archived_us: Option<i64>,
    delete_after_us: Option<i64>,
    deleted_us: Option<i64>,
    team: String,
    site: String,
    contest: String,
    machine_number: Option<u32>,
    /// Absent on sticks stored before the creator was kept.
    #[serde(default)]
    created_by: Option<String>,
}

/// An empty creator on a code means nobody was recorded.
fn creator_of(id: &str) -> Option<String> {
    (!id.is_empty()).then(|| id.to_owned())
}

fn stick_key(id: &StickId) -> String {
    format!("stick:{}", id.as_str())
}

fn stick_doc(org: &str, stick: &Stick, retired: Option<OffsetDateTime>) -> StickDoc {
    StickDoc {
        id: stick_key(&stick.stick_id),
        pk: GLOBAL.to_owned(),
        kind: "stick".to_owned(),
        org: org.to_owned(),
        stick: stick.stick_id.as_str().to_owned(),
        token: stick.token.expose().to_owned(),
        sessions: stick.sessions.clone(),
        scope: stick.credential_scope.as_ref().map(scope_doc),
        retired_us: retired.map(micros),
        archived_us: None,
        delete_after_us: None,
        deleted_us: None,
        team: stick.team.clone(),
        site: stick.site.clone(),
        contest: stick.contest.clone(),
        machine_number: stick.machine_number,
        created_by: stick.created_by_user_id.clone(),
    }
}

fn stick_from(doc: StickDoc) -> Result<Stick, StoreError> {
    let at = |us: Option<i64>| us.map(from_micros).transpose();
    Ok(Stick {
        stick_id: StickId::parse(&doc.stick).map_err(failed)?,
        token: Token::new(doc.token),
        sessions: doc.sessions,
        credential_scope: doc.scope.map(scope_from).transpose()?,
        retired_at: at(doc.retired_us)?,
        archived_at: at(doc.archived_us)?,
        delete_after: at(doc.delete_after_us)?,
        deleted_at: at(doc.deleted_us)?,
        team: doc.team,
        site: doc.site,
        contest: doc.contest,
        machine_number: doc.machine_number,
        created_by_user_id: doc.created_by,
    })
}

/// What a deleted (or never written) stick keeps: only its id and when it ended.
fn tombstone(doc: &mut StickDoc, now: OffsetDateTime) {
    doc.token.clear();
    doc.sessions = crate::StickSessions::default();
    doc.scope = None;
    doc.retired_us.get_or_insert(micros(now));
    doc.archived_us = None;
    doc.delete_after_us = None;
    doc.deleted_us = Some(micros(now));
    doc.team.clear();
    doc.site.clear();
    doc.contest.clear();
    doc.machine_number = None;
    doc.created_by = None;
}

/// Id `code:<hash>`, in the shared partition.
#[derive(Serialize, Deserialize)]
struct CodeDoc {
    id: String,
    pk: String,
    kind: String,
    org: String,
    created_by: String,
    team: String,
    site: String,
    contest: String,
    machine_number: Option<u32>,
    created_us: i64,
    expires_us: i64,
    scope: Option<ScopeDoc>,
    fingerprint: Option<String>,
    serial_hint: Option<String>,
    /// The pre-registered stick this code activates.
    preregistered: Option<String>,
    used_us: Option<i64>,
    /// The stick that claimed the code, so the same proof can recover a lost answer.
    claimed: Option<String>,
}

impl CodeDoc {
    fn enrolled(&self) -> EnrolledStick {
        EnrolledStick {
            organization: self.org.clone(),
            team: self.team.clone(),
            site: self.site.clone(),
            contest: self.contest.clone(),
            machine_number: self.machine_number,
        }
    }
}

/// Id `hw:<fingerprint>`, in the organization partition.
#[derive(Serialize, Deserialize)]
struct HardwareDoc {
    id: String,
    pk: String,
    kind: String,
    fingerprint: String,
    serial_hint: String,
    write_count: u32,
    first_us: i64,
    last_us: i64,
    current: Option<String>,
}

/// Id `cfg:<stick>`, in the organization partition. The `stick` field lets `delete_stick` find it.
#[derive(Serialize, Deserialize)]
struct ConfigDoc {
    id: String,
    pk: String,
    kind: String,
    stick: String,
    sha256: String,
    recorded_us: i64,
}

#[derive(Deserialize)]
struct IdOnly {
    id: String,
}

#[allow(clippy::unnecessary_wraps)] // the batch API wants an `Option`
fn if_match(etag: azure_core::http::Etag) -> Option<BatchReplaceOptions> {
    Some(BatchReplaceOptions::default().with_precondition(Precondition::if_match(etag)))
}

impl CosmosStore {
    pub(super) fn x_commit_stick_sessions(
        &self,
        organization: &str,
        stick: &Stick,
        next: &crate::StickSessions,
    ) -> Result<bool, StoreError> {
        let id = stick_key(&stick.stick_id);
        let prepare = |doc: &mut StickDoc| {
            doc.sessions = next.clone();
            // The first session or offline binding seals the plaintext in one write.
            if next.encrypted() {
                doc.token.clear();
            }
        };
        if let Some((mut doc, etag)) = self.read::<StickDoc>(GLOBAL, &id)? {
            if doc.org != organization
                || doc.sessions != stick.sessions
                || doc.retired_us.is_some()
                || doc.archived_us.is_some()
                || doc.deleted_us.is_some()
            {
                return Ok(false);
            }
            prepare(&mut doc);
            return self.replace_doc(GLOBAL, &id, &doc, etag);
        }
        let mut doc = stick_doc(organization, stick, None);
        prepare(&mut doc);
        self.create_doc(GLOBAL, &id, &doc)
    }

    pub(super) fn x_prune_stick_sessions(
        &self,
        organization: &str,
        stick: &StickId,
        before: OffsetDateTime,
        limit: usize,
    ) -> Result<usize, StoreError> {
        let id = stick_key(stick);
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<StickDoc>(GLOBAL, &id)? else {
                return Ok(0);
            };
            if doc.org != organization {
                return Ok(0);
            }
            let removed = doc.sessions.prune(before, limit);
            if removed == 0 || self.replace_doc(GLOBAL, &id, &doc, etag)? {
                return Ok(removed);
            }
        }
        Err(failed(
            "the stick secret history changed while it was being pruned",
        ))
    }
    pub(super) fn x_add_stick(
        &self,
        organization: &str,
        stick: &Stick,
    ) -> Result<bool, StoreError> {
        self.create_doc(
            GLOBAL,
            &stick_key(&stick.stick_id),
            &stick_doc(organization, stick, None),
        )
    }

    pub(super) fn x_retire_stick(
        &self,
        organization: &str,
        id: &StickId,
        file: Option<&Stick>,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        if let Some(file) = file.filter(|file| &file.stick_id == id)
            && self.create_doc(
                GLOBAL,
                &stick_key(id),
                &stick_doc(organization, file, Some(now)),
            )?
        {
            return Ok(true);
        }
        // Retiring a pre-registered stick that never activated tombstones it right away.
        let done = self.update_doc::<StickDoc, _>(GLOBAL, &stick_key(id), |doc| {
            if doc.org != organization || doc.deleted_us.is_some() {
                return (false, false);
            }
            if doc.token.is_empty() && !doc.sessions.encrypted() {
                tombstone(doc, now);
                return (true, true);
            }
            doc.retired_us.get_or_insert(micros(now));
            (true, false)
        })?;
        let (found, tombstoned) = done.unwrap_or((false, false));
        if tombstoned {
            self.delete_doc(organization, &format!("cfg:{}", id.as_str()))?;
        }
        Ok(found)
    }

    pub(super) fn x_archive_stick(
        &self,
        organization: &str,
        id: &StickId,
        file: Option<&Stick>,
        now: OffsetDateTime,
        delete_after: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        if let Some(file) = file.filter(|file| &file.stick_id == id) {
            self.create_doc(GLOBAL, &stick_key(id), &stick_doc(organization, file, None))?;
        }
        // The first archiving decides the time; a second one changes nothing.
        let done = self.update_doc::<StickDoc, _>(GLOBAL, &stick_key(id), |doc| {
            if doc.org != organization || doc.deleted_us.is_some() {
                return false;
            }
            doc.archived_us.get_or_insert(micros(now));
            doc.delete_after_us.get_or_insert(micros(delete_after));
            true
        })?;
        Ok(done.unwrap_or(false))
    }

    pub(super) fn x_restore_stick(
        &self,
        organization: &str,
        id: &StickId,
    ) -> Result<bool, StoreError> {
        let done = self.update_doc::<StickDoc, _>(GLOBAL, &stick_key(id), |doc| {
            if doc.org != organization || doc.archived_us.is_none() || doc.deleted_us.is_some() {
                return false;
            }
            doc.archived_us = None;
            doc.delete_after_us = None;
            true
        })?;
        Ok(done.unwrap_or(false))
    }

    pub(super) fn x_sticks_due_for_deletion(
        &self,
        organization: &str,
        now: OffsetDateTime,
    ) -> Result<Vec<StickId>, StoreError> {
        // The sticks are in the shared partition: the `org` filter is what keeps organizations apart.
        self.query_docs::<StickDoc>(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'stick' AND c.org = @org AND IS_NULL(c.deleted_us) \
             AND IS_NUMBER(c.delete_after_us) AND c.delete_after_us <= @now",
            &[("@org", organization.into()), ("@now", micros(now).into())],
        )?
        .iter()
        .map(|doc| StickId::parse(&doc.stick).map_err(failed))
        .collect()
    }

    /// Deleting is not one transaction: the tombstone goes first (it is the gate, with an `ETag`),
    /// then the codes, then everything in the organization partition. shortcut: a crash in between
    /// leaves some leftovers of a deleted stick behind, nothing worse; sweep them if it happens.
    pub(super) fn x_delete_stick(
        &self,
        organization: &str,
        id: &StickId,
        now: OffsetDateTime,
    ) -> Result<bool, StoreError> {
        let done = self.update_doc::<StickDoc, _>(GLOBAL, &stick_key(id), |doc| {
            if doc.org != organization || doc.archived_us.is_none() || doc.deleted_us.is_some() {
                return false;
            }
            tombstone(doc, now);
            true
        })?;
        if !done.unwrap_or(false) {
            return Ok(false);
        }
        let params = [
            ("@org", organization.into()),
            ("@stick", id.as_str().into()),
        ];
        for code in self.query_docs::<IdOnly>(
            GLOBAL,
            "SELECT c.id FROM c WHERE c.kind = 'code' AND c.org = @org \
             AND c.preregistered = @stick AND IS_NULL(c.used_us)",
            &params,
        )? {
            self.delete_doc(GLOBAL, &code.id)?;
        }
        for code in self.query_docs::<IdOnly>(
            GLOBAL,
            "SELECT c.id FROM c WHERE c.kind = 'code' AND c.org = @org \
             AND (c.preregistered = @stick OR c.claimed = @stick)",
            &params,
        )? {
            self.update_doc::<CodeDoc, _>(GLOBAL, &code.id, |doc| {
                if doc.claimed.as_deref() == Some(id.as_str()) {
                    doc.claimed = None;
                }
                if doc.preregistered.as_deref() == Some(id.as_str()) {
                    doc.preregistered = None;
                }
            })?;
        }
        // Heartbeats, boots, events, commands, recordings and the expected config all carry a
        // `stick` field. The partition is the organization, so nobody else's data is touched.
        for doc in self.query_docs::<IdOnly>(
            organization,
            "SELECT c.id FROM c WHERE c.pk = @org AND c.stick = @stick",
            &params,
        )? {
            self.delete_doc(organization, &doc.id)?;
        }
        Ok(true)
    }

    pub(super) fn x_stick(&self, id: &StickId) -> Result<Option<(String, Stick)>, StoreError> {
        self.read::<StickDoc>(GLOBAL, &stick_key(id))?
            .map(|(doc, _)| Ok((doc.org.clone(), stick_from(doc)?)))
            .transpose()
    }

    pub(super) fn x_sticks(&self, organization: &str) -> Result<Vec<Stick>, StoreError> {
        // Shared partition: the `org` filter is what keeps organizations apart.
        self.query_docs::<StickDoc>(
            GLOBAL,
            "SELECT * FROM c WHERE c.kind = 'stick' AND c.org = @org",
            &[("@org", organization.into())],
        )?
        .into_iter()
        .map(stick_from)
        .collect()
    }

    pub(super) fn x_record_hardware_write(
        &self,
        organization: &str,
        hardware: &Hardware,
        stick: Option<&StickId>,
        now: OffsetDateTime,
    ) -> Result<u32, StoreError> {
        let id = format!("hw:{}", hardware.fingerprint);
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<HardwareDoc>(organization, &id)? else {
                let fresh = HardwareDoc {
                    id: id.clone(),
                    pk: organization.to_owned(),
                    kind: "hw".to_owned(),
                    fingerprint: hardware.fingerprint.clone(),
                    serial_hint: hardware.serial_hint.clone(),
                    write_count: 1,
                    first_us: micros(now),
                    last_us: micros(now),
                    current: stick.map(|s| s.as_str().to_owned()),
                };
                if self.create_doc(organization, &id, &fresh)? {
                    return Ok(1);
                }
                continue;
            };
            doc.write_count += 1;
            doc.last_us = micros(now);
            doc.serial_hint.clone_from(&hardware.serial_hint);
            if let Some(stick) = stick {
                doc.current = Some(stick.as_str().to_owned());
            }
            if self.replace_doc(organization, &id, &doc, etag)? {
                return Ok(doc.write_count);
            }
        }
        Err(failed(
            "a disk write could not be counted: too many writers at once",
        ))
    }

    pub(super) fn x_hardware(&self, organization: &str) -> Result<Vec<StickHardware>, StoreError> {
        self.query_docs::<HardwareDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @org AND c.kind = 'hw'",
            &[("@org", organization.into())],
        )?
        .into_iter()
        .map(|doc| {
            Ok(StickHardware {
                fingerprint: doc.fingerprint,
                serial_hint: doc.serial_hint,
                write_count: doc.write_count,
                first_written_at: from_micros(doc.first_us)?,
                last_written_at: from_micros(doc.last_us)?,
                current_stick_id: doc
                    .current
                    .map(|s| StickId::parse(&s).map_err(failed))
                    .transpose()?,
            })
        })
        .collect()
    }

    pub(super) fn x_record_expected_config(
        &self,
        organization: &str,
        stick: &StickId,
        sha256: &str,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let id = format!("cfg:{}", stick.as_str());
        let doc = ConfigDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            kind: "cfg".to_owned(),
            stick: stick.as_str().to_owned(),
            sha256: sha256.to_owned(),
            recorded_us: micros(now),
        };
        self.upsert_doc(organization, &id, &doc)
    }

    pub(super) fn x_expected_configs(
        &self,
        organization: &str,
    ) -> Result<Vec<(StickId, String)>, StoreError> {
        self.query_docs::<ConfigDoc>(
            organization,
            "SELECT * FROM c WHERE c.pk = @org AND c.kind = 'cfg'",
            &[("@org", organization.into())],
        )?
        .into_iter()
        .map(|doc| Ok((StickId::parse(&doc.stick).map_err(failed)?, doc.sha256)))
        .collect()
    }

    pub(super) fn x_add_enrolment_code(
        &self,
        organization: &str,
        code: &NewEnrolmentCode,
    ) -> Result<bool, StoreError> {
        let doc = CodeDoc {
            id: format!("code:{}", code.code_hash),
            pk: GLOBAL.to_owned(),
            kind: "code".to_owned(),
            org: organization.to_owned(),
            created_by: code.created_by_user_id.clone(),
            team: code.team.clone(),
            site: code.site.clone(),
            contest: code.contest.clone(),
            machine_number: code.machine_number,
            created_us: micros(code.created_at),
            expires_us: micros(code.expires_at),
            scope: code.credential_scope.as_ref().map(scope_doc),
            fingerprint: code.hardware.as_ref().map(|h| h.fingerprint.clone()),
            serial_hint: code.hardware.as_ref().map(|h| h.serial_hint.clone()),
            preregistered: code.stick_id.as_ref().map(|s| s.as_str().to_owned()),
            used_us: None,
            claimed: None,
        };
        let Some(stick_id) = &code.stick_id else {
            // The code is random: a repeated hash is a fault, not an answer.
            return if self.create_doc(GLOBAL, &doc.id, &doc)? {
                Ok(true)
            } else {
                Err(failed("the enrolment code exists already"))
            };
        };
        // The not yet activated stick and its code appear together, or not at all.
        let stick = Stick {
            sessions: crate::StickSessions::default(),
            stick_id: stick_id.clone(),
            token: Token::new(String::new()),
            credential_scope: code.credential_scope.clone(),
            retired_at: None,
            archived_at: None,
            delete_after: None,
            deleted_at: None,
            team: code.team.clone(),
            site: code.site.clone(),
            contest: code.contest.clone(),
            machine_number: code.machine_number,
            created_by_user_id: creator_of(&code.created_by_user_id),
        };
        let batch = TransactionalBatch::new(GLOBAL.to_owned())
            .create_item(stick_doc(organization, &stick, None))
            .and_then(|batch| batch.create_item(&doc))
            .map_err(failed)?;
        if self.commit(batch)? {
            return Ok(true);
        }
        if self
            .read::<StickDoc>(GLOBAL, &stick_key(stick_id))?
            .is_some()
        {
            Ok(false)
        } else {
            Err(failed("the enrolment code could not be kept"))
        }
    }

    pub(super) fn x_redeem_enrolment_code(
        &self,
        code_hash: &str,
        now: OffsetDateTime,
        stick: &StickId,
        token: &Token,
    ) -> Result<Redemption, StoreError> {
        self.use_enrolment_code(code_hash, now, stick, token, false)
    }

    pub(super) fn x_claim_enrolment_code(
        &self,
        code_hash: &str,
        now: OffsetDateTime,
        stick: &StickId,
        token: &Token,
    ) -> Result<Redemption, StoreError> {
        self.use_enrolment_code(code_hash, now, stick, token, true)
    }

    pub(super) fn x_delete_enrolment_codes_before(
        &self,
        organization: &str,
        before: OffsetDateTime,
    ) -> Result<(), StoreError> {
        // Shared partition: the `org` filter is what keeps organizations apart.
        for code in self.query_docs::<IdOnly>(
            GLOBAL,
            "SELECT c.id FROM c WHERE c.kind = 'code' AND c.org = @org AND c.created_us < @before \
             AND (IS_NULL(c.claimed) OR c.used_us < @before)",
            &[
                ("@org", organization.into()),
                ("@before", micros(before).into()),
            ],
        )? {
            self.delete_doc(GLOBAL, &code.id)?;
        }
        Ok(())
    }

    /// One batch: the code is used up and the stick is made (or activated), or neither happens.
    #[allow(clippy::too_many_lines)] // One batch, read top to bottom.
    fn use_enrolment_code(
        &self,
        code_hash: &str,
        now: OffsetDateTime,
        stick: &StickId,
        token: &Token,
        recoverable: bool,
    ) -> Result<Redemption, StoreError> {
        let code_key = format!("code:{code_hash}");
        for _ in 0..ATTEMPTS {
            let Some((mut code, etag)) = self.read::<CodeDoc>(GLOBAL, &code_key)? else {
                return Ok(Redemption::Invalid);
            };
            if let Some(used) = code.used_us {
                let recovering = recoverable
                    && code.claimed.as_deref() == Some(stick.as_str())
                    && used > micros(now - CLAIM_RECOVERY);
                if recovering
                    && let Some((kept, _)) = self.read::<StickDoc>(GLOBAL, &stick_key(stick))?
                    && kept.org == code.org
                    && !kept.token.is_empty()
                    && kept.retired_us.is_none()
                    && kept.archived_us.is_none()
                    && kept.deleted_us.is_none()
                    && &Token::new(kept.token) == token
                {
                    return Ok(Redemption::Done(code.enrolled()));
                }
                return Ok(Redemption::Invalid);
            }
            if code.expires_us <= micros(now) {
                return Ok(Redemption::Invalid);
            }
            code.used_us = Some(micros(now));
            code.claimed = recoverable.then(|| stick.as_str().to_owned());
            let enrolled = code.enrolled();
            let hardware = code.fingerprint.clone().map(|fingerprint| Hardware {
                fingerprint,
                serial_hint: code.serial_hint.clone().unwrap_or_default(),
            });
            let batch = TransactionalBatch::new(GLOBAL.to_owned()).replace_item(
                code_key.clone(),
                &code,
                if_match(etag),
            );
            let creates = code.preregistered.is_none();
            let batch = if let Some(expected) = &code.preregistered {
                // A pre-registered stick may only activate its own empty secret via the claim.
                if !recoverable || stick.as_str() != expected {
                    return Ok(Redemption::Invalid);
                }
                let Some((mut kept, stick_etag)) =
                    self.read::<StickDoc>(GLOBAL, &stick_key(stick))?
                else {
                    return Ok(Redemption::Invalid);
                };
                if kept.org != code.org
                    || !kept.token.is_empty()
                    || kept.sessions.encrypted()
                    || kept.retired_us.is_some()
                    || kept.archived_us.is_some()
                    || kept.deleted_us.is_some()
                {
                    return Ok(Redemption::Invalid);
                }
                token.expose().clone_into(&mut kept.token);
                // The creator is copied from the code at claim time, so sticks made before this field existed get it too.
                if kept.created_by.is_none() {
                    kept.created_by = creator_of(&code.created_by);
                }
                batch.and_then(|b| b.replace_item(stick_key(stick), &kept, if_match(stick_etag)))
            } else {
                let made = Stick {
                    sessions: crate::StickSessions::default(),
                    stick_id: stick.clone(),
                    token: token.clone(),
                    credential_scope: code.scope.clone().map(scope_from).transpose()?,
                    retired_at: None,
                    archived_at: None,
                    delete_after: None,
                    deleted_at: None,
                    team: code.team.clone(),
                    site: code.site.clone(),
                    contest: code.contest.clone(),
                    machine_number: code.machine_number,
                    created_by_user_id: creator_of(&code.created_by),
                };
                batch.and_then(|b| b.create_item(stick_doc(&code.org, &made, None)))
            }
            .map_err(failed)?;
            if self.commit(batch)? {
                if let Some(hardware) = hardware {
                    // The write counts now, when the stick that was written trades its code. The
                    // code is used up and the stick exists: a counter that fails must not turn
                    // that into an error the stick cannot retry.
                    if let Err(error) =
                        self.x_record_hardware_write(&code.org, &hardware, Some(stick), now)
                    {
                        tracing::error!(
                            "a disk write could not be counted after enrolment: {error}"
                        );
                    }
                }
                return Ok(Redemption::Done(enrolled));
            }
            // Either somebody got there first (read again) or the id is taken (the code stays).
            // A code that is still unused when read again means the id is what failed.
            if creates
                && self
                    .read::<CodeDoc>(GLOBAL, &code_key)?
                    .is_some_and(|(again, _)| again.used_us.is_none())
                && self.read::<StickDoc>(GLOBAL, &stick_key(stick))?.is_some()
            {
                return Ok(Redemption::IdTaken);
            }
        }
        Err(failed(
            "an enrolment code could not be used: too many writers at once",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stick stored before the creator was kept has no `created_by`; it must still load, as unknown.
    #[test]
    fn a_stored_stick_without_a_creator_still_loads() {
        let old = serde_json::json!({
            "id": "stick:abcd1234", "pk": "global", "kind": "stick", "org": "o",
            "stick": "abcd1234", "token": "", "scope": null, "retired_us": null,
            "archived_us": null, "delete_after_us": null, "deleted_us": null,
            "team": "T", "site": "S", "contest": "C", "machine_number": 1
        });
        let doc: StickDoc = serde_json::from_value(old).expect("an old stick document reads");
        assert_eq!(stick_from(doc).expect("loads").created_by_user_id, None);
    }

    #[test]
    fn an_empty_creator_on_a_code_is_unknown() {
        assert_eq!(creator_of(""), None);
        assert_eq!(creator_of("u-1").as_deref(), Some("u-1"));
    }
}
