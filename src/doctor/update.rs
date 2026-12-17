//! The Arch maintenance routine, in the order that keeps the system whole.
//!
//! Section 4 of the design, and the *only* module in the doctor that may run a
//! privileged command. The rules it works under:
//!
//! * **Arch news first.** The news feed is how Arch announces upgrades that
//!   need manual intervention. Anything published since the last `-Syu` is
//!   printed and must be acknowledged *before* the upgrade is offered.
//! * **Never a bare `-Sy`.** A sync without an upgrade leaves the sync database
//!   ahead of the installed packages, which is the textbook way to break an
//!   Arch install. Only `-Syu` is ever offered.
//! * **Never a removal.** No `-R`, no `-Rns`, no orphan cleanup. Orphans are
//!   printed for the user to review, because that list has nearly taken out
//!   go, rust and fnm on this machine.
//! * **Sudo belongs to the user.** Nothing here reads, stores or forwards a
//!   password: a privileged command is spawned with the terminal attached so
//!   the user's own `sudo` prompt appears.
//! * **One explicit `y` per step.** `--yes` pre-answers the steps that only
//!   *add* (reflector, the upgrade). It deliberately does **not** cover the
//!   steps that delete files (`paccache`) or rewrite configs (`pacdiff`), and
//!   it never answers the news gate.
//! * **`.pacnew` files are classified first.** `mirrorlist.pacnew` is only
//!   ever deleted (it is an all-commented template); hand-edited configs
//!   (`pacman.conf`, `locale.gen`, `fstab`, …) are shown with a diff command
//!   and never offered for overwrite; pacdiff is offered only when every
//!   pending file is safe for it. Afterwards a read-only check confirms pacman
//!   still has servers and `[multilib]`.
//! * **`--dry-run` runs nothing at all** — it prints every command it would
//!   offer, in order, and asks nothing.

use std::io::{IsTerminal, Write};
use std::process::{Command, Stdio};

use super::time::{self, human_days};
use super::{freshness, have, report, run, Check, Status};

/// Days of mirrorlist age past which reflector is worth offering.
const MIRRORLIST_STALE_DAYS: i64 = 30;
/// The Arch news feed.
const NEWS_URL: &str = "https://archlinux.org/feeds/news/";
/// How long to wait for it before giving up and carrying on.
const NEWS_TIMEOUT_SECS: &str = "10";

/// Exit codes: ok / something needs attention / aborted or broken.
const EXIT_OK: i32 = 0;
const EXIT_ATTENTION: i32 = 1;
const EXIT_ABORTED: i32 = 2;

// ---------------------------------------------------------------------------
// entry point
// ---------------------------------------------------------------------------

/// How this run should behave.
pub struct Options {
    /// Print every command, run none, ask nothing.
    pub dry_run: bool,
    /// Pre-answer the additive steps (never the news gate, never a deletion).
    pub assume_yes: bool,
}

/// Run the routine. Returns the process exit code.
pub fn run_update(opts: &Options) -> i32 {
    let on = report::colour_enabled();
    heading(&format!("Arch maintenance routine{}", if opts.dry_run { " — DRY RUN" } else { "" }), on);
    if opts.dry_run {
        println!("  Nothing will be run. Every command below is printed only.");
    } else if opts.assume_yes {
        println!(
            "  --yes pre-answers the additive steps. Cache trimming and .pacnew merging still\n  \
             ask, and the Arch-news gate always asks: no package is ever removed."
        );
    }

    let last_upgrade = last_upgrade_epoch();
    match last_upgrade {
        Some(ts) => match time::now_epoch() {
            Ok(now) => println!("  Last full upgrade: {}", human_days(time::days_between(ts, now))),
            Err(_) => println!("  Last full upgrade: recorded, clock unreadable"),
        },
        None => println!("  Last full upgrade: no record found in the pacman log"),
    }

    let mut exit = EXIT_OK;

    // 1 — news, before anything touches the package set.
    match step_news(opts, last_upgrade, on) {
        NewsOutcome::Clear => {}
        NewsOutcome::Degraded => exit = exit.max(EXIT_ATTENTION),
        NewsOutcome::Aborted => {
            println!();
            println!("  Stopped before the upgrade. Read the news above, then re-run.");
            return EXIT_ABORTED;
        }
    }

    // 2 — mirrors, so the upgrade downloads from somewhere current.
    step_mirrors(opts, on);

    // 3 — the upgrade itself.
    if !step_upgrade(opts, on) {
        exit = exit.max(EXIT_ATTENTION);
    }

    // 4 — cache, 5 — .pacnew: cleanup after the upgrade, never automatic.
    step_cache(opts, on);
    step_pacnew(opts, on);
    if !sanity_after_pacnew(on) {
        exit = exit.max(EXIT_ATTENTION);
    }

    // 6 — did that upgrade leave the running kernel behind?
    if step_reboot(opts, on) {
        exit = exit.max(EXIT_ATTENTION);
    }

    // 7 — orphans, printed for review only.
    step_orphans(on);

    println!();
    println!("  Done. No package was removed by this command.");
    exit
}

