//! Profiles, contests and judge submissions. All of it lives in the partition of its
//! organization (the organization id is the `pk`, and every read and write below names it, since
//! Cosmos DB has no row-level security: AGENTS rule 10).

use azure_data_cosmos::TransactionalBatch;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use time::OffsetDateTime;

use super::{ATTEMPTS, CosmosStore, EventDoc, failed, from_micros, micros, stored_event};
use crate::documentation::DocFile;
use crate::judge::{JudgeSubmission, SubmitEvent, submit_event};
use crate::lock::Locked;
use crate::store::{
    Contest, NewProfile, Profile, ProfileSummary, RosterName, Round, StoreError, Wallpaper,
};

/// A document is limited to 2 MB, a wallpaper to 5 MB: the picture is kept as base64 text in
/// chunks of this many characters, in documents of their own.
const CHUNK: usize = 1_000_000;

/// Id `prof:<profile id>`.
#[derive(Serialize, Deserialize)]
struct ProfileDoc {
    id: String,
    pk: String,
    kind: String,
    name: String,
    settings: serde_json::Value,
    wallpaper_name: Option<String>,
    /// Which set of chunks holds the picture, and how many there are.
    wallpaper_version: Option<String>,
    wallpaper_chunks: usize,
    updated_us: i64,
}

/// Id `wall:<profile id>:<version>:<n>`.
#[derive(Serialize, Deserialize)]
struct ChunkDoc {
    id: String,
    pk: String,
    kind: String,
    version: String,
    text: String,
}

/// Id `contest:<hex of the name>`: a name may hold characters an id cannot.
#[derive(Serialize, Deserialize)]
struct ContestDoc {
    id: String,
    pk: String,
    kind: String,
    name: String,
    default_profile_id: Option<String>,
    rounds: Vec<Round>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice_language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    starts_us: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ends_us: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    docs: Vec<DocFile>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    names: Vec<RosterName>,
}

/// Id `js:<judge>:<contest>:<submission>`: the id is what keeps a submission once.
#[derive(Serialize, Deserialize)]
struct SubmissionDoc {
    id: String,
    pk: String,
    kind: String,
    judge: String,
    contest_id: u64,
    #[serde(default)]
    submission_id: Option<u64>,
    handles: Vec<String>,
    problem_index: String,
    submitted_us: i64,
    received_us: i64,
}

/// Id `js:<judge>:<contest>:<submission id>`, or for a ranking row, which has none,
/// `js:<judge>:<contest>:r<seconds>:<problem>:<handle>`. The ranking reader keeps only handles and
/// problems that may be part of an id.
fn judge_doc_id(judge: &str, submission: &JudgeSubmission) -> String {
    let contest = submission.contest_id;
    match submission.submission_id {
        Some(id) => format!("js:{judge}:{contest}:{id}"),
        None => format!(
            "js:{judge}:{contest}:r{}:{}:{}",
            submission.submitted_at.unix_timestamp(),
            submission.problem_index,
            submission.handles.join(",")
        ),
    }
}

/// Id `contestpw:<sha256 of the name>`: a document of its own, so saving the contest never
/// replaces the password and creating it is what makes only one. A digest, because the hex of a
/// long name would pass the 1023 byte limit of a Cosmos item id.
#[derive(Serialize, Deserialize)]
struct PasswordDoc {
    id: String,
    pk: String,
    kind: String,
    password: String,
}

fn contest_password_id(name: &str) -> String {
    format!("contestpw:{}", ck_crypto::sha256_hex(name.as_bytes()))
}

fn profile_doc_id(id: &str) -> String {
    super::hashed_id("prof", id, "")
}

/// The id of a contest: its name's bytes in hexadecimal, which is a safe id for any name but longer
/// than Cosmos's 255 characters from 124 bytes on (a name may have 200 characters). Such a name is
/// kept under `contest-h:` and the SHA-256 of its bytes instead; a shorter one keeps its id.
fn contest_doc_id(name: &str) -> String {
    use std::fmt::Write;
    let id = name.bytes().fold(String::from("contest:"), |mut id, byte| {
        let _ = write!(id, "{byte:02x}");
        id
    });
    if id.len() <= super::MAX_ID_CHARS {
        id
    } else {
        format!("contest-h:{}", ck_crypto::sha256_hex(name.as_bytes()))
    }
}

