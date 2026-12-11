//! The jury report as a PDF: plain text in the built-in Helvetica, written with `pdf-writer`.
//!
//! Helvetica has no `ă`, `ș` or `ț` and no Cyrillic: those letters are written as the nearest
//! plain letter, or `?`. The printable HTML keeps every character.

use pdf_writer::{Content, Name, Pdf, Rect, Ref, Str};

use super::{ContestReport, Contestant, MatchedBy, REHEARSAL_PLAIN, ReportStick, at, range};

const PAGE: (f32, f32) = (595.0, 842.0);
const MARGIN: f32 = 50.0;
const SIZE: f32 = 9.0;
const LEADING: f32 = 12.0;
/// Characters that fit between the margins at 9 pt even when most are capitals (70 x ~6.5 pt = 455 pt of 495).
const WIDTH: usize = 70;
const LINES_PER_PAGE: usize = 60;

#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // a report has a few hundred pages at most
pub(crate) fn pdf(report: &ContestReport) -> Vec<u8> {
    let lines = lines(report)
        .iter()
        .flat_map(|line| wrap(line))
        .collect::<Vec<_>>();
    let pages = lines.chunks(LINES_PER_PAGE).collect::<Vec<_>>();
    let (catalog, tree, font) = (Ref::new(1), Ref::new(2), Ref::new(3));
    let mut pdf = Pdf::new();
    pdf.catalog(catalog).pages(tree);
    let kids = (0..pages.len())
        .map(|n| Ref::new(4 + 2 * n as i32))
        .collect::<Vec<_>>();
    pdf.pages(tree)
        .kids(kids.iter().copied())
        .count(pages.len() as i32);
    pdf.type1_font(font)
        .base_font(Name(b"Helvetica"))
        .encoding_predefined(Name(b"WinAnsiEncoding"));
    for (page, text) in pages.iter().enumerate() {
        let content_id = Ref::new(5 + 2 * page as i32);
        {
            let mut sheet = pdf.page(kids[page]);
            sheet
                .media_box(Rect::new(0.0, 0.0, PAGE.0, PAGE.1))
                .parent(tree)
                .contents(content_id);
            sheet.resources().fonts().pair(Name(b"F1"), font);
        }
        let mut content = Content::new();
        content.begin_text();
        content.set_font(Name(b"F1"), SIZE);
        content.next_line(MARGIN, PAGE.1 - MARGIN);
        for (n, line) in text.iter().enumerate() {
            if n > 0 {
                content.next_line(0.0, -LEADING);
            }
            content.show(Str(&encode(line)));
        }
        content.end_text();
        pdf.stream(content_id, &content.finish());
    }
    pdf.finish()
}

/// What the report says, one line per entry, before wrapping.
fn lines(report: &ContestReport) -> Vec<String> {
    let mut out = vec![report.contest.clone(), "Jury report".to_owned()];
    if report.rehearsal {
        out.push(REHEARSAL_PLAIN.to_owned());
    }
    out.push(format!(
        "Contest window: {}",
        report
            .window
            .map_or_else(|| "Unavailable".to_owned(), range)
    ));
    for round in &report.rounds {
        out.push(format!(
            "{} round {}. Participants last read: {}. {} {}",
            round.round.judge.label(),
            round.round.round_id,
            round
                .judge_read_at
                .map_or_else(|| "Unavailable".to_owned(), at),
            if round.judge_stale {
                "Judge data is stale."
            } else {
                ""
            },
            round
                .participants_refusal
                .as_deref()
                .or(round.roster_note)
                .unwrap_or_default()
        ));
    }
    if report.rounds.is_empty() {
        out.push("No judge round is configured.".to_owned());
    }
    out.push(String::new());
    out.push("HUB OUTAGES".to_owned());
    if report.hub_outages.is_empty() {
        out.push("No Hub outages recorded in retained stick silence data.".to_owned());
    }
    out.extend(
        report
            .hub_outages
            .iter()
            .map(|window| format!("- {}", range(*window))),
    );
    out.push(format!(
        "{}: {}.",
        report.unavailable_reason,
        report.unavailable.join(", ")
    ));
    if report.contestants.is_empty() {
        out.push("No contestants in the retained evidence.".to_owned());
    }
    for person in &report.contestants {
        contestant(&mut out, person);
    }
    out
}

fn contestant(out: &mut Vec<String>, person: &Contestant) {
    out.push(String::new());
    out.push(
        person
            .handle
            .as_deref()
            .unwrap_or("Unbound contestant")
            .to_uppercase(),
    );
    if let Some(name) = &person.name {
        let team = person
            .team
            .as_deref()
            .map_or_else(String::new, |t| format!(", {t}"));
        out.push(format!("{name}{team} (from the uploaded names)"));
    }
    for stick in &person.sticks {
        stick_lines(out, stick);
    }
    if !person.submissions.is_empty() {
        out.push("Judge submissions".to_owned());
    }
    for sub in &person.submissions {
        let row = &sub.row;
        let result = match row.matched_by {
            Some(_) if !row.weak_reasons.is_empty() => "matched (weak)",
            Some(MatchedBy::Id) => "matched by ID",
            Some(MatchedBy::Time) => "matched by time",
            None if row.suspect => "no matching stick report (flagged)",
            None => "no matching stick report",
        };
        out.push(format!(
            "- {} {} #{} {} problem {} handles {} {} {} {}",
            sub.round.judge.label(),
            sub.round.round_id,
            row.submission_id
                .or(row.stick_submission_id)
                .map_or_else(|| "-".to_owned(), |id| id.to_string()),
            at(row.submitted_at),
            row.problem,
            row.handles.join(", "),
            result,
            row.stick_id.as_deref().unwrap_or_default(),
            row.detail.as_deref().unwrap_or_default()
        ));
    }
}

