//! Talking to the Codeforces API.

use crate::lock::Locked;
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;
use sha2::{Digest, Sha512};
use time::OffsetDateTime;

use crate::judge::{JudgeSubmission, RoundWindow};

#[derive(Debug, thiserror::Error)]
pub enum CodeforcesError {
    #[error("the answer is not what Codeforces sends: {0}")]
    Malformed(String),
    #[error("Codeforces refused the request: {0}")]
    Refused(String),
    /// The judge said too many calls were made: try again later. Never a refusal of the contest.
    #[error("the judge asked to wait: {0}")]
    Limited(String),
    #[error("the request failed: {0}")]
    Request(String),
}

#[derive(Deserialize)]
struct Answer {
    status: String,
    comment: Option<String>,
    #[serde(default)]
    result: Vec<Row>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    id: u64,
    /// Absent for a submission outside any contest (a user's own history); that is contest 0.
    #[serde(default)]
    contest_id: u64,
    creation_time_seconds: i64,
    problem: Problem,
    author: Author,
}

#[derive(Deserialize)]
struct Problem {
    index: String,
}

#[derive(Deserialize)]
struct Author {
    members: Vec<Member>,
}

#[derive(Deserialize)]
struct Member {
    handle: String,
}

/// What Codeforces says when calls come too fast (its API help page: "Call limit exceeded").
const CALL_LIMIT: &str = "Call limit exceeded";

/// A `FAILED` answer: a rate limit, which passes, or a refusal, which stays.
fn failed(comment: Option<String>, status: String) -> CodeforcesError {
    match comment {
        Some(comment) if comment.contains(CALL_LIMIT) => CodeforcesError::Limited(comment),
        comment => CodeforcesError::Refused(comment.unwrap_or(status)),
    }
}

/// Reads the answer of `contest.status`. Codeforces lists the newest submission first.
///
/// # Errors
/// [`CodeforcesError::Limited`] when Codeforces says calls come too fast,
/// [`CodeforcesError::Refused`] when it says `FAILED` for anything else, [`CodeforcesError::Malformed`]
/// when the body is not the expected JSON.
pub fn parse_status(body: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
    let answer: Answer = serde_json::from_str(body)
        .map_err(|error| CodeforcesError::Malformed(error.to_string()))?;
    if answer.status != "OK" {
        return Err(failed(answer.comment, answer.status));
    }
    let mut submissions = Vec::with_capacity(answer.result.len());
    for row in answer.result {
        let submitted_at =
            OffsetDateTime::from_unix_timestamp(row.creation_time_seconds).map_err(|_| {
                CodeforcesError::Malformed("a submission time is out of range".to_owned())
            })?;
        submissions.push(JudgeSubmission {
            submission_id: Some(row.id),
            contest_id: row.contest_id,
            handles: row.author.members.into_iter().map(|m| m.handle).collect(),
            problem_index: row.problem.index,
            submitted_at,
        });
    }
    Ok(submissions)
}

#[derive(Deserialize)]
struct StandingsAnswer {
    status: String,
    comment: Option<String>,
    result: Option<Standings>,
}

#[derive(Deserialize)]
struct Standings {
    contest: ContestInfo,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContestInfo {
    /// Absent for a contest that has not been scheduled.
    start_time_seconds: Option<i64>,
    duration_seconds: Option<i64>,
}

impl ContestInfo {
    fn window(self) -> Option<RoundWindow> {
        RoundWindow::from_seconds(self.start_time_seconds?, self.duration_seconds?)
    }
}

#[derive(Deserialize)]
struct ContestList {
    status: String,
    comment: Option<String>,
    result: Option<Vec<ListedContest>>,
}

#[derive(Deserialize)]
struct ListedContest {
    id: u64,
    #[serde(flatten)]
    contest: ContestInfo,
}

type ContestIndex = HashMap<u64, ContestInfo>;

fn parse_contest_list(body: &str) -> Result<ContestIndex, CodeforcesError> {
    let list: ContestList = serde_json::from_str(body)
        .map_err(|error| CodeforcesError::Malformed(error.to_string()))?;
    if list.status != "OK" {
        return Err(failed(list.comment, list.status));
    }
    let entries = list
        .result
        .ok_or_else(|| CodeforcesError::Malformed("the contest list has no result".to_owned()))?;
    Ok(entries
        .into_iter()
        .map(|entry| (entry.id, entry.contest))
        .collect())
}

/// Reads the answer of `contest.standings` for when the contest runs.
///
/// # Errors
/// [`CodeforcesError::Limited`] when Codeforces says calls come too fast,
/// [`CodeforcesError::Refused`] when it says `FAILED` for anything else, [`CodeforcesError::Malformed`]
/// when the body is not the expected JSON.
pub fn parse_round(body: &str) -> Result<Option<RoundWindow>, CodeforcesError> {
    let answer: StandingsAnswer = serde_json::from_str(body)
        .map_err(|error| CodeforcesError::Malformed(error.to_string()))?;
    if answer.status != "OK" {
        return Err(failed(answer.comment, answer.status));
    }
    Ok(answer.result.and_then(|result| result.contest.window()))
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("writing to a string");
    }
    text
}

