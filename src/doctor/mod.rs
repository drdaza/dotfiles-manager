//! System doctor — read-only health checks for this Arch machine.
//!
//! Phase 1 implements the *freshness* group (section 1 of the design): how far
//! behind the system is, and whether a past upgrade left it in a half-applied
//! state. Every check is a function that reads files or runs a command with an
//! explicit argument list and returns a [`Check`]; nothing here ever modifies
//! the system. A suggested remedy is carried as a command *string* in
//! [`Check::fix`] for the user to run themselves — the doctor never executes
//! it, and never handles sudo.
//!
//! Later phases (config health, disk/stale, the `update` routine) add more
//! modules alongside [`freshness`] and append them to [`run_all`].

pub mod config_health;
pub mod freshness;
pub mod json;
pub mod report;
pub mod time;
pub mod update;

use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// Severity of a single check's outcome.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Status {
    /// Healthy, or informational with nothing to do.
    Ok,
    /// Worth attention, or a check that could not run (missing tool, unreadable
    /// file, no network) — never silently treated as healthy.
    Warn,
    /// Actively broken or dangerously stale.
    Problem,
}

impl Status {
    /// Short label used by the CLI and the JSON output.
    pub fn label(self) -> &'static str {
        match self {
            Status::Ok => "ok",
            Status::Warn => "warn",
            Status::Problem => "problem",
        }
    }

    /// Glyph shown in the colourised report.
    pub fn glyph(self) -> &'static str {
        match self {
            Status::Ok => "●",
            Status::Warn => "▲",
            Status::Problem => "✖",
        }
    }

    /// Process exit code for this (worst) status: 0 ok, 1 warn, 2 problem.
    pub fn exit_code(self) -> i32 {
        match self {
            Status::Ok => 0,
            Status::Warn => 1,
            Status::Problem => 2,
        }
    }
}

/// Name of the group a check belongs to, used as a report heading.
pub const GROUP_FRESHNESS: &str = "freshness";
pub const GROUP_CONFIG_HEALTH: &str = "config health";

/// The outcome of one check.
pub struct Check {
    /// Human name, e.g. `"last full upgrade"`.
    pub name: String,
    /// Severity.
    pub status: Status,
    /// Evidence: what was found, and why it matters.
    pub detail: String,
    /// A command the *user* may choose to run. Phase 1 only displays it.
    pub fix: Option<String>,
    /// Report section this check belongs to, e.g. [`GROUP_FRESHNESS`]. Set by
    /// [`run_all`]; an individually-constructed check starts ungrouped.
    pub group: &'static str,
}

impl Check {
    /// A check with no suggested command.
    pub fn new(name: &str, status: Status, detail: impl Into<String>) -> Check {
        Check { name: name.to_string(), status, detail: detail.into(), fix: None, group: "" }
    }

    /// Attach a suggested command (displayed, never executed).
    pub fn fix(mut self, cmd: &str) -> Check {
        self.fix = Some(cmd.to_string());
        self
    }

    /// Place this check in a report section.
    pub fn in_group(mut self, group: &'static str) -> Check {
        self.group = group;
        self
    }

    /// Convenience constructors.
    pub fn ok(name: &str, detail: impl Into<String>) -> Check {
        Check::new(name, Status::Ok, detail)
    }
    pub fn warn(name: &str, detail: impl Into<String>) -> Check {
        Check::new(name, Status::Warn, detail)
    }
    pub fn problem(name: &str, detail: impl Into<String>) -> Check {
        Check::new(name, Status::Problem, detail)
    }
}

/// The worst status across a set of checks (`Ok` when the set is empty).
pub fn worst(checks: &[Check]) -> Status {
    checks.iter().map(|c| c.status).max().unwrap_or(Status::Ok)
}

/// The freshness group (section 1 of the design).
///
/// The Arch-news item of that section lives in [`update`] instead: it needs the
/// network, and it only matters immediately before an upgrade, which is exactly
/// where `dotfiles-manager update` gates on it.
fn freshness_group() -> &'static [(&'static str, fn() -> Check)] {
    &[
        ("last full upgrade", freshness::last_full_upgrade),
        ("pending repo updates", freshness::pending_repo_updates),
        ("pending AUR updates", freshness::pending_aur_updates),
        ("mirrorlist age", freshness::mirrorlist_age),
        ("mirrorlist servers", freshness::mirrorlist_servers),
        ("multilib repo", freshness::multilib_repo),
        ("reboot required", freshness::reboot_required),
        (".pacnew files", freshness::pacnew_files),
        ("orphan packages", freshness::orphan_packages),
        ("pacman cache size", freshness::pacman_cache_size),
        ("failed units", freshness::failed_units),
        ("boot time", freshness::boot_time),
    ]
}

/// The config-health group (section 2 of the design): "is what I wrote actually
/// applied?" Every check here caught a real silent breakage on this machine.
fn config_health_group() -> &'static [(&'static str, fn() -> Check)] {
    &[
        ("referenced binaries", config_health::referenced_binaries),
        ("fonts resolve", config_health::fonts_resolve),
        ("nerd font glyphs", config_health::nerd_font_glyphs),
        ("hyprland config errors", config_health::hyprland_config_errors),
        ("config files parse", config_health::config_files_parse),
        ("symlink map", config_health::symlink_map),
        ("user daemons", config_health::user_daemons),
        ("idle/lock chain", config_health::idle_lock_chain),
        ("monitor mode", config_health::monitor_mode),
    ]
}