// ---------------------------------------------------------------------------
// 1. Arch news
// ---------------------------------------------------------------------------

/// What the news step decided.
enum NewsOutcome {
    /// Nothing unread, or the user acknowledged what there was.
    Clear,
    /// The feed could not be read; the user was told and chose to continue.
    Degraded,
    /// The user declined to continue.
    Aborted,
}

fn step_news(opts: &Options, last_upgrade: Option<i64>, on: bool) -> NewsOutcome {
    heading("1. Arch news", on);
    println!("  $ curl -sS --max-time {NEWS_TIMEOUT_SECS} {NEWS_URL}");

    if opts.dry_run {
        println!("  (dry run: feed not fetched. Items newer than the last -Syu would be shown,");
        println!("   and would require an explicit confirmation before the upgrade.)");
        return NewsOutcome::Clear;
    }

    if !have("curl") {
        warn(
            "`curl` not installed — the news feed could not be checked. Arch announces \
             manual-intervention upgrades there and nowhere else.",
            on,
        );
        println!("  Read it yourself: {NEWS_URL}");
        return if confirm("Continue without having read the news?", false, on) {
            NewsOutcome::Degraded
        } else {
            NewsOutcome::Aborted
        };
    }

    let xml = match run("curl", &["-sS", "--max-time", NEWS_TIMEOUT_SECS, NEWS_URL]) {
        Ok(out) if out.success() && !out.stdout.trim().is_empty() => out.stdout,
        Ok(out) => {
            let why = if out.stderr.is_empty() { "empty reply".to_string() } else { out.stderr };
            warn(&format!("could not fetch the news feed: {why}"), on);
            return if confirm("Continue without having read the news?", false, on) {
                NewsOutcome::Degraded
            } else {
                NewsOutcome::Aborted
            };
        }
        Err(e) => {
            warn(&format!("could not fetch the news feed: {}", e.describe("curl")), on);
            return if confirm("Continue without having read the news?", false, on) {
                NewsOutcome::Degraded
            } else {
                NewsOutcome::Aborted
            };
        }
    };

    let items = parse_rss(&xml);
    if items.is_empty() {
        warn("the news feed returned no items — its format may have changed", on);
        return NewsOutcome::Degraded;
    }

    let Some(since) = last_upgrade else {
        println!("  No upgrade record to compare against; showing the 5 most recent items.");
        for item in items.iter().take(5) {
            println!("    · {}  {}", item.date_text, item.title);
        }
        return if confirm("Have you read these?", false, on) {
            NewsOutcome::Clear
        } else {
            NewsOutcome::Aborted
        };
    };

    let unread = unread_since(&items, since);
    if unread.is_empty() {
        println!("  No news published since the last full upgrade ({} items in the feed).", items.len());
        return NewsOutcome::Clear;
    }

    println!();
    attention(
        &format!("{} news item(s) published since your last full upgrade", unread.len()),
        on,
    );
    for item in &unread {
        println!("    · {}  {}", item.date_text, item.title);
        if !item.link.is_empty() {
            println!("      {}", item.link);
        }
    }
    println!();
    println!("  This is where Arch announces upgrades that need manual steps *first*.");
    // Deliberately not covered by --yes: the whole point of the gate is a human.
    if confirm("Read them, then confirm: continue with the upgrade?", false, on) {
        NewsOutcome::Clear
    } else {
        NewsOutcome::Aborted
    }
}

/// One item from the news feed.
#[derive(Debug, PartialEq)]
pub struct NewsItem {
    /// The headline, with XML entities resolved.
    pub title: String,
    /// `pubDate` as epoch seconds, if it parsed.
    pub published: Option<i64>,
    /// `pubDate` as written, for display.
    pub date_text: String,
    /// The item's URL.
    pub link: String,
}

/// Parse `<item>` blocks out of the Arch news RSS.
///
/// Hand-rolled rather than pulled from a crate: the feed is a flat RSS 2.0
/// document with no nesting inside `<item>`, so finding the three child tags by
/// name is sufficient and cannot be confused by the HTML-escaped `<description>`
/// (its markup is entity-encoded, so it contains no real tags).
pub fn parse_rss(xml: &str) -> Vec<NewsItem> {
    let mut out = Vec::new();
    for block in xml.split("<item>").skip(1) {
        let block = block.split("</item>").next().unwrap_or(block);
        let title = tag_text(block, "title").unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let date_text = tag_text(block, "pubDate").unwrap_or_default();
        out.push(NewsItem {
            title,
            published: parse_rfc822(&date_text),
            date_text: date_text.clone(),
            link: tag_text(block, "link").unwrap_or_default(),
        });
    }
    out
}