impl CosmosStore {
    pub(super) fn x_put_profile(
        &self,
        organization: &str,
        profile: NewProfile,
        now: OffsetDateTime,
    ) -> Result<(), StoreError> {
        let version = super::docs::new_id();
        let mut chunks = 0;
        let mut wallpaper_name = None;
        if let Some(wallpaper) = &profile.wallpaper {
            wallpaper_name = Some(wallpaper.name.clone());
            let text = STANDARD.encode(&wallpaper.data);
            // Base64 is ASCII, so cutting at any byte is a valid cut.
            for (n, piece) in text.as_bytes().chunks(CHUNK).enumerate() {
                let id = format!("wall:{}:{version}:{n}", profile.id);
                let doc = ChunkDoc {
                    id: id.clone(),
                    pk: organization.to_owned(),
                    kind: "wallpaper".to_owned(),
                    version: version.clone(),
                    text: String::from_utf8_lossy(piece).into_owned(),
                };
                self.upsert_doc(organization, &id, &doc)?;
                chunks += 1;
            }
        }
        let doc = ProfileDoc {
            id: profile_doc_id(&profile.id),
            pk: organization.to_owned(),
            kind: "profile".to_owned(),
            name: profile.name,
            settings: profile.settings,
            wallpaper_version: wallpaper_name.is_some().then(|| version.clone()),
            wallpaper_name,
            wallpaper_chunks: chunks,
            updated_us: micros(now),
        };
        self.upsert_doc(organization, &doc.id, &doc)?;
        // The old picture goes once the profile no longer points at it.
        self.delete_wallpapers(organization, &profile.id, Some(&version))
    }

    fn delete_wallpapers(
        &self,
        organization: &str,
        profile: &str,
        keep: Option<&str>,
    ) -> Result<(), StoreError> {
        let ids: Vec<String> = self
            .query_docs::<serde_json::Value>(
                organization,
                "SELECT c.id FROM c WHERE STARTSWITH(c.id, @prefix) AND c.version != @keep",
                &[
                    ("@prefix", format!("wall:{profile}:").into()),
                    ("@keep", keep.unwrap_or_default().into()),
                ],
            )?
            .iter()
            .filter_map(|doc| doc["id"].as_str().map(str::to_owned))
            .collect();
        for id in ids {
            self.delete_doc(organization, &id)?;
        }
        Ok(())
    }

    fn profile_doc(&self, organization: &str, id: &str) -> Result<Option<ProfileDoc>, StoreError> {
        Ok(self
            .read::<ProfileDoc>(organization, &profile_doc_id(id))?
            .map(|(doc, _)| doc))
    }

    pub(super) fn x_profiles(&self, organization: &str) -> Result<Vec<ProfileSummary>, StoreError> {
        let docs = self.query_docs::<ProfileDoc>(
            organization,
            "SELECT * FROM c WHERE STARTSWITH(c.id, 'prof:')",
            &[],
        )?;
        let mut all = docs
            .into_iter()
            .map(|doc| {
                Ok(ProfileSummary {
                    id: doc.id.trim_start_matches("prof:").to_owned(),
                    name: doc.name,
                    updated_at: from_micros(doc.updated_us)?,
                })
            })
            .collect::<Result<Vec<_>, StoreError>>()?;
        all.sort_by_key(|p| (p.name.to_lowercase(), p.id.clone()));
        Ok(all)
    }