/// Run every check and return the results grouped, in a stable order.
///
/// Checks are independent reads, so they run on their own threads: the ones
/// that touch the network (`checkupdates`, `yay -Qua`) or fork a handful of
/// small processes (`fc-match` per font) then cost wall-clock time once rather
/// than in series. A check that panics is reported as a `Warn` instead of
/// taking the process down.
pub fn run_all() -> Vec<Check> {
    let groups: [(&'static str, &'static [(&'static str, fn() -> Check)]); 2] = [
        (GROUP_FRESHNESS, freshness_group()),
        (GROUP_CONFIG_HEALTH, config_health_group()),
    ];

    std::thread::scope(|scope| {
        let handles: Vec<_> = groups
            .iter()
            .flat_map(|(group, checks)| {
                checks.iter().map(move |(name, f)| (*group, *name, scope.spawn(*f)))
            })
            .collect();
        handles
            .into_iter()
            .map(|(group, name, h)| {
                h.join()
                    .unwrap_or_else(|_| Check::warn(name, "check panicked; skipped"))
                    .in_group(group)
            })
            .collect()
    })
}

/// The group headings, in report order.
pub fn group_order() -> [&'static str; 2] {
    [GROUP_FRESHNESS, GROUP_CONFIG_HEALTH]
}

/// A finished external command.
pub struct CmdOutput {
    /// Exit status, `None` if the process was killed by a signal.
    pub code: Option<i32>,
    /// Captured stdout, trailing newline trimmed.
    pub stdout: String,
    /// Captured stderr, trailing newline trimmed.
    pub stderr: String,
}

impl CmdOutput {
    /// Non-empty stdout lines.
    pub fn lines(&self) -> Vec<&str> {
        self.stdout.lines().map(str::trim_end).filter(|l| !l.is_empty()).collect()
    }

    /// Whether the command exited 0.
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// Why an external command produced no output.
pub enum CmdError {
    /// The binary is not installed (or not on `PATH`).
    Missing,
    /// It exists but could not be run or read.
    Failed(String),
}

impl CmdError {
    /// Message suitable for a check's `detail`.
    pub fn describe(&self, bin: &str) -> String {
        match self {
            CmdError::Missing => format!("`{bin}` not installed"),
            CmdError::Failed(e) => format!("running `{bin}` failed: {e}"),
        }
    }
}

/// Run `bin` with an explicit argument list and capture its output.
///
/// No shell is involved, so nothing is word-split or interpolated. `stdin` is
/// `/dev/null` so a command can never sit waiting on input (there is no
/// timeout; every command used here is a local, bounded read apart from the two
/// update queries, which the caller runs on their own thread). A non-zero exit
/// is *not* an error: `checkupdates`, `pacman -Qdtq` and `find` all use exit
/// codes to mean "nothing found" or "some paths were unreadable".
pub fn run(bin: &str, args: &[&str]) -> Result<CmdOutput, CmdError> {
    let out = Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            ErrorKind::NotFound => CmdError::Missing,
            _ => CmdError::Failed(e.to_string()),
        })?;
    Ok(CmdOutput {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).trim_end().to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim_end().to_string(),
    })
}

/// Whether `bin` exists on `PATH` (used to tell "not installed" from "failed"
/// before spending time on a slow command).
pub fn have(bin: &str) -> bool {
    which(bin).is_some()
}

/// Resolve `bin` against `PATH`, requiring the execute bit.
///
/// `PATH` order is honoured, so this answers the same question the shell would:
/// "is there something here that would actually run?" A non-executable file of
/// the right name is *not* a match — that is precisely the failure mode a stale
/// bind has (the AppImage was deleted, a same-named leftover was not).
pub fn which(bin: &str) -> Option<PathBuf> {
    if bin.contains('/') {
        let p = PathBuf::from(bin);
        return is_executable_file(&p).then_some(p);
    }
    let path = std::env::var("PATH").ok()?;
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .map(|dir| PathBuf::from(dir).join(bin))
        .find(|p| is_executable_file(p))
}

/// Whether `path` is a regular file (after following links) with any execute
/// bit set.
pub fn is_executable_file(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(meta) => meta.is_file() && meta.permissions().mode() & 0o111 != 0,
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_orders_by_severity() {
        assert!(Status::Problem > Status::Warn);
        assert!(Status::Warn > Status::Ok);
        assert_eq!(Status::Ok.exit_code(), 0);
        assert_eq!(Status::Warn.exit_code(), 1);
        assert_eq!(Status::Problem.exit_code(), 2);
    }

    #[test]
    fn worst_of_a_set() {
        assert_eq!(worst(&[]), Status::Ok);
        assert_eq!(worst(&[Check::ok("a", ""), Check::warn("b", "")]), Status::Warn);
        assert_eq!(
            worst(&[Check::ok("a", ""), Check::problem("b", ""), Check::warn("c", "")]),
            Status::Problem
        );
    }

    #[test]
    fn fix_is_only_a_string() {
        let c = Check::warn("x", "stale").fix("sudo pacman -Syu");
        assert_eq!(c.fix.as_deref(), Some("sudo pacman -Syu"));
    }
}