/// The query string for a signed call: the parameters, `apiKey`, `time` and `apiSig`, with the
/// parameters in the order the signature covers. `rand` is six characters the caller picks.
#[must_use]
pub fn signed_query(
    method: &str,
    params: &[(&str, String)],
    key: &str,
    secret: &str,
    time: i64,
    rand: &str,
) -> String {
    let mut all: Vec<(String, String)> = params
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    all.push(("apiKey".to_owned(), key.to_owned()));
    all.push(("time".to_owned(), time.to_string()));
    all.sort();
    let joined = all
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&");
    let digest = Sha512::digest(format!("{rand}/{method}?{joined}#{secret}").as_bytes());
    format!("{joined}&apiSig={rand}{}", hex(&digest))
}

/// The real site, as opposed to a stand-in a test runs.
const PUBLIC_SITE: &str = "https://codeforces.com";
/// Codeforces allows about one call every two seconds.
const CALL_GAP: Duration = Duration::from_secs(2);

/// Waits until `gap` has passed since the last turn taken from `last`, and takes the next one.
/// Callers queue on the lock.
pub(crate) fn wait_turn(last: &Mutex<Option<Instant>>, gap: Duration) {
    let mut last = last.locked();
    if let Some(at) = *last {
        std::thread::sleep(gap.saturating_sub(at.elapsed()));
    }
    *last = Some(Instant::now());
}

/// A Codeforces API client. With credentials every call is signed, which also covers gyms and
/// group contests; without them only public contests can be read.
pub struct Client {
    agent: ureq::Agent,
    base: String,
    credentials: Option<(String, String)>,
    /// `None` remembers a failed read, so a Codeforces outage is not retried by every page load.
    contest_lists: Mutex<HashMap<bool, (Instant, Option<ContestIndex>)>>,
}

