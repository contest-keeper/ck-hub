//! Talking to `VJudge`'s public status list (`/status/data`), which answers JSON to a client with no
//! login. For some contests that list stays empty while the public ranking
//! (`/contest/rank/single/{id}`) shows the submissions, without their ids; the ranking is read
//! then. The error type is the Codeforces one: it is the Hub's judge error, not Codeforces-only.

use crate::lock::Locked;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use time::OffsetDateTime;

use crate::codeforces::{CodeforcesError, HISTORY_ROWS, Judge, STATUS_PAGE, wait_turn};
use crate::judge::{JudgeSubmission, RoundWindow};
use crate::submissions::is_handle;
use crate::watcher::Page;

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    data: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    run_id: u64,
    /// Milliseconds since 1970, by `VJudge`'s clock.
    time: i64,
    user_name: String,
    contest_id: Option<u64>,
    /// The problem's letter in the contest.
    contest_num: Option<String>,
    /// The problem's origin judge and number, for a run outside any contest.
    oj: Option<String>,
    prob_num: Option<String>,
}

/// Reads the answer of `/status/data`, newest first. A row that is not in a contest, or has no
/// usable time, is left out.
///
/// # Errors
/// [`CodeforcesError::Malformed`] when the body is not the expected JSON.
#[cfg(test)]
pub fn parse_status(body: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
    parse_page(body, None).map(|page| page.rows)
}

/// [`parse_status`] that also tells how many rows the judge sent, for paging.
///
/// With `contest` set, a row that names another contest makes the page a refusal, whether or not
/// the row is usable: `VJudge` lists everyone's runs for a contest it will not show.
///
/// # Errors
/// [`CodeforcesError::Malformed`] when the body is not the expected JSON.
pub fn parse_page(body: &str, contest: Option<u64>) -> Result<Page, CodeforcesError> {
    let answer: Answer = serde_json::from_str(body)
        .map_err(|error| CodeforcesError::Malformed(error.to_string()))?;
    if let Some(contest) = contest
        && answer
            .data
            .iter()
            .any(|row| row.contest_id.is_some_and(|id| id != contest))
    {
        return Err(CodeforcesError::Refused(
            "the judge does not list this contest's submissions".to_owned(),
        ));
    }
    let raw = answer.data.len();
    let rows = answer
        .data
        .into_iter()
        .filter_map(|row| {
            Some(JudgeSubmission {
                submission_id: Some(row.run_id),
                contest_id: row.contest_id?,
                handles: vec![row.user_name],
                problem_index: row.contest_num?,
                submitted_at: OffsetDateTime::from_unix_timestamp(row.time / 1000).ok()?,
            })
        })
        .collect();
    Ok(Page { rows, raw })
}

/// Reads the answer of `/status/data` for one person, with no contest asked for: their newest runs
/// in any contest or none (checked 2026-12-05: `VJudge` lists both, with `contestId` on the first).
/// A run outside a contest is contest 0 and the problem is named by its origin judge.
///
/// # Errors
/// [`CodeforcesError::Malformed`] when the body is not the expected JSON.
fn parse_runs(body: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
    let answer: Answer = serde_json::from_str(body)
        .map_err(|error| CodeforcesError::Malformed(error.to_string()))?;
    Ok(answer
        .data
        .into_iter()
        .filter_map(|row| {
            let problem_index = match row.contest_num {
                Some(letter) if row.contest_id.is_some() => letter,
                _ => format!("{} {}", row.oj?, row.prob_num?),
            };
            Some(JudgeSubmission {
                submission_id: Some(row.run_id),
                contest_id: row.contest_id.unwrap_or(0),
                handles: vec![row.user_name],
                problem_index,
                submitted_at: OffsetDateTime::from_unix_timestamp(row.time / 1000).ok()?,
            })
        })
        .collect())
}

/// How long what was learned about a contest's ranking is used again, so following many people in
/// one contest costs a few requests per half minute, not a few per person.
const RANK_FOR: Duration = Duration::from_secs(30);