    pub(super) fn x_profile(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<Profile>, StoreError> {
        self.profile_doc(organization, id)?
            .map(|doc| {
                Ok(Profile {
                    id: id.to_owned(),
                    name: doc.name,
                    settings: doc.settings,
                    wallpaper_name: doc.wallpaper_name,
                    updated_at: from_micros(doc.updated_us)?,
                })
            })
            .transpose()
    }

    pub(super) fn x_profile_wallpaper(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<Option<Wallpaper>, StoreError> {
        // A save that lands between the two reads deletes the chunks read here: read again.
        'again: for _ in 0..ATTEMPTS {
            let Some(doc) = self.profile_doc(organization, id)? else {
                return Ok(None);
            };
            let (Some(name), Some(version)) = (doc.wallpaper_name, doc.wallpaper_version) else {
                return Ok(None);
            };
            let mut text = String::new();
            for n in 0..doc.wallpaper_chunks {
                let chunk_id = format!("wall:{id}:{version}:{n}");
                match self.read::<ChunkDoc>(organization, &chunk_id)? {
                    Some((chunk, _)) => text.push_str(&chunk.text),
                    None => continue 'again,
                }
            }
            let data = STANDARD.decode(text).map_err(failed)?;
            return Ok(Some(Wallpaper { name, data }));
        }
        Err(failed(
            "a wallpaper could not be read: too many writers at once",
        ))
    }

    pub(super) fn x_delete_profile(
        &self,
        organization: &str,
        id: &str,
    ) -> Result<bool, StoreError> {
        let deleted = self.delete_doc(organization, &profile_doc_id(id))?;
        self.delete_wallpapers(organization, id, None)?;
        Ok(deleted)
    }

    pub(super) fn x_put_contest(
        &self,
        organization: &str,
        contest: &Contest,
    ) -> Result<(), StoreError> {
        let id = contest_doc_id(&contest.name);
        for _ in 0..ATTEMPTS {
            let existing = self.read::<ContestDoc>(organization, &id)?;
            let doc = ContestDoc {
                id: id.clone(),
                pk: organization.to_owned(),
                kind: "contest".to_owned(),
                name: contest.name.clone(),
                default_profile_id: contest.default_profile_id.clone(),
                rounds: contest.rounds.clone(),
                notice_language: contest.notice_language.clone(),
                starts_us: contest.starts_at.map(micros),
                ends_us: contest.ends_at.map(micros),
                // A profile or round edit must preserve document choices made concurrently.
                docs: existing
                    .as_ref()
                    .map_or_else(Vec::new, |(old, _)| old.docs.clone()),
                names: existing
                    .as_ref()
                    .map_or_else(Vec::new, |(old, _)| old.names.clone()),
            };
            let saved = if let Some((_, etag)) = existing {
                self.replace_doc(organization, &id, &doc, etag)?
            } else {
                self.create_doc(organization, &id, &doc)?
            };
            if saved {
                return Ok(());
            }
        }
        Err(failed("the contest changed too many times"))
    }

    pub(super) fn x_contest_docs(
        &self,
        organization: &str,
        name: &str,
    ) -> Result<Option<Vec<DocFile>>, StoreError> {
        Ok(self
            .read::<ContestDoc>(organization, &contest_doc_id(name))?
            .map(|(doc, _)| doc.docs))
    }

    pub(super) fn x_save_contest_docs(
        &self,
        organization: &str,
        name: &str,
        files: &[DocFile],
    ) -> Result<bool, StoreError> {
        let id = contest_doc_id(name);
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<ContestDoc>(organization, &id)? else {
                return Ok(false);
            };
            doc.docs = files.to_vec();
            if self.replace_doc(organization, &id, &doc, etag)? {
                return Ok(true);
            }
        }
        Err(failed("the contest changed too many times"))
    }

    pub(super) fn x_contest_names(
        &self,
        organization: &str,
        name: &str,
    ) -> Result<Vec<RosterName>, StoreError> {
        Ok(self
            .read::<ContestDoc>(organization, &contest_doc_id(name))?
            .map_or_else(Vec::new, |(doc, _)| doc.names))
    }