impl Client {
    #[must_use]
    pub fn new(base: &str, credentials: Option<(String, String)>) -> Self {
        // Codeforces explains a refusal in a JSON body with an error status, so the body is read
        // whatever the status is.
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(20)))
            .http_status_as_error(false)
            .build()
            .into();
        Self {
            agent,
            base: base.trim_end_matches('/').to_owned(),
            credentials,
            contest_lists: Mutex::default(),
        }
    }

    /// One page of `contest.status`, newest first. `from` starts at 1.
    ///
    /// # Errors
    /// [`CodeforcesError::Request`] when the call fails, otherwise what [`parse_status`] says. The
    /// error never holds the address, which carries the API key.
    pub fn status(
        &self,
        contest_id: u64,
        from: u64,
        count: u64,
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        self.contest_status(&[
            ("contestId", contest_id.to_string()),
            ("from", from.to_string()),
            ("count", count.to_string()),
        ])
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
        self.contest_status(&[
            ("contestId", contest_id.to_string()),
            ("handle", handle.to_owned()),
            ("from", "1".to_owned()),
            ("count", count.to_string()),
        ])
    }

    /// The newest submissions of one person, in any contest or none. One call: the newest
    /// [`HISTORY_ROWS`] are read.
    ///
    /// # Errors
    /// The same as [`Client::status`].
    pub fn history(&self, handle: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        parse_status(&self.call(
            "user.status",
            &[
                ("handle", handle.to_owned()),
                ("from", "1".to_owned()),
                ("count", HISTORY_ROWS.to_string()),
            ],
        )?)
    }

    fn contest_status(
        &self,
        params: &[(&str, String)],
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        parse_status(&self.call("contest.status", params)?)
    }

    /// When the contest starts and ends, from the first row of its standings.
    ///
    /// # Errors
    /// [`CodeforcesError::Request`] when the call fails, otherwise what [`parse_round`] says.
    pub fn round(&self, contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        match self.standings_window(contest_id) {
            // Codeforces limits the standings endpoint for public rounds, even with credentials.
            Err(error @ CodeforcesError::Refused(_)) => self
                .contest_info(contest_id, false)
                .ok()
                .flatten()
                .map(ContestInfo::window)
                .ok_or(error),
            answer => answer,
        }
    }

    fn standings_window(&self, contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        parse_round(&self.call(
            "contest.standings",
            &[
                ("contestId", contest_id.to_string()),
                ("from", "1".to_owned()),
                ("count", "1".to_owned()),
            ],
        )?)
    }

    /// The judge's public list and its gym list (with the configured credentials when present)
    /// distinguish public rounds from gym, mashup and restricted rounds. A failed list is not
    /// evidence that a contest is private.
    fn venue_only(&self, contest_id: u64) -> Option<bool> {
        let public = self.contest_info(contest_id, false);
        if matches!(public, Ok(Some(_))) {
            return Some(false);
        }
        if self
            .contest_info(contest_id, true)
            .is_ok_and(|gym| gym.is_some())
        {
            return Some(true);
        }
        if public.is_ok()
            && self.credentials.is_some()
            && self
                .standings_window(contest_id)
                .is_ok_and(|window| window.is_some())
        {
            return Some(true);
        }
        None
    }

    fn contest_info(&self, id: u64, gym: bool) -> Result<Option<ContestInfo>, CodeforcesError> {
        let failed = || CodeforcesError::Request("cannot reach Codeforces".to_owned());
        if let Some((at, list)) = self.contest_lists.locked().get(&gym) {
            match list {
                Some(list) if at.elapsed() < Duration::from_mins(10) => {
                    return Ok(list.get(&id).copied());
                }
                None if at.elapsed() < Duration::from_mins(1) => return Err(failed()),
                _ => {}
            }
        }
        // The lock is not held across the request, so one slow call cannot queue the others.
        let started = Instant::now();
        let params = [("gym", gym.to_string())];
        let list = self
            .call_as(
                "contest.list",
                &params,
                self.credentials.as_ref().filter(|_| gym),
            )
            .and_then(|body| parse_contest_list(&body));
        let mut lists = self.contest_lists.locked();
        match list {
            Ok(list) => {
                let found = list.get(&id).copied();
                lists.insert(gym, (Instant::now(), Some(list)));
                Ok(found)
            }
            Err(error) => {
                // A request that began later may already have stored a good list: keep it.
                if !matches!(lists.get(&gym), Some((at, Some(_))) if *at > started) {
                    lists.insert(gym, (Instant::now(), None));
                }
                Err(error)
            }
        }
    }

    /// The body of one API call, signed when there are credentials.
    fn call(&self, method: &str, params: &[(&str, String)]) -> Result<String, CodeforcesError> {
        self.call_as(method, params, self.credentials.as_ref())
    }

    fn call_as(
        &self,
        method: &str,
        params: &[(&str, String)],
        credentials: Option<&(String, String)>,
    ) -> Result<String, CodeforcesError> {
        let query = match credentials {
            Some((key, secret)) => {
                let now = OffsetDateTime::now_utc();
                let rand = format!("{:06}", now.nanosecond() % 1_000_000);
                signed_query(method, params, key, secret, now.unix_timestamp(), &rand)
            }
            None => params
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("&"),
        };
        let url = format!("{}/api/{method}?{query}", self.base);
        // The watcher, the follower and the page all ask from one address.
        // The turn is taken last, so nothing between it and the request can eat into the gap.
        if self.base == PUBLIC_SITE {
            static LAST: Mutex<Option<Instant>> = Mutex::new(None);
            wait_turn(&LAST, CALL_GAP);
        }
        let mut response = self
            .agent
            .get(&url)
            .call()
            .map_err(|_| CodeforcesError::Request("cannot reach Codeforces".to_owned()))?;
        let body = response
            .body_mut()
            .read_to_string()
            .map_err(|_| CodeforcesError::Request("cannot read the answer".to_owned()))?;
        Ok(body)
    }
}