#[derive(Deserialize)]
struct Ranking {
    id: u64,
    /// Milliseconds since 1970.
    begin: i64,
    /// How long the contest runs, in milliseconds. Not every ranking says.
    length: Option<i64>,
    #[serde(default)]
    participants: HashMap<String, Participant>,
    /// `[user id, problem index, accepted, seconds from begin, ...]`.
    #[serde(default)]
    submissions: Vec<Vec<serde_json::Value>>,
}

#[derive(Deserialize)]
struct Participant {
    // shortcut: a team is known by its own name only; read `members` when its shape is known.
    name: String,
}

/// Reads a contest's public ranking as submissions without ids.
///
/// # Errors
/// [`CodeforcesError::Malformed`] when the body is not the ranking of this contest.
fn parse_ranking(body: &str, contest_id: u64) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
    let ranking: Ranking = serde_json::from_str(body)
        .map_err(|error| CodeforcesError::Malformed(error.to_string()))?;
    if ranking.id != contest_id {
        return Err(CodeforcesError::Malformed("another contest".to_owned()));
    }
    Ok(ranking
        .submissions
        .iter()
        .filter_map(|row| {
            let user = row.first()?.as_u64()?;
            let name = &ranking.participants.get(&user.to_string())?.name;
            // shortcut: problems past Z are left out; name them once a contest shows how.
            let problem = u8::try_from(row.get(1)?.as_u64()?)
                .ok()
                .filter(|index| *index < 26)?;
            let seconds = row.get(3)?.as_i64()?;
            let at = (ranking.begin / 1000).checked_add(seconds)?;
            // The name becomes part of a stored row's key, so only a plain handle is taken.
            is_handle(name).then_some(JudgeSubmission {
                submission_id: None,
                contest_id,
                handles: vec![name.clone()],
                problem_index: char::from(b'A' + problem).to_string(),
                submitted_at: OffsetDateTime::from_unix_timestamp(at).ok()?,
            })
        })
        .collect())
}

/// When the contest of a public ranking starts and ends.
///
/// # Errors
/// [`CodeforcesError::Malformed`] when the body is not the ranking of this contest.
fn parse_round(body: &str, contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
    let ranking: Ranking = serde_json::from_str(body)
        .map_err(|error| CodeforcesError::Malformed(error.to_string()))?;
    if ranking.id != contest_id {
        return Err(CodeforcesError::Malformed("another contest".to_owned()));
    }
    Ok(ranking
        .length
        .and_then(|length| RoundWindow::from_seconds(ranking.begin / 1000, length / 1000)))
}

/// Handles are put in a query as they are only when they are plain; anything else is encoded.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// What was last learned about a contest: `Some` holds the ranking of one whose status list shows
/// nothing, `None` says the status list does show it.
type Seen = HashMap<u64, (Instant, Option<Vec<JudgeSubmission>>)>;

/// A `VJudge` client. It needs no credentials: the lists of a public contest are public.
pub struct Client {
    agent: ureq::Agent,
    base: String,
    seen: Mutex<Seen>,
    /// Calls take turns a [`CALL_GAP`] apart. Set for the background readers only, so a page
    /// that asks live never queues behind them.
    paced: bool,
}

impl Client {
    #[must_use]
    pub fn new(base: &str) -> Self {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .user_agent("keeper-hub")
            .build()
            .into();
        Self {
            agent,
            base: base.trim_end_matches('/').to_owned(),
            seen: Mutex::default(),
            paced: false,
        }
    }

    /// The same client, its calls to the public site taking turns [`CALL_GAP`] apart.
    #[must_use]
    pub fn paced(mut self) -> Self {
        self.paced = self.base == PUBLIC_SITE;
        self
    }