/// Text content of the first `<tag>…</tag>` in a block, unescaped.
///
/// The opening tag may carry attributes (`<link href="…"/>`), so the match is
/// on `<tag` followed by `>` or whitespace.
fn tag_text(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let mut from = 0;
    loop {
        let at = from + block[from..].find(&open)?;
        let after = at + open.len();
        match block.as_bytes().get(after) {
            Some(b'>') => {
                let body = &block[after + 1..];
                let end = body.find(&format!("</{tag}>"))?;
                return Some(unescape_xml(body[..end].trim()));
            }
            // `<titles>`-style false positive, or a self-closing attribute tag.
            _ => from = after,
        }
    }
}

/// Resolve the five predefined XML entities plus numeric references.
pub fn unescape_xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(end) = rest.find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let resolved = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            e if e.starts_with("#x") || e.starts_with("#X") => {
                u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32)
            }
            e if e.starts_with('#') => e[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match resolved {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            // An unknown entity is kept verbatim rather than dropped.
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parse an RFC 822 / RFC 2822 date as epoch seconds.
///
/// The feed writes `Tue, 22 Sep 2026 09:09:27 +0000`. The day name is optional
/// and ignored; the offset may be `+HHMM`, `-HH:MM`, `Z`, `UT`, `GMT` or one of
/// the US military zone names RFC 822 defines.
pub fn parse_rfc822(text: &str) -> Option<i64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    // Drop the optional "Tue, " prefix.
    let body = text.split_once(',').map(|(_, rest)| rest).unwrap_or(text).trim();
    let mut parts = body.split_whitespace();
    let day: i64 = parts.next()?.parse().ok()?;
    let month_name = parts.next()?.to_lowercase();
    let month = MONTHS.iter().position(|m| month_name.starts_with(m))? as i64 + 1;
    let year: i64 = {
        let y: i64 = parts.next()?.parse().ok()?;
        // RFC 822 allowed two-digit years; RSS feeds in the wild still emit them.
        match y {
            0..=49 => 2000 + y,
            50..=99 => 1900 + y,
            _ => y,
        }
    };
    if !(1..=31).contains(&day) {
        return None;
    }

    let mut hms = parts.next()?.split(':');
    let hh: i64 = hms.next()?.parse().ok()?;
    let mm: i64 = hms.next()?.parse().ok()?;
    let ss: i64 = hms.next().unwrap_or("0").parse().ok()?;
    if hh > 23 || mm > 59 || ss > 60 {
        return None;
    }

    let offset = parts.next().map(parse_rfc822_zone).unwrap_or(Some(0))?;
    let local = time::days_from_civil(year, month, day) * time::DAY + hh * 3600 + mm * 60 + ss;
    Some(local - offset)
}

/// An RFC 822 zone as seconds east of UTC.
fn parse_rfc822_zone(zone: &str) -> Option<i64> {
    let z = zone.trim();
    match z.to_uppercase().as_str() {
        "UT" | "UTC" | "GMT" | "Z" => return Some(0),
        "EST" => return Some(-5 * 3600),
        "EDT" => return Some(-4 * 3600),
        "CST" => return Some(-6 * 3600),
        "CDT" => return Some(-5 * 3600),
        "MST" => return Some(-7 * 3600),
        "MDT" => return Some(-6 * 3600),
        "PST" => return Some(-8 * 3600),
        "PDT" => return Some(-7 * 3600),
        _ => {}
    }
    let sign = match z.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = z[1..].chars().filter(char::is_ascii_digit).collect();
    if digits.len() != 4 {
        return None;
    }
    let hh: i64 = digits[0..2].parse().ok()?;
    let mm: i64 = digits[2..4].parse().ok()?;
    Some(sign * (hh * 3600 + mm * 60))
}

/// Items published after `since`.
///
/// An item whose `pubDate` could not be parsed is *included*: a news item we
/// cannot date is exactly the one not to hide.
pub fn unread_since(items: &[NewsItem], since: i64) -> Vec<&NewsItem> {
    items.iter().filter(|i| i.published.is_none_or(|ts| ts > since)).collect()
}

/// Epoch seconds of the last full upgrade, from the pacman log.
fn last_upgrade_epoch() -> Option<i64> {
    let log = std::fs::read_to_string("/var/log/pacman.log").ok()?;
    freshness::newest_full_upgrade(&log)
}

// ---------------------------------------------------------------------------
// 2. mirrors
// ---------------------------------------------------------------------------

fn step_mirrors(opts: &Options, on: bool) {
    heading("2. Mirrors", on);
    let days = match time::now_epoch()
        .ok()
        .and_then(|now| freshness::file_age_days(std::path::Path::new("/etc/pacman.d/mirrorlist"), now).ok())
    {
        Some(days) => days,
        None => {
            warn("could not stat /etc/pacman.d/mirrorlist; skipping", on);
            return;
        }
    };
    println!("  /etc/pacman.d/mirrorlist updated {}", human_days(days));

    if days <= MIRRORLIST_STALE_DAYS {
        println!("  Fresh enough (threshold {MIRRORLIST_STALE_DAYS} d); nothing to do.");
        return;
    }
    if !have("reflector") {
        warn("mirrorlist is stale and `reflector` is not installed", on);
        println!("  $ sudo pacman -S --needed reflector");
        return;
    }

    // Keeps a copy of the current list: a reflector run that picks bad mirrors
    // is otherwise unrecoverable without network access.
    println!("  $ sudo cp /etc/pacman.d/mirrorlist /etc/pacman.d/mirrorlist.bak");
    let args = [
        "reflector",
        "--latest",
        "20",
        "--protocol",
        "https",
        "--sort",
        "rate",
        "--save",
        "/etc/pacman.d/mirrorlist",
    ];
    println!("  $ sudo {}", args.join(" "));
    if opts.dry_run {
        return;
    }
    if !confirm("Refresh the mirrorlist with reflector?", opts.assume_yes, on) {
        println!("  Skipped.");
        return;
    }
    if let Err(e) = spawn("sudo", &["cp", "/etc/pacman.d/mirrorlist", "/etc/pacman.d/mirrorlist.bak"]) {
        warn(&format!("backup failed, not touching the mirrorlist: {e}"), on);
        return;
    }
    if let Err(e) = spawn("sudo", &args) {
        warn(&format!("reflector failed: {e} — the old list is at mirrorlist.bak"), on);
    }
}

// ---------------------------------------------------------------------------
// 3. upgrade
// ---------------------------------------------------------------------------

/// Run (or offer) the full upgrade. Returns false if it did not complete.
fn step_upgrade(opts: &Options, on: bool) -> bool {
    heading("3. Full upgrade", on);
    // yay upgrades repo *and* AUR packages in one transaction and calls sudo
    // itself; plain pacman needs sudo in front. Either way it is -Syu: a bare
    // -Sy would leave the sync db ahead of what is installed.
    //
    // `--answerupgrade None` pre-answers yay's "Packages to exclude" menu with
    // "exclude nothing": excluding is a partial upgrade, and the menu's bare
    // `==>` prompt reads like log output, so it left the routine looking hung.
    let yay = have("yay");
    let (bin, args): (&str, &[&str]) = if yay {
        ("yay", &["-Syu", "--answerupgrade", "None"])
    } else {
        ("sudo", &["pacman", "-Syu"])
    };
    println!("  $ {bin} {}", args.join(" "));
    println!("  (never a bare `-Sy`: a sync without an upgrade is a partial-upgrade trap)");
    if opts.dry_run {
        return true;
    }
    if !confirm("Run the full upgrade now?", opts.assume_yes, on) {
        println!("  Skipped — the system stays as it is.");
        return false;
    }
    print_prompts_ahead(yay, on);
    match spawn(bin, args) {
        Ok(()) => true,
        Err(e) => {
            warn(&format!("upgrade did not complete: {e}"), on);
            false
        }
    }
}

/// Tell the user which questions the upgrade will stop on. yay and pacman
/// prompt with terse lines (`==>`, `[Y/n]`) that are easy to mistake for log
/// output, and an unanswered one looks exactly like a hang.
fn prompts_ahead(yay: bool) -> Vec<&'static str> {
    let mut v = Vec::new();
    if yay {
        v.push("AUR \"Diffs to show?\" / \"Packages to cleanBuild?\" — Enter (or N) skips them");
    }
    v.push("your sudo password");
    v.push("\":: Proceed with installation? [Y/n]\" — Enter confirms");
    v.push("watch the DKMS lines: nvidia must build for the new kernel");
    v
}

