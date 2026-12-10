//! The optional CSV of names an organiser uploads for a contest (`handle,name[,team]`). It is
//! for the page and the report only: nothing in the checks depends on it, and it proves no identity.

use std::collections::HashSet;

use crate::store::RosterName;
use crate::submissions::is_handle;

pub(crate) const MAX_ROWS: usize = 5000;
const MAX_TEXT: usize = 100;

/// Rows of an uploaded CSV, or what is wrong with it, naming the line.
///
/// shortcut: no quoting, so a name with a comma or a quote is refused; upgrade when an organiser
/// needs one.
pub(crate) fn parse(text: &str) -> Result<Vec<RosterName>, String> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut first = true;
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let number = index + 1;
        if line.trim().is_empty() {
            continue;
        }
        if line.contains('"') {
            return Err(format!(
                "line {number}: quotes are not supported; export without quoting and without commas in names"
            ));
        }
        let cells: Vec<&str> = line.split(',').map(str::trim).collect();
        if !(2..=3).contains(&cells.len()) {
            return Err(format!("line {number}: expected handle,name[,team]"));
        }
        // Only the first nonblank line can be the header, so a later row is never taken for one.
        let header = std::mem::take(&mut first)
            && cells[0].eq_ignore_ascii_case("handle")
            && cells[1].eq_ignore_ascii_case("name");
        if header {
            continue;
        }
        if !is_handle(cells[0]) {
            return Err(format!("line {number}: not a judge handle"));
        }
        if cells
            .iter()
            .any(|cell| cell.chars().count() > MAX_TEXT || cell.chars().any(char::is_control))
        {
            return Err(format!(
                "line {number}: a cell is over {MAX_TEXT} characters or has control characters"
            ));
        }
        if cells[1].is_empty() {
            return Err(format!("line {number}: the name is empty"));
        }
        if !seen.insert(cells[0].to_ascii_lowercase()) {
            return Err(format!("line {number}: the handle is listed twice"));
        }
        if rows.len() == MAX_ROWS {
            return Err(format!("at most {MAX_ROWS} rows"));
        }
        rows.push(RosterName {
            handle: cells[0].to_owned(),
            name: cells[1].to_owned(),
            team: cells
                .get(2)
                .filter(|team| !team.is_empty())
                .map(|team| (*team).to_owned()),
        });
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write;

    #[test]
    fn reads_rows_with_or_without_a_header_and_a_team() {
        let rows =
            parse("\u{feff}Handle,Name,Team\r\nalice,Alice A,Red\r\n\r\nbob,Bob B\n").expect("ok");
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0].name.as_str(), rows[0].team.as_deref()),
            ("Alice A", Some("Red"))
        );
        assert_eq!(rows[1].team, None);
        assert_eq!(parse("").expect("empty clears"), []);
        let rows = parse("handle,name\nhandle,Alice\nbob,Bob").expect("ok");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].handle, "handle");
    }

    #[test]
    fn refuses_bad_rows_and_names_the_line() {
        for (text, line) in [
            ("alice,A\nbad handle,B", 2),
            ("alice,A\nALICE,B", 2),
            ("alice", 1),
            ("alice,a,b,c", 1),
            ("alice,\"A, B\"", 1),
            ("alice,", 1),
            ("alice,A\u{7}", 1),
            (&format!("alice,{}", "x".repeat(101)), 1),
        ] {
            let error = parse(text).expect_err(text);
            assert!(
                error.starts_with(&format!("line {line}:")),
                "{text:?}: {error}"
            );
        }
        let mut many = String::new();
        for n in 0..=MAX_ROWS {
            let _ = writeln!(many, "h{n},N");
        }
        assert!(parse(&many).is_err());
    }

    #[test]
    fn keeps_a_formula_as_text_for_the_output_to_defuse() {
        let rows = parse("alice,=HYPERLINK(1)").expect("ok");
        assert_eq!(rows[0].name, "=HYPERLINK(1)");
    }
}