    pub(super) fn x_save_contest_names(
        &self,
        organization: &str,
        name: &str,
        names: &[RosterName],
    ) -> Result<bool, StoreError> {
        let id = contest_doc_id(name);
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<ContestDoc>(organization, &id)? else {
                return Ok(false);
            };
            doc.names = names.to_vec();
            if self.replace_doc(organization, &id, &doc, etag)? {
                return Ok(true);
            }
        }
        Err(failed("the contest changed too many times"))
    }

    /// Drops one handle from a contest's name list. Read, filter and replace share one etag, so a name
    /// added meanwhile is not overwritten. `false` when the handle was not listed.
    pub(super) fn x_remove_contest_name(
        &self,
        organization: &str,
        name: &str,
        handle: &str,
    ) -> Result<bool, StoreError> {
        let id = contest_doc_id(name);
        for _ in 0..ATTEMPTS {
            let Some((mut doc, etag)) = self.read::<ContestDoc>(organization, &id)? else {
                return Ok(false);
            };
            let before = doc.names.len();
            doc.names
                .retain(|listed| !listed.handle.eq_ignore_ascii_case(handle));
            if doc.names.len() == before {
                return Ok(false);
            }
            if self.replace_doc(organization, &id, &doc, etag)? {
                return Ok(true);
            }
        }
        Err(failed("the contest changed too many times"))
    }

    pub(super) fn x_contests(&self, organization: &str) -> Result<Vec<Contest>, StoreError> {
        let mut all: Vec<Contest> = self
            .query_docs::<ContestDoc>(
                organization,
                "SELECT * FROM c WHERE c.kind = 'contest'",
                &[],
            )?
            .into_iter()
            .map(contest_from_doc)
            .collect::<Result<Vec<_>, _>>()?;
        all.sort_by_key(|c| (c.name.to_lowercase(), c.name.clone()));
        Ok(all)
    }

    pub(super) fn x_contest(
        &self,
        organization: &str,
        name: &str,
    ) -> Result<Option<Contest>, StoreError> {
        self.read::<ContestDoc>(organization, &contest_doc_id(name))?
            .map(|(doc, _)| contest_from_doc(doc))
            .transpose()
    }

    pub(super) fn x_delete_contest(
        &self,
        organization: &str,
        name: &str,
    ) -> Result<bool, StoreError> {
        // Notes go only after the contest did, so a failed delete costs a kept contest nothing.
        let deleted = self.delete_contest_docs(organization, name)?;
        self.x_delete_contest_notes(organization, name)?;
        Ok(deleted)
    }

    fn delete_contest_docs(&self, organization: &str, name: &str) -> Result<bool, StoreError> {
        let contest_id = contest_doc_id(name);
        let password_id = contest_password_id(name);
        // Both go in one step, so a failed delete never costs a kept contest its password.
        if self
            .read::<PasswordDoc>(organization, &password_id)?
            .is_some()
        {
            let batch = TransactionalBatch::new(organization.to_owned())
                .delete_item(contest_id.clone(), None)
                .delete_item(password_id.clone(), None);
            if self.commit(batch)? {
                return Ok(true);
            }
        }
        // No password yet (a contest never listed to an admin), or a writer got there first.
        let deleted = self.delete_doc(organization, &contest_id)?;
        self.delete_doc(organization, &password_id)?;
        Ok(deleted)
    }

    pub(super) fn x_contest_password(
        &self,
        organization: &str,
        name: &str,
        fresh: &str,
    ) -> Result<String, StoreError> {
        let id = contest_password_id(name);
        for _ in 0..ATTEMPTS {
            if let Some((doc, _)) = self.read::<PasswordDoc>(organization, &id)? {
                return Ok(doc.password);
            }
            let doc = PasswordDoc {
                id: id.clone(),
                pk: organization.to_owned(),
                kind: "contest_password".to_owned(),
                password: fresh.to_owned(),
            };
            // The create fails when another reader got there first; theirs is read next round.
            if self.create_doc(organization, &id, &doc)? {
                return Ok(doc.password);
            }
        }
        Err(failed("the contest password cannot be kept"))
    }

    pub(super) fn x_add_judge_submissions(
        &self,
        organization: &str,
        judge: &str,
        submissions: &[JudgeSubmission],
        received_at: OffsetDateTime,
    ) -> Result<usize, StoreError> {
        // A ranking is read again whole at every poll: ask once which rows are kept, so each poll
        // does not try to write every row.
        let mut kept = HashSet::new();
        if let Some(ranked) = submissions.iter().find(|s| s.submission_id.is_none()) {
            kept.extend(
                self.x_judge_submissions(organization, judge, ranked.contest_id)?
                    .iter()
                    .map(|s| judge_doc_id(judge, s)),
            );
        }
        store_judge_submissions(
            &self.judge_revisions,
            organization,
            judge,
            submissions,
            &kept,
            received_at,
            |id, doc| self.create_doc(organization, id, doc),
        )
    }

    pub(super) fn x_judge_submissions(
        &self,
        organization: &str,
        judge: &str,
        contest_id: u64,
    ) -> Result<Vec<JudgeSubmission>, StoreError> {
        let mut docs = self.query_docs::<SubmissionDoc>(
            organization,
            "SELECT * FROM c WHERE c.kind = 'judge_submission' AND c.judge = @judge \
             AND c.contest_id = @contest",
            &[("@judge", judge.into()), ("@contest", contest_id.into())],
        )?;
        // Oldest first, ties in the order they were kept.
        docs.sort_by_key(|d| (d.submitted_us, d.received_us, d.submission_id));
        docs.into_iter()
            .map(|doc| {
                Ok(JudgeSubmission {
                    submission_id: doc.submission_id,
                    contest_id,
                    handles: doc.handles,
                    problem_index: doc.problem_index,
                    submitted_at: from_micros(doc.submitted_us)?,
                })
            })
            .collect()
    }

    pub(super) fn x_submission_events(
        &self,
        organization: &str,
    ) -> Result<Vec<SubmitEvent>, StoreError> {
        let docs = self.query_docs::<EventDoc>(
            organization,
            "SELECT * FROM c WHERE STARTSWITH(c.id, 'ev:') AND c.event.kind = 'submission' \
             ORDER BY c.ord",
            &[],
        )?;
        let mut found = Vec::new();
        for doc in docs {
            found.extend(submit_event(&stored_event(doc)?));
        }
        Ok(found)
    }
}