    /// One page of the contest's submissions, newest first. `from` starts at 1.
    ///
    /// # Errors
    /// [`CodeforcesError::Request`] when the call fails, otherwise what [`parse_status`] says.
    pub fn status(
        &self,
        contest_id: u64,
        from: u64,
        count: u64,
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        self.list(contest_id, "", from, count).map(|page| page.rows)
    }

    /// The newest `count` submissions of one person in a contest, newest first.
    ///
    /// # Errors
    /// The same as [`Client::status`].
    pub fn status_of(
        &self,
        contest_id: u64,
        handle: &str,
        count: u64,
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        self.list(contest_id, handle, 1, count)
            .map(|page| page.rows)
    }

    /// One page of the status list, or, for a contest that list does not show, the whole ranking
    /// as the first page.
    pub(crate) fn list(
        &self,
        contest_id: u64,
        handle: &str,
        from: u64,
        count: u64,
    ) -> Result<Page, CodeforcesError> {
        let known = self
            .seen
            .locked()
            .get(&contest_id)
            .filter(|(at, _)| at.elapsed() < RANK_FOR)
            .map(|(_, ranking)| ranking.clone());
        if let Some(Some(ranking)) = &known {
            return Ok(ranked(ranking, handle, from));
        }
        let page = self.status_page(contest_id, handle, from, count)?;
        if page.raw > 0 || from > 1 {
            return Ok(page);
        }
        // Nothing for one person: either they sent nothing, or the list does not show the contest.
        if !handle.is_empty()
            && (known.is_some() || self.status_page(contest_id, "", 1, 1)?.raw > 0)
        {
            if known.is_none() {
                self.learned(contest_id, None);
            }
            return Ok(page);
        }
        let ranking = parse_ranking(
            &self.get(&format!("{}/contest/rank/single/{contest_id}", self.base))?,
            contest_id,
        )?;
        let found = ranked(&ranking, handle, from);
        self.learned(contest_id, Some(ranking));
        Ok(found)
    }

    fn learned(&self, contest_id: u64, ranking: Option<Vec<JudgeSubmission>>) {
        self.seen
            .locked()
            .insert(contest_id, (Instant::now(), ranking));
    }

    fn status_page(
        &self,
        contest_id: u64,
        handle: &str,
        from: u64,
        count: u64,
    ) -> Result<Page, CodeforcesError> {
        let url = format!(
            "{}/status/data?draw=1&start={}&length={count}&un={}&OJId=All&probNum=&res=0\
             &language=&onlyFollowee=false&orderBy=run_id&contestId={contest_id}",
            self.base,
            from.saturating_sub(1),
            encode(handle)
        );
        parse_page(&self.get(&url)?, Some(contest_id))
    }

    fn get(&self, url: &str) -> Result<String, CodeforcesError> {
        // The paced readers of every round ask from one address; they queue for turns.
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        pace(self.paced, &LAST);
        let mut response = self
            .agent
            .get(url)
            .call()
            .map_err(|_| CodeforcesError::Request("cannot reach VJudge".to_owned()))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|_| CodeforcesError::Request("cannot read the answer".to_owned()))?;
        refusal(status).map_or(Ok(body), Err)
    }
}

/// Takes a turn from `last` when `paced`: see [`Client::paced`].
fn pace(paced: bool, last: &Mutex<Option<Instant>>) {
    if paced {
        wait_turn(last, CALL_GAP);
    }
}

/// The real site, as opposed to a stand-in a test runs.
const PUBLIC_SITE: &str = "https://vjudge.net";
/// `VJudge` publishes no limit; one call a second keeps the Hub a quiet client.
const CALL_GAP: Duration = Duration::from_secs(1);

/// What an answer that is not `200` means: `429` (too many requests) and `503` pass, a `403`
/// (also what a bot check answers) or another server error is tried again later, and anything
/// else is the judge refusing.
fn refusal(status: u16) -> Option<CodeforcesError> {
    let why = format!("VJudge answered {status}");
    match status {
        200 => None,
        429 | 503 => Some(CodeforcesError::Limited(why)),
        // A bot check answers 403 too: it passes, it is not the contest being closed.
        403 | 500..=599 => Some(CodeforcesError::Request(why)),
        _ => Some(CodeforcesError::Refused(why)),
    }
}