fn print_prompts_ahead(yay: bool, on: bool) {
    println!();
    warn("the upgrade waits for input — a line ending in `==>` or `[Y/n]` is a question:", on);
    for p in prompts_ahead(yay) {
        println!("    · {p}");
    }
}

// ---------------------------------------------------------------------------
// 4. package cache
// ---------------------------------------------------------------------------

fn step_cache(opts: &Options, on: bool) {
    heading("4. Package cache", on);
    if !have("paccache") {
        println!("  `paccache` not installed (pacman-contrib); skipping.");
        return;
    }
    println!("  $ sudo paccache -rk2      # keep the 2 newest versions of installed packages");
    println!("  $ sudo paccache -ruk0     # drop cached versions of uninstalled packages");
    if opts.dry_run {
        return;
    }
    // These delete files, so `--yes` does not answer them.
    if opts.assume_yes {
        println!("  --yes does not cover deletions; asking anyway.");
    }
    if !confirm("Trim the package cache? (this deletes cached package files)", false, on) {
        println!("  Skipped — nothing was deleted.");
        return;
    }
    for args in [["paccache", "-rk2"], ["paccache", "-ruk0"]] {
        if let Err(e) = spawn("sudo", &args) {
            warn(&format!("paccache failed: {e}"), on);
            return;
        }
    }
}

