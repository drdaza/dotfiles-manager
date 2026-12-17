//! Freshness checks: "is my system out of date, or half-upgraded?"
//!
//! Section 1 of the design. Each public `fn() -> Check` gathers evidence
//! (reading a file, or running one command with an explicit argument list) and
//! hands it to a pure `judge_*` function that applies the thresholds — the
//! judges take plain strings and numbers so they can be unit-tested against
//! fixtures without touching the system.
//!
//! Nothing here writes, syncs or removes anything: no `pacman -Sy`, no
//! `-Syu`, no removals, no sudo. Remedies are returned as command strings for
//! the user to run.

use std::fs;
use std::path::Path;
use std::time::SystemTime;

use super::time::{self, human_days};
use super::{run, Check, CmdError};

/// pacman's transaction log.
const PACMAN_LOG: &str = "/var/log/pacman.log";
/// The mirror list whose mtime tells us when `reflector` last ran.
const MIRRORLIST: &str = "/etc/pacman.d/mirrorlist";
/// Where the running kernel's modules must live for module loading to work.
const MODULES_DIR: &str = "/usr/lib/modules";
/// Present only while the NVIDIA kernel module is loaded.
const NVIDIA_PROC: &str = "/proc/driver/nvidia/version";
/// pacman's package cache.
const PKG_CACHE: &str = "/var/cache/pacman/pkg";

/// Days since the last full upgrade before we warn / call it a problem.
const UPGRADE_WARN_DAYS: i64 = 14;
const UPGRADE_PROBLEM_DAYS: i64 = 30;
/// Mirrorlist age that earns a warning.
const MIRRORLIST_WARN_DAYS: i64 = 30;
/// Pending-update count that turns "info" into "warn".
const MANY_UPDATES: usize = 100;
/// Cache size that earns a warning, in KiB (5 GiB).
const CACHE_WARN_KIB: u64 = 5 * 1024 * 1024;

// ---------------------------------------------------------------------------
// last full upgrade
// ---------------------------------------------------------------------------

/// How long ago pacman last ran a *full* system upgrade.
///
/// Partial upgrades (`-Sy` plus a single package) are the classic way to break
/// an Arch install, so a long gap here is the headline number.
pub fn last_full_upgrade() -> Check {
    let name = "last full upgrade";
    let log = match fs::read_to_string(PACMAN_LOG) {
        Ok(text) => text,
        Err(e) => return Check::warn(name, format!("cannot read {PACMAN_LOG}: {e}")),
    };
    let now = match time::now_epoch() {
        Ok(now) => now,
        Err(e) => return Check::warn(name, e),
    };
    judge_last_upgrade(&log, now)
}

/// Whether a log line records the start of a full system upgrade.
pub fn is_full_upgrade_line(line: &str) -> bool {
    if line.contains("[PACMAN] starting full system upgrade") {
        return true;
    }
    // Belt and braces: an invocation line carrying a sysupgrade flag.
    line.contains("[PACMAN] Running")
        && line
            .split_whitespace()
            .any(|tok| tok == "--sysupgrade" || (tok.starts_with('-') && !tok.starts_with("--") && tok.contains('u')))
}

/// Newest full-upgrade timestamp in a pacman log, as epoch seconds.
pub fn newest_full_upgrade(log: &str) -> Option<i64> {
    log.lines()
        .filter(|l| is_full_upgrade_line(l))
        .filter_map(time::parse_timestamp)
        .max()
}

/// Apply the upgrade-age thresholds to a log's contents.
pub fn judge_last_upgrade(log: &str, now: i64) -> Check {
    let name = "last full upgrade";
    let Some(ts) = newest_full_upgrade(log) else {
        return Check::warn(name, format!("no full-upgrade record found in {PACMAN_LOG}"))
            .fix("sudo pacman -Syu");
    };
    let days = time::days_between(ts, now);
    let when = human_days(days);
    match days {
        d if d > UPGRADE_PROBLEM_DAYS => Check::problem(
            name,
            format!(
                "{when} ({d} d > {UPGRADE_PROBLEM_DAYS} d); installing anything now risks a \
                 partial upgrade"
            ),
        )
        .fix("sudo pacman -Syu"),
        d if d > UPGRADE_WARN_DAYS => {
            Check::warn(name, format!("{when} ({d} d > {UPGRADE_WARN_DAYS} d)")).fix("sudo pacman -Syu")
        }
        _ => Check::ok(name, when),
    }
}

// ---------------------------------------------------------------------------
// pending updates
// ---------------------------------------------------------------------------

