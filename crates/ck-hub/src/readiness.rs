//! The pre-contest checks of a stick, as observed by the Hub.

use std::net::IpAddr;

use serde::Serialize;

use crate::hub::{StickView, clock_warning};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ready,
    Warning,
    Failing,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Readiness {
    contest: String,
    network: Option<IpAddr>,
    status: Status,
    issues: Vec<String>,
}

impl Readiness {
    fn new(contest: &str, network: Option<IpAddr>) -> Self {
        Self {
            contest: contest.to_owned(),
            network,
            status: Status::Ready,
            issues: Vec::new(),
        }
    }

    fn issue(&mut self, status: Status, message: impl Into<String>) {
        self.status = self.status.max(status);
        self.issues.push(message.into());
    }

    /// Missing signals stay warnings. A reported mismatch is an observed failure.
    fn check(&mut self, message: &str, result: Option<bool>) {
        match result {
            Some(true) => {}
            Some(false) => self.issue(Status::Failing, message),
            None => self.issue(Status::Warning, message),
        }
    }

    pub(crate) fn assess(
        contest: &str,
        network: Option<IpAddr>,
        stick: &StickView,
        window_matches: Option<bool>,
    ) -> Self {
        let mut result = Self::new(contest, network);
        if !stick.online {
            let status = if stick.last.is_some() {
                Status::Failing
            } else {
                Status::Warning
            };
            result.issue(
                status,
                if stick.last.is_some() {
                    "Stick is offline"
                } else {
                    "No heartbeat received"
                },
            );
        }
        match &stick.self_test {
            Some(test) if test.status == "red" => result.issue(
                Status::Failing,
                format!(
                    "Self-test failed: {}",
                    test.failing
                        .iter()
                        .map(|check| check.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ),
            Some(test) if test.status == "green" => {}
            Some(_) => result.issue(
                Status::Warning,
                "Self-test is empty or from an earlier boot",
            ),
            None => result.issue(Status::Warning, "Self-test not reported"),
        }
        match &stick.protection {
            Some(info) if info.level == "full" => {}
            Some(info) => result.issue(
                Status::Warning,
                format!("Reported protection: {}", info.level),
            ),
            None => result.issue(Status::Warning, "Protection not reported for this boot"),
        }
        for flag in &stick.device_status.flags {
            result.issue(Status::Warning, &flag.text);
        }
        let offset = stick.last.as_ref().and_then(|last| last.clock_offset_ms);
        if offset.is_none() {
            result.issue(Status::Warning, "Clock offset not reported");
        } else if let Some(warning) = clock_warning(offset) {
            result.issue(Status::Warning, warning);
        }
        match stick.last.as_ref().and_then(|last| last.queue.as_ref()) {
            Some(queue) if queue.full_since.is_some() => {
                result.issue(Status::Failing, "Event queue is full");
            }
            Some(queue) if queue.pending > 0 || queue.recordings_pending > 0 => result.issue(
                Status::Warning,
                format!(
                    "{} event(s) and {} recording(s) queued",
                    queue.pending, queue.recordings_pending
                ),
            ),
            Some(_) => {}
            None => result.issue(Status::Warning, "Queue state not reported"),
        }
        result.check(
            if window_matches.is_none() {
                "Contest window comparison unavailable"
            } else {
                "Contest window differs from the Hub"
            },
            window_matches,
        );
        let sites_match = match stick.sites_state {
            Some("applied") => Some(true),
            Some("pending") => Some(false),
            _ => None,
        };
        result.check(
            if sites_match.is_none() {
                "Allowed sites comparison unavailable"
            } else {
                "Allowed sites differ from the Hub"
            },
            sites_match,
        );
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_evidence_warns_and_a_failed_self_test_takes_precedence() {
        let mut result = Readiness::new("Spring", None);
        result.check("No self-test reported", None);
        assert_eq!(result.status, Status::Warning);
        result.check("Contest window disagrees with Hub", Some(false));
        result.check("Clock not reported", None);
        assert_eq!(result.status, Status::Failing);
        assert_eq!(result.issues.len(), 3);
    }
}
