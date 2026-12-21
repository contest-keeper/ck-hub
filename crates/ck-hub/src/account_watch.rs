//! Which judge accounts were used on a stick, and what was done with them besides submitting:
//! problems and messages opened. All of it is read from events the stick already sends (logins,
//! submits and the network log), so no new event kind is needed.
//!
//! An account is a suspect when a second one is used on the same judge: a contestant logs in as
//! one person. Activity is marked `contest_related` when it is about a contest the stick's
//! contest follows, `None` when that cannot be told.

use ck_protocol::{AccountActivity, AccountActivityKind, ContestRelation, EventKind, NetworkAlert};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use time::OffsetDateTime;

use crate::evidence::Evidence;
use crate::judge::{JudgeKind, JudgeSubmission, SubmitEvent};
use crate::matcher::match_with_evidence;
use crate::network;
use crate::recordings::{Kind, Recording};
use crate::store::StoredEvent;
use crate::submissions::{GRACE, Reason, WINDOW, happened_at, is_handle};

/// The newest activity rows listed.
const MAX_ACTIVITY: usize = 200;
const MAX_ALERTS: usize = 50;

/// What the stick's firewall flagged, with the picture taken then.
#[derive(Debug, Serialize, PartialEq)]
pub struct AlertView {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The host and port the firewall flagged.
    pub what: String,
    /// The stick's name for the picture, when it took one.
    pub screenshot: Option<String>,
    /// When the picture shows the screen, from sticks that say it: the page shows how far it is from t.
    #[serde(with = "time::serde::rfc3339::option")]
    pub screenshot_at: Option<OffsetDateTime>,
    /// The recording that holds the picture once it has arrived, to open at
    /// `/api/v1/orgs/{slug}/recordings/{id}/view`.
    pub recording_id: Option<String>,
}

/// The `network_alert` events of a stick, newest first. A `what` that is not a short plain text is
/// not shown, so nothing a stick sends reaches the page unchecked. `recordings` are the stick's.
#[must_use]
pub fn alerts(stored: &[StoredEvent], recordings: &[Recording]) -> Vec<AlertView> {
    let mut alerts = firewall_alerts(stored, recordings);
    alerts.truncate(MAX_ALERTS);
    alerts
}

pub(crate) fn firewall_alerts(stored: &[StoredEvent], recordings: &[Recording]) -> Vec<AlertView> {
    let mut found = every_alert(stored, recordings);
    found.retain(|a| !is_bluetooth(&a.what));
    found
}

/// The Bluetooth alerts of a stick, newest first. They are not a host and port, so [`alerts`]
/// leaves them out: they must never show as a refused site.
#[must_use]
pub fn bluetooth_alerts(stored: &[StoredEvent], recordings: &[Recording]) -> Vec<AlertView> {
    let mut found = every_alert(stored, recordings);
    found.retain(|a| is_bluetooth(&a.what));
    found.truncate(MAX_ALERTS);
    found
}

fn is_bluetooth(what: &str) -> bool {
    what.starts_with("Bluetooth: ")
}

/// The pictures taken at any alert of the stick, however old: [`alerts`] lists only the newest.
#[must_use]
pub fn flagged_recordings(stored: &[StoredEvent], recordings: &[Recording]) -> HashSet<String> {
    every_alert(stored, recordings)
        .into_iter()
        .filter_map(|alert| alert.recording_id)
        .collect()
}