/// Pending repo updates, via `checkupdates`.
///
/// `checkupdates` syncs into its own temporary database, so unlike `pacman -Sy`
/// it never leaves the real sync db ahead of the installed packages.
pub fn pending_repo_updates() -> Check {
    let name = "pending repo updates";
    match run("checkupdates", &[]) {
        Err(CmdError::Missing) => Check::warn(name, "`checkupdates` not installed")
            .fix("sudo pacman -S --needed pacman-contrib"),
        Err(e) => Check::warn(name, e.describe("checkupdates")),
        Ok(out) => {
            // Exit 2 means "no updates"; exit 1 means it could not check.
            if out.code == Some(1) {
                let why = if out.stderr.is_empty() { "check failed (offline?)".to_string() } else { out.stderr.clone() };
                return Check::warn(name, format!("checkupdates: {why}"));
            }
            judge_pending(name, &out.lines(), "sudo pacman -Syu")
        }
    }
}

/// Pending AUR updates, via `yay -Qua` (a query; it installs nothing).
pub fn pending_aur_updates() -> Check {
    let name = "pending AUR updates";
    if !super::have("yay") {
        return Check::warn(name, "`yay` not installed; AUR packages unchecked");
    }
    match run("yay", &["-Qua"]) {
        Err(e) => Check::warn(name, e.describe("yay")),
        Ok(out) => {
            let lines = out.lines();
            if lines.is_empty() && !out.success() && !out.stderr.is_empty() {
                return Check::warn(name, format!("yay: {}", out.stderr));
            }
            judge_pending(name, &lines, "yay -Sua")
        }
    }
}

/// Shared thresholds for a list of `pkg old -> new` lines.
pub fn judge_pending(name: &str, lines: &[&str], fix: &str) -> Check {
    let n = lines.len();
    if n == 0 {
        return Check::ok(name, "none pending");
    }
    let detail = format!("{n} pending: {}", summarise_packages(lines));
    if n > MANY_UPDATES {
        Check::warn(name, format!("{detail} (>{MANY_UPDATES}: expect a long upgrade)")).fix(fix)
    } else {
        Check::ok(name, detail).fix(fix)
    }
}

/// First few package names from `pkg old -> new` lines, with a tail count.
pub fn summarise_packages(lines: &[&str]) -> String {
    const SHOWN: usize = 6;
    let names: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    let head = names.iter().take(SHOWN).copied().collect::<Vec<_>>().join(", ");
    if names.len() > SHOWN {
        format!("{head}, +{} more", names.len() - SHOWN)
    } else {
        head
    }
}

// ---------------------------------------------------------------------------
// mirrorlist
// ---------------------------------------------------------------------------

/// Age of the mirror list, plus whether `reflector.timer` keeps it fresh.
pub fn mirrorlist_age() -> Check {
    let name = "mirrorlist age";
    let now = match time::now_epoch() {
        Ok(now) => now,
        Err(e) => return Check::warn(name, e),
    };
    let days = match file_age_days(Path::new(MIRRORLIST), now) {
        Ok(days) => days,
        Err(e) => return Check::warn(name, format!("cannot stat {MIRRORLIST}: {e}")),
    };
    judge_mirrorlist(days, unit_enabled_state("reflector.timer").as_deref())
}

/// Apply the mirrorlist thresholds.
pub fn judge_mirrorlist(days: i64, reflector_timer: Option<&str>) -> Check {
    let name = "mirrorlist age";
    let timer = match reflector_timer {
        Some(state) => format!("reflector.timer {state}"),
        None => "reflector.timer state unknown".to_string(),
    };
    let automated = reflector_timer == Some("enabled");
    let detail = format!("updated {} · {timer}", human_days(days));
    if days > MIRRORLIST_WARN_DAYS {
        let extra = if automated { " — timer enabled but the file is stale" } else { "" };
        Check::warn(name, format!("{detail} (>{MIRRORLIST_WARN_DAYS} d){extra}"))
            .fix("sudo systemctl start reflector.service")
    } else if !automated {
        Check::warn(name, format!("{detail}; nothing refreshes it automatically"))
            .fix("sudo systemctl enable --now reflector.timer")
    } else {
        Check::ok(name, detail)
    }
}

// ---------------------------------------------------------------------------
// reboot required
// ---------------------------------------------------------------------------

/// Whether the running kernel and NVIDIA module still match what is installed.
///
/// This is the state that actually broke this machine: after a kernel upgrade
/// the running kernel's `/usr/lib/modules` tree is gone, so no further module
/// can be loaded, and a newer `nvidia-open-dkms` than the loaded module means
/// Vulkan/NVENC stay dead until a reboot.
pub fn reboot_required() -> Check {
    let name = "reboot required";
    let running = match run("uname", &["-r"]) {
        Ok(out) if !out.stdout.is_empty() => out.stdout,
        Ok(_) => return Check::warn(name, "`uname -r` returned nothing"),
        Err(e) => return Check::warn(name, e.describe("uname")),
    };
    let modules_present = Path::new(MODULES_DIR).join(&running).is_dir();
    let nvidia_running = fs::read_to_string(NVIDIA_PROC).ok().and_then(|t| parse_nvidia_running(&t));
    judge_reboot(
        &running,
        installed_version("linux").as_deref(),
        modules_present,
        nvidia_running.as_deref(),
        installed_version("nvidia-open-dkms").as_deref(),
    )
}