// ---------------------------------------------------------------------------
// 5. .pacnew
// ---------------------------------------------------------------------------

/// The `.pacnew` a fresh `pacman-mirrorlist` ships: always all-commented.
const MIRRORLIST_PACNEW: &str = "/etc/pacman.d/mirrorlist.pacnew";

/// Configs that are edited by hand on any working install. Their `.pacnew` is
/// the package default *without* those edits, so overwriting loses them —
/// which is how this machine lost `[multilib]` and every enabled locale.
const HAND_EDITED: &[(&str, &str)] = &[
    ("/etc/pacman.conf", "enabled repos such as [multilib], ParallelDownloads, Color"),
    ("/etc/locale.gen", "the locales you enabled (glibc regenerates only those)"),
    ("/etc/fstab", "every mount, including the root filesystem"),
    ("/etc/crypttab", "your encrypted volumes"),
    ("/etc/sudoers", "your sudo rules (edit only with visudo)"),
    ("/etc/mkinitcpio.conf", "your initramfs HOOKS/MODULES (e.g. nvidia, encrypt)"),
    ("/etc/default/grub", "your kernel command line and GRUB settings"),
    ("/etc/makepkg.conf", "your build flags and MAKEFLAGS"),
    ("/etc/hosts", "your host entries"),
    ("/etc/hostname", "the machine's name"),
    ("/etc/locale.conf", "your LANG setting"),
    ("/etc/vconsole.conf", "your console keymap and font"),
    ("/etc/ssh/sshd_config", "your SSH server settings"),
    ("/etc/passwd", "user accounts"),
    ("/etc/group", "group memberships"),
    ("/etc/shadow", "password hashes"),
    ("/etc/gshadow", "group passwords"),
    ("/etc/shells", "the list of login shells"),
];