/// The ranking as the one page of a list: everything of `handle`, or of everyone for an empty one.
/// `raw` is zero so the page counts as the last one.
fn ranked(ranking: &[JudgeSubmission], handle: &str, from: u64) -> Page {
    let mut rows: Vec<JudgeSubmission> = ranking
        .iter()
        .filter(|row| {
            from <= 1
                && (handle.is_empty() || row.handles.iter().any(|h| h.eq_ignore_ascii_case(handle)))
        })
        .cloned()
        .collect();
    // Newest first, like the status list.
    rows.sort_by_key(|row| std::cmp::Reverse(row.submitted_at));
    Page { rows, raw: 0 }
}

impl Judge for Client {
    fn submissions_of(
        &self,
        contest_id: u64,
        handle: &str,
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        self.status_of(contest_id, handle, STATUS_PAGE)
    }

    fn history_of(&self, handle: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        parse_runs(&self.get(&format!(
            "{}/status/data?draw=1&start=0&length={HISTORY_ROWS}&un={}&OJId=All&probNum=&res=0&language=&onlyFollowee=false&orderBy=run_id",
            self.base,
            encode(handle)
        ))?)
    }

    fn round_of(&self, contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        parse_round(
            &self.get(&format!("{}/contest/rank/single/{contest_id}", self.base))?,
            contest_id,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = r#"{"data":[
        {"runId":74477117,"time":1795789024000,"userName":"robbertp","status":"Accepted",
         "contestId":871412,"contestNum":"C","oj":null,"probNum":null},
        {"runId":74479366,"time":1795797584000,"userName":"caluete","status":"Accepted",
         "contestId":null,"contestNum":null,"oj":"CSES","probNum":"1094"},
        {"runId":74476990,"time":9223372036854775807,"userName":"x","contestId":871412,"contestNum":"A"}
    ],"recordsTotal":9999999}"#;

    #[test]
    fn only_the_public_site_is_paced() {
        assert!(Client::new(PUBLIC_SITE).paced().paced);
        assert!(!Client::new("http://127.0.0.1:1").paced().paced);
        let last = Mutex::new(None);
        let start = Instant::now();
        pace(false, &last);
        pace(false, &last);
        assert!(start.elapsed() < CALL_GAP, "an unpaced call never waits");
        pace(true, &last);
        pace(true, &last);
        assert!(start.elapsed() >= CALL_GAP, "paced calls are a gap apart");
    }