/// Apply the kernel/driver comparison.
pub fn judge_reboot(
    running: &str,
    kernel_pkg: Option<&str>,
    modules_present: bool,
    nvidia_running: Option<&str>,
    nvidia_pkg: Option<&str>,
) -> Check {
    let name = "reboot required";
    let mut problems: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    match kernel_pkg {
        Some(pkg) => {
            let expected = kernel_pkg_to_uname(pkg);
            if expected == running {
                notes.push(format!("kernel {running} matches the installed `linux`"));
            } else {
                problems.push(format!(
                    "kernel: running {running}, installed {expected} — reboot to match"
                ));
            }
        }
        None => notes.push("installed `linux` version unknown".to_string()),
    }

    if !modules_present {
        problems.push(format!(
            "{MODULES_DIR}/{running} is gone — no further kernel module can be loaded until reboot"
        ));
    }

    match (nvidia_running, nvidia_pkg) {
        (Some(loaded), Some(pkg)) => {
            let want = strip_pkgrel(pkg);
            if loaded == want {
                notes.push(format!("nvidia {loaded} matches nvidia-open-dkms"));
            } else {
                problems.push(format!(
                    "nvidia: module {loaded}, installed {want} — Vulkan/NVENC stay broken until reboot"
                ));
            }
        }
        (None, Some(pkg)) => {
            notes.push(format!("nvidia-open-dkms {pkg} installed, module not loaded"))
        }
        (Some(loaded), None) => notes.push(format!("nvidia module {loaded} loaded, package unknown")),
        (None, None) => {}
    }

    if problems.is_empty() {
        Check::ok(name, format!("no reboot needed ({})", notes.join("; ")))
    } else {
        Check::problem(name, problems.join(" · ")).fix("systemctl reboot")
    }
}

/// Turn a `linux` package version into the `uname -r` spelling
/// (`7.2.6.arch2-1` → `7.2.6-arch2-1`), dropping any epoch.
pub fn kernel_pkg_to_uname(pkgver: &str) -> String {
    let v = pkgver.split_once(':').map(|(_, rest)| rest).unwrap_or(pkgver);
    match v.rfind(".arch") {
        Some(i) => format!("{}-{}", &v[..i], &v[i + 1..]),
        None => v.to_string(),
    }
}

/// Drop epoch and pkgrel: `1:615.71.09-2` → `615.71.09`.
pub fn strip_pkgrel(pkgver: &str) -> &str {
    let v = pkgver.split_once(':').map(|(_, rest)| rest).unwrap_or(pkgver);
    v.rsplit_once('-').map(|(base, _)| base).unwrap_or(v)
}

/// Extract the driver version from `/proc/driver/nvidia/version`.
pub fn parse_nvidia_running(text: &str) -> Option<String> {
    text.lines().next()?.split_whitespace().find_map(|tok| {
        let dotted = tok.chars().all(|c| c.is_ascii_digit() || c == '.')
            && tok.starts_with(|c: char| c.is_ascii_digit())
            && tok.matches('.').count() >= 1;
        dotted.then(|| tok.to_string())
    })
}

// ---------------------------------------------------------------------------
// .pacnew files
// ---------------------------------------------------------------------------

/// Config files shipped by an upgrade that were never merged.
pub fn pacnew_files() -> Check {
    let name = ".pacnew files";
    match run("find", &["/etc", "-name", "*.pacnew"]) {
        Err(e) => Check::warn(name, e.describe("find")),
        Ok(out) => {
            // find exits 1 when some directories were unreadable; the paths it
            // *did* list are still valid, so only a truly empty result with an
            // error is inconclusive.
            let files = out.lines();
            if files.is_empty() && !out.success() {
                return Check::warn(name, "could not search /etc (permission denied?)");
            }
            judge_pacnew(&files)
        }
    }
}

/// Apply the `.pacnew` thresholds.
pub fn judge_pacnew(files: &[&str]) -> Check {
    let name = ".pacnew files";
    if files.is_empty() {
        return Check::ok(name, "none pending");
    }
    let mut sorted: Vec<&str> = files.to_vec();
    sorted.sort_unstable();
    Check::warn(
        name,
        format!(
            "{} unmerged: {} — your edits and the new defaults have diverged",
            sorted.len(),
            sorted.join(", ")
        ),
    )
    // Not `pacdiff`: its (O)verwrite once replaced this machine's mirrorlist,
    // pacman.conf and locale.gen with the stock templates. `update` classifies
    // each file first and never offers overwrite for hand-edited ones.
    .fix("dotfiles-manager update")
}

// ---------------------------------------------------------------------------
// pacman still usable (mirrorlist servers, multilib)
// ---------------------------------------------------------------------------

/// pacman's main config.
const PACMAN_CONF: &str = "/etc/pacman.conf";
/// Where `update` keeps the pre-reflector copy of the mirror list.
const MIRRORLIST_BAK: &str = "/etc/pacman.d/mirrorlist.bak";