/// How many submissions one call to the judge returns. A full answer may have left older ones out.
pub(crate) const STATUS_PAGE: u64 = 100;
/// How many of a person's newest submissions, in any contest or none, are read: the last fifty.
pub(crate) const HISTORY_ROWS: u64 = 50;

/// Where the submissions of a person in a contest come from. The Codeforces client is the real one;
/// tests use a fake.
pub trait Judge: Send + Sync {
    /// The newest submissions of `handle` in `contest_id`, newest first.
    ///
    /// # Errors
    /// The judge cannot be asked or does not answer as expected.
    fn submissions_of(
        &self,
        contest_id: u64,
        handle: &str,
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError>;

    /// Whether this round's participant list belongs to the venue, when the judge confirms it.
    fn venue_only(&self, _contest_id: u64) -> Option<bool> {
        None
    }

    /// When the contest runs, if the judge says. The default says nothing, so a fake judge need
    /// not know about rounds.
    ///
    /// # Errors
    /// The judge cannot be asked or does not answer as expected.
    fn round_of(&self, _contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        Ok(None)
    }

    /// Everything `handle` submitted anywhere, newest first; a submission outside any contest has
    /// contest 0. The default says the judge cannot tell.
    ///
    /// # Errors
    /// The judge cannot be asked, does not answer as expected, or has no such list.
    fn history_of(&self, _handle: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        Err(CodeforcesError::Request(
            "the judge gives no history".to_owned(),
        ))
    }
}

impl Judge for Client {
    fn submissions_of(
        &self,
        contest_id: u64,
        handle: &str,
    ) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        self.status_of(contest_id, handle, STATUS_PAGE)
    }

    fn round_of(&self, contest_id: u64) -> Result<Option<RoundWindow>, CodeforcesError> {
        self.round(contest_id)
    }

    fn venue_only(&self, contest_id: u64) -> Option<bool> {
        self.venue_only(contest_id)
    }