/// What to do with one `.pacnew`.
#[derive(Debug, PartialEq)]
pub enum PacnewAction {
    /// The new file is a template with nothing to merge; delete it.
    Discard,
    /// A hand-edited config: show how to diff it, never offer overwrite.
    /// Carries what an overwrite would lose.
    ReviewOnly(&'static str),
    /// Anything else: pacdiff is reasonable, with its keys explained.
    Merge,
}

/// Classify a `.pacnew` path. Pure: decides on the path alone.
pub fn classify_pacnew(pacnew: &str) -> PacnewAction {
    if pacnew == MIRRORLIST_PACNEW {
        return PacnewAction::Discard;
    }
    let live = pacnew.strip_suffix(".pacnew").unwrap_or(pacnew);
    match HAND_EDITED.iter().find(|(path, _)| *path == live) {
        Some((_, loses)) => PacnewAction::ReviewOnly(loses),
        None => PacnewAction::Merge,
    }
}

/// The pacdiff key reminder printed before it is launched.
pub const PACDIFF_KEYS: &str = "pacdiff keys: (V)iew diff · (S)kip · (R)emove the .pacnew · \
     (O)verwrite = REPLACE your file with the package default — only for files you never edited";

fn step_pacnew(opts: &Options, on: bool) {
    heading("5. .pacnew files", on);
    let files = match run("find", &["/etc", "-name", "*.pacnew"]) {
        Ok(out) => {
            let mut v = out.lines().iter().map(|l| l.to_string()).collect::<Vec<String>>();
            v.sort_unstable();
            v
        }
        Err(e) => {
            warn(&format!("could not search /etc: {}", e.describe("find")), on);
            return;
        }
    };
    if files.is_empty() {
        println!("  None pending.");
        return;
    }
    println!("  {} unmerged — classified before anything is offered:", files.len());

    let mut discard: Vec<&str> = Vec::new();
    let mut review: Vec<&str> = Vec::new();
    let mut merge: Vec<&str> = Vec::new();
    for f in &files {
        match classify_pacnew(f) {
            PacnewAction::Discard => {
                println!("    · {f}  [discard] stock template, every server commented out");
                discard.push(f);
            }
            PacnewAction::ReviewOnly(loses) => {
                println!("    · {f}  [review only] overwriting loses {loses}");
                review.push(f);
            }
            PacnewAction::Merge => {
                println!("    · {f}  [merge] package default changed");
                merge.push(f);
            }
        }
    }

    // Discard: the live mirrorlist is reflector's; the template adds nothing.
    for f in &discard {
        println!();
        println!("  {f}: NEVER overwrite the live list with it — pacman would have no servers.");
        println!("  $ sudo rm {f}");
        if opts.dry_run {
            continue;
        }
        if opts.assume_yes {
            println!("  --yes does not cover deletions; asking anyway.");
        }
        if confirm(&format!("Delete {f}?"), false, on) {
            if let Err(e) = spawn("sudo", &["rm", f]) {
                warn(&format!("rm failed: {e}"), on);
            }
        } else {
            println!("  Kept.");
        }
    }

    // Review only: printed, never offered.
    if !review.is_empty() {
        println!();
        warn("hand-edited configs: merge the new lines in by hand, never overwrite", on);
        for f in &review {
            let live = f.strip_suffix(".pacnew").unwrap_or(f);
            println!("  $ diff -u {live} {f}        # see what changed");
            println!("  $ sudo nvim -d {live} {f}   # copy wanted lines into {live}, then: sudo rm {f}");
        }
    }

    if merge.is_empty() {
        return;
    }
    println!();
    // pacdiff walks *every* .pacnew; with a hand-edited one still pending, one
    // wrong key would overwrite it. Offer per-file commands instead.
    if !review.is_empty() || !have("pacdiff") {
        if review.is_empty() {
            println!("  `pacdiff` not installed (pacman-contrib); merge them by hand:");
        } else {
            println!("  pacdiff withheld: it would also offer to overwrite the files above. Merge by hand:");
        }
        for f in &merge {
            let live = f.strip_suffix(".pacnew").unwrap_or(f);
            println!("  $ sudo nvim -d {live} {f}");
        }
        return;
    }
    println!("  $ sudo DIFFPROG=nvim pacdiff");
    println!("  {PACDIFF_KEYS}");
    if opts.dry_run {
        return;
    }
    // pacdiff overwrites live configs under your direction; never automatic.
    if opts.assume_yes {
        println!("  --yes does not cover config merges; asking anyway.");
    }
    if confirm("Review them with pacdiff now?", false, on) {
        if let Err(e) = spawn_with_env("sudo", &["DIFFPROG=nvim", "pacdiff"], on) {
            warn(&format!("pacdiff failed: {e}"), on);
        }
    } else {
        println!("  Skipped — nothing was merged.");
    }
}

/// Read-only, run even in `--dry-run`: is pacman still usable after the
/// `.pacnew` step? Returns false if it is not.
fn sanity_after_pacnew(on: bool) -> bool {
    let checks = [freshness::mirrorlist_servers(), freshness::multilib_repo()];
    println!();
    println!("  pacman still usable?");
    for c in &checks {
        match c.status {
            Status::Ok => println!("  ✔ {}: {}", c.name, c.detail),
            _ => {
                attention(&format!("{}: {}", c.name, c.detail), on);
                if let Some(fix) = &c.fix {
                    println!("  $ {fix}");
                }
            }
        }
    }
    checks.iter().all(|c| c.status == Status::Ok)
}

// ---------------------------------------------------------------------------
// 6. reboot check
// ---------------------------------------------------------------------------

/// Re-run Phase 1's reboot check. Returns true if a reboot is now required.
fn step_reboot(opts: &Options, on: bool) -> bool {
    heading("6. Reboot check", on);
    if opts.dry_run {
        println!("  (dry run: the kernel/nvidia check would run here, after the upgrade.)");
        return false;
    }
    let check: Check = freshness::reboot_required();
    match check.status {
        Status::Ok => {
            println!("  {}", check.detail);
            false
        }
        _ => {
            println!();
            attention("REBOOT REQUIRED", on);
            println!("  {}", check.detail);
            println!(
                "  Until you reboot, no further kernel module can load and Vulkan/NVENC stay \
                 broken."
            );
            println!("  $ systemctl reboot");
            true
        }
    }
}

// ---------------------------------------------------------------------------
// 7. orphans — printed, never removed
// ---------------------------------------------------------------------------

fn step_orphans(on: bool) {
    heading("7. Orphans (review only)", on);
    let check = freshness::orphan_packages();
    println!("  {}", check.detail);
    println!(
        "  This command will never remove a package. Toolchains pulled in as dependencies \
         (go, rust, fnm) appear here."
    );
}

// ---------------------------------------------------------------------------
// output and process helpers
// ---------------------------------------------------------------------------

fn heading(text: &str, on: bool) {
    println!();
    if on {
        use crossterm::style::{style, Color, Stylize};
        println!("{}", style(text.to_string()).with(Color::Cyan).bold());
    } else {
        println!("{text}");
    }
}

fn warn(text: &str, on: bool) {
    if on {
        use crossterm::style::{style, Color, Stylize};
        println!("  {} {text}", style("▲").with(Color::Yellow));
    } else {
        println!("  ▲ {text}");
    }
}

fn attention(text: &str, on: bool) {
    if on {
        use crossterm::style::{style, Color, Stylize};
        println!("  {}", style(format!("✖ {text}")).with(Color::Red).bold());
    } else {
        println!("  ✖ {text}");
    }
}

/// Ask a `y/N` question.
///
/// `assume_yes` answers it without asking — callers pass `false` for any step
/// that deletes or rewrites something. With no terminal attached the answer is
/// always no: a maintenance routine must never proceed on a guess.
fn confirm(prompt: &str, assume_yes: bool, on: bool) -> bool {
    if assume_yes {
        println!("  {prompt} [y/N] y   (--yes)");
        return true;
    }
    if !std::io::stdin().is_terminal() {
        warn(&format!("{prompt} — no terminal to ask on, assuming no"), on);
        return false;
    }
    print!("  {prompt} [y/N] ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    if std::io::stdin().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim().to_lowercase().as_str(), "y" | "yes")
}

/// Run a command with the terminal attached, so the user's own sudo prompt
/// appears and interactive tools (pacman, pacdiff) work normally.
fn spawn(bin: &str, args: &[&str]) -> Result<(), String> {
    println!();
    let status = Command::new(bin)
        .args(args)
        .stdin(Stdio::inherit())
        .status()
        .map_err(|e| format!("could not start `{bin}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{bin}` exited {}", status.code().map(|c| c.to_string()).unwrap_or("by signal".into())))
    }
}

/// Like [`spawn`], but the leading `VAR=value` arguments become environment
/// variables rather than being passed to the program.
///
/// `sudo` itself would reject `DIFFPROG=nvim` as an unknown option, so the
/// assignment is lifted out and `sudo --preserve-env` is used instead.
fn spawn_with_env(bin: &str, args: &[&str], on: bool) -> Result<(), String> {
    let mut envs: Vec<(&str, &str)> = Vec::new();
    let mut rest: Vec<&str> = Vec::new();
    for arg in args {
        match arg.split_once('=') {
            Some((k, v)) if rest.is_empty() && k.chars().all(|c| c.is_ascii_uppercase() || c == '_') => {
                envs.push((k, v))
            }
            _ => rest.push(arg),
        }
    }
    let mut full: Vec<String> = Vec::new();
    if bin == "sudo" && !envs.is_empty() {
        full.push(format!(
            "--preserve-env={}",
            envs.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(",")
        ));
    }
    full.extend(rest.iter().map(|s| s.to_string()));
    let printable: Vec<&str> = full.iter().map(String::as_str).collect();
    if envs.is_empty() {
        return spawn(bin, &printable);
    }
    warn(
        &format!(
            "passing {} through sudo --preserve-env",
            envs.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(",")
        ),
        on,
    );
    println!();
    let mut cmd = Command::new(bin);
    cmd.args(&printable).stdin(Stdio::inherit());
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    let status = cmd.status().map_err(|e| format!("could not start `{bin}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{bin}` exited {}", status.code().map(|c| c.to_string()).unwrap_or("by signal".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doctor::time::{days_from_civil, DAY};

    #[test]
    fn prompts_ahead_mentions_aur_menus_only_with_yay() {
        assert!(prompts_ahead(true).iter().any(|p| p.contains("AUR")));
        assert!(!prompts_ahead(false).iter().any(|p| p.contains("AUR")));
        assert!(prompts_ahead(false).iter().any(|p| p.contains("sudo")));
    }

    #[test]
    fn pacnew_classification() {
        assert_eq!(classify_pacnew("/etc/pacman.d/mirrorlist.pacnew"), PacnewAction::Discard);
        for f in [
            "/etc/pacman.conf.pacnew",
            "/etc/locale.gen.pacnew",
            "/etc/fstab.pacnew",
            "/etc/sudoers.pacnew",
            "/etc/mkinitcpio.conf.pacnew",
            "/etc/default/grub.pacnew",
        ] {
            assert!(matches!(classify_pacnew(f), PacnewAction::ReviewOnly(_)), "{f}");
        }
        match classify_pacnew("/etc/pacman.conf.pacnew") {
            PacnewAction::ReviewOnly(loses) => assert!(loses.contains("multilib")),
            other => panic!("{other:?}"),
        }
        match classify_pacnew("/etc/locale.gen.pacnew") {
            PacnewAction::ReviewOnly(loses) => assert!(loses.contains("locales")),
            other => panic!("{other:?}"),
        }
        // Matching is on the exact path, not a suffix.
        assert_eq!(classify_pacnew("/etc/foo/pacman.conf.pacnew"), PacnewAction::Merge);
        assert_eq!(classify_pacnew("/etc/pacman.d/mirrorlist.bak.pacnew"), PacnewAction::Merge);
        assert_eq!(classify_pacnew("/etc/xdg/reflector/reflector.conf.pacnew"), PacnewAction::Merge);
        assert!(PACDIFF_KEYS.contains("(O)verwrite"));
    }

    /// A trimmed copy of the real feed: two items, HTML-escaped titles, a
    /// `<description>` full of entity-encoded markup, and a self-closing
    /// `<atom:link>` in the channel header.
    const FEED: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0"><channel><title>Arch Linux: Recent news updates</title>
<link>https://archlinux.org/news/</link>
<atom:link href="https://archlinux.org/feeds/news/" rel="self"/>
<item><title>Mkinitcpio &gt;=42 requires manual intervention</title>
<link>https://archlinux.org/news/mkinitcpio-42/</link>
<description>&lt;p&gt;Starting with &lt;code&gt;42-1&lt;/code&gt;&lt;/p&gt;</description>
<pubDate>Tue, 22 Sep 2026 09:09:27 +0000</pubDate></item>
<item><title>Glibc 2.41 &amp; the new linker</title>
<link>https://archlinux.org/news/glibc-241/</link>
<description>&lt;p&gt;Nothing to do.&lt;/p&gt;</description>
<pubDate>Mon, 01 Jun 2026 10:00:00 +0200</pubDate></item>
</channel></rss>"#;

    #[test]
    fn parses_titles_and_dates_from_the_feed() {
        let items = parse_rss(FEED);
        assert_eq!(items.len(), 2);
        // The channel-level <title> is not an item.
        assert_eq!(items[0].title, "Mkinitcpio >=42 requires manual intervention");
        assert_eq!(items[1].title, "Glibc 2.41 & the new linker");
        assert_eq!(items[0].link, "https://archlinux.org/news/mkinitcpio-42/");
        assert_eq!(items[0].date_text, "Tue, 22 Sep 2026 09:09:27 +0000");
        assert_eq!(
            items[0].published,
            Some(days_from_civil(2026, 9, 22) * DAY + 9 * 3600 + 9 * 60 + 27)
        );
        // +0200 is two hours *ahead* of UTC, so UTC is two hours earlier.
        assert_eq!(items[1].published, Some(days_from_civil(2026, 6, 1) * DAY + 8 * 3600));

        assert!(parse_rss("").is_empty());
        assert!(parse_rss("<rss><channel></channel></rss>").is_empty());
    }

    #[test]
    fn parses_rfc822_dates_and_zones() {
        let base = days_from_civil(2026, 9, 22) * DAY + 9 * 3600;
        assert_eq!(parse_rfc822("Tue, 22 Sep 2026 09:00:00 +0000"), Some(base));
        // The day name is optional.
        assert_eq!(parse_rfc822("22 Sep 2026 09:00:00 GMT"), Some(base));
        assert_eq!(parse_rfc822("22 Sep 2026 09:00:00 Z"), Some(base));
        assert_eq!(parse_rfc822("22 Sep 2026 09:00:00 +0200"), Some(base - 2 * 3600));
        assert_eq!(parse_rfc822("22 Sep 2026 09:00:00 -0500"), Some(base + 5 * 3600));
        assert_eq!(parse_rfc822("22 Sep 2026 09:00:00 EST"), Some(base + 5 * 3600));
        // Seconds are optional; a missing zone means UTC.
        assert_eq!(parse_rfc822("22 Sep 2026 09:00"), Some(base));
        // Two-digit years, as RFC 822 allowed.
        assert_eq!(parse_rfc822("22 Sep 26 09:00:00 +0000"), Some(base));

        assert_eq!(parse_rfc822(""), None);
        assert_eq!(parse_rfc822("not a date"), None);
        assert_eq!(parse_rfc822("32 Sep 2026 09:00:00 +0000"), None);
        assert_eq!(parse_rfc822("22 Xxx 2026 09:00:00 +0000"), None);
        assert_eq!(parse_rfc822("22 Sep 2026 25:00:00 +0000"), None);
    }

    #[test]
    fn unescapes_the_entities_the_feed_uses() {
        assert_eq!(unescape_xml("a &amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos;"), "a & b <c> \"d\" 'e'");
        assert_eq!(unescape_xml("&#64;&#x41;"), "@A");
        // An unknown or unterminated entity is kept rather than silently eaten.
        assert_eq!(unescape_xml("&unknown; x"), "&unknown; x");
        assert_eq!(unescape_xml("50% & more"), "50% & more");
        assert_eq!(unescape_xml("plain"), "plain");
    }

    #[test]
    fn only_items_newer_than_the_last_upgrade_count_as_unread() {
        let items = parse_rss(FEED);
        // Last upgrade on 2026-09-17: the 09-22 item is unread, the June one is not.
        let since = days_from_civil(2026, 9, 17) * DAY;
        let unread = unread_since(&items, since);
        assert_eq!(unread.len(), 1);
        assert!(unread[0].title.starts_with("Mkinitcpio"));

        // Upgraded after everything: nothing unread.
        assert!(unread_since(&items, days_from_civil(2026, 10, 1) * DAY).is_empty());
        // Upgraded before everything: all unread.
        assert_eq!(unread_since(&items, 0).len(), 2);

        // An item we cannot date is shown, never hidden.
        let undated = vec![NewsItem {
            title: "Undated".into(),
            published: None,
            date_text: "???".into(),
            link: String::new(),
        }];
        assert_eq!(unread_since(&undated, i64::MAX).len(), 1);
    }
}