/// Whether the mirror list still has a server pacman can use.
///
/// A `.pacnew` mirrorlist is an all-commented template; overwriting the live
/// list with it leaves pacman with "no servers configured for repository".
pub fn mirrorlist_servers() -> Check {
    let text = fs::read_to_string(MIRRORLIST).ok();
    judge_mirrorlist_servers(text.as_deref(), Path::new(MIRRORLIST_BAK).is_file())
}

/// Count uncommented `Server = …` lines.
pub fn count_servers(mirrorlist: &str) -> usize {
    mirrorlist
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.split_once('=')
                .is_some_and(|(k, v)| k.trim() == "Server" && !v.trim().is_empty())
        })
        .count()
}

/// Apply the "at least one server" rule. `text` is `None` when unreadable.
pub fn judge_mirrorlist_servers(text: Option<&str>, bak_exists: bool) -> Check {
    let name = "mirrorlist servers";
    let Some(text) = text else {
        return Check::warn(name, format!("cannot read {MIRRORLIST}"));
    };
    match count_servers(text) {
        0 => {
            let fix = if bak_exists {
                format!("sudo cp {MIRRORLIST_BAK} {MIRRORLIST}")
            } else {
                "sudo systemctl start reflector.service".to_string()
            };
            Check::problem(
                name,
                format!(
                    "no uncommented `Server =` line in {MIRRORLIST} — pacman cannot download \
                     anything (was it overwritten by mirrorlist.pacnew?)"
                ),
            )
            .fix(&fix)
        }
        n => Check::ok(name, format!("{n} active server(s)")),
    }
}

/// Whether `[multilib]` is enabled when 32-bit packages depend on it.
pub fn multilib_repo() -> Check {
    let conf = fs::read_to_string(PACMAN_CONF).ok();
    let pkgs = run("pacman", &["-Qq"]).ok().map(|o| o.stdout);
    judge_multilib(conf.as_deref(), pkgs.as_deref())
}

/// Whether a pacman.conf has an uncommented `[multilib]` section header.
pub fn has_multilib(conf: &str) -> bool {
    conf.lines().any(|l| l.trim() == "[multilib]")
}

/// Apply the multilib rule: any installed `lib32-` package needs the repo, or
/// the next `-Syu` cannot upgrade it (and anything depending on it).
pub fn judge_multilib(conf: Option<&str>, installed: Option<&str>) -> Check {
    let name = "multilib repo";
    let Some(conf) = conf else {
        return Check::warn(name, format!("cannot read {PACMAN_CONF}"));
    };
    let lib32 = installed
        .map(|p| p.lines().filter(|l| l.trim().starts_with("lib32-")).count())
        .unwrap_or(0);
    match (has_multilib(conf), lib32) {
        (true, _) => Check::ok(name, "enabled"),
        (false, 0) if installed.is_none() => {
            Check::ok(name, "not enabled (installed packages unknown)")
        }
        (false, 0) => Check::ok(name, "not enabled, no lib32- packages installed"),
        (false, n) => Check::problem(
            name,
            format!(
                "[multilib] is commented out in {PACMAN_CONF} but {n} lib32- package(s) are \
                 installed — they can no longer be upgraded (was it overwritten by pacman.conf.pacnew?)"
            ),
        )
        .fix("sudoedit /etc/pacman.conf  # uncomment [multilib] and its Include line"),
    }
}

// ---------------------------------------------------------------------------
// orphans
// ---------------------------------------------------------------------------

/// Packages no longer required by anything — listed, never removed.
pub fn orphan_packages() -> Check {
    let name = "orphan packages";
    match run("pacman", &["-Qdtq"]) {
        Err(e) => Check::warn(name, e.describe("pacman")),
        Ok(out) => {
            if !out.success() && out.stdout.is_empty() && !out.stderr.is_empty() {
                return Check::warn(name, format!("pacman: {}", out.stderr));
            }
            judge_orphans(&out.lines())
        }
    }
}

/// Report orphans as information only.
///
/// The detail deliberately spells out that this list is *not* a removal list:
/// dev toolchains installed as dependencies (go, rust, fnm) show up here.
pub fn judge_orphans(pkgs: &[&str]) -> Check {
    let name = "orphan packages";
    if pkgs.is_empty() {
        return Check::ok(name, "none");
    }
    let shown = if pkgs.len() > 20 {
        format!("{}, +{} more", pkgs[..20].join(", "), pkgs.len() - 20)
    } else {
        pkgs.join(", ")
    };
    Check::warn(
        name,
        format!(
            "{}: {shown} — NOT automatically safe to remove; toolchains pulled in as \
             dependencies appear here, so review each one before touching it",
            pkgs.len()
        ),
    )
}

// ---------------------------------------------------------------------------
// package cache
// ---------------------------------------------------------------------------