    fn history_of(&self, handle: &str) -> Result<Vec<JudgeSubmission>, CodeforcesError> {
        self.history(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn callers_of_one_site_take_turns_a_gap_apart() {
        let last = Mutex::new(None);
        let gap = Duration::from_millis(40);
        let start = Instant::now();
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| wait_turn(&last, gap));
            }
        });
        assert!(start.elapsed() >= gap * 2);
    }

    const BODY: &str = r#"{"status":"OK","result":[
        {"id":20,"contestId":1900,"creationTimeSeconds":1800000100,
         "problem":{"contestId":1900,"index":"B","name":"x"},
         "author":{"members":[{"handle":"tourist"},{"handle":"petr"}]},"verdict":"OK"},
        {"id":10,"contestId":1900,"creationTimeSeconds":1800000000,
         "problem":{"contestId":1900,"index":"A","name":"y"},
         "author":{"members":[{"handle":"petr"}]}}]}"#;

    #[test]
    fn a_submission_without_a_contest_is_contest_zero_and_does_not_spoil_the_rest() {
        let body = r#"{"status":"OK","result":[
            {"id":2,"creationTimeSeconds":1800000100,"problem":{"index":"A"},
             "author":{"members":[{"handle":"ana"}]}},
            {"id":1,"contestId":7,"creationTimeSeconds":1800000000,"problem":{"index":"B"},
             "author":{"members":[{"handle":"ana"}]}}]}"#;
        let rows = parse_status(body).expect("parsed");
        assert_eq!(
            rows.iter().map(|r| r.contest_id).collect::<Vec<_>>(),
            [0, 7]
        );
    }

    #[test]
    fn reads_submissions_newest_first() {
        let submissions = parse_status(BODY).expect("parsed");
        assert_eq!(submissions.len(), 2);
        assert_eq!(submissions[0].submission_id, Some(20));
        assert_eq!(submissions[0].handles, vec!["tourist", "petr"]);
        assert_eq!(submissions[0].problem_index, "B");
        assert_eq!(submissions[1].submitted_at.unix_timestamp(), 1_800_000_000);
    }

    #[test]
    fn a_failed_status_is_a_refusal_with_the_comment() {
        let error = parse_status(r#"{"status":"FAILED","comment":"contestId: not found"}"#)
            .expect_err("refused");
        assert!(error.to_string().contains("contestId: not found"));
    }

    #[test]
    fn a_rate_limit_is_not_a_refusal() {
        let limited = r#"{"status":"FAILED","comment":"Call limit exceeded"}"#;
        assert!(matches!(
            parse_status(limited),
            Err(CodeforcesError::Limited(_))
        ));
        assert!(matches!(
            parse_round(limited),
            Err(CodeforcesError::Limited(_))
        ));
        let private = r#"{"status":"FAILED","comment":"contestId: You have no access"}"#;
        assert!(matches!(
            parse_status(private),
            Err(CodeforcesError::Refused(_))
        ));
        assert!(matches!(
            parse_status(r#"{"status":"FAILED"}"#),
            Err(CodeforcesError::Refused(why)) if why == "FAILED"
        ));
    }

    #[test]
    fn roster_scope_distinguishes_public_gym_and_unknown_rounds() {
        let client = Client::new("http://127.0.0.1:0", None);
        let public = parse_contest_list(
            r#"{"status":"OK","result":[{"id":7,"startTimeSeconds":1800000000,"durationSeconds":3600}]}"#,
        ).expect("public list");
        let gym = parse_contest_list(r#"{"status":"OK","result":[{"id":8}]}"#).expect("gym list");
        assert_eq!(
            public[&7].window(),
            RoundWindow::from_seconds(1_800_000_000, 3600)
        );
        *client.contest_lists.locked() = HashMap::from([
            (false, (Instant::now(), Some(public))),
            (true, (Instant::now(), Some(gym))),
        ]);
        assert_eq!(client.venue_only(7), Some(false));
        assert_eq!(client.venue_only(8), Some(true));
        assert_eq!(client.venue_only(9), None);
    }

    #[test]
    fn a_failed_contest_list_is_remembered_for_a_minute() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let requests = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = requests.clone();
        std::thread::spawn(move || {
            // Each connection is dropped unanswered, so the call fails.
            for _ in listener.incoming().flatten() {
                seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        });
        let client = Client::new(&base, None);
        assert!(client.contest_info(7, false).is_err());
        // The remembered failure answers without another request.
        assert!(client.contest_info(7, false).is_err());
        assert_eq!(requests.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[test]
    fn reads_when_a_contest_runs() {
        let body = r#"{"status":"OK","result":{"contest":{"id":1,"startTimeSeconds":1000,"durationSeconds":7200},"problems":[],"rows":[]}}"#;
        let round = parse_round(body).expect("parsed").expect("a window");
        assert_eq!(round.start.unix_timestamp(), 1000);
        assert_eq!(round.end.unix_timestamp(), 8200);
        let unscheduled = r#"{"status":"OK","result":{"contest":{"id":1,"durationSeconds":7200}}}"#;
        assert_eq!(parse_round(unscheduled).expect("parsed"), None);
        assert!(parse_round(r#"{"status":"FAILED","comment":"no"}"#).is_err());
    }

    #[test]
    fn garbage_is_malformed() {
        assert!(matches!(
            parse_status("<html>"),
            Err(CodeforcesError::Malformed(_))
        ));
    }

    #[test]
    fn the_signature_covers_sorted_parameters_and_the_secret() {
        let query = signed_query(
            "contest.status",
            &[("contestId", "1".to_owned()), ("count", "5".to_owned())],
            "k",
            "s",
            100,
            "abcdef",
        );
        let signed = "abcdef/contest.status?apiKey=k&contestId=1&count=5&time=100#s";
        let digest = Sha512::digest(signed.as_bytes());
        let hex = hex(&digest);
        assert_eq!(
            query,
            format!("apiKey=k&contestId=1&count=5&time=100&apiSig=abcdef{hex}")
        );
        assert!(
            !query.contains('s') || !query.contains("#s"),
            "the secret is never sent"
        );
    }
}