    #[test]
    fn a_foreign_row_refuses_the_page_even_when_it_is_unusable() {
        let body = r#"{"data":[{"runId":1,"time":1795797584000,"userName":"ana",
            "contestId":8,"contestNum":null}]}"#;
        assert!(matches!(
            parse_page(body, Some(7)),
            Err(CodeforcesError::Refused(_))
        ));
        assert_eq!(parse_page(body, None).expect("parsed").raw, 1);
        let own = body.replace("\"contestId\":8", "\"contestId\":7");
        assert_eq!(parse_page(&own, Some(7)).expect("parsed").rows.len(), 0);
    }

    #[test]
    fn runs_are_read_in_a_contest_or_outside_any() {
        let body = r#"{"data":[{"runId":5,"time":1795797584000,"userName":"ana","oj":"CSES",
            "probNum":"1094","status":"Accepted"},
            {"runId":6,"time":1795797584000,"userName":"ana"},
            {"runId":7,"time":1795797585000,"userName":"ana","contestId":9,"contestNum":"C",
            "oj":"AtCoder","probNum":"abc_e"}]}"#;
        let rows = parse_runs(body).expect("parsed");
        assert_eq!(rows.len(), 2, "a row that names no problem is left out");
        assert_eq!(
            (rows[1].contest_id, rows[1].problem_index.as_str()),
            (9, "C"),
            "a contest run keeps the contest and its letter"
        );
        assert_eq!(
            (rows[0].contest_id, rows[0].problem_index.as_str()),
            (0, "CSES 1094")
        );
    }

    #[test]
    fn reads_when_a_ranking_says_the_contest_runs() {
        let body = r#"{"id":7,"begin":1795789024000,"length":18000000,"participants":{},"submissions":[]}"#;
        let round = parse_round(body, 7).expect("parsed").expect("a window");
        assert_eq!(round.start.unix_timestamp(), 1_795_789_024);
        assert_eq!(round.end.unix_timestamp(), 1_795_807_024);
        let short = r#"{"id":7,"begin":1795789024000}"#;
        assert_eq!(parse_round(short, 7).expect("parsed"), None);
        assert!(parse_round(body, 8).is_err(), "another contest is refused");
    }

    #[test]
    fn reads_contest_rows_with_the_judges_time_and_skips_the_rest() {
        let rows = parse_status(BODY).expect("parsed");
        assert_eq!(
            rows.len(),
            1,
            "a row outside a contest or with no time is left out"
        );
        assert_eq!(rows[0].submission_id, Some(74_477_117));
        assert_eq!(rows[0].contest_id, 871_412);
        assert_eq!(rows[0].problem_index, "C");
        assert_eq!(rows[0].handles, vec!["robbertp"]);
        assert_eq!(rows[0].submitted_at.unix_timestamp(), 1_795_789_024);
    }

    #[test]
    fn a_ranking_gives_rows_without_an_id_and_only_for_plain_handles() {
        // The shape of `/contest/rank/single/{id}`, with made-up people.
        let body = r#"{"id":900001,"title":"t","begin":1796277600000,"length":1800000000,
            "isReplay":false,
            "participants":{"11":{"type":"user","name":"ana_x","members":[]},
                            "12":{"type":"user","name":"no/id","members":[]}},
            "submissions":[[11,2,0,545,0.0,31.0],[12,0,1,60],[13,0,1,60],[11,26,1,60],
                           [11,0,1,9223372036854775807],[11]]}"#;
        let rows = parse_ranking(body, 900_001).expect("parsed");
        assert_eq!(
            rows.len(),
            1,
            "odd names, problems, users and times are left out"
        );
        assert_eq!(rows[0].submission_id, None);
        assert_eq!(rows[0].handles, ["ana_x"]);
        assert_eq!(rows[0].problem_index, "C");
        assert_eq!(rows[0].submitted_at.unix_timestamp(), 1_796_278_145);
        assert!(parse_ranking(body, 5).is_err(), "another contest's ranking");
        assert!(parse_ranking(r#"{"error":"x"}"#, 900_001).is_err());
    }

    #[test]
    fn a_body_that_is_not_the_list_is_malformed() {
        assert!(matches!(
            parse_status("<html>Just a moment...</html>"),
            Err(CodeforcesError::Malformed(_))
        ));
        assert!(parse_status(r#"{"data":[{"runId":"x"}]}"#).is_err());
        assert_eq!(parse_status("{}").expect("empty").len(), 0);
    }

    #[test]
    fn too_many_requests_is_a_rate_limit_and_a_closed_contest_a_refusal() {
        assert!(refusal(200).is_none());
        assert!(matches!(refusal(429), Some(CodeforcesError::Limited(_))));
        assert!(matches!(refusal(503), Some(CodeforcesError::Limited(_))));
        assert!(matches!(refusal(403), Some(CodeforcesError::Request(_))));
        assert!(matches!(refusal(404), Some(CodeforcesError::Refused(_))));
        assert!(matches!(refusal(502), Some(CodeforcesError::Request(_))));
    }

    #[test]
    fn a_handle_is_encoded_in_the_query() {
        assert_eq!(encode("robbertp_1.x-y"), "robbertp_1.x-y");
        assert_eq!(encode("a b&c=d"), "a%20b%26c%3Dd");
    }
}