fn every_alert(stored: &[StoredEvent], recordings: &[Recording]) -> Vec<AlertView> {
    let mut found: Vec<AlertView> = stored
        .iter()
        .filter(|item| item.event.kind == EventKind::NetworkAlert)
        .filter_map(|item| {
            let alert: NetworkAlert = serde_json::from_value(item.event.payload.clone()).ok()?;
            if alert.what.is_empty()
                || alert.what.chars().count() > 80
                || alert.what.chars().any(char::is_control)
            {
                return None;
            }
            let screenshot = alert.screenshot.filter(|file| file.chars().count() <= 64);
            let recording_id = screenshot.as_ref().and_then(|file| {
                recordings
                    .iter()
                    .find(|r| &r.file == file && r.kind == Kind::Snapshot && r.is_complete())
                    .map(|r| r.id.clone())
            });
            Some(AlertView {
                at: item.event.sent_at.as_offset_date_time(),
                what: alert.what,
                screenshot_at: alert
                    .screenshot_at
                    .filter(|_| screenshot.is_some())
                    .map(ck_protocol::Timestamp::as_offset_date_time),
                screenshot,
                recording_id,
            })
        })
        .collect();
    found.sort_by_key(|row| std::cmp::Reverse(row.at));
    found
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AccountView {
    pub judge: JudgeKind,
    /// Where the judge's pages are, so the page can link the handle.
    pub site: &'static str,
    pub handle: String,
    /// The latest account used on this judge.
    pub current: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub first_seen: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub last_seen: OffsetDateTime,
}

#[derive(Debug, Serialize, PartialEq, Eq, Clone, Copy, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    ProblemOpened,
    MessageOpened,
    ProfileViewed,
    SubmissionsViewed,
    StandingsViewed,
    ContestOpened,
    ContestRegistration,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ActivityRow {
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    pub judge: JudgeKind,
    /// The account in use on that judge at the time, when one was known.
    pub handle: Option<String>,
    pub kind: ActivityKind,
    pub contest_id: Option<u64>,
    /// `None` when no contest is known to compare with, or the page names none.
    pub contest_related: Option<bool>,
    pub path: String,
    /// The user whose profile or submissions were looked at.
    pub target: Option<String>,
}

/// Each time an account was used on a judge (a login, a submit or an `account` event), in the order stored. The time
/// is the stick's, bounded as the comparison of submissions bounds it, so a stick with a wrong
/// clock cannot move an account's first sight past the submissions it made.
fn uses(stored: &[StoredEvent]) -> Vec<(OffsetDateTime, JudgeKind, String)> {
    stored
        .iter()
        .filter_map(|item| {
            let (judge, handle) = who(item)?;
            Some((happened_at(item), judge, handle))
        })
        .collect()
}

/// Accounts seen in login and submit events, per judge, oldest first.
#[must_use]
pub fn accounts(stored: &[StoredEvent]) -> Vec<AccountView> {
    let mut found: Vec<AccountView> = Vec::new();
    for (at, judge, handle) in uses(stored) {
        let handle = handle.as_str();
        match found
            .iter_mut()
            .find(|a| a.judge == judge && a.handle.eq_ignore_ascii_case(handle))
        {
            Some(known) => {
                known.first_seen = known.first_seen.min(at);
                known.last_seen = known.last_seen.max(at);
            }
            None => found.push(AccountView {
                judge,
                site: judge.site(),
                handle: handle.to_owned(),
                current: false,
                first_seen: at,
                last_seen: at,
            }),
        }
    }
    for judge in JudgeKind::ALL {
        if let Some(latest) = found
            .iter_mut()
            .filter(|a| a.judge == judge)
            .max_by_key(|a| a.last_seen)
        {
            latest.current = true;
        }
    }
    found
}

/// The judge and account an event names: a login or submit, or an `account` event that says one.
fn who(item: &StoredEvent) -> Option<(JudgeKind, String)> {
    let payload = &item.event.payload;
    let (judge, handle) = match item.event.kind {
        EventKind::Login | EventKind::Submission => (
            JudgeKind::of_payload(payload)?,
            ["username", "handle"]
                .iter()
                .find_map(|name| payload.get(*name).and_then(Value::as_str))?
                .to_owned(),
        ),
        EventKind::Account => {
            let activity: AccountActivity = serde_json::from_value(payload.clone()).ok()?;
            (JudgeKind::from_key(&activity.platform)?, activity.account?)
        }
        _ => return None,
    };
    is_handle(&handle).then_some((judge, handle))
}

/// Judges on which more than one account was used on this stick.
#[must_use]
pub fn switched(accounts: &[AccountView]) -> Vec<JudgeKind> {
    JudgeKind::ALL
        .into_iter()
        .filter(|judge| accounts.iter().filter(|a| a.judge == *judge).count() > 1)
        .collect()
}

/// What a page on a judge is about, as far as its address tells.
struct Page {
    judge: JudgeKind,
    kind: ActivityKind,
    contest_id: Option<u64>,
    /// The user a profile or submissions page is about.
    target: Option<String>,
}

/// The judge a host belongs to, and what the path of a page on it is about. A registration is
/// sent with POST, everything else is read with GET.
fn classify(host: &str, method: &str, path: &str) -> Option<Page> {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let number = |rest: &str| {
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    };
    let user = |rest: &str| {
        let name = rest.split('/').next().unwrap_or_default();
        is_handle(name).then(|| name.to_owned())
    };
    let on = |name: &str| host == name || host.ends_with(&format!(".{name}"));
    let page = |judge, kind, contest_id, target| {
        Some(Page {
            judge,
            kind,
            contest_id,
            target,
        })
    };
    if on("codeforces.com") {
        // A contest of a group is the same page under `/group/<name>/`.
        let path = path
            .strip_prefix("/group/")
            .and_then(|rest| rest.find('/').map(|slash| &rest[slash..]))
            .unwrap_or(path);
        let cf = JudgeKind::Codeforces;
        if let Some(rest) = path.strip_prefix("/contestRegistration/") {
            return page(cf, ActivityKind::ContestRegistration, number(rest), None);
        }
        if method != "GET" {
            return None;
        }
        for prefix in ["/contest/", "/gym/"] {
            if let Some(rest) = path.strip_prefix(prefix) {
                let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
                let kind = match tail.split('/').next().unwrap_or_default() {
                    "problem" if tail.len() > "problem/".len() => ActivityKind::ProblemOpened,
                    "standings" => ActivityKind::StandingsViewed,
                    "status" | "my" | "submission" => ActivityKind::SubmissionsViewed,
                    "" => ActivityKind::ContestOpened,
                    _ => return None,
                };
                return page(cf, kind, number(id), None);
            }
        }
        if let Some(rest) = path.strip_prefix("/problemset/problem/") {
            return page(cf, ActivityKind::ProblemOpened, number(rest), None);
        }
        if path.starts_with("/problemset/status") {
            return page(cf, ActivityKind::SubmissionsViewed, None, None);
        }
        if let Some(rest) = path.strip_prefix("/profile/") {
            return page(cf, ActivityKind::ProfileViewed, None, user(rest));
        }
        if let Some(rest) = path.strip_prefix("/submissions/") {
            return page(cf, ActivityKind::SubmissionsViewed, None, user(rest));
        }
        // Not checked against the live site (it refuses scripts): `/usertalk` is the inbox,
        // `/talks` and `/messages` are kept in case a page uses them.
        if ["/usertalk", "/talks", "/messages"]
            .iter()
            .any(|prefix| path.starts_with(prefix))
        {
            return page(cf, ActivityKind::MessageOpened, None, None);
        }
    } else if on("vjudge.net") && method == "GET" {
        let vj = JudgeKind::Vjudge;
        // A contest shows its problems under `/contest/<id>#problem/A` (the fragment never reaches
        // the proxy), so a problem's own page (`/problem/HDU-1000`) is one opened outside any
        // contest: contest 0, as in the judge's history. `/problem/description/..` loads in both.
        if let Some(rest) = path.strip_prefix("/problem/") {
            let alone = !rest.contains('/') && rest.contains('-');
            return page(vj, ActivityKind::ProblemOpened, alone.then_some(0), None);
        }
        if path.starts_with("/message") {
            return page(vj, ActivityKind::MessageOpened, None, None);
        }
        if let Some(rest) = path.strip_prefix("/user/") {
            return page(vj, ActivityKind::ProfileViewed, None, user(rest));
        }
        if path == "/status" {
            return page(vj, ActivityKind::SubmissionsViewed, None, None);
        }
        if let Some(rest) = path.strip_prefix("/contest/")
            && let Some(id) = number(rest)
        {
            return page(vj, ActivityKind::ContestOpened, Some(id), None);
        }
    }
    None
}

/// What was opened on the judges (problems, messages, profiles, submissions, standings, contests), newest first. `marked` are the (judge, contest)
/// pairs of the stick's contest; with none, nothing is told as related or not.
#[cfg(test)]
fn activity(stored: &[StoredEvent], marked: &[(JudgeKind, u64)]) -> Vec<ActivityRow> {
    activity_of(stored, &network::view(stored).entries, marked)
}

/// [`activity`] with the page's entries at hand, for `stored` without its network events.
#[must_use]
pub fn activity_of(
    stored: &[StoredEvent],
    entries: &[network::EntryView],
    marked: &[(JudgeKind, u64)],
) -> Vec<ActivityRow> {
    let used = uses(stored);
    let related = |id: Option<u64>, judge, said: ContestRelation| match (said, id) {
        (ContestRelation::Yes, _) => Some(true),
        (ContestRelation::No, _) => Some(false),
        // The stick could not tell: the Hub works it out when the page names a contest.
        (ContestRelation::Unknown, Some(id)) if !marked.is_empty() => {
            Some(marked.contains(&(judge, id)))
        }
        (_, _) => None,
    };
    let mut told: Vec<ActivityRow> = stored
        .iter()
        .filter(|item| item.event.kind == EventKind::Account)
        .filter_map(|item| {
            let a: AccountActivity = serde_json::from_value(item.event.payload.clone()).ok()?;
            let kind = match a.kind {
                AccountActivityKind::ProblemOpened => ActivityKind::ProblemOpened,
                AccountActivityKind::MessageOpened => ActivityKind::MessageOpened,
                _ => return None,
            };
            let judge = JudgeKind::from_key(&a.platform)?;
            let at = happened_at(item);
            // The account the event names, else the one used last before it.
            let handle = a
                .account
                .clone()
                .filter(|handle| is_handle(handle))
                .or_else(|| {
                    used.iter()
                        .filter(|(when, j, _)| *j == judge && *when <= at)
                        .max_by_key(|(when, ..)| *when)
                        .map(|(.., handle)| handle.clone())
                });
            // The reference may be a problem like `2285A`: its leading digits are the contest.
            let contest_id = a.reference.as_deref().and_then(|text| {
                let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
                digits.parse().ok()
            });
            Some(ActivityRow {
                at,
                judge,
                handle,
                kind,
                contest_id,
                contest_related: related(contest_id, judge, a.contest_related),
                path: a.reference.unwrap_or_default().chars().take(64).collect(),
                target: None,
            })
        })
        .collect();
    told.extend(
        entries
            .iter()
            .filter(|entry| !entry.blocked)
            .filter_map(|entry| {
                let Page {
                    judge,
                    kind,
                    contest_id,
                    target,
                } = classify(&entry.host, &entry.method, &entry.path)?;
                let at = OffsetDateTime::from_unix_timestamp(entry.t).ok()?;
                let contest_related = match (contest_id, marked.is_empty()) {
                    (Some(id), false) => Some(marked.contains(&(judge, id))),
                    _ => None,
                };
                // The account used last before the page, so going back to an earlier account counts.
                let handle = used
                    .iter()
                    .filter(|(when, j, _)| *j == judge && *when <= at)
                    .max_by_key(|(when, ..)| *when)
                    .map(|(.., handle)| handle.clone());
                Some(ActivityRow {
                    at,
                    judge,
                    handle,
                    kind,
                    contest_id,
                    contest_related,
                    path: entry.path.clone(),
                    target,
                })
            }),
    );
    told.sort_by_key(|row| row.at);
    // A standings or status page reloads itself: one row per page per minute is enough, or it
    // fills the list. Compared without the query, and not only with the row just before.
    let mut last: std::collections::HashMap<_, OffsetDateTime> = std::collections::HashMap::new();
    told.retain(|row| {
        let page = row.path.split(['?', '#']).next().unwrap_or_default();
        let key = (row.judge, row.kind, page.to_owned(), row.handle.clone());
        let repeat = last
            .get(&key)
            .is_some_and(|before| row.at - *before < time::Duration::minutes(1));
        if !repeat {
            last.insert(key, row.at);
        }
        !repeat
    });
    told.reverse();
    told.truncate(MAX_ACTIVITY);
    told
}

/// Said when a judge is used that the stick's contest does not follow: an account on it has
/// nothing to do there, so the network is worth a look.
#[must_use]
pub fn network_flag(accounts: &[AccountView], marked: &[(JudgeKind, u64)]) -> Option<String> {
    if marked.is_empty() {
        return None;
    }
    let judge = JudgeKind::ALL.into_iter().find(|judge| {
        accounts.iter().any(|a| a.judge == *judge) && !marked.iter().any(|(j, _)| j == judge)
    })?;
    Some(format!(
        "Someone is logged in on {} but this contest is not on {}: check what this network is used for.",
        judge.label(),
        judge.label()
    ))
}

#[derive(Debug, Serialize, PartialEq)]
pub struct HistoryRow {
    pub judge: JudgeKind,
    pub handle: String,
    pub submission_id: Option<u64>,
    /// `None` for a submission outside any contest (practice).
    pub contest_id: Option<u64>,
    pub problem: String,
    #[serde(with = "time::serde::rfc3339")]
    pub submitted_at: OffsetDateTime,
    /// In a contest of the stick's contest; `None` when no contest is known to compare with.
    pub in_contest: Option<bool>,
    pub suspect: bool,
    pub reason: Option<Reason>,
    pub detail: Option<String>,
}

/// How many of an account's newest submissions on a judge are listed and checked.
pub const LAST_RUNS: usize = 50;

/// The newest [`LAST_RUNS`] submissions the judge says `account` made, in any contest or none,
/// each checked against what the sticks reported. A row is a suspect when it is not in the stick's
/// contest, when no stick reported it, or when the stick's time is not the judge's; whether the
/// account showed on the stick before does not matter. `events` are the accepted submits the stick
/// reported on this judge.
#[must_use]
pub(crate) fn history(
    account: &AccountView,
    rows: &[JudgeSubmission],
    marked: &[(JudgeKind, u64)],
    events: &[SubmitEvent],
    now: OffsetDateTime,
    evidence: &Evidence,
) -> Vec<HistoryRow> {
    let mut mine: Vec<JudgeSubmission> = rows
        .iter()
        .filter(|row| {
            row.handles
                .iter()
                .any(|h| h.eq_ignore_ascii_case(&account.handle))
        })
        .cloned()
        .collect();
    mine.sort_by_key(|row| std::cmp::Reverse(row.submitted_at));
    mine.truncate(LAST_RUNS);
    let theirs: Vec<SubmitEvent> = events
        .iter()
        .filter(|e| e.handle.eq_ignore_ascii_case(&account.handle))
        .cloned()
        .collect();
    let verdicts = match_with_evidence(&mine, &theirs, WINDOW, evidence);
    mine.iter()
        .zip(&verdicts)
        .map(|(row, verdict)| {
            let in_contest =
                (!marked.is_empty()).then(|| marked.contains(&(account.judge, row.contest_id)));
            let gap = verdict.key().and_then(|key| {
                theirs
                    .iter()
                    .find(|e| &e.key == key)
                    .map(|e| e.at - row.submitted_at)
            });
            let from_stick = gap.is_some();
            let time_off = gap.is_some_and(|gap| gap.abs() > WINDOW);
            // A submit the stick has not had time to report is not yet a problem.
            let fresh = now - row.submitted_at <= WINDOW + GRACE;
            let (reason, detail) = if in_contest == Some(false) {
                let place = match row.contest_id {
                    0 => "Submitted outside any contest.".to_owned(),
                    id => format!("Submitted in contest {id}, which is not this stick's contest."),
                };
                (Some(Reason::OtherContest), Some(place))
            } else if !from_stick && fresh {
                (None, None)
            } else {
                Reason::of(
                    from_stick,
                    time_off,
                    gap.map(time::Duration::whole_seconds),
                    verdict.weak_reasons(),
                )
            };
            HistoryRow {
                judge: account.judge,
                handle: account.handle.clone(),
                submission_id: row.submission_id,
                contest_id: (row.contest_id != 0).then_some(row.contest_id),
                problem: row.problem_index.clone(),
                submitted_at: row.submitted_at,
                in_contest,
                suspect: reason.is_some(),
                reason,
                detail,
            }
        })
        .collect()
}

/// What the list of sticks shows about the accounts of one.
pub struct Review {
    pub accounts: Vec<AccountView>,
    pub switched: bool,
    pub network_flag: Option<String>,
    /// The warnings for an organizer: the flag, and a line for each judge that has two accounts.
    pub warnings: Vec<String>,
}

#[must_use]
pub fn review(stored: &[StoredEvent], marked: &[(JudgeKind, u64)]) -> Review {
    let accounts = accounts(stored);
    let twice = switched(&accounts);
    let network_flag = network_flag(&accounts, marked);
    let warnings = twice
        .iter()
        .map(|judge| {
            format!(
                "More than one {} account was used on this stick.",
                judge.label()
            )
        })
        .chain(network_flag.clone())
        .collect();
    Review {
        accounts,
        switched: !twice.is_empty(),
        network_flag,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use ck_protocol::{Event, FIRST_PREV_HASH, StickId};
    use serde_json::json;

    use super::*;

    fn at(seconds: i64) -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_800_000_000 + seconds).expect("time")
    }

    fn stored(seq: u64, seconds: i64, kind: EventKind, payload: Value) -> StoredEvent {
        StoredEvent {
            received_at: at(seconds),
            integrity: None,
            online_keyed: false,
            event: Event {
                stick_id: StickId::parse("03c9f556").expect("id"),
                boot_id: "boot-1".to_owned(),
                seq,
                prev_hash: FIRST_PREV_HASH.to_owned(),
                sent_at: at(seconds).into(),
                kind,
                payload,
            },
        }
    }

    fn login(seq: u64, seconds: i64, platform: &str, user: &str) -> StoredEvent {
        stored(
            seq,
            seconds,
            EventKind::Login,
            json!({"platform": platform, "username": user}),
        )
    }

    fn page(seq: u64, seconds: i64, host: &str, path: &str) -> StoredEvent {
        stored(
            seq,
            seconds,
            EventKind::Network,
            json!({"entries": [{"t": 1_800_000_000 + seconds, "method": "GET", "host": host,
                   "path": path, "status": 200, "result": "TCP_MISS", "type": "text/html"}]}),
        )
    }

    #[test]
    fn a_second_account_on_one_judge_is_a_switch_but_two_judges_are_not() {
        let events = [
            login(1, 0, "codeforces", "ana"),
            login(2, 10, "vjudge", "ana2"),
            login(3, 20, "codeforces", "bob"),
        ];
        let seen = accounts(&events);
        assert_eq!(switched(&seen), [JudgeKind::Codeforces]);
        let current: Vec<_> = seen
            .iter()
            .filter(|a| a.current)
            .map(|a| &a.handle[..])
            .collect();
        assert_eq!(current, ["ana2", "bob"]);
        // The same account in another case is the same account.
        assert_eq!(
            switched(&accounts(&[
                login(1, 0, "codeforces", "Ana"),
                login(2, 5, "codeforces", "ana")
            ])),
            []
        );
    }

    #[test]
    fn opened_problems_and_messages_are_marked_by_contest() {
        let events = [
            login(1, 0, "codeforces", "ana"),
            page(2, 10, "codeforces.com", "/contest/7/problem/A"),
            page(3, 20, "codeforces.com", "/contest/8/problem/B"),
            page(4, 30, "codeforces.com", "/usertalk"),
            page(5, 40, "codeforces.com", "/contest/7/standings"),
        ];
        let rows = activity(&events, &[(JudgeKind::Codeforces, 7)]);
        let by = |kind, related| {
            rows.iter()
                .filter(|r| r.kind == kind && r.contest_related == related)
                .count()
        };
        assert_eq!(rows.len(), 4);
        assert_eq!(by(ActivityKind::ProblemOpened, Some(true)), 1);
        assert_eq!(by(ActivityKind::ProblemOpened, Some(false)), 1);
        assert_eq!(by(ActivityKind::MessageOpened, None), 1);
        assert_eq!(by(ActivityKind::StandingsViewed, Some(true)), 1);
        assert_eq!(rows[0].handle.as_deref(), Some("ana"));
        // With no contest known, nothing is called related or not.
        assert!(
            activity(&events, &[])
                .iter()
                .all(|r| r.contest_related.is_none())
        );
    }

    #[test]
    fn vjudge_pages_outside_the_contest_are_marked() {
        let events = [
            page(1, 0, "vjudge.net", "/problem/HDU-1000"),
            page(2, 10, "vjudge.net", "/problem/description/42?1"),
            page(3, 20, "vjudge.net", "/contest/12"),
            page(4, 30, "vjudge.net", "/contest/13"),
        ];
        let rows = activity(&events, &[(JudgeKind::Vjudge, 12)]);
        let related = |path: &str| {
            rows.iter()
                .find(|r| r.path.starts_with(path))
                .unwrap_or_else(|| panic!("{path} in {rows:?}"))
                .contest_related
        };
        assert_eq!(related("/problem/HDU"), Some(false));
        assert_eq!(related("/problem/description"), None);
        assert_eq!(related("/contest/12"), Some(true));
        assert_eq!(related("/contest/13"), Some(false));
    }

    #[test]
    fn other_pages_a_user_opens_are_recorded_and_marked() {
        let post = |seq, seconds, path: &str| {
            stored(
                seq,
                seconds,
                EventKind::Network,
                json!({"entries": [{"t": 1_800_000_000 + seconds, "method": "POST",
                    "host": "codeforces.com", "path": path, "status": 200,
                    "result": "TCP_MISS", "type": "text/html"}]}),
            )
        };
        let events = [
            page(1, 0, "codeforces.com", "/profile/bob"),
            page(2, 10, "www.codeforces.com", "/submissions/bob?x=1"),
            page(3, 20, "codeforces.com", "/contest/8/status"),
            page(4, 30, "codeforces.com", "/group/abc/contest/7/standings"),
            post(5, 40, "/contestRegistration/9"),
            page(6, 50, "vjudge.net", "/user/carol"),
            page(7, 60, "vjudge.net", "/status"),
            page(8, 70, "vjudge.net", "/contest/12"),
            page(9, 80, "codeforces.com", "/contest/7"),
            page(13, 32, "codeforces.com", "/profile/zed"),
            page(10, 90, "codeforces.com", "/contest/7/problems"),
            // Reloading the standings does not add a row each time.
            page(
                11,
                35,
                "codeforces.com",
                "/group/abc/contest/7/standings?reload=1",
            ),
            page(12, 100, "evil.example", "/profile/bob"),
        ];
        let rows = activity(&events, &[(JudgeKind::Codeforces, 7)]);
        let find = |kind, id| {
            rows.iter()
                .find(|r| r.kind == kind && r.contest_id == id)
                .unwrap_or_else(|| panic!("{kind:?} {id:?} in {rows:?}"))
        };
        let profile = find(ActivityKind::ProfileViewed, None);
        assert!(profile.target.is_some() && profile.contest_related.is_none());
        assert_eq!(
            rows.iter()
                .filter(|r| r.target.as_deref() == Some("bob"))
                .count(),
            2
        );
        assert_eq!(
            find(ActivityKind::SubmissionsViewed, Some(8)).contest_related,
            Some(false)
        );
        assert_eq!(
            find(ActivityKind::StandingsViewed, Some(7)).contest_related,
            Some(true)
        );
        assert_eq!(
            find(ActivityKind::ContestRegistration, Some(9)).contest_related,
            Some(false)
        );
        assert_eq!(
            find(ActivityKind::ContestOpened, Some(7)).judge,
            JudgeKind::Codeforces
        );
        find(ActivityKind::ContestOpened, Some(12));
        assert_eq!(
            rows.len(),
            10,
            "the problem list, the reload and a foreign host are left out: {rows:?}"
        );
    }

    #[test]
    fn the_last_fifty_are_checked_whatever_the_login_time() {
        let account = &accounts(&[login(1, 0, "codeforces", "ana")])[0];
        let row = |id: u64, contest, seconds| JudgeSubmission {
            submission_id: Some(id),
            contest_id: contest,
            handles: vec!["Ana".to_owned()],
            problem_index: "A".to_owned(),
            submitted_at: at(seconds),
        };
        let event = |seq, id, seconds| SubmitEvent {
            judge: JudgeKind::Codeforces,
            key: ("s".to_owned(), "b".to_owned(), seq),
            handle: "ana".to_owned(),
            contest_id: 7,
            problem_index: "A".to_owned(),
            at: at(seconds),
            submission_id: Some(id),
            accepted: true,
            online_keyed: false,
            cloned: false,
        };
        let marked = [(JudgeKind::Codeforces, 7)];
        let now = at(100_000);
        let rows = [
            row(1, 7, 50),
            row(2, 8, 60),
            row(3, 8, -5000),
            row(4, 0, 70),
            row(5, 7, 80),
            row(6, 7, 90),
        ];
        let events = [event(1, 1, 50), event(2, 6, 200)];
        let found = history(account, &rows, &marked, &events, now, &Evidence::new());
        let by_id = |id| {
            found
                .iter()
                .find(|r| r.submission_id == Some(id))
                .expect("row")
        };
        assert_eq!(by_id(1).reason, Some(Reason::WeakMatch));
        assert_eq!(by_id(1).in_contest, Some(true));
        assert!(by_id(2).suspect && by_id(2).reason == Some(Reason::OtherContest));
        assert!(by_id(3).suspect, "older than the login: still checked");
        assert!(by_id(4).suspect && by_id(4).contest_id.is_none());
        assert_eq!(by_id(5).reason, Some(Reason::NotReported));
        assert_eq!(by_id(6).reason, Some(Reason::TimeOff));
        assert_eq!(found[0].submission_id, Some(6), "newest first");
        // Without a contest, only the stick's report decides.
        let open = history(account, &rows, &[], &events, now, &Evidence::new());
        assert!(open.iter().all(|r| r.in_contest.is_none()));
        assert_eq!(open.iter().filter(|r| r.suspect).count(), 6);
        // A submit too new for the stick to have reported is not yet a suspect.
        let early = history(account, &rows, &marked, &events, at(100), &Evidence::new());
        assert!(
            !early
                .iter()
                .find(|r| r.submission_id == Some(5))
                .expect("row")
                .suspect
        );
        // Only fifty are kept, the newest.
        let many: Vec<_> = (0..75)
            .map(|i| row(100 + i, 7, i64::try_from(i).unwrap()))
            .collect();
        let kept = history(account, &many, &marked, &[], now, &Evidence::new());
        assert_eq!(kept.len(), 50);
        assert_eq!(kept[0].submission_id, Some(174));
    }

    #[test]
    fn a_future_dated_login_does_not_hide_a_submission_and_going_back_to_an_account_counts() {
        // The stick's clock says 11:00 for a login that arrived at 10:00.
        let mut early = login(1, 0, "codeforces", "ana");
        early.event.sent_at = at(3600).into();
        assert!(accounts(&[early])[0].first_seen <= at(0));

        let events = [
            login(1, 0, "codeforces", "ana"),
            login(2, 10, "codeforces", "bob"),
            login(3, 20, "codeforces", "ana"),
            page(4, 30, "codeforces.com", "/contest/7/problem/A"),
        ];
        let rows = activity(&events, &[]);
        assert_eq!(rows[0].handle.as_deref(), Some("ana"));
    }

    #[test]
    fn account_events_name_accounts_and_activity() {
        let account = |seq, seconds, payload| stored(seq, seconds, EventKind::Account, payload);
        let events = [
            account(
                1,
                0,
                json!({"kind": "login", "platform": "vjudge", "account": "ana"}),
            ),
            account(
                2,
                10,
                json!({"kind": "switch", "platform": "vjudge", "account": "bob"}),
            ),
            account(
                3,
                20,
                json!({"kind": "problem_opened", "platform": "vjudge",
                "reference": "7A", "contest_related": "no"}),
            ),
            account(
                4,
                30,
                json!({"kind": "message_opened", "platform": "vjudge"}),
            ),
            account(
                5,
                40,
                json!({"kind": "problem_opened", "platform": "codeforces",
                "reference": "7B"}),
            ),
            // An account name that is no plain handle is not kept.
            account(
                6,
                50,
                json!({"kind": "login", "platform": "vjudge", "account": "a b"}),
            ),
        ];
        let seen = accounts(&events);
        assert_eq!(switched(&seen), [JudgeKind::Vjudge]);
        let rows = activity(&events, &[(JudgeKind::Codeforces, 7)]);
        let related: Vec<_> = rows.iter().rev().map(|r| r.contest_related).collect();
        // The stick said no; none said for the message; the Hub works the last one out.
        assert_eq!(related, [Some(false), None, Some(true)]);
    }

    #[test]
    fn alerts_are_listed_newest_first_with_the_picture_when_it_arrived() {
        let alert = |seq, seconds, payload| stored(seq, seconds, EventKind::NetworkAlert, payload);
        let events = [
            alert(
                1,
                0,
                json!({"what": "a.example:443", "screenshot": "shot-1.jpg", "screenshot_at": "2026-11-10T09:29:59Z"}),
            ),
            // A picture time without a picture means nothing.
            alert(
                2,
                10,
                json!({"what": "b.example:80", "screenshot_at": "2026-11-10T09:29:59Z"}),
            ),
            alert(
                3,
                20,
                json!({"what": "bad
host"}),
            ),
            alert(
                4,
                30,
                json!({"what": "c.example:443", "screenshot": "shot-4.jpg"}),
            ),
        ];
        let recording = |id: &str, file: &str, done: bool| Recording {
            id: id.to_owned(),
            stick_id: "03c9f556".to_owned(),
            file: file.to_owned(),
            kind: Kind::Snapshot,
            size: 1,
            sha256: String::new(),
            started_at: None,
            duration_s: None,
            next_chunk: 1,
            created_at: at(0),
            completed_at: done.then(|| at(1)),
            expires_at: None,
        };
        let seen = alerts(
            &events,
            &[
                recording("r1", "shot-1.jpg", true),
                recording("r4", "shot-4.jpg", false),
            ],
        );
        let whats: Vec<_> = seen.iter().map(|a| a.what.as_str()).collect();
        assert_eq!(whats, ["c.example:443", "b.example:80", "a.example:443"]);
        // The picture of the newest has not finished uploading: no link yet.
        assert_eq!(seen[0].recording_id, None);
        assert_eq!(seen[2].recording_id.as_deref(), Some("r1"));
        assert!(seen[2].screenshot_at.is_some());
        assert_eq!(seen[1].screenshot_at, None);
        assert_eq!(seen[0].screenshot_at, None, "an older stick does not say");
    }

    #[test]
    fn a_bluetooth_alert_is_not_a_refused_site() {
        let events = [
            stored(
                1,
                0,
                EventKind::NetworkAlert,
                json!({"what": "Bluetooth: sent 64 KiB to 11:22:33:44:55:66"}),
            ),
            stored(
                2,
                1,
                EventKind::NetworkAlert,
                json!({"what": "a.example:443"}),
            ),
        ];
        let sites: Vec<_> = alerts(&events, &[]).into_iter().map(|a| a.what).collect();
        assert_eq!(sites, ["a.example:443"]);
        let radio = bluetooth_alerts(&events, &[]);
        assert_eq!(radio.len(), 1);
        assert!(radio[0].what.ends_with("11:22:33:44:55:66"));
    }

    /// Only the exact prefix marks a radio alert; anything a stick sends that merely looks like it
    /// stays on the refused-site list, so a crafted text cannot hide a site or raise a radio alert.
    #[test]
    fn only_the_exact_bluetooth_prefix_makes_a_radio_alert() {
        let cases = [
            ("Bluetooth: sent 64 KiB", true),
            ("Bluetooth: ", true),
            ("Bluetooth:", false),
            ("Bluetooth:sent", false),
            ("bluetooth: sent", false),
            (" Bluetooth: sent", false),
            ("x Bluetooth: sent", false),
            ("Bluetooth", false),
        ];
        for (what, radio) in cases {
            let events = [stored(
                1,
                0,
                EventKind::NetworkAlert,
                json!({ "what": what }),
            )];
            assert_eq!(
                bluetooth_alerts(&events, &[]).len(),
                usize::from(radio),
                "radio: {what:?}"
            );
            assert_eq!(
                alerts(&events, &[]).len(),
                usize::from(!radio),
                "site: {what:?}"
            );
        }
    }

    #[test]
    fn a_picture_stays_flagged_after_its_alert_left_the_list() {
        let events: Vec<_> = (0..=MAX_ALERTS)
            .map(|n| {
                let n = i64::try_from(n).expect("small");
                stored(
                    n.unsigned_abs() + 1,
                    n,
                    EventKind::NetworkAlert,
                    json!({"what": "a.example:443", "screenshot": format!("shot-{n}.jpg")}),
                )
            })
            .collect();
        let oldest = Recording {
            id: "r0".to_owned(),
            stick_id: "03c9f556".to_owned(),
            file: "shot-0.jpg".to_owned(),
            kind: Kind::Snapshot,
            size: 1,
            sha256: String::new(),
            started_at: None,
            duration_s: None,
            next_chunk: 1,
            created_at: at(0),
            completed_at: Some(at(1)),
            expires_at: None,
        };
        let kept = std::slice::from_ref(&oldest);
        assert!(
            alerts(&events, kept)
                .iter()
                .all(|a| a.recording_id.is_none())
        );
        assert!(flagged_recordings(&events, kept).contains("r0"));
    }

    #[test]
    fn a_judge_the_contest_does_not_follow_flags_the_network() {
        let seen = accounts(&[login(1, 0, "vjudge", "ana")]);
        assert!(network_flag(&seen, &[(JudgeKind::Codeforces, 7)]).is_some());
        assert!(network_flag(&seen, &[(JudgeKind::Vjudge, 7)]).is_none());
        assert!(network_flag(&seen, &[]).is_none(), "no contest, no claim");
    }
}