fn contest_from_doc(doc: ContestDoc) -> Result<Contest, StoreError> {
    Ok(Contest {
        name: doc.name,
        default_profile_id: doc.default_profile_id,
        rounds: doc.rounds,
        notice_language: doc.notice_language,
        starts_at: doc.starts_us.map(from_micros).transpose()?,
        ends_at: doc.ends_us.map(from_micros).transpose()?,
    })
}

fn store_judge_submissions(
    revisions: &std::sync::Mutex<std::collections::HashMap<String, u64>>,
    organization: &str,
    judge: &str,
    submissions: &[JudgeSubmission],
    kept: &HashSet<String>,
    received_at: OffsetDateTime,
    mut create: impl FnMut(&str, &SubmissionDoc) -> Result<bool, StoreError>,
) -> Result<usize, StoreError> {
    let mut added = 0;
    for submission in submissions {
        let id = judge_doc_id(judge, submission);
        if kept.contains(&id) {
            continue;
        }
        let doc = SubmissionDoc {
            id: id.clone(),
            pk: organization.to_owned(),
            kind: "judge_submission".to_owned(),
            judge: judge.to_owned(),
            contest_id: submission.contest_id,
            submission_id: submission.submission_id,
            handles: submission.handles.clone(),
            problem_index: submission.problem_index.clone(),
            submitted_us: micros(submission.submitted_at),
            received_us: micros(received_at),
        };
        match create(&id, &doc) {
            Ok(true) => {
                added += 1;
                *revisions
                    .locked()
                    .entry(organization.to_owned())
                    .or_insert(0) += 1;
            }
            Ok(false) => {}
            Err(error) => {
                // An error after transmission may still have committed the document.
                *revisions
                    .locked()
                    .entry(organization.to_owned())
                    .or_insert(0) += 1;
                return Err(error);
            }
        }
    }
    Ok(added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_contest_doc_without_times_deserializes_with_none() {
        let raw = r#"{"id":"contest:61","pk":"org","kind":"contest","name":"a","default_profile_id":null,"rounds":[]}"#;
        let doc: ContestDoc = serde_json::from_str(raw).expect("legacy ContestDoc");
        let contest = contest_from_doc(doc).expect("convert");
        assert_eq!(contest.starts_at, None);
        assert_eq!(contest.ends_at, None);
    }

    #[test]
    fn a_contest_name_over_123_bytes_is_a_hash_and_a_shorter_one_does_not_move() {
        assert_eq!(contest_doc_id("Alpha"), "contest:416c706861");
        let fits = contest_doc_id(&"x".repeat(123));
        assert_eq!(fits.len(), 8 + 246);
        assert!(fits.starts_with("contest:78"));
        for name in ["x".repeat(124), "é".repeat(200)] {
            let id = contest_doc_id(&name);
            assert_eq!(id.len(), "contest-h:".len() + 64, "{}", name.len());
            assert_eq!(id, contest_doc_id(&name));
        }
        assert_ne!(
            contest_doc_id(&"x".repeat(124)),
            contest_doc_id(&"x".repeat(125))
        );
    }
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn sample_submission(id: u64) -> JudgeSubmission {
        JudgeSubmission {
            submission_id: Some(id),
            contest_id: 2285,
            handles: vec!["ana".to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time"),
        }
    }

    #[test]
    fn partial_failure_advances_judge_revision_and_duplicates_do_not() {
        let revisions = Mutex::new(HashMap::new());
        let now = OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("time");
        let kept = HashSet::new();
        let subs = [sample_submission(1), sample_submission(2)];

        // First submission persists (+1) and second fails with ambiguous commit state (+1).
        let mut calls = 0usize;
        let err = store_judge_submissions(
            &revisions,
            "org-a",
            "codeforces",
            &subs,
            &kept,
            now,
            |_id, _doc| {
                calls += 1;
                if calls == 1 {
                    Ok(true)
                } else {
                    Err(StoreError("transient error".to_owned()))
                }
            },
        )
        .expect_err("second create fails");
        assert!(err.to_string().contains("transient"));
        assert_eq!(revisions.locked().get("org-a").copied(), Some(2));

        // Duplicate-only retry leaves revision unchanged.
        let added = store_judge_submissions(
            &revisions,
            "org-a",
            "codeforces",
            &[sample_submission(1)],
            &kept,
            now,
            |_id, _doc| Ok(false),
        )
        .expect("duplicate retry");
        assert_eq!(added, 0);
        assert_eq!(revisions.locked().get("org-a").copied(), Some(2));
    }
}