/// Size of pacman's package cache, plus whether `paccache.timer` trims it.
pub fn pacman_cache_size() -> Check {
    let name = "pacman cache size";
    match run("du", &["-sk", PKG_CACHE]) {
        Err(e) => Check::warn(name, e.describe("du")),
        Ok(out) => match parse_du_kib(&out.stdout) {
            // du still prints the total when a root-only subdirectory (pacman's
            // `download-*` staging dirs) cannot be read, so a non-zero exit with
            // a parsable total is fine — we just note the undercount.
            Some(kib) => {
                let partial = out.stderr.contains("Permission denied");
                judge_cache(kib, partial, unit_enabled_state("paccache.timer").as_deref())
            }
            None => Check::warn(name, format!("could not measure {PKG_CACHE}")),
        },
    }
}

/// First field of `du -sk` output, in KiB.
pub fn parse_du_kib(stdout: &str) -> Option<u64> {
    stdout
        .lines()
        .last()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

/// Apply the cache-size threshold.
pub fn judge_cache(kib: u64, partial: bool, paccache_timer: Option<&str>) -> Check {
    let name = "pacman cache size";
    let timer = match paccache_timer {
        Some(state) => format!("paccache.timer {state}"),
        None => "paccache.timer state unknown".to_string(),
    };
    let note = if partial { " (root-only staging dirs not counted)" } else { "" };
    let detail = format!("{}{note} · {timer}", human_kib(kib));
    if kib > CACHE_WARN_KIB {
        Check::warn(name, format!("{detail} (>5.0 GiB)")).fix("paccache -rk2 && paccache -ruk0")
    } else if paccache_timer != Some("enabled") {
        Check::warn(name, format!("{detail}; nothing trims it automatically"))
            .fix("sudo systemctl enable --now paccache.timer")
    } else {
        Check::ok(name, detail)
    }
}

/// Format KiB as MiB/GiB.
pub fn human_kib(kib: u64) -> String {
    let k = kib as f64;
    if kib >= 1024 * 1024 {
        format!("{:.1} GiB", k / (1024.0 * 1024.0))
    } else if kib >= 1024 {
        format!("{:.1} MiB", k / 1024.0)
    } else {
        format!("{kib} KiB")
    }
}

// ---------------------------------------------------------------------------
// systemd
// ---------------------------------------------------------------------------

/// Failed system and user units.
pub fn failed_units() -> Check {
    let name = "failed units";
    let system = run("systemctl", &["--failed", "--no-legend", "--plain"]);
    let user = run("systemctl", &["--user", "--failed", "--no-legend", "--plain"]);
    let (Ok(system), Ok(user)) = (&system, &user) else {
        return Check::warn(name, "`systemctl` not available");
    };
    judge_failed_units(&system.lines(), &user.lines())
}

/// Any failed unit is a problem: something configured is not actually running.
pub fn judge_failed_units(system: &[&str], user: &[&str]) -> Check {
    let name = "failed units";
    let pick = |lines: &[&str]| -> Vec<String> {
        lines
            .iter()
            .filter(|l| !l.starts_with("UNIT") && !l.contains("loaded units listed"))
            .filter_map(|l| l.split_whitespace().find(|t| t.contains('.')))
            .map(|t| t.to_string())
            .collect()
    };
    let sys = pick(system);
    let usr = pick(user);
    if sys.is_empty() && usr.is_empty() {
        return Check::ok(name, "none failed");
    }
    let mut parts = Vec::new();
    if !sys.is_empty() {
        parts.push(format!("system: {}", sys.join(", ")));
    }
    if !usr.is_empty() {
        parts.push(format!("user: {}", usr.join(", ")));
    }
    let first = sys.first().or_else(|| usr.first()).cloned().unwrap_or_default();
    Check::problem(name, parts.join(" · ")).fix(&format!("systemctl status {first}"))
}

/// Boot time, informational: a number to watch over time, not a threshold.
pub fn boot_time() -> Check {
    let name = "boot time";
    match run("systemd-analyze", &[]) {
        Err(e) => Check::warn(name, e.describe("systemd-analyze")),
        Ok(out) => match parse_boot_total(&out.stdout) {
            Some(total) => Check::ok(name, total),
            None => Check::warn(name, "could not parse `systemd-analyze` output"),
        },
    }
}

/// Reduce `systemd-analyze`'s first line to the interesting parts.
pub fn parse_boot_total(stdout: &str) -> Option<String> {
    let line = stdout.lines().find(|l| l.contains("Startup finished"))?;
    let total = line.rsplit_once('=')?.1.trim().to_string();
    if total.is_empty() {
        return None;
    }
    // Keep the per-stage breakdown, which is what makes the total actionable.
    let stages = line
        .split_once("finished in")
        .map(|(_, rest)| rest.split('=').next().unwrap_or("").trim().to_string())
        .unwrap_or_default();
    Some(if stages.is_empty() { total } else { format!("{total} ({stages})") })
}

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

/// Age of a path's mtime in whole days.
pub fn file_age_days(path: &Path, now: i64) -> Result<i64, String> {
    let meta = fs::metadata(path).map_err(|e| e.to_string())?;
    let mtime = meta.modified().map_err(|e| e.to_string())?;
    let secs = mtime
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_secs() as i64;
    Ok(time::days_between(secs, now))
}

/// Installed version of a package, or `None` if it is not installed.
fn installed_version(pkg: &str) -> Option<String> {
    let out = run("pacman", &["-Q", pkg]).ok()?;
    if !out.success() {
        return None;
    }
    out.stdout.split_whitespace().nth(1).map(|v| v.to_string())
}

/// `systemctl is-enabled <unit>` as a word (`enabled`, `disabled`, `static`…).
///
/// `is-enabled` exits non-zero for anything but `enabled`, so the printed word
/// is the answer; `None` means systemctl itself was unavailable.
fn unit_enabled_state(unit: &str) -> Option<String> {
    let out = run("systemctl", &["is-enabled", unit]).ok()?;
    let word = out.stdout.lines().next().unwrap_or("").trim();
    if word.is_empty() {
        Some("not found".to_string())
    } else {
        Some(word.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::time::{days_from_civil, DAY};
    use crate::doctor::Status;

    /// A trimmed pacman log with three full upgrades and plenty of noise.
    const LOG: &str = "\
[2026-05-15T19:07:53+0200] [PACMAN] Running 'pacman -Syu'
[2026-05-15T19:07:53+0200] [PACMAN] starting full system upgrade
[2026-08-01T20:11:22+0200] [PACMAN] starting full system upgrade
[2026-09-17T20:57:13+0200] [PACMAN] starting full system upgrade
[2026-09-20T20:27:10+0200] [ALPM] removed blosc (1.21.6-2)
[2026-09-20T20:27:11+0200] [PACMAN] Running 'pacman -R -n -s --noconfirm -- insomnia-bin'
[2026-09-20T20:27:11+0200] [ALPM] transaction completed";

    /// Epoch seconds for a date at midnight UTC, for threshold arithmetic.
    fn at(y: i64, m: i64, d: i64) -> i64 {
        days_from_civil(y, m, d) * DAY
    }

    #[test]
    fn finds_the_newest_full_upgrade_not_the_newest_line() {
        let ts = newest_full_upgrade(LOG).expect("a marker");
        // 2026-09-17T20:57:13+0200, not the 09-20 removal.
        assert_eq!(ts, at(2026, 9, 17) + 18 * 3600 + 57 * 60 + 13);
    }

    #[test]
    fn upgrade_markers_recognised_and_noise_rejected() {
        assert!(is_full_upgrade_line("[x] [PACMAN] starting full system upgrade"));
        assert!(is_full_upgrade_line("[x] [PACMAN] Running 'pacman -Syu'"));
        assert!(is_full_upgrade_line("[x] [PACMAN] Running 'pacman -Su --noconfirm'"));
        assert!(!is_full_upgrade_line("[x] [PACMAN] Running 'pacman -S firefox'"));
        assert!(!is_full_upgrade_line("[x] [PACMAN] Running 'pacman -R -n -s -- foo'"));
        assert!(!is_full_upgrade_line("[x] [ALPM] upgraded linux (7.2.5 -> 7.2.6)"));
    }

    #[test]
    fn upgrade_age_thresholds() {
        let base = at(2026, 9, 17) + 19 * 3600;
        let judge = |days: i64| judge_last_upgrade(LOG, base + days * DAY).status;
        assert_eq!(judge(0), Status::Ok);
        assert_eq!(judge(14), Status::Ok); // boundary: warn only past 14 d
        assert_eq!(judge(15), Status::Warn);
        assert_eq!(judge(30), Status::Warn); // boundary: problem only past 30 d
        assert_eq!(judge(31), Status::Problem);
        // A log with no marker at all is inconclusive, not healthy.
        let c = judge_last_upgrade("[2026-01-01T00:00:00+0000] [ALPM] nothing\n", base);
        assert_eq!(c.status, Status::Warn);
        assert_eq!(c.fix.as_deref(), Some("sudo pacman -Syu"));
    }

    #[test]
    fn pending_update_thresholds() {
        assert_eq!(judge_pending("repo", &[], "fix").status, Status::Ok);
        let few: Vec<&str> = vec!["bash 5.3.15-1 -> 5.3.20-1", "iwd 3.12-1 -> 3.12-2"];
        let c = judge_pending("repo", &few, "sudo pacman -Syu");
        assert_eq!(c.status, Status::Ok);
        assert!(c.detail.starts_with("2 pending: bash, iwd"));
        assert_eq!(c.fix.as_deref(), Some("sudo pacman -Syu"));
        // Over 100 pending is a warning, and the list gets truncated.
        let many: Vec<String> = (0..101).map(|i| format!("pkg{i} 1-1 -> 2-1")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let c = judge_pending("repo", &many, "fix");
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("+95 more"), "{}", c.detail);
    }

    #[test]
    fn mirrorlist_thresholds_and_timer_state() {
        assert_eq!(judge_mirrorlist(3, Some("enabled")).status, Status::Ok);
        assert_eq!(judge_mirrorlist(30, Some("enabled")).status, Status::Ok);
        assert_eq!(judge_mirrorlist(31, Some("enabled")).status, Status::Warn);
        // Fresh file but nothing keeping it fresh is still worth flagging.
        let c = judge_mirrorlist(3, Some("disabled"));
        assert_eq!(c.status, Status::Warn);
        assert_eq!(c.fix.as_deref(), Some("sudo systemctl enable --now reflector.timer"));
        // 18 months stale (the real historical case).
        let c = judge_mirrorlist(548, None);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("548 days ago"), "{}", c.detail);
    }

    #[test]
    fn kernel_version_normalisation() {
        assert_eq!(kernel_pkg_to_uname("7.2.6.arch2-1"), "7.2.6-arch2-1");
        assert_eq!(kernel_pkg_to_uname("6.9.10.arch1-1"), "6.9.10-arch1-1");
        assert_eq!(kernel_pkg_to_uname("1:7.2.6.arch2-1"), "7.2.6-arch2-1");
        // No `.arch` component (e.g. an -lts style version): left alone.
        assert_eq!(kernel_pkg_to_uname("6.6.63-1"), "6.6.63-1");
    }

    #[test]
    fn nvidia_version_parsing() {
        let proc = "NVRM version: NVIDIA UNIX Open Kernel Module for x86_64  615.71.09  Release Build  (root@)\nGCC version:  gcc version 16.2.1 20260810 (GCC)";
        assert_eq!(parse_nvidia_running(proc).as_deref(), Some("615.71.09"));
        assert_eq!(parse_nvidia_running("").as_deref(), None);
        assert_eq!(parse_nvidia_running("NVRM version: nothing numeric here").as_deref(), None);
        assert_eq!(strip_pkgrel("615.71.09-1"), "615.71.09");
        assert_eq!(strip_pkgrel("1:615.71.09-2"), "615.71.09");
        assert_eq!(strip_pkgrel("615.71.09"), "615.71.09");
    }

    #[test]
    fn reboot_matching_states() {
        // All aligned.
        let c = judge_reboot("7.2.6-arch2-1", Some("7.2.6.arch2-1"), true, Some("615.71.09"), Some("615.71.09-1"));
        assert_eq!(c.status, Status::Ok);
        assert!(c.fix.is_none());

        // Kernel upgraded but not rebooted: modules tree for the running
        // kernel is gone — this is the state that broke module loading.
        let c = judge_reboot("7.2.5-arch1-1", Some("7.2.6.arch2-1"), false, None, None);
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("reboot to match"), "{}", c.detail);
        assert!(c.detail.contains("no further kernel module"), "{}", c.detail);
        assert_eq!(c.fix.as_deref(), Some("systemctl reboot"));

        // Driver upgraded, kernel fine: Vulkan/NVENC dead until reboot.
        let c = judge_reboot("7.2.6-arch2-1", Some("7.2.6.arch2-1"), true, Some("615.71.09"), Some("616.0.0-1"));
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("Vulkan/NVENC"), "{}", c.detail);

        // Unknown package versions must not fabricate a problem.
        let c = judge_reboot("7.2.6-arch2-1", None, true, None, None);
        assert_eq!(c.status, Status::Ok);
    }

    #[test]
    fn pacnew_listing() {
        assert_eq!(judge_pacnew(&[]).status, Status::Ok);
        let files = vec!["/etc/pacman.conf.pacnew", "/etc/locale.gen.pacnew"];
        let c = judge_pacnew(&files);
        assert_eq!(c.status, Status::Warn);
        // Sorted, counted, and both paths named.
        assert!(c.detail.starts_with("2 unmerged: /etc/locale.gen.pacnew, /etc/pacman.conf.pacnew"), "{}", c.detail);
        // Never point at a blind pacdiff run.
        assert!(!c.fix.as_deref().unwrap_or("").contains("pacdiff"));
        assert_eq!(c.fix.as_deref(), Some("dotfiles-manager update"));
    }

    /// The stock template a `mirrorlist.pacnew` ships: every server commented.
    const MIRRORLIST_TEMPLATE: &str = "##\n## Arch Linux repository mirrorlist\n##\n\n\
## Worldwide\n#Server = https://geo.mirror.pkgbuild.com/$repo/os/$arch\n\
#Server = https://mirror.rackspace.com/archlinux/$repo/os/$arch\n";

    #[test]
    fn mirrorlist_needs_an_uncommented_server() {
        assert_eq!(count_servers(MIRRORLIST_TEMPLATE), 0);
        let live = "# reflector output\nServer = https://a.example/$repo/os/$arch\n  Server=https://b.example/$repo/os/$arch\n#Server = https://c\nServer =\n";
        assert_eq!(count_servers(live), 2);

        let c = judge_mirrorlist_servers(Some(live), false);
        assert_eq!(c.status, Status::Ok);
        assert!(c.detail.starts_with("2 "), "{}", c.detail);

        // The template: red, and the fix restores the backup when there is one.
        let c = judge_mirrorlist_servers(Some(MIRRORLIST_TEMPLATE), true);
        assert_eq!(c.status, Status::Problem);
        assert!(c.fix.as_deref().unwrap().contains("mirrorlist.bak"));
        let c = judge_mirrorlist_servers(Some(MIRRORLIST_TEMPLATE), false);
        assert!(c.fix.as_deref().unwrap().contains("reflector"));

        assert_eq!(judge_mirrorlist_servers(None, true).status, Status::Warn);
    }

    #[test]
    fn multilib_required_only_with_lib32_packages() {
        let enabled = "[options]\nArchitecture = auto\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n\n[multilib]\nInclude = /etc/pacman.d/mirrorlist\n";
        let stock = "[options]\n\n[core]\nInclude = /etc/pacman.d/mirrorlist\n\n#[multilib]\n#Include = /etc/pacman.d/mirrorlist\n";
        assert!(has_multilib(enabled));
        assert!(!has_multilib(stock));

        let pkgs = "base\nlib32-glibc\nlib32-nvidia-utils\nsteam\n";
        assert_eq!(judge_multilib(Some(enabled), Some(pkgs)).status, Status::Ok);
        let c = judge_multilib(Some(stock), Some(pkgs));
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("2 lib32-"), "{}", c.detail);
        assert!(c.fix.as_deref().unwrap().contains("[multilib]"));

        // No 32-bit packages, or unknown: commented multilib is fine.
        assert_eq!(judge_multilib(Some(stock), Some("base\nlinux\n")).status, Status::Ok);
        assert_eq!(judge_multilib(Some(stock), None).status, Status::Ok);
        assert_eq!(judge_multilib(None, Some(pkgs)).status, Status::Warn);
    }

    #[test]
    fn orphans_are_never_presented_as_safe_to_remove() {
        assert_eq!(judge_orphans(&[]).status, Status::Ok);
        let c = judge_orphans(&["rust", "go", "electron34"]);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("NOT automatically safe to remove"), "{}", c.detail);
        // Never suggest a removal command.
        assert!(c.fix.is_none());
        // Long lists are truncated.
        let many: Vec<String> = (0..25).map(|i| format!("pkg{i}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(judge_orphans(&many).detail.contains("+5 more"));
    }

    #[test]
    fn cache_size_parsing_and_threshold() {
        assert_eq!(parse_du_kib("3771904\t/var/cache/pacman/pkg"), Some(3_771_904));
        assert_eq!(parse_du_kib(""), None);
        assert_eq!(parse_du_kib("du: cannot read"), None);
        assert_eq!(human_kib(512), "512 KiB");
        assert_eq!(human_kib(2048), "2.0 MiB");
        assert_eq!(human_kib(3_771_904), "3.6 GiB");

        assert_eq!(judge_cache(3_771_904, false, Some("enabled")).status, Status::Ok);
        assert_eq!(judge_cache(CACHE_WARN_KIB, false, Some("enabled")).status, Status::Ok);
        let c = judge_cache(CACHE_WARN_KIB + 1, true, Some("enabled"));
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("not counted"), "{}", c.detail);
        assert!(c.fix.as_deref().unwrap_or("").contains("paccache -rk2"));
        // Small cache but no trimming timer.
        assert_eq!(judge_cache(1024, false, Some("disabled")).status, Status::Warn);
    }

    #[test]
    fn failed_units_are_problems() {
        assert_eq!(judge_failed_units(&[], &[]).status, Status::Ok);
        let system = vec!["  systemd-vconsole-setup.service loaded failed failed Virtual Console Setup"];
        let user = vec!["  pipewire-pulse.service loaded failed failed PipeWire"];
        let c = judge_failed_units(&system, &user);
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("system: systemd-vconsole-setup.service"), "{}", c.detail);
        assert!(c.detail.contains("user: pipewire-pulse.service"), "{}", c.detail);
        assert_eq!(c.fix.as_deref(), Some("systemctl status systemd-vconsole-setup.service"));
        // A header row (should `--no-legend` ever fail us) is not a unit.
        assert_eq!(judge_failed_units(&["UNIT LOAD ACTIVE SUB DESCRIPTION"], &[]).status, Status::Ok);
    }

    #[test]
    fn boot_time_parsing() {
        let out = "Startup finished in 10.481s (firmware) + 5.964s (loader) + 2.923s (kernel) + 2.189s (initrd) + 5.155s (userspace) = 26.714s \ngraphical.target reached after 5.154s in userspace.";
        let parsed = parse_boot_total(out).expect("total");
        assert!(parsed.starts_with("26.714s"), "{parsed}");
        assert!(parsed.contains("firmware"), "{parsed}");
        // A machine without a firmware stage still parses.
        let short = "Startup finished in 1.2s (kernel) + 3.4s (userspace) = 4.6s";
        assert_eq!(parse_boot_total(short).as_deref(), Some("4.6s (1.2s (kernel) + 3.4s (userspace))"));
        assert_eq!(parse_boot_total("bootup is not yet finished"), None);
    }
}
