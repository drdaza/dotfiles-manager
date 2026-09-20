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

pub mod freshness;
pub mod report;
pub mod time;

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
}

impl Check {
    /// A check with no suggested command.
    pub fn new(name: &str, status: Status, detail: impl Into<String>) -> Check {
        Check { name: name.to_string(), status, detail: detail.into(), fix: None }
    }

    /// Attach a suggested command (displayed, never executed).
    pub fn fix(mut self, cmd: &str) -> Check {
        self.fix = Some(cmd.to_string());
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

/// Run every Phase 1 check and return the results in a stable order.
///
/// Checks are independent reads, so they run on their own threads: the two that
/// touch the network (`checkupdates`, `yay -Qua`) then cost wall-clock time
/// once rather than in series. A check that panics is reported as a `Warn`
/// instead of taking the process down.
pub fn run_all() -> Vec<Check> {
    let checks: &[(&str, fn() -> Check)] = &[
        ("last full upgrade", freshness::last_full_upgrade),
        ("pending repo updates", freshness::pending_repo_updates),
        ("pending AUR updates", freshness::pending_aur_updates),
        ("mirrorlist age", freshness::mirrorlist_age),
        ("reboot required", freshness::reboot_required),
        (".pacnew files", freshness::pacnew_files),
        ("orphan packages", freshness::orphan_packages),
        ("pacman cache size", freshness::pacman_cache_size),
        ("failed units", freshness::failed_units),
        ("boot time", freshness::boot_time),
        // TODO(phase 1.5): Arch news — needs network + an RSS parser; show
        // items newer than the last full upgrade, since those carry the
        // manual-intervention notices that must be read before upgrading.
    ];

    std::thread::scope(|scope| {
        let handles: Vec<_> = checks
            .iter()
            .map(|(name, f)| (*name, scope.spawn(*f)))
            .collect();
        handles
            .into_iter()
            .map(|(name, h)| {
                h.join()
                    .unwrap_or_else(|_| Check::warn(name, "check panicked; skipped"))
            })
            .collect()
    })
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
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    path.split(':')
        .filter(|dir| !dir.is_empty())
        .any(|dir| PathBuf::from(dir).join(bin).is_file())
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