fn stick_lines(out: &mut Vec<String>, stick: &ReportStick) {
    out.push(format!(
        "Stick {}{}. Reported protection: {}. Estimated online time: {}.",
        stick.stick_id,
        stick
            .reported_name
            .as_ref()
            .map_or_else(String::new, |name| format!(" ({name})")),
        stick.reported_protection.unwrap_or("Not reported"),
        stick
            .online_seconds
            .map_or_else(|| "Unavailable".into(), |seconds| format!("{seconds} s"))
    ));
    for span in &stick.offline {
        out.push(format!(
            "- {}: {} to {}",
            if span.hub_outage {
                "Hub outage"
            } else {
                "Offline"
            },
            at(span.from),
            span.to.map_or_else(|| "end not reported".into(), at)
        ));
    }
    out.extend(stick.flags.iter().map(|flag| format!("- {}", flag.text)));
    for window in &stick.fallback {
        out.push(format!(
            "- Network fallback opened at {}; end: {}.",
            at(window.opened_at),
            window.closed_at.map_or_else(|| "not reported".into(), at)
        ));
    }
    for test in &stick.self_test_failures {
        for failure in &test.failing {
            out.push(format!(
                "- Self-test failed at {}: {} {}",
                at(test.at),
                failure.name,
                failure.detail.as_deref().unwrap_or_default()
            ));
        }
    }
    out.push(format!("Firewall alerts: {}", stick.firewall_alerts.len()));
    out.extend(
        stick
            .firewall_alerts
            .iter()
            .map(|alert| format!("- {}: {}", at(alert.at), alert.what)),
    );
}

/// Breaks a line at spaces (or hard, for a word longer than a line) so it fits the page.
fn wrap(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    for word in line.split(' ') {
        let mut word = word;
        while word.chars().count() > WIDTH {
            let cut = word
                .char_indices()
                .nth(WIDTH)
                .map_or(word.len(), |(i, _)| i);
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            out.push(word[..cut].to_owned());
            word = &word[cut..];
        }
        if !current.is_empty() && current.chars().count() + 1 + word.chars().count() > WIDTH {
            out.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    out.push(current);
    out
}

/// `WinAnsi` bytes: ASCII and Latin-1 as they are, Romanian letters without marks, `?` for the rest.
fn encode(line: &str) -> Vec<u8> {
    line.chars()
        .map(|c| match c {
            ' '..='~' | '\u{a0}'..='\u{ff}' => c as u8,
            'ă' | 'ā' => b'a',
            'Ă' => b'A',
            'ș' | 'ş' => b's',
            'Ș' | 'Ş' => b'S',
            'ț' | 'ţ' => b't',
            'Ț' | 'Ţ' => b'T',
            '\u{2013}' | '\u{2014}' => b'-',
            _ => b'?',
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    fn report(flags: usize) -> ContestReport {
        let mut stick = ReportStick::fixture("stick-a", Some("alice"));
        for n in 0..flags {
            stick.flags.push(crate::flags::Flag {
                kind: "queue_full",
                text: format!("Flag {n} of Ștefan Țepeș, Ăă"),
            });
        }
        ContestReport::assemble(
            "Spring".into(),
            None,
            Vec::new(),
            vec![stick],
            datetime!(2026-11-12 10:00 UTC),
        )
    }

    #[test]
    fn the_lines_say_what_the_html_says_and_mark_a_rehearsal() {
        let mut report = report(1);
        let text = lines(&report).join("\n");
        assert!(text.contains("Spring") && text.contains("Flag 0") && text.contains("ALICE"));
        // The same facts are in the HTML the page shows.
        let page = super::super::html(&report, "org");
        assert!(page.contains("Spring") && page.contains("Flag 0") && page.contains("alice"));
        assert!(!text.contains("REHEARSAL"));
        report.rehearsal = true;
        assert!(lines(&report).join("\n").contains("REHEARSAL"));
    }

    #[test]
    fn romanian_letters_lose_their_marks_and_other_scripts_become_question_marks() {
        assert_eq!(encode("Ștefan Țepeș ăâî Д"), b"Stefan Tepes a\xe2\xee ?");
    }

    #[test]
    fn brackets_are_escaped_and_control_characters_are_not_written() {
        let mut report = report(0);
        report.contestants[0].sticks[0]
            .flags
            .push(crate::flags::Flag {
                kind: "queue_full",
                text: "odd ) ( \\ \n\t text".to_owned(),
            });
        let bytes = pdf(&report);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("odd \\) \\( \\\\ ?? text"), "{text}");
    }

    #[test]
    fn long_text_wraps_and_the_pdf_is_a_valid_looking_file_with_several_pages() {
        let bytes = pdf(&report(400));
        assert!(bytes.starts_with(b"%PDF-"));
        assert!(bytes.trim_ascii_end().ends_with(b"%%EOF"));
        let count = String::from_utf8_lossy(&bytes)
            .matches("/Type /Page\n")
            .count();
        assert!(count > 1, "{count} pages");
        assert!(wrap(&"x".repeat(250)).iter().all(|l| l.len() <= WIDTH));
        // Pinned to 70: a wider line can run past the right margin when it is mostly capitals.
        assert_eq!(
            wrap(&"x".repeat(150))
                .iter()
                .map(String::len)
                .collect::<Vec<_>>(),
            [70, 70, 10]
        );
    }
}
