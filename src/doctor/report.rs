//! Rendering of doctor results: a colourised CLI report and a JSON dump.
//!
//! Presentation only — nothing here inspects the system. The checks are handed
//! in already computed, so the same results can feed the CLI, the TUI tab and
//! (later) a waybar module.

use std::io::IsTerminal;

use crossterm::style::{style, Color, Stylize};

use super::{group_order, worst, Check, Status};

/// Colour for a status, in the palette the rest of the TUI uses.
fn colour(status: Status) -> Color {
    match status {
        Status::Ok => Color::Green,
        Status::Warn => Color::Yellow,
        Status::Problem => Color::Red,
    }
}

/// Paint `text` unless colour is disabled (piped output, `NO_COLOR`).
fn paint(text: &str, c: Color, bold: bool, enabled: bool) -> String {
    if !enabled {
        return text.to_string();
    }
    let styled = style(text.to_string()).with(c);
    if bold {
        styled.bold().to_string()
    } else {
        styled.to_string()
    }
}

/// Whether to emit ANSI colour: only for a real terminal, and never when
/// `NO_COLOR` is set.
pub fn colour_enabled() -> bool {
    std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

/// The group headings present in `checks`, in report order, with any unknown
/// group appended so a check can never be dropped from the report.
pub fn groups_present(checks: &[Check]) -> Vec<&'static str> {
    let mut out: Vec<&'static str> =
        group_order().into_iter().filter(|g| checks.iter().any(|c| c.group == *g)).collect();
    for c in checks {
        if !out.contains(&c.group) {
            out.push(c.group);
        }
    }
    out
}

/// Print the human-readable report, one section per group.
pub fn print_human(checks: &[Check]) {
    let on = colour_enabled();
    let width = checks.iter().map(|c| c.name.chars().count()).max().unwrap_or(0);

    let title = "System doctor";
    println!("{}", if on { title.bold().to_string() } else { title.to_string() });

    for group in groups_present(checks) {
        let heading = if group.is_empty() { "other" } else { group };
        println!();
        println!("  {}", paint(heading, Color::Cyan, true, on));
        for c in checks.iter().filter(|c| c.group == group) {
            let glyph = paint(c.status.glyph(), colour(c.status), false, on);
            println!("  {glyph} {:<width$}  {}", c.name, c.detail, width = width);
            if let Some(fix) = &c.fix {
                // A suggestion, not an action: the doctor never runs it.
                let label = paint("fix", Color::DarkGrey, false, on);
                println!("    {:<width$}  {label}: {fix}", "", width = width);
            }
        }
    }

    let (ok, warn, problem) = tally(checks);
    let overall = worst(checks);
    println!();
    println!(
        "{} ok · {} warn · {} problem → {}",
        ok,
        warn,
        problem,
        paint(overall.label(), colour(overall), true, on)
    );
    println!(
        "(read-only report; nothing was changed. Arch news is checked by \
         `dotfiles-manager update`, which needs the network.)"
    );
}

/// Counts per status.
pub fn tally(checks: &[Check]) -> (usize, usize, usize) {
    let count = |s: Status| checks.iter().filter(|c| c.status == s).count();
    (count(Status::Ok), count(Status::Warn), count(Status::Problem))
}

/// Print the machine-readable report (hand-rolled JSON — no serde).
pub fn print_json(checks: &[Check]) {
    let (ok, warn, problem) = tally(checks);
    println!("{{");
    println!("  \"status\": \"{}\",", worst(checks).label());
    println!("  \"exit_code\": {},", worst(checks).exit_code());
    println!("  \"summary\": {{\"ok\": {ok}, \"warn\": {warn}, \"problem\": {problem}}},");
    println!("  \"checks\": [");
    for (i, c) in checks.iter().enumerate() {
        let comma = if i + 1 == checks.len() { "" } else { "," };
        let fix = match &c.fix {
            Some(f) => format!("\"{}\"", escape(f)),
            None => "null".to_string(),
        };
        // `group` is additive: every field Phase 1 emitted is still here, in
        // the same place, so existing consumers keep working.
        println!(
            "    {{\"name\": \"{}\", \"group\": \"{}\", \"status\": \"{}\", \"detail\": \"{}\", \"fix\": {fix}}}{comma}",
            escape(&c.name),
            escape(c.group),
            c.status.label(),
            escape(&c.detail),
        );
    }
    println!("  ]");
    println!("}}");
}

/// Escape a string for a JSON double-quoted literal.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_json_specials() {
        assert_eq!(escape("plain"), "plain");
        assert_eq!(escape("a\"b\\c"), "a\\\"b\\\\c");
        assert_eq!(escape("line\nbreak\ttab"), "line\\nbreak\\ttab");
        assert_eq!(escape("bell\u{7}"), "bell\\u0007");
        // Non-ASCII passes through: the output is UTF-8.
        assert_eq!(escape("upgrade — stale"), "upgrade — stale");
    }

    #[test]
    fn tallies_and_worst() {
        let checks = vec![
            Check::ok("a", "fine"),
            Check::warn("b", "meh"),
            Check::warn("c", "meh"),
            Check::problem("d", "bad"),
        ];
        assert_eq!(tally(&checks), (1, 2, 1));
        assert_eq!(worst(&checks), Status::Problem);
    }

    #[test]
    fn groups_are_ordered_and_never_drop_a_check() {
        use super::super::{GROUP_CONFIG_HEALTH, GROUP_FRESHNESS};
        let checks = vec![
            Check::ok("a", "").in_group(GROUP_CONFIG_HEALTH),
            Check::ok("b", "").in_group(GROUP_FRESHNESS),
            Check::ok("c", "").in_group("experimental"),
        ];
        // Known groups come in report order; an unknown one is appended.
        assert_eq!(groups_present(&checks), vec![GROUP_FRESHNESS, GROUP_CONFIG_HEALTH, "experimental"]);
        // An empty set of groups is still safe.
        assert!(groups_present(&[]).is_empty());
        // Every check lands in exactly one printed section.
        let total: usize = groups_present(&checks)
            .iter()
            .map(|g| checks.iter().filter(|c| c.group == *g).count())
            .sum();
        assert_eq!(total, checks.len());
    }

    #[test]
    fn paint_is_plain_when_disabled() {
        assert_eq!(paint("x", Color::Red, true, false), "x");
        assert!(paint("x", Color::Red, false, true).contains('x'));
    }
}
