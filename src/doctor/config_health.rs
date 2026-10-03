//! Config-health checks: "is what I wrote actually applied?"
//!
//! Section 2 of the design. Every check in here corresponds to a bug that was
//! live on this machine and produced *no* error message: a keybind pointing at
//! a deleted binary, a font name that silently fell back to FreeMono, pre-v3
//! Nerd Font codepoints rendering as tofu, a 180 Hz panel running at 60, a
//! `kitty/kitty -> kitty` recursive symlink, an installed-but-never-started
//! hypridle, `hyprctl dispatch dpms` that cannot work under a Lua config.
//!
//! Same shape as [`super::freshness`]: a public `fn() -> Check` gathers
//! evidence, pure helpers do the judging so they can be unit-tested against
//! fixtures. Rules, without exception:
//!
//! * **Read-only.** Nothing here writes a file, syncs a database or runs sudo.
//! * **Nothing is launched that could take the session.** No rofi window, no
//!   hyprlock, no greeter, no GUI. `hyprctl` is used only for its read-only
//!   queries (`configerrors`, `monitors -j`) — never `hyprctl dispatch`, which
//!   returns `ok` for garbage and once blanked the screen during a dpms test.
//! * **A missing file or tool degrades to [`Status::Warn`]**, never a panic and
//!   never a silent pass.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::json::{self, Json};
use super::{run, which, Check, CmdError, Status};

// ---------------------------------------------------------------------------
// paths
// ---------------------------------------------------------------------------

/// The dotfiles repo root (`~/dotfiles`), the source of every managed config.
fn dotfiles() -> PathBuf {
    crate::config::dotfiles_dir()
}

/// `$HOME`.
fn home() -> PathBuf {
    crate::config::home()
}

/// Hyprland's Lua config fragments.
fn hypr_conf_dir() -> PathBuf {
    dotfiles().join("config/hypr/hypr-conf")
}

/// waybar's JSON config.
fn waybar_config() -> PathBuf {
    dotfiles().join("config/waybar/config")
}

/// waybar's stylesheet.
fn waybar_style() -> PathBuf {
    dotfiles().join("config/waybar/style.css")
}

/// User-level `.desktop` entries (the ones a launcher offers).
fn desktop_dir() -> PathBuf {
    home().join(".local/share/applications")
}

/// hypridle's config.
fn hypridle_config() -> PathBuf {
    dotfiles().join("config/hypr/hypridle.conf")
}

/// hyprlock's config, and the sample hyprlock ships to validate keys against.
fn hyprlock_config() -> PathBuf {
    dotfiles().join("config/hypr/hyprlock.conf")
}
const HYPRLOCK_SAMPLE: &str = "/usr/share/hypr/hyprlock.conf";

/// Where SDDM records the active theme, and where themes live.
const SDDM_CONF_D: &str = "/etc/sddm.conf.d";
const SDDM_THEMES: &str = "/usr/share/sddm/themes";

// ---------------------------------------------------------------------------
// 1. binaries referenced by configs exist
// ---------------------------------------------------------------------------

/// One command found in a config, with where it came from.
#[derive(Debug, PartialEq)]
pub struct Reference {
    /// Display path of the file it was read from.
    pub file: String,
    /// 1-based line, or 0 when the line could not be located.
    pub line: usize,
    /// The command text as written.
    pub command: String,
}

/// Every binary a config asks the system to run must exist.
///
/// A missing one fails *silently*: Hyprland logs nothing a user will read, and
/// waybar's `on-click` simply does nothing. Two of these were live here — dead
/// `brightnessctl` binds and `SUPER+X` pointing at a deleted AppImage.
pub fn referenced_binaries() -> Check {
    let mut refs: Vec<Reference> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();

    // Hyprland Lua fragments: hl.exec_cmd(...) / hl.dsp.exec_cmd(...).
    match lua_files(&hypr_conf_dir()) {
        Ok(files) if files.is_empty() => {
            unreadable.push(format!("{} has no .lua files", short(&hypr_conf_dir())))
        }
        Ok(files) => {
            for file in files {
                match fs::read_to_string(&file) {
                    Ok(text) => refs.extend(lua_exec_commands(&text, &short(&file))),
                    Err(e) => unreadable.push(format!("{}: {e}", short(&file))),
                }
            }
        }
        Err(e) => unreadable.push(format!("{}: {e}", short(&hypr_conf_dir()))),
    }

    // waybar: on-click / on-click-right / custom-module exec.
    let waybar = waybar_config();
    match fs::read_to_string(&waybar) {
        Ok(text) => match json::parse(&text) {
            Ok(doc) => refs.extend(waybar_commands(&doc, &text, &short(&waybar))),
            // The parse check reports the syntax error itself; here we only
            // note that we could not look inside.
            Err(e) => unreadable.push(format!("{}: not valid JSON ({e})", short(&waybar))),
        },
        Err(e) => unreadable.push(format!("{}: {e}", short(&waybar))),
    }

    // .desktop entries.
    match desktop_files(&desktop_dir()) {
        Ok(files) => {
            for file in files {
                match fs::read_to_string(&file) {
                    Ok(text) => refs.extend(desktop_exec_commands(&text, &short(&file))),
                    Err(e) => unreadable.push(format!("{}: {e}", short(&file))),
                }
            }
        }
        Err(e) => unreadable.push(format!("{}: {e}", short(&desktop_dir()))),
    }

    judge_referenced_binaries(&refs, &unreadable, &|bin| resolve_binary(bin).is_some())
}

/// Classify each reference with an injected "does this resolve?" predicate.
pub fn judge_referenced_binaries(
    refs: &[Reference],
    unreadable: &[String],
    resolves: &dyn Fn(&str) -> bool,
) -> Check {
    let name = "referenced binaries";
    let mut missing: Vec<String> = Vec::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    let mut checked = 0usize;

    for r in refs {
        for bin in command_binaries(&r.command) {
            checked += 1;
            if resolves(&bin) {
                continue;
            }
            // One line may name the same binary twice (`grim … | grim`).
            if !seen.insert((r.file.clone(), bin.clone())) {
                continue;
            }
            missing.push(format!("`{bin}` ({}:{})", r.file, r.line));
        }
    }

    let scanned = format!("{} commands in {} refs", checked, refs.len());
    if missing.is_empty() {
        // A file we could not read is reported as unknown, never as healthy.
        return if unreadable.is_empty() {
            Check::ok(name, format!("all referenced binaries resolve ({scanned})"))
        } else {
            Check::warn(
                name,
                format!("{scanned} resolve, but could not read: {}", unreadable.join("; ")),
            )
        };
    }

    let mut detail = format!(
        "{} missing — these binds/clicks do nothing and say nothing: {}",
        missing.len(),
        missing.join(", ")
    );
    if !unreadable.is_empty() {
        detail.push_str(&format!(" · also unreadable: {}", unreadable.join("; ")));
    }
    Check::problem(name, detail)
}

/// `.lua` files in a directory, sorted for a stable report.
fn lua_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    files_with_extension(dir, "lua")
}

/// `.desktop` files in a directory, sorted.
fn desktop_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    files_with_extension(dir, "desktop")
}

fn files_with_extension(dir: &Path, ext: &str) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut out: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some(ext))
        .filter(|p| p.is_file())
        .collect();
    out.sort();
    Ok(out)
}

/// Extract the commands from every `exec_cmd(...)` call in a Lua config.
///
/// The config is Lua, so the argument is an expression rather than a literal:
/// `exec_cmd(terminal)`, `exec_cmd(home .. "/scripts/x.sh")`. Rather than
/// embed a Lua interpreter we resolve the two forms the configs actually use —
/// a `local NAME = "…"` binding and `..` concatenation — and skip anything
/// else. Lua line comments (`--`) are ignored: `layout.lua` documents the
/// hyprctl form in a comment, and a commented example is not a live reference.
pub fn lua_exec_commands(text: &str, file: &str) -> Vec<Reference> {
    let locals = lua_locals(text);
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = strip_lua_comment(raw);
        let mut from = 0;
        while let Some(rel) = line[from..].find("exec_cmd(") {
            let open = from + rel + "exec_cmd(".len();
            let Some(arg) = balanced_arg(line, open) else { break };
            from = open + arg.len();
            if let Some(cmd) = lua_eval_string(arg, &locals) {
                if !cmd.trim().is_empty() {
                    out.push(Reference { file: file.to_string(), line: i + 1, command: cmd });
                }
            }
        }
    }
    out
}

/// Drop a Lua line comment, respecting quoted strings so a `--` inside a
/// command (`wpctl … 5%-`-style flags, `--user`) is kept.
pub fn strip_lua_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'-' && bytes.get(i + 1) == Some(&b'-') {
                    return &line[..i];
                }
            }
        }
        i += 1;
    }
    line
}

/// `local NAME = "value"` bindings, plus `home = os.getenv("HOME")`.
fn lua_locals(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let home = home().to_string_lossy().to_string();
    for raw in text.lines() {
        let line = strip_lua_comment(raw).trim();
        let Some(rest) = line.strip_prefix("local ") else { continue };
        let Some((lhs, rhs)) = rest.split_once('=') else { continue };
        let name = lhs.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        let rhs = rhs.trim();
        if rhs.starts_with("os.getenv(") {
            // The only getenv in these configs is HOME.
            out.insert(name.to_string(), home.clone());
            continue;
        }
        if let Some(value) = lua_eval_string(rhs, &out) {
            out.insert(name.to_string(), value);
        }
    }
    out
}

/// Evaluate a Lua string expression: quoted literals and `..` concatenation of
/// literals and already-known locals. `None` if any term is something else.
pub fn lua_eval_string(expr: &str, locals: &BTreeMap<String, String>) -> Option<String> {
    let mut out = String::new();
    for term in split_concat(expr) {
        let t = term.trim();
        if t.is_empty() {
            return None;
        }
        let first = t.as_bytes()[0];
        if first == b'"' || first == b'\'' {
            out.push_str(&unquote_lua(t)?);
        } else if let Some(value) = locals.get(t) {
            out.push_str(value);
        } else {
            // A table field, a function call, a number: not a command we can
            // judge, so the whole reference is skipped rather than guessed at.
            return None;
        }
    }
    Some(out)
}

/// Split on `..` outside quotes.
fn split_concat(expr: &str) -> Vec<&str> {
    let bytes = expr.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => {
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                } else if b == b'.' && bytes.get(i + 1) == Some(&b'.') {
                    parts.push(&expr[start..i]);
                    i += 2;
                    start = i;
                    continue;
                }
            }
        }
        i += 1;
    }
    parts.push(&expr[start..]);
    parts
}

/// Strip the surrounding quotes from a Lua literal and undo its escapes.
fn unquote_lua(lit: &str) -> Option<String> {
    let q = lit.as_bytes().first().copied()?;
    if q != b'"' && q != b'\'' {
        return None;
    }
    let body = lit.strip_prefix(q as char)?.strip_suffix(q as char)?;
    let mut out = String::new();
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => return None,
        }
    }
    Some(out)
}

/// The text of a call argument starting at `open`, up to the matching `)`.
///
/// Quote-aware, so a `)` inside a command string does not end the argument.
/// Returns `None` if the call is unbalanced on this line (a wrapped call), in
/// which case the reference is skipped rather than truncated.
fn balanced_arg(line: &str, open: usize) -> Option<&str> {
    let bytes = line.as_bytes();
    let mut depth = 1i32;
    let mut quote: Option<u8> = None;
    let mut i = open;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
            }
            None => match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&line[open..i]);
                    }
                }
                _ => {}
            },
        }
        i += 1;
    }
    None
}

/// waybar click handlers and custom-module `exec` commands.
///
/// The tree is walked rather than grepped for one specific reason: a `clock`
/// module's `"actions"` block also uses the key `on-click`, but its value is a
/// *module action* (`shift_up`), not a shell command. Grepping reports
/// `shift_up` as a missing binary; walking skips the `actions` subtree.
pub fn waybar_commands(doc: &Json, raw: &str, file: &str) -> Vec<Reference> {
    const CLICK_KEYS: &[&str] = &[
        "on-click",
        "on-click-right",
        "on-click-middle",
        "on-click-forward",
        "on-click-backward",
        "on-scroll-up",
        "on-scroll-down",
        "on-update",
    ];
    let mut out = Vec::new();
    walk_waybar(doc, false, &mut |key, value| {
        let interesting = CLICK_KEYS.contains(&key) || key == "exec";
        if !interesting {
            return;
        }
        if let Some(cmd) = value.as_str() {
            if cmd.trim().is_empty() {
                return;
            }
            out.push(Reference {
                file: file.to_string(),
                line: line_of(raw, cmd),
                command: cmd.to_string(),
            });
        }
    });
    out
}

/// Visit every `(key, value)` pair, skipping `actions` subtrees.
fn walk_waybar(value: &Json, in_actions: bool, visit: &mut impl FnMut(&str, &Json)) {
    match value {
        Json::Obj(members) => {
            for (key, child) in members {
                if key == "actions" {
                    continue;
                }
                if !in_actions {
                    visit(key, child);
                }
                walk_waybar(child, in_actions, visit);
            }
        }
        Json::Arr(items) => {
            for item in items {
                walk_waybar(item, in_actions, visit);
            }
        }
        _ => {}
    }
}

/// 1-based line of the first occurrence of `needle`, or 0.
pub fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|l| l.contains(needle))
        .map(|i| i + 1)
        .unwrap_or(0)
}

/// `Exec=` lines of a `.desktop` entry, with field codes removed.
pub fn desktop_exec_commands(text: &str, file: &str) -> Vec<Reference> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("Exec=") else { continue };
        let cmd = strip_field_codes(rest);
        if cmd.trim().is_empty() {
            continue;
        }
        out.push(Reference { file: file.to_string(), line: i + 1, command: cmd });
    }
    out
}

/// Remove the `%f %F %u %U %i %c %k %d %D %n %N %v %m` field codes the desktop
/// spec substitutes at launch (`%%` is a literal percent).
pub fn strip_field_codes(exec: &str) -> String {
    let mut out = String::with_capacity(exec.len());
    let mut chars = exec.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('%') => {
                out.push('%');
                chars.next();
            }
            Some(code) if "fFuUicdDnNvmk".contains(*code) => {
                chars.next();
            }
            _ => out.push('%'),
        }
    }
    out.trim().to_string()
}

/// Every binary a shell command line would execute, in order.
///
/// Handles what these configs actually contain:
///
/// * pipelines and lists — `grim … | wl-copy`, `mkdir -p … && grim …`;
/// * environment prefixes — `GDK_BACKEND=x11 dbeaver` runs `dbeaver`;
/// * `sh -c '…'` wrappers — the interesting binary is *inside* the string, so
///   the inner command is parsed instead of reporting that `sh` exists;
/// * `pidof hyprlock || hyprlock`, hypridle's idiom.
///
/// A word containing a shell substitution (`$(slurp)`, `$VAR`) is skipped: its
/// value is not knowable statically, and guessing would produce false alarms.
pub fn command_binaries(command: &str) -> Vec<String> {
    let mut out = Vec::new();
    for segment in split_shell_segments(command) {
        let words = shell_words(segment);
        let mut i = 0;
        // Environment assignments precede the command name.
        while i < words.len() && is_env_assignment(&words[i]) {
            i += 1;
        }
        let Some(head) = words.get(i) else { continue };
        if head.contains('$') || head.contains('`') {
            continue;
        }
        // `sh -c '<inner>'`: check the inner command, which is the real one.
        let shell = matches!(basename(head), "sh" | "bash" | "zsh" | "dash");
        if shell {
            if let Some(inner) = words[i + 1..]
                .iter()
                .position(|w| w == "-c")
                .and_then(|p| words.get(i + 1 + p + 1))
            {
                out.extend(command_binaries(inner));
                continue;
            }
        }
        out.push(head.clone());
    }
    out
}

/// Whether a word is a `VAR=value` prefix rather than a command name.
fn is_env_assignment(word: &str) -> bool {
    match word.split_once('=') {
        Some((name, _)) => {
            !name.is_empty()
                && !name.contains('/')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        }
        None => false,
    }
}

/// Split a command line on `|`, `||`, `&&`, `;` and `&`, outside quotes and
/// `$( )`.
fn split_shell_segments(command: &str) -> Vec<&str> {
    let bytes = command.as_bytes();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote: Option<u8> = None;
    let mut subst = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(q) => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
            }
            None => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                    i += 1;
                } else if b == b'$' && bytes.get(i + 1) == Some(&b'(') {
                    subst += 1;
                    i += 2;
                } else if b == b')' && subst > 0 {
                    subst -= 1;
                    i += 1;
                } else if subst > 0 {
                    i += 1;
                } else if b == b'|' || b == b'&' || b == b';' {
                    parts.push(&command[start..i]);
                    // Consume a doubled operator as one separator.
                    i += if bytes.get(i + 1) == Some(&b) { 2 } else { 1 };
                    start = i;
                } else {
                    i += 1;
                }
            }
        }
    }
    parts.push(&command[start..]);
    parts.into_iter().map(str::trim).filter(|s| !s.is_empty()).collect()
}

/// Split a segment into words, removing one level of quoting.
pub fn shell_words(segment: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut has_word = false;
    let mut quote: Option<char> = None;
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == '\\' && q == '"' {
                    if let Some(next) = chars.next() {
                        word.push(next);
                    }
                } else if c == q {
                    quote = None;
                } else {
                    word.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has_word = true;
                }
                '\\' => {
                    if let Some(next) = chars.next() {
                        word.push(next);
                        has_word = true;
                    }
                }
                c if c.is_whitespace() => {
                    if has_word {
                        out.push(std::mem::take(&mut word));
                        has_word = false;
                    }
                }
                c => {
                    word.push(c);
                    has_word = true;
                }
            },
        }
    }
    if has_word {
        out.push(word);
    }
    out
}

/// Last path component of a command word.
fn basename(word: &str) -> &str {
    word.rsplit('/').next().unwrap_or(word)
}

/// Resolve a command word to an executable on disk.
///
/// Absolute paths and `~/…` are checked directly; a bare name goes through
/// `PATH`. Shell builtins that have no binary on a minimal system would show up
/// as missing, so the handful these configs use are accepted by name.
pub fn resolve_binary(word: &str) -> Option<PathBuf> {
    const BUILTINS: &[&str] = &["true", "false", "cd", "exec", "exit", "echo", "test", ":"];
    if BUILTINS.contains(&word) {
        return Some(PathBuf::from(word));
    }
    let expanded: PathBuf = if let Some(rest) = word.strip_prefix("~/") {
        home().join(rest)
    } else if word == "~" {
        home()
    } else {
        return which(word);
    };
    super::is_executable_file(&expanded).then_some(expanded)
}

// ---------------------------------------------------------------------------
// 2. fonts requested vs installed
// ---------------------------------------------------------------------------

/// A font name a config asks for, and where.
#[derive(Debug, PartialEq)]
pub struct FontRequest {
    /// Display path of the config.
    pub file: String,
    /// The family name, with any trailing size removed.
    pub family: String,
}

/// Every font a config names must be the font fontconfig actually returns.
///
/// fontconfig never fails: ask for a family that is not installed and it hands
/// back its best guess, so the only symptom is "the bar looks slightly wrong".
/// Four families were silently falling back on this machine.
pub fn fonts_resolve() -> Check {
    let name = "fonts resolve";
    let mut requests: Vec<FontRequest> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();

    let mut collect = |path: PathBuf, extract: fn(&str) -> Vec<String>| match fs::read_to_string(
        &path,
    ) {
        Ok(text) => {
            let file = short(&path);
            requests.extend(
                extract(&text).into_iter().map(|family| FontRequest { file: file.clone(), family }),
            );
        }
        Err(e) => unreadable.push(format!("{}: {e}", short(&path))),
    };

    collect(waybar_style(), css_font_families);
    collect(dotfiles().join("config/kitty/kitty.conf"), kitty_font_families);
    collect(home().join(".config/dunst/dunstrc"), dunst_font_families);
    collect(hyprlock_config(), hyprlang_font_families);
    collect(home().join(".config/gtk-3.0/settings.ini"), gtk_font_families);
    match sddm_theme_conf() {
        Ok(path) => collect(path, sddm_font_families),
        Err(e) => unreadable.push(format!("SDDM theme: {e}")),
    }

    if !super::have("fc-match") {
        return Check::warn(
            name,
            format!("`fc-match` not installed; {} requested families unchecked", requests.len()),
        )
        .fix("sudo pacman -S --needed fontconfig");
    }

    // De-duplicate the family lookups: several configs ask for the same font.
    let mut resolved: BTreeMap<String, Option<String>> = BTreeMap::new();
    for r in &requests {
        resolved.entry(r.family.clone()).or_insert_with(|| fc_match_family(&r.family));
    }
    judge_fonts(&requests, &resolved, &unreadable)
}

/// Compare each requested family with what fontconfig returns.
pub fn judge_fonts(
    requests: &[FontRequest],
    resolved: &BTreeMap<String, Option<String>>,
    unreadable: &[String],
) -> Check {
    let name = "fonts resolve";
    let mut fallbacks: Vec<String> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for r in requests {
        if !seen.insert(format!("{}|{}", r.file, r.family)) {
            continue;
        }
        match resolved.get(&r.family) {
            Some(Some(got)) if family_matches(&r.family, got) => {}
            Some(Some(got)) => {
                fallbacks.push(format!("{} → falls back to {} ({})", r.family, got, r.file))
            }
            Some(None) | None => unknown.push(format!("{} ({})", r.family, r.file)),
        }
    }

    let mut notes = Vec::new();
    if !unknown.is_empty() {
        notes.push(format!("fc-match gave no answer for: {}", unknown.join(", ")));
    }
    if !unreadable.is_empty() {
        notes.push(format!("could not read: {}", unreadable.join("; ")));
    }
    let suffix = if notes.is_empty() { String::new() } else { format!(" · {}", notes.join(" · ")) };

    if fallbacks.is_empty() {
        let detail = format!("{} font request(s) all resolve to themselves{suffix}", seen.len());
        if notes.is_empty() {
            Check::ok(name, detail)
        } else {
            Check::warn(name, detail)
        }
    } else {
        Check::warn(
            name,
            format!(
                "{} silently substituted (fontconfig never errors, it just picks something \
                 else): {}{suffix}",
                fallbacks.len(),
                fallbacks.join(", ")
            ),
        )
        .fix("fc-list | grep -i '<family>'")
    }
}

/// `fc-match "<family>" family`, or `None` if it could not be asked.
fn fc_match_family(family: &str) -> Option<String> {
    let out = run("fc-match", &[family, "family"]).ok()?;
    let line = out.stdout.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_string())
}

/// Whether fc-match's answer is the family that was asked for.
///
/// fc-match prints every alias of the match, comma-separated
/// (`JetBrainsMono Nerd Font,JetBrainsMono NF`), so any one of them counts.
/// Comparison ignores case and surrounding space, because config files and
/// font metadata disagree about both.
pub fn family_matches(requested: &str, matched: &str) -> bool {
    let want = requested.trim().to_lowercase();
    matched.split(',').any(|alias| alias.trim().to_lowercase() == want)
}

/// Split a trailing point size off a font value: `Cantarell 11` → `Cantarell`.
///
/// Pango-style values (dunst, GTK) append the size to the family; passing the
/// whole string to fc-match makes it match nothing and silently return
/// FreeSans, which looks exactly like a missing font.
pub fn split_font_size(value: &str) -> String {
    let v = value.trim().trim_matches('"').trim_matches('\'').trim();
    let mut words: Vec<&str> = v.split_whitespace().collect();
    while words.len() > 1 {
        let last = words[words.len() - 1];
        let numeric = !last.is_empty()
            && last.chars().all(|c| c.is_ascii_digit() || c == '.')
            && last.chars().any(|c| c.is_ascii_digit());
        // Pango style words are not part of the family name either.
        let style = matches!(
            last.to_lowercase().as_str(),
            "bold" | "italic" | "oblique" | "light" | "medium" | "regular" | "semibold" | "condensed"
        );
        if numeric || style {
            words.pop();
        } else {
            break;
        }
    }
    words.join(" ")
}

/// `font-family:` declarations in a CSS file, one entry per family listed.
pub fn css_font_families(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in css.lines() {
        let line = raw.split("/*").next().unwrap_or(raw);
        let Some(rest) = line.split_once("font-family") else { continue };
        let Some(value) = rest.1.trim_start().strip_prefix(':') else { continue };
        let value = value.split(';').next().unwrap_or(value);
        for family in value.split(',') {
            let family = split_font_size(family);
            if !family.is_empty() && !is_generic_family(&family) {
                out.push(family);
            }
        }
    }
    dedup(out)
}

/// A CSS/pango generic family is a request for *whatever fits*, so a
/// substitution is not a bug.
fn is_generic_family(family: &str) -> bool {
    matches!(
        family.to_lowercase().as_str(),
        "monospace" | "sans-serif" | "serif" | "sans" | "cursive" | "fantasy" | "system-ui"
    )
}

/// kitty's `font_family` / `bold_font` / `italic_font` / `bold_italic_font`.
///
/// `auto` means "derive it from the main family", so it is not a request.
pub fn kitty_font_families(conf: &str) -> Vec<String> {
    const KEYS: &[&str] = &["font_family", "bold_font", "italic_font", "bold_italic_font"];
    let mut out = Vec::new();
    for raw in conf.lines() {
        let line = raw.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once(char::is_whitespace) else { continue };
        if !KEYS.contains(&key) {
            continue;
        }
        let family = split_font_size(value);
        if family.is_empty() || family.eq_ignore_ascii_case("auto") {
            continue;
        }
        out.push(family);
    }
    dedup(out)
}

/// dunst's `font = <pango description>`.
pub fn dunst_font_families(conf: &str) -> Vec<String> {
    ini_values(conf, "font")
}

/// GTK 3's `gtk-font-name = <pango description>`.
pub fn gtk_font_families(conf: &str) -> Vec<String> {
    ini_values(conf, "gtk-font-name")
}

/// An SDDM theme's `Font=`.
pub fn sddm_font_families(conf: &str) -> Vec<String> {
    ini_values(conf, "Font")
}

/// `key = value` lines of an ini-ish file, skipping comments.
fn ini_values(conf: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in conf.lines() {
        let line = raw.trim();
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((k, value)) = line.split_once('=') else { continue };
        if k.trim() != key {
            continue;
        }
        let family = split_font_size(value);
        if !family.is_empty() && !is_generic_family(&family) {
            out.push(family);
        }
    }
    dedup(out)
}

/// hyprlang `font_family = <name>` values (hyprlock, and anything like it).
///
/// A value of `$var` is a hyprlang variable, not a family name, so it is
/// skipped rather than reported as a missing font.
pub fn hyprlang_font_families(conf: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in conf.lines() {
        // In hyprlang '#' opens a comment and '##' is a literal '#'.
        let line = strip_hyprlang_comment(raw);
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        if key.trim() != "font_family" {
            continue;
        }
        let family = split_font_size(value);
        if family.is_empty() || family.starts_with('$') {
            continue;
        }
        out.push(family);
    }
    dedup(out)
}

/// Drop a hyprlang comment, keeping an escaped `##`.
pub fn strip_hyprlang_comment(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '#' {
            out.push(c);
            continue;
        }
        if chars.peek() == Some(&'#') {
            chars.next();
            out.push('#');
            continue;
        }
        break;
    }
    out
}

/// Path to the active SDDM theme's `theme.conf`.
fn sddm_theme_conf() -> Result<PathBuf, String> {
    let theme = sddm_current_theme()?;
    let path = Path::new(SDDM_THEMES).join(&theme).join("theme.conf");
    if path.is_file() {
        Ok(path)
    } else {
        Err(format!("{} has no theme.conf", path.display()))
    }
}

/// The theme named by `[Theme] Current=` under `/etc/sddm.conf.d`.
fn sddm_current_theme() -> Result<String, String> {
    let mut files: Vec<PathBuf> = match fs::read_dir(SDDM_CONF_D) {
        Ok(entries) => entries.filter_map(Result::ok).map(|e| e.path()).collect(),
        Err(e) => return Err(format!("cannot read {SDDM_CONF_D}: {e}")),
    };
    files.sort();
    // Later files win, matching SDDM's own drop-in precedence.
    let mut current: Option<String> = None;
    for file in files {
        if let Ok(text) = fs::read_to_string(&file) {
            if let Some(theme) = ini_values(&text, "Current").into_iter().next() {
                current = Some(theme);
            }
        }
    }
    current.ok_or_else(|| format!("no `[Theme] Current=` in {SDDM_CONF_D}"))
}

/// Keep insertion order, drop repeats.
fn dedup(values: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    values.into_iter().filter(|v| seen.insert(v.clone())).collect()
}

// ---------------------------------------------------------------------------
// 3. nerd font glyphs exist
// ---------------------------------------------------------------------------

/// The Nerd Font family the bar and terminal are built around.
const PRIMARY_NERD_FONT: &str = "JetBrainsMono Nerd Font";
/// The file that family is expected to resolve to.
const PRIMARY_NERD_FILE: &str = "JetBrainsMonoNerdFont-Regular.ttf";

/// Every glyph a config asks for must exist in the font that renders it.
///
/// Nerd Fonts v3 moved most of its icons, so a config written against v2 asks
/// for codepoints the installed font no longer has. Nothing reports this: the
/// glyph renders as a box, or — worse — as whatever unrelated symbol now sits
/// at that codepoint. The bar still "works".
pub fn nerd_font_glyphs() -> Check {
    let name = "nerd font glyphs";

    let mut wanted: BTreeSet<u32> = BTreeSet::new();
    let mut sources: Vec<String> = Vec::new();
    let mut unread: Vec<String> = Vec::new();

    let waybar = waybar_config();
    match fs::read_to_string(&waybar) {
        Ok(text) => {
            let found = match json::parse(&text) {
                Ok(doc) => waybar_glyph_codepoints(&doc),
                // Fall back to a raw scan so a syntax error does not also hide
                // the glyph problem; the parse check reports the syntax itself.
                Err(_) => pua_codepoints(&text),
            };
            if !found.is_empty() {
                sources.push(format!("{} ({} glyphs)", short(&waybar), found.len()));
            }
            wanted.extend(found);
        }
        Err(e) => unread.push(format!("{}: {e}", short(&waybar))),
    }

    // Stylesheets can carry glyphs too (pseudo-element `content:`).
    for path in [waybar_style(), hyprlock_config()] {
        match fs::read_to_string(&path) {
            Ok(text) => {
                let found = pua_codepoints(&text);
                if !found.is_empty() {
                    sources.push(format!("{} ({} glyphs)", short(&path), found.len()));
                }
                wanted.extend(found);
            }
            Err(e) => unread.push(format!("{}: {e}", short(&path))),
        }
    }

    if wanted.is_empty() {
        return if unread.is_empty() {
            Check::ok(name, "no private-use glyphs referenced")
        } else {
            Check::warn(name, format!("could not read: {}", unread.join("; ")))
        };
    }

    if !super::have("fc-match") || !super::have("fc-query") {
        return missing_tool(name, "fc-query", "glyph coverage unchecked")
            .fix("sudo pacman -S --needed fontconfig");
    }

    // The declared font chain: the primary family plus the CSS fallbacks, so a
    // glyph only counts as missing when *nothing* in the chain has it.
    let mut chain: Vec<String> = vec![PRIMARY_NERD_FONT.to_string()];
    if let Ok(css) = fs::read_to_string(waybar_style()) {
        for family in css_font_families(&css) {
            if !chain.iter().any(|f| f.eq_ignore_ascii_case(&family)) {
                chain.push(family);
            }
        }
    }

    let mut charsets: Vec<(String, PathBuf, Vec<(u32, u32)>)> = Vec::new();
    let mut font_notes: Vec<String> = Vec::new();
    for family in &chain {
        match font_charset(family) {
            Ok((file, ranges)) => charsets.push((family.clone(), file, ranges)),
            Err(e) => font_notes.push(format!("{family}: {e}")),
        }
    }
    if charsets.is_empty() {
        return Check::warn(
            name,
            format!("no font charset could be read ({})", font_notes.join("; ")),
        );
    }

    // The primary family must actually be the expected file, not a fallback.
    if let Some((_, file, _)) = charsets.first() {
        let got = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if got != PRIMARY_NERD_FILE {
            font_notes.push(format!(
                "{PRIMARY_NERD_FONT} resolves to {got}, not {PRIMARY_NERD_FILE}"
            ));
        }
    }

    judge_glyphs(&wanted, &charsets, &sources, &font_notes, &unread)
}

/// Compare the requested codepoints against the font chain's charsets.
pub fn judge_glyphs(
    wanted: &BTreeSet<u32>,
    charsets: &[(String, PathBuf, Vec<(u32, u32)>)],
    sources: &[String],
    font_notes: &[String],
    unread: &[String],
) -> Check {
    let name = "nerd font glyphs";
    let covers = |ranges: &[(u32, u32)], cp: u32| ranges.iter().any(|(lo, hi)| cp >= *lo && cp <= *hi);

    let mut absent: Vec<u32> = Vec::new();
    let mut fallback_only: Vec<(u32, String)> = Vec::new();
    for &cp in wanted {
        match charsets.iter().position(|(_, _, ranges)| covers(ranges, cp)) {
            None => absent.push(cp),
            Some(0) => {}
            Some(i) => fallback_only.push((cp, charsets[i].0.clone())),
        }
    }

    let scanned = if sources.is_empty() { "no sources".to_string() } else { sources.join(", ") };
    let mut notes: Vec<String> = Vec::new();
    if !fallback_only.is_empty() {
        let shown: Vec<String> =
            fallback_only.iter().map(|(cp, f)| format!("{} via {f}", fmt_codepoint(*cp))).collect();
        notes.push(format!("{} covered only by a fallback: {}", shown.len(), shown.join(", ")));
    }
    notes.extend(font_notes.iter().cloned());
    if !unread.is_empty() {
        notes.push(format!("could not read: {}", unread.join("; ")));
    }
    let suffix = if notes.is_empty() { String::new() } else { format!(" · {}", notes.join(" · ")) };

    if !absent.is_empty() {
        let shown: Vec<String> = absent.iter().map(|cp| fmt_codepoint(*cp)).collect();
        return Check::warn(
            name,
            format!(
                "{} codepoint(s) in no font of the chain ({}) — these render as tofu or as an \
                 unrelated symbol: {}{suffix}",
                absent.len(),
                charsets.iter().map(|(f, _, _)| f.as_str()).collect::<Vec<_>>().join(" → "),
                shown.join(", ")
            ),
        )
        .fix("check the glyph at https://www.nerdfonts.com/cheat-sheet (v3 moved most icons)");
    }

    // A fallback-covered glyph still renders, so it is only a note. An
    // unexpected font file or an unreadable config means the answer is partly
    // unknown, which is a Warn rather than a pass.
    let detail = format!("all {} glyph(s) present ({scanned}){suffix}", wanted.len());
    if font_notes.is_empty() && unread.is_empty() {
        Check::ok(name, detail)
    } else {
        Check::warn(name, detail)
    }
}

/// `U+F0150`, with at least four digits.
pub fn fmt_codepoint(cp: u32) -> String {
    format!("U+{cp:04X}")
}

/// Whether a codepoint lies in a private-use area, where icon fonts live.
///
/// Plane 0's PUA (U+E000–F8FF) holds the classic Nerd Font range; the
/// supplementary PUA-A (U+F0000–FFFFD) holds the Material Design icons v3
/// moved into. Supplementary PUA-B is not used by any of these fonts.
pub fn is_private_use(cp: u32) -> bool {
    (0xE000..=0xF8FF).contains(&cp) || (0xF_0000..=0xF_FFFD).contains(&cp)
}

/// Every private-use codepoint in a block of text.
pub fn pua_codepoints(text: &str) -> BTreeSet<u32> {
    text.chars().map(|c| c as u32).filter(|cp| is_private_use(*cp)).collect()
}

/// Private-use codepoints in a waybar config's `format*` strings and
/// `format-icons`.
///
/// Only the display strings are scanned: a glyph in a module name or a command
/// would not be rendered by the bar, so it is not a glyph problem.
pub fn waybar_glyph_codepoints(doc: &Json) -> BTreeSet<u32> {
    let mut out = BTreeSet::new();
    collect_glyphs(doc, false, &mut out);
    out
}

/// Walk the tree, collecting from anything under a `format…` key.
fn collect_glyphs(value: &Json, inside_format: bool, out: &mut BTreeSet<u32>) {
    match value {
        Json::Str(s) => {
            if inside_format {
                out.extend(pua_codepoints(s));
            }
        }
        Json::Arr(items) => {
            for item in items {
                collect_glyphs(item, inside_format, out);
            }
        }
        Json::Obj(members) => {
            for (key, child) in members {
                let is_format = key == "format" || key.starts_with("format-");
                collect_glyphs(child, inside_format || is_format, out);
            }
        }
        _ => {}
    }
}

/// The file and codepoint ranges of the font a family resolves to.
fn font_charset(family: &str) -> Result<(PathBuf, Vec<(u32, u32)>), String> {
    let out = run("fc-match", &["--format=%{file}", family])
        .map_err(|e| e.describe("fc-match"))?;
    let file = out.stdout.trim();
    if file.is_empty() {
        return Err("fc-match returned no file".to_string());
    }
    let query = run("fc-query", &["--format=%{charset}\\n", file])
        .map_err(|e| e.describe("fc-query"))?;
    if !query.success() && query.stdout.is_empty() {
        return Err(format!("fc-query failed on {file}: {}", query.stderr));
    }
    let ranges = parse_charset(&query.stdout);
    if ranges.is_empty() {
        return Err(format!("empty charset for {file}"));
    }
    Ok((PathBuf::from(file), ranges))
}

/// Parse fontconfig's charset syntax: space-separated hex singles and
/// `lo-hi` ranges (`20-7e a0-131 192 f0150-f0157`).
pub fn parse_charset(text: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for token in text.split_whitespace() {
        let hex = |s: &str| u32::from_str_radix(s, 16).ok();
        // Split on the *last* '-' so a leading one (never produced, but cheap
        // to be safe about) cannot create an empty low bound.
        match token.split_once('-') {
            Some((lo, hi)) => {
                if let (Some(lo), Some(hi)) = (hex(lo), hex(hi)) {
                    if lo <= hi {
                        out.push((lo, hi));
                    }
                }
            }
            None => {
                if let Some(cp) = hex(token) {
                    out.push((cp, cp));
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 4. hyprland config errors
// ---------------------------------------------------------------------------

/// `hyprctl configerrors` must be empty.
///
/// A read-only query. `hyprctl dispatch` is never used anywhere in the doctor:
/// it answers `ok` even for a command it did not understand, and a dpms probe
/// once blanked the screen.
pub fn hyprland_config_errors() -> Check {
    let name = "hyprland config errors";
    match run("hyprctl", &["configerrors"]) {
        Err(CmdError::Missing) => missing_tool(name, "hyprctl", "Hyprland config unchecked"),
        Err(e) => Check::warn(name, e.describe("hyprctl")),
        Ok(out) => {
            if !out.success() && out.stdout.is_empty() {
                let why = if out.stderr.is_empty() {
                    "no reply (is Hyprland running?)".to_string()
                } else {
                    out.stderr.clone()
                };
                return Check::warn(name, format!("hyprctl: {why}"));
            }
            judge_config_errors(&out.stdout)
        }
    }
}

/// Any line of output is a config error Hyprland is already living with.
pub fn judge_config_errors(stdout: &str) -> Check {
    let name = "hyprland config errors";
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && *l != "ok" && !l.eq_ignore_ascii_case("no errors"))
        .collect();
    if lines.is_empty() {
        Check::ok(name, "none")
    } else {
        Check::problem(name, format!("{}: {}", lines.len(), lines.join(" · ")))
            .fix("hyprctl configerrors")
    }
}

// ---------------------------------------------------------------------------
// 5. config files parse
// ---------------------------------------------------------------------------

/// Every config whose parser we can ask must actually parse.
///
/// A syntax error here is the quietest failure of all: waybar falls back to its
/// built-in defaults, rofi to its stock theme, and the config you are editing
/// has no effect whatsoever.
///
/// hyprlock is deliberately *not* launched — it grabs the keyboard and covers
/// the screen. Instead its keys are checked against the sample hyprlock ships.
pub fn config_files_parse() -> Check {
    let mut results: Vec<(String, Status, String)> = Vec::new();

    // waybar: JSON (jsoncpp dialect — see doctor::json).
    let waybar = waybar_config();
    results.push(match fs::read_to_string(&waybar) {
        Ok(text) => match json::parse(&text) {
            Ok(_) => ("waybar config".into(), Status::Ok, "valid JSON".into()),
            Err(e) => ("waybar config".into(), Status::Problem, format!("invalid JSON at {e}")),
        },
        Err(e) => ("waybar config".into(), Status::Warn, format!("unreadable: {e}")),
    });

    // rofi: -dump-theme parses the config and theme and prints; it opens no
    // window and grabs no keyboard.
    results.push(if super::have("rofi") {
        match run("rofi", &["-dump-theme"]) {
            Err(e) => ("rofi theme".into(), Status::Warn, e.describe("rofi")),
            Ok(out) => {
                let stderr = out.stderr.trim();
                if out.success() && stderr.is_empty() {
                    ("rofi theme".into(), Status::Ok, "dump-theme clean".into())
                } else {
                    let why = if stderr.is_empty() {
                        format!("exit {:?}", out.code)
                    } else {
                        first_lines(stderr, 3)
                    };
                    ("rofi theme".into(), Status::Problem, why)
                }
            }
        }
    } else {
        ("rofi theme".into(), Status::Warn, "`rofi` not installed".into())
    });

    // kitty: ask kitty's own loader, which is the only authority on its syntax.
    let kitty_conf = home().join(".config/kitty/kitty.conf");
    results.push(if !super::have("kitty") {
        ("kitty.conf".into(), Status::Warn, "`kitty` not installed".into())
    } else if !kitty_conf.is_file() {
        ("kitty.conf".into(), Status::Warn, format!("{} missing", short(&kitty_conf)))
    } else {
        let script = format!(
            "from kitty.config import load_config; load_config(\"{}\")",
            kitty_conf.display()
        );
        match run("kitty", &["+runpy", &script]) {
            Err(e) => ("kitty.conf".into(), Status::Warn, e.describe("kitty")),
            Ok(out) => {
                if out.success() {
                    ("kitty.conf".into(), Status::Ok, "kitty's loader accepted it".into())
                } else {
                    ("kitty.conf".into(), Status::Problem, first_lines(&out.stderr, 3))
                }
            }
        }
    });

    // hyprlock: key-name check against the shipped sample, never a launch.
    results.push(hyprlock_keys_result());

    judge_parse_results(&results)
}

/// Fold the per-file results into one check.
pub fn judge_parse_results(results: &[(String, Status, String)]) -> Check {
    let name = "config files parse";
    let worst = results.iter().map(|(_, s, _)| *s).max().unwrap_or(Status::Ok);
    let bad: Vec<String> = results
        .iter()
        .filter(|(_, s, _)| *s != Status::Ok)
        .map(|(file, s, why)| format!("{file} [{}]: {why}", s.label()))
        .collect();
    if bad.is_empty() {
        return Check::ok(name, format!("{} ok: {}", results.len(), names_of(results)));
    }
    Check::new(name, worst, format!("{} of {} failed — {}", bad.len(), results.len(), bad.join(" · ")))
}

fn names_of(results: &[(String, Status, String)]) -> String {
    results.iter().map(|(f, _, _)| f.as_str()).collect::<Vec<_>>().join(", ")
}

/// Compare the keys used in our hyprlock config with the sample's.
fn hyprlock_keys_result() -> (String, Status, String) {
    let label = "hyprlock keys".to_string();
    let ours = match fs::read_to_string(hyprlock_config()) {
        Ok(text) => text,
        Err(e) => return (label, Status::Warn, format!("unreadable: {e}")),
    };
    let sample = match fs::read_to_string(HYPRLOCK_SAMPLE) {
        Ok(text) => text,
        Err(e) => return (label, Status::Warn, format!("{HYPRLOCK_SAMPLE}: {e}")),
    };
    let unknown = unknown_hyprlang_keys(&ours, &sample);
    if unknown.is_empty() {
        (label, Status::Ok, "every key appears in the shipped sample".into())
    } else {
        (
            label,
            Status::Warn,
            format!(
                "{} key(s) not in {HYPRLOCK_SAMPLE}: {} — either newer than the sample or a \
                 typo hyprlock would ignore in silence",
                unknown.len(),
                unknown.join(", ")
            ),
        )
    }
}

/// Keys present in `ours` but nowhere in `sample`.
///
/// Commented-out keys in the sample count as known: the sample documents a good
/// half of its options only as commented examples, and hyprlock accepts them.
pub fn unknown_hyprlang_keys(ours: &str, sample: &str) -> Vec<String> {
    let known = hyprlang_keys(sample, true);
    let mut unknown: Vec<String> =
        hyprlang_keys(ours, false).into_iter().filter(|k| !known.contains(k)).collect();
    unknown.sort();
    unknown.dedup();
    unknown
}

/// `key =` names in a hyprlang file.
///
/// With `include_commented`, a `# key = …` line counts too (for reading the
/// sample). Without it, only live assignments are collected. hyprlang variables
/// (`$font = …`) and section headers are not keys.
pub fn hyprlang_keys(text: &str, include_commented: bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in text.lines() {
        let owned: String = if include_commented {
            raw.trim().trim_start_matches(['#', ' ']).trim().to_string()
        } else {
            strip_hyprlang_comment(raw).trim().to_string()
        };
        let line = owned.as_str();
        if line.is_empty() {
            continue;
        }
        let Some((key, _)) = line.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() || key.starts_with('$') {
            continue;
        }
        if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            continue;
        }
        out.insert(key.to_string());
    }
    out
}

/// First `n` non-empty lines of a message, joined.
fn first_lines(text: &str, n: usize) -> String {
    let joined: Vec<&str> =
        text.lines().map(str::trim).filter(|l| !l.is_empty()).take(n).collect();
    if joined.is_empty() {
        "no output".to_string()
    } else {
        joined.join(" | ")
    }
}

// ---------------------------------------------------------------------------
// 6. symlink map
// ---------------------------------------------------------------------------

/// The managed links, as `install.sh` creates them.
///
/// `dunst` and `rofi` are linked by the install script but are not yet in
/// [`crate::config::MAPPINGS`] (the TUI does not manage them), so they are
/// listed here too — the doctor's job is to report what is on disk, not what
/// the TUI happens to know about.
const MANAGED: &[(&str, &str, &str)] = &[
    ("hypr", "config/hypr", "~/.config/hypr"),
    ("kitty", "config/kitty", "~/.config/kitty"),
    ("waybar", "config/waybar", "~/.config/waybar"),
    ("dunst", "config/dunst", "~/.config/dunst"),
    ("rofi", "config/rofi", "~/.config/rofi"),
    ("zshrc", "shell/.zshrc", "~/.zshrc"),
    ("bashrc", "shell/.bashrc", "~/.bashrc"),
    ("p10k", "shell/.p10k.zsh", "~/.p10k.zsh"),
    ("gitconfig", "git/.gitconfig", "~/.gitconfig"),
];

/// Classification of one managed link.
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum LinkState {
    /// Symlink to our source, source present.
    Live,
    /// Symlink to our source, source gone.
    Broken,
    /// Symlink to something else.
    WrongTarget,
    /// A real file or directory sitting where the link belongs.
    Conflict,
    /// Nothing there at all.
    Missing,
}

impl LinkState {
    fn label(self) -> &'static str {
        match self {
            LinkState::Live => "live",
            LinkState::Broken => "broken",
            LinkState::WrongTarget => "wrong-target",
            LinkState::Conflict => "conflict",
            LinkState::Missing => "missing",
        }
    }
}

/// Every managed symlink is where it should be, and nothing links to itself.
///
/// The recursive case is its own category because it is survivable but
/// poisonous: `config/kitty/kitty -> config/kitty` makes every tool that walks
/// the tree (backup, rsync, `fd`) recurse until it gives up.
pub fn symlink_map() -> Check {
    let states: Vec<(String, LinkState, String)> = MANAGED
        .iter()
        .map(|(label, source_rel, target_raw)| {
            let m = crate::config::Mapping {
                name: label,
                source_rel,
                target_raw,
                requires_sudo: false,
            };
            let (state, note) = classify_link(&m.target(), &m.source());
            (label.to_string(), state, note)
        })
        .collect();

    let recursive = find_recursive_links(&dotfiles());
    judge_symlinks(&states, &recursive)
}

/// Classify a target against the source it should point at.
pub fn classify_link(target: &Path, source: &Path) -> (LinkState, String) {
    match fs::symlink_metadata(target) {
        Err(_) => (LinkState::Missing, String::new()),
        Ok(meta) if meta.file_type().is_symlink() => match fs::read_link(target) {
            Ok(dest) if dest == source => {
                if source.exists() {
                    (LinkState::Live, String::new())
                } else {
                    (LinkState::Broken, format!("source {} is gone", short(source)))
                }
            }
            Ok(dest) => (LinkState::WrongTarget, format!("points at {}", dest.display())),
            Err(e) => (LinkState::Broken, e.to_string()),
        },
        Ok(_) => (LinkState::Conflict, "a real file/dir, not a link".to_string()),
    }
}

/// Find `<dir>/<same-name>` symlinks that point at their own parent.
///
/// Walks the dotfiles tree one level into each config directory, which is where
/// a mis-aimed `ln -s` leaves this: `ln -s ~/dotfiles/config/kitty ~/.config/`
/// run twice puts a `kitty` link *inside* `kitty`.
pub fn find_recursive_links(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    collect_recursive_links(root, 0, &mut found);
    found.sort();
    found
}

fn collect_recursive_links(dir: &Path, depth: usize, found: &mut Vec<String>) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut subdirs = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            if is_self_referential(&path) {
                found.push(short(&path));
            }
            continue;
        }
        if meta.is_dir() && path.file_name().and_then(|n| n.to_str()) != Some(".git") {
            subdirs.push(path);
        }
    }
    for sub in subdirs {
        collect_recursive_links(&sub, depth + 1, found);
    }
}

/// Whether `link` is named after its parent and points at it (or at an
/// ancestor of it) — the recursive-link shape.
pub fn is_self_referential(link: &Path) -> bool {
    let Some(parent) = link.parent() else { return false };
    let Ok(dest) = fs::read_link(link) else { return false };
    let dest = if dest.is_absolute() { dest } else { parent.join(dest) };
    // A link pointing at its own parent, or at any ancestor, recurses.
    let same_name = link.file_name() == parent.file_name();
    let points_at_ancestor = parent.ancestors().any(|a| a == dest.as_path());
    same_name && points_at_ancestor
}

/// Fold the link states into one check.
pub fn judge_symlinks(states: &[(String, LinkState, String)], recursive: &[String]) -> Check {
    let name = "symlink map";
    let mut bad: Vec<String> = Vec::new();
    let mut live = 0usize;
    for (label, state, note) in states {
        if *state == LinkState::Live {
            live += 1;
            continue;
        }
        let suffix = if note.is_empty() { String::new() } else { format!(" ({note})") };
        bad.push(format!("{label}: {}{suffix}", state.label()));
    }

    let mut status = if bad.is_empty() { Status::Ok } else { Status::Warn };
    // A broken, wrong-target or conflicting link means the config you are
    // editing is not the config in use — that is a Problem, not a note.
    if states.iter().any(|(_, s, _)| {
        matches!(s, LinkState::Broken | LinkState::WrongTarget | LinkState::Conflict)
    }) {
        status = Status::Problem;
    }
    if !recursive.is_empty() {
        status = Status::Problem;
    }

    let mut detail = format!("{live}/{} live", states.len());
    if !bad.is_empty() {
        detail.push_str(&format!(" · {}", bad.join(", ")));
    }
    if !recursive.is_empty() {
        detail.push_str(&format!(
            " · RECURSIVE link(s) pointing at their own parent: {} — anything that walks the \
             tree loops here",
            recursive.join(", ")
        ));
    }
    let check = Check::new(name, status, detail);
    if status == Status::Ok {
        check
    } else {
        check.fix("~/dotfiles/scripts/install.sh   # or relink from the TUI")
    }
}

// ---------------------------------------------------------------------------
// 7. expected user daemons
// ---------------------------------------------------------------------------

/// The daemons the session needs, and what silently breaks without each.
const DAEMONS: &[(&str, &str)] = &[
    ("waybar", "no status bar"),
    ("hyprpaper", "no wallpaper"),
    ("hypridle", "no idle lock, no DPMS off, no auto-suspend"),
    ("dunst", "notifications are dropped with no trace"),
    (
        "/usr/lib/polkit-kde-authentication-agent-1",
        "GUI privilege prompts fail silently — a GUI app asking for root just does nothing",
    ),
];

/// Each expected user daemon is actually running.
///
/// "Configured" is not "running": hypridle was installed and fully configured
/// here but never started, so the machine simply never locked.
pub fn user_daemons() -> Check {
    let name = "user daemons";
    let running = match running_processes() {
        Ok(set) => set,
        Err(e) => return Check::warn(name, format!("cannot read /proc: {e}")),
    };
    judge_daemons(DAEMONS, &running)
}

/// Compare the expected daemons against a set of running command names.
///
/// Matching is on the executable's basename, which is what both `comm` and the
/// first `cmdline` word reduce to. The polkit agent is identified by its path's
/// basename for the same reason: its name is longer than the 15 characters
/// `/proc/<pid>/comm` keeps, which is exactly why `pgrep -x` misses it.
pub fn judge_daemons(expected: &[(&str, &str)], running: &BTreeSet<String>) -> Check {
    let name = "user daemons";
    let mut missing: Vec<String> = Vec::new();
    let mut present: Vec<String> = Vec::new();
    for (path, consequence) in expected {
        let base = basename(path);
        if running.contains(base) {
            present.push(base.to_string());
        } else {
            missing.push(format!("{base} — {consequence}"));
        }
    }
    if missing.is_empty() {
        Check::ok(name, format!("all running: {}", present.join(", ")))
    } else {
        Check::warn(
            name,
            format!("{} not running: {}", missing.len(), missing.join(" · ")),
        )
        .fix("hyprctl reload   # autostart.lua launches these on hyprland.start")
    }
}

/// Basenames of every running process's executable, from `/proc`.
///
/// Read directly rather than via `pgrep`, which truncates to the 15-character
/// `comm` name and so can never match the polkit agent.
fn running_processes() -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    let entries = fs::read_dir("/proc").map_err(|e| e.to_string())?;
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.file_name().and_then(|n| n.to_str()).is_none_or(|n| !n.chars().all(|c| c.is_ascii_digit()))
        {
            continue;
        }
        // cmdline's argv[0] keeps the full path; comm is the fallback for a
        // process whose cmdline is unreadable or empty (a kernel thread).
        if let Ok(cmdline) = fs::read(path.join("cmdline")) {
            if let Some(argv0) = cmdline.split(|b| *b == 0).next() {
                let argv0 = String::from_utf8_lossy(argv0);
                if !argv0.is_empty() {
                    out.insert(basename(argv0.trim()).to_string());
                }
            }
        }
        if let Ok(comm) = fs::read_to_string(path.join("comm")) {
            let comm = comm.trim();
            if !comm.is_empty() {
                out.insert(comm.to_string());
            }
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// 8. idle / lock chain
// ---------------------------------------------------------------------------

/// One command hypridle is configured to run.
#[derive(Debug, PartialEq)]
pub struct IdleCommand {
    /// The hypridle key (`lock_cmd`, `on-timeout`, …).
    pub key: String,
    /// 1-based line in hypridle.conf.
    pub line: usize,
    /// The command text.
    pub command: String,
}

/// hypridle's commands must exist, and must be in the form Hyprland accepts.
///
/// Nothing in this chain reports a failure: hypridle runs the command, the
/// command fails, and the screen simply never locks or never blanks. The
/// specific trap on this machine is `hyprctl dispatch dpms off`: under a Lua
/// config Hyprland parses the argument as Lua and fails with "')' expected",
/// while `hyprctl` still prints `ok`. The working form is
/// `hyprctl dispatch 'hl.dsp.dpms("off")'`.
///
/// None of these commands is executed here.
pub fn idle_lock_chain() -> Check {
    let name = "idle/lock chain";
    let path = hypridle_config();
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => return unreadable(name, &path, e),
    };
    let commands = parse_hypridle(&text);
    judge_idle_chain(&commands, &short(&path), &|bin| resolve_binary(bin).is_some())
}

/// Extract every command-valued key from a hypridle config.
pub fn parse_hypridle(text: &str) -> Vec<IdleCommand> {
    const KEYS: &[&str] = &[
        "lock_cmd",
        "unlock_cmd",
        "before_sleep_cmd",
        "after_sleep_cmd",
        "on-timeout",
        "on-resume",
    ];
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = strip_hyprlang_comment(raw);
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if !KEYS.contains(&key) {
            continue;
        }
        let command = value.trim().to_string();
        if command.is_empty() {
            continue;
        }
        out.push(IdleCommand { key: key.to_string(), line: i + 1, command });
    }
    out
}

/// Whether a `hyprctl dispatch …` command uses the Lua form a Lua config needs.
///
/// Accepted: `hyprctl dispatch 'hl.dsp.dpms("off")'` — a quoted argument that
/// is a Lua expression. Rejected: `hyprctl dispatch dpms off`, the keyword form
/// from a `.conf` config, which fails under Lua while still printing `ok`.
/// A command that is not `hyprctl dispatch` at all returns `None`.
pub fn hyprctl_dispatch_is_lua(command: &str) -> Option<bool> {
    let words = shell_words(command);
    let pos = words.iter().position(|w| basename(w) == "hyprctl")?;
    // `hyprctl --instance 0 dispatch …`: find `dispatch` after the binary.
    let dispatch = words[pos + 1..].iter().position(|w| w == "dispatch")?;
    let arg = words.get(pos + 1 + dispatch + 1)?;
    // shell_words has already removed the quotes, so the Lua call shape is
    // what identifies the good form.
    Some(arg.starts_with("hl.") && arg.contains('(') && arg.ends_with(')'))
}

/// Judge the idle chain with an injected binary-resolution predicate.
pub fn judge_idle_chain(
    commands: &[IdleCommand],
    file: &str,
    resolves: &dyn Fn(&str) -> bool,
) -> Check {
    let name = "idle/lock chain";
    if commands.is_empty() {
        return Check::warn(name, format!("{file} defines no commands — nothing locks this session"));
    }

    let mut missing: Vec<String> = Vec::new();
    let mut bad_form: Vec<String> = Vec::new();
    for c in commands {
        if hyprctl_dispatch_is_lua(&c.command) == Some(false) {
            bad_form.push(format!("{}:{} `{}`", file, c.line, c.command));
            // The binary (hyprctl) exists; it is the argument that is wrong.
            continue;
        }
        for bin in command_binaries(&c.command) {
            if !resolves(&bin) {
                missing.push(format!("`{bin}` ({}:{} {})", file, c.line, c.key));
            }
        }
    }

    if bad_form.is_empty() && missing.is_empty() {
        return Check::ok(
            name,
            format!("{} command(s) in {file} all resolve and use the Lua dispatch form", commands.len()),
        );
    }

    let mut parts = Vec::new();
    if !bad_form.is_empty() {
        parts.push(format!(
            "{} keyword-form `hyprctl dispatch` — fails in Lua mode (hyprctl still prints `ok`), \
             use `hyprctl dispatch 'hl.dsp.<fn>(...)'`: {}",
            bad_form.len(),
            bad_form.join(", ")
        ));
    }
    if !missing.is_empty() {
        parts.push(format!("{} missing binary/ies: {}", missing.len(), missing.join(", ")));
    }
    let status = if bad_form.is_empty() { Status::Warn } else { Status::Problem };
    Check::new(name, status, parts.join(" · "))
        .fix("hyprctl dispatch 'hl.dsp.dpms(\"off\")'   # the Lua form, for reference only")
}

// ---------------------------------------------------------------------------
// 9. monitor running at its best mode
// ---------------------------------------------------------------------------

/// A monitor's current and available modes, from `hyprctl monitors -j`.
#[derive(Debug, PartialEq)]
pub struct MonitorMode {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
    /// `WxH@RHz` strings, as Hyprland reports them.
    pub available: Vec<String>,
}

/// Each monitor runs at the highest refresh rate its current resolution offers.
///
/// `mode = preferred` trusts the EDID, and this panel's preferred mode is
/// 60 Hz — so an explicitly 180 Hz display ran at a third of its capability
/// with nothing anywhere saying so.
pub fn monitor_mode() -> Check {
    let name = "monitor mode";
    match run("hyprctl", &["monitors", "-j"]) {
        Err(CmdError::Missing) => missing_tool(name, "hyprctl", "monitor mode unchecked"),
        Err(e) => Check::warn(name, e.describe("hyprctl")),
        Ok(out) => {
            if out.stdout.trim().is_empty() {
                let why = if out.stderr.is_empty() {
                    "no reply (is Hyprland running?)".to_string()
                } else {
                    out.stderr.clone()
                };
                return Check::warn(name, format!("hyprctl monitors: {why}"));
            }
            match parse_monitors(&out.stdout) {
                Ok(monitors) => judge_monitors(&monitors),
                Err(e) => Check::warn(name, format!("could not read `hyprctl monitors -j`: {e}")),
            }
        }
    }
}

/// Parse the fields we need out of `hyprctl monitors -j`.
pub fn parse_monitors(stdout: &str) -> Result<Vec<MonitorMode>, String> {
    let doc = json::parse(stdout).map_err(|e| e.to_string())?;
    let items = doc.as_arr().ok_or("expected a JSON array")?;
    let mut out = Vec::new();
    for item in items {
        // A disabled output has no mode worth judging.
        if item.get("disabled").map(|v| v == &Json::Bool(true)).unwrap_or(false) {
            continue;
        }
        let name = item.get("name").and_then(Json::as_str).unwrap_or("?").to_string();
        let width = item.get("width").and_then(Json::as_f64).unwrap_or(0.0) as u32;
        let height = item.get("height").and_then(Json::as_f64).unwrap_or(0.0) as u32;
        let refresh = item.get("refreshRate").and_then(Json::as_f64).unwrap_or(0.0);
        let available = item
            .get("availableModes")
            .and_then(Json::as_arr)
            .map(|modes| modes.iter().filter_map(Json::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        out.push(MonitorMode { name, width, height, refresh, available });
    }
    Ok(out)
}

/// Parse `3440x1440@179.98Hz` into its parts.
pub fn parse_mode(mode: &str) -> Option<(u32, u32, f64)> {
    let (res, rate) = mode.trim().split_once('@')?;
    let (w, h) = res.split_once('x')?;
    let rate = rate.trim_end_matches("Hz").trim_end_matches("hz");
    Some((w.trim().parse().ok()?, h.trim().parse().ok()?, rate.trim().parse().ok()?))
}

/// Highest refresh rate available at exactly `width`x`height`.
pub fn best_refresh_at(available: &[String], width: u32, height: u32) -> Option<f64> {
    available
        .iter()
        .filter_map(|m| parse_mode(m))
        .filter(|(w, h, _)| *w == width && *h == height)
        .map(|(_, _, r)| r)
        .fold(None, |acc: Option<f64>, r| Some(acc.map_or(r, |a: f64| a.max(r))))
}

/// Refresh rates within this many Hz count as the same mode.
///
/// Hyprland reports the live rate as `179.98100` and the mode as `179.98Hz`;
/// the difference is rounding, not a downgrade.
const REFRESH_TOLERANCE_HZ: f64 = 0.5;

/// Compare each monitor's live refresh with the best its resolution offers.
pub fn judge_monitors(monitors: &[MonitorMode]) -> Check {
    let name = "monitor mode";
    if monitors.is_empty() {
        return Check::warn(name, "no enabled monitors reported");
    }
    let mut below: Vec<String> = Vec::new();
    let mut fine: Vec<String> = Vec::new();
    let mut unknown: Vec<String> = Vec::new();

    for m in monitors {
        let res = format!("{}x{}", m.width, m.height);
        match best_refresh_at(&m.available, m.width, m.height) {
            None => unknown.push(format!("{} ({res}: no matching mode listed)", m.name)),
            Some(best) if m.refresh + REFRESH_TOLERANCE_HZ < best => below.push(format!(
                "{} running {res}@{:.2}Hz but {res}@{best:.2}Hz is available",
                m.name, m.refresh
            )),
            Some(best) => fine.push(format!("{} {res}@{:.2}Hz (best {best:.2}Hz)", m.name, m.refresh)),
        }
    }

    let mut notes = Vec::new();
    if !unknown.is_empty() {
        notes.push(unknown.join(", "));
    }
    if below.is_empty() {
        let detail = format!("{}{}", fine.join(" · "), if notes.is_empty() { String::new() } else { format!(" · {}", notes.join(" · ")) });
        if notes.is_empty() {
            Check::ok(name, detail)
        } else {
            Check::warn(name, detail)
        }
    } else {
        Check::warn(
            name,
            format!(
                "{} — `mode = preferred` trusts the EDID, which on this panel means 60 Hz{}",
                below.join(" · "),
                if notes.is_empty() { String::new() } else { format!(" · {}", notes.join(" · ")) }
            ),
        )
        .fix("set an explicit mode in ~/dotfiles/config/hypr/hypr-conf/monitor.lua")
    }
}

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

/// Shorten a path for display: `$HOME` becomes `~`.
fn short(path: &Path) -> String {
    let home = home();
    match path.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// A `Warn` for a file we could not read, rather than a silent pass.
fn unreadable(name: &'static str, path: &Path, err: impl std::fmt::Display) -> Check {
    Check::warn(name, format!("cannot read {}: {err}", short(path)))
}

/// Downgrade: used where a tool is missing but the check is still meaningful
/// to report as "unknown".
fn missing_tool(name: &'static str, bin: &str, consequence: &str) -> Check {
    Check::warn(name, format!("`{bin}` not installed; {consequence}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `lua_eval_string` and friends want a locals table; most tests want none.
    fn no_locals() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    // --- 1. binary extraction -------------------------------------------

    #[test]
    fn extracts_binaries_from_plain_and_piped_commands() {
        assert_eq!(command_binaries("kitty"), ["kitty"]);
        assert_eq!(command_binaries("kitty -e ranger"), ["kitty"]);
        // A pipeline and an && list each contribute their own head.
        assert_eq!(command_binaries("grim -g \"$(slurp)\" - | wl-copy"), ["grim", "wl-copy"]);
        assert_eq!(
            command_binaries("mkdir -p ~/Pictures && grim -g \"$(slurp)\" ~/Pictures/a.png"),
            ["mkdir", "grim"]
        );
        // hypridle's idiom.
        assert_eq!(command_binaries("pidof hyprlock || hyprlock"), ["pidof", "hyprlock"]);
        assert_eq!(command_binaries("a; b & c"), ["a", "b", "c"]);
    }

    #[test]
    fn strips_env_prefixes_and_keeps_the_real_binary() {
        assert_eq!(command_binaries("GDK_BACKEND=x11 dbeaver"), ["dbeaver"]);
        assert_eq!(command_binaries("A=1 B=2 foo --bar"), ["foo"]);
        // A path is not an assignment even if it contains '='.
        assert_eq!(command_binaries("/opt/a=b/bin/tool"), ["/opt/a=b/bin/tool"]);
        assert!(is_env_assignment("GDK_BACKEND=x11"));
        assert!(!is_env_assignment("=x11"));
        assert!(!is_env_assignment("1VAR=x"));
        assert!(!is_env_assignment("no-equals"));
    }

    #[test]
    fn looks_inside_sh_c_wrappers() {
        // The binary that matters is the one inside the string, not `sh`.
        assert_eq!(
            command_binaries("sh -c 'systemctl --user reset-failed foo; systemctl --user restart foo'"),
            ["systemctl", "systemctl"]
        );
        assert_eq!(command_binaries("bash -c \"notify-send hi\""), ["notify-send"]);
        assert_eq!(command_binaries("/usr/bin/zsh -c 'true'"), ["true"]);
        // Without -c there is nothing inner, so `sh` itself is the reference.
        assert_eq!(command_binaries("sh /tmp/script.sh"), ["sh"]);
    }

    #[test]
    fn skips_words_whose_value_is_not_knowable() {
        // A substituted command name cannot be judged statically.
        assert!(command_binaries("$TERMINAL -e ranger").is_empty());
        assert!(command_binaries("`which foo`").is_empty());
        assert!(command_binaries("").is_empty());
        // ...but a substitution in an *argument* does not hide the head.
        assert_eq!(command_binaries("grim -o $(cat /tmp/out)"), ["grim"]);
    }

    #[test]
    fn splits_shell_words_respecting_quotes() {
        assert_eq!(shell_words("a 'b c' \"d e\""), ["a", "b c", "d e"]);
        assert_eq!(shell_words("hyprctl dispatch 'hl.dsp.dpms(\"off\")'"),
                   ["hyprctl", "dispatch", "hl.dsp.dpms(\"off\")"]);
        // An empty quoted argument is still an argument.
        assert_eq!(shell_words("foo ''"), ["foo", ""]);
    }

    #[test]
    fn reads_exec_cmd_from_lua_including_locals_and_concatenation() {
        let lua = r#"
local home     = os.getenv("HOME")
local terminal = "kitty"
local menu     = "rofi -show drun"
local script   = home .. "/.config/hypr/scripts/x.sh"

hl.bind("SUPER + T", hl.dsp.exec_cmd(terminal))
hl.bind("SUPER + M", hl.dsp.exec_cmd(menu))
hl.exec_cmd(script)
hl.exec_cmd("GDK_BACKEND=x11 dbeaver")
hl.exec_cmd(home .. "/bin/direct")
-- hl.exec_cmd("commented-out")
hl.exec_cmd(some.table.field)
"#;
        let refs = lua_exec_commands(lua, "keybinds.lua");
        let commands: Vec<&str> = refs.iter().map(|r| r.command.as_str()).collect();
        let home = home().to_string_lossy().to_string();
        assert_eq!(
            commands,
            vec![
                "kitty",
                "rofi -show drun",
                format!("{home}/.config/hypr/scripts/x.sh").as_str(),
                "GDK_BACKEND=x11 dbeaver",
                format!("{home}/bin/direct").as_str(),
            ]
        );
        // The commented line and the unresolvable table field are both skipped.
        assert!(!commands.iter().any(|c| c.contains("commented-out")));
        // Line numbers point at the real line.
        assert_eq!(refs[0].line, 7);
        assert_eq!(refs[0].file, "keybinds.lua");
    }

    #[test]
    fn lua_comments_are_stripped_but_not_inside_strings() {
        assert_eq!(strip_lua_comment("foo -- bar"), "foo ");
        assert_eq!(strip_lua_comment("--   hyprctl dispatch 'x'"), "");
        // `--user` and `5%-` must survive: they are inside the command string.
        assert_eq!(
            strip_lua_comment(r#"hl.exec_cmd("systemctl --user restart x")"#),
            r#"hl.exec_cmd("systemctl --user restart x")"#
        );
        assert_eq!(strip_lua_comment("no comment here"), "no comment here");
    }

    #[test]
    fn lua_string_evaluation_rejects_what_it_cannot_resolve() {
        let mut locals = no_locals();
        locals.insert("home".into(), "/home/x".into());
        assert_eq!(lua_eval_string(r#""a""#, &locals).as_deref(), Some("a"));
        assert_eq!(lua_eval_string(r#"home .. "/b""#, &locals).as_deref(), Some("/home/x/b"));
        assert_eq!(lua_eval_string("'single'", &locals).as_deref(), Some("single"));
        assert_eq!(lua_eval_string("unknown", &locals), None);
        assert_eq!(lua_eval_string("42", &locals), None);
        assert_eq!(lua_eval_string("", &locals), None);
    }

    #[test]
    fn waybar_click_handlers_are_read_but_module_actions_are_not() {
        // The clock's `actions` block uses the key `on-click` for a module
        // action (`shift_up`), which is not a binary. Reporting it would be a
        // false alarm, so the subtree is skipped.
        let text = r#"{
          "custom/menu": {
            "on-click": "rofi -show drun",
            "on-click-right": "notify-send 'hi'"
          },
          "custom/power": { "exec": "~/bin/power.sh", "format": "x" },
          "clock": {
            "format": "x",
            "actions": { "on-click": "shift_up", "on-click-right": "shift_down" }
          }
        }"#;
        let doc = json::parse(text).expect("fixture parses");
        let refs = waybar_commands(&doc, text, "config");
        let commands: Vec<&str> = refs.iter().map(|r| r.command.as_str()).collect();
        assert_eq!(commands, ["rofi -show drun", "notify-send 'hi'", "~/bin/power.sh"]);
        assert!(!commands.contains(&"shift_up"));
        // Line numbers come from the raw text.
        assert_eq!(refs[0].line, 3);
    }

    #[test]
    fn desktop_exec_lines_lose_their_field_codes() {
        let text = "[Desktop Entry]\nName=X\nExec=\"/home/u/.local/bin/claude\" --handle-uri %u\nTryExec=foo\nExec=steam steam://rungameid/220240\n";
        let refs = desktop_exec_commands(text, "x.desktop");
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].command, "\"/home/u/.local/bin/claude\" --handle-uri");
        assert_eq!(refs[0].line, 3);
        assert_eq!(command_binaries(&refs[0].command), ["/home/u/.local/bin/claude"]);
        assert_eq!(refs[1].command, "steam steam://rungameid/220240");

        assert_eq!(strip_field_codes("foo %U %i bar"), "foo   bar");
        assert_eq!(strip_field_codes("foo 50%% off"), "foo 50% off");
        assert_eq!(strip_field_codes("foo %z"), "foo %z"); // unknown code kept
    }

    #[test]
    fn missing_binaries_are_reported_with_file_and_line() {
        let refs = vec![
            Reference { file: "keybinds.lua".into(), line: 18, command: "zeditor".into() },
            Reference { file: "keybinds.lua".into(), line: 52, command: "brightnessctl set 5%+".into() },
            Reference { file: "config".into(), line: 3, command: "rofi -show drun".into() },
        ];
        let c = judge_referenced_binaries(&refs, &[], &|bin| bin != "brightnessctl");
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("`brightnessctl` (keybinds.lua:52)"), "{}", c.detail);
        assert!(!c.detail.contains("zeditor"), "{}", c.detail);

        // All present and nothing unreadable: Ok.
        let c = judge_referenced_binaries(&refs, &[], &|_| true);
        assert_eq!(c.status, Status::Ok);
        // All present but a file could not be read: never a silent pass.
        let c = judge_referenced_binaries(&refs, &["config: EACCES".into()], &|_| true);
        assert_eq!(c.status, Status::Warn);
    }

    // --- 2. fonts -------------------------------------------------------

    #[test]
    fn font_values_lose_their_trailing_size_and_style() {
        assert_eq!(split_font_size("Cantarell 11"), "Cantarell");
        assert_eq!(split_font_size("  \"JetBrainsMono Nerd Font\"  "), "JetBrainsMono Nerd Font");
        assert_eq!(split_font_size("Noto Sans Bold 12"), "Noto Sans");
        assert_eq!(split_font_size("DejaVu Sans Mono 10.5"), "DejaVu Sans Mono");
        // A family that is only a number is not stripped away to nothing.
        assert_eq!(split_font_size("11"), "11");
        // No size at all: unchanged.
        assert_eq!(split_font_size("Symbols Nerd Font"), "Symbols Nerd Font");
    }

    #[test]
    fn collects_font_families_from_every_config_shape() {
        let css = "/* font-family: Ignored Comment; */\n* { font-family: \"JetBrainsMono Nerd Font\", \"Symbols Nerd Font\", monospace; font-size: 14px; }\n";
        // The generic `monospace` is a request for anything, so it is excluded.
        assert_eq!(css_font_families(css), ["JetBrainsMono Nerd Font", "Symbols Nerd Font"]);

        let kitty = "# font_family Commented\nfont_family      JetBrainsMono Nerd Font\nbold_font        auto\nitalic_font      auto\nfont_size 14.5\n";
        assert_eq!(kitty_font_families(kitty), ["JetBrainsMono Nerd Font"]);

        assert_eq!(dunst_font_families("[global]\n    font = Cantarell 11\n"), ["Cantarell"]);
        assert_eq!(gtk_font_families("[Settings]\ngtk-font-name=Cantarell 11\n"), ["Cantarell"]);
        assert_eq!(sddm_font_families("[General]\nFont=\"JetBrainsMono Nerd Font\"\nFontSize=12\n"), ["JetBrainsMono Nerd Font"]);

        let hyprlock = "label {\n    font_family = JetBrainsMono Nerd Font\n}\ninput-field {\n    font_family = $font\n}\n# font_family = Commented\n";
        assert_eq!(hyprlang_font_families(hyprlock), ["JetBrainsMono Nerd Font"]);
    }

    #[test]
    fn hyprlang_comments_respect_the_double_hash_escape() {
        assert_eq!(strip_hyprlang_comment("color = rgba(1) # text"), "color = rgba(1) ");
        // '##' is a literal '#' in hyprlang, not the start of a comment.
        assert_eq!(
            strip_hyprlang_comment("placeholder_text = <span foreground='##a6adc8'>P</span>"),
            "placeholder_text = <span foreground='#a6adc8'>P</span>"
        );
        assert_eq!(strip_hyprlang_comment("# whole line"), "");
    }

    #[test]
    fn a_family_that_resolves_to_something_else_is_a_fallback() {
        // fc-match prints every alias of the match, comma-separated.
        assert!(family_matches("JetBrainsMono Nerd Font", "JetBrainsMono Nerd Font,JetBrainsMono NF"));
        assert!(family_matches("cantarell", " Cantarell "));
        assert!(!family_matches("Ubuntu Nerd Font", "FreeSans"));

        let requests = vec![
            FontRequest { file: "style.css".into(), family: "JetBrainsMono Nerd Font".into() },
            FontRequest { file: "config".into(), family: "Ubuntu Nerd Font".into() },
            FontRequest { file: "dunstrc".into(), family: "Nope".into() },
        ];
        let mut resolved = BTreeMap::new();
        resolved.insert("JetBrainsMono Nerd Font".to_string(), Some("JetBrainsMono Nerd Font,JetBrainsMono NF".to_string()));
        resolved.insert("Ubuntu Nerd Font".to_string(), Some("FreeSans".to_string()));
        resolved.insert("Nope".to_string(), None);

        let c = judge_fonts(&requests, &resolved, &[]);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("Ubuntu Nerd Font → falls back to FreeSans"), "{}", c.detail);
        assert!(c.detail.contains("no answer for: Nope"), "{}", c.detail);

        // Everything matching, nothing unreadable: Ok.
        let good = vec![requests.remove_first_clone()];
        let c = judge_fonts(&good, &resolved, &[]);
        assert_eq!(c.status, Status::Ok);
    }

    /// Small helper so the test above can reuse one request without moving the
    /// whole vector.
    trait FirstClone {
        fn remove_first_clone(&self) -> FontRequest;
    }
    impl FirstClone for Vec<FontRequest> {
        fn remove_first_clone(&self) -> FontRequest {
            FontRequest { file: self[0].file.clone(), family: self[0].family.clone() }
        }
    }

    // --- 3. glyphs ------------------------------------------------------

    #[test]
    fn identifies_private_use_codepoints_only() {
        assert!(is_private_use(0xE000));
        assert!(is_private_use(0xF8FF));
        assert!(is_private_use(0xF014C)); // the clock glyph, PUA-A
        assert!(is_private_use(0xF_FFFD));
        assert!(!is_private_use(0xDFFF));
        assert!(!is_private_use(0xF900)); // just past plane 0's PUA
        assert!(!is_private_use('%' as u32));
        assert!(!is_private_use(0x10_0000)); // PUA-B: not used by these fonts
    }

    #[test]
    fn extracts_glyphs_only_from_format_strings() {
        let text = "{
          \"clock\": { \"format\": \"\u{f014c}   {:%I:%M %p}\" },
          \"pulseaudio\": {
            \"format-muted\": \"\u{f05df}\",
            \"format-icons\": { \"default\": [\"\u{f057f}\", \"\u{f0580}\"] }
          },
          \"custom/x\": { \"on-click\": \"\u{e000}-not-a-glyph\" }
        }";
        let doc = json::parse(text).expect("fixture parses");
        let found = waybar_glyph_codepoints(&doc);
        assert_eq!(
            found.iter().copied().collect::<Vec<u32>>(),
            vec![0xf014c, 0xf057f, 0xf0580, 0xf05df]
        );
        // A glyph in a command is not rendered by the bar, so it is excluded.
        assert!(!found.contains(&0xe000));
        // The raw scan is deliberately broader (it is the fallback path).
        assert!(pua_codepoints(text).contains(&0xe000));
        assert_eq!(fmt_codepoint(0xf014c), "U+F014C");
        assert_eq!(fmt_codepoint(0xe0b0), "U+E0B0");
    }

    #[test]
    fn parses_fontconfig_charsets_and_judges_coverage() {
        let ranges = parse_charset("20-7e a0-131 192 f0001-f1af0 junk -3 \n");
        assert!(ranges.contains(&(0x20, 0x7e)));
        assert!(ranges.contains(&(0x192, 0x192)));
        assert!(ranges.contains(&(0xf0001, 0xf1af0)));
        // Unparsable tokens are dropped rather than poisoning the set.
        assert_eq!(ranges.len(), 4);
        assert!(parse_charset("").is_empty());

        let primary = ("JetBrainsMono Nerd Font".to_string(), PathBuf::from("a.ttf"), vec![(0xf0001, 0xf1af0)]);
        let fallback = ("Symbols Nerd Font".to_string(), PathBuf::from("b.ttf"), vec![(0xe000, 0xe00a)]);
        let wanted: BTreeSet<u32> = [0xf014c, 0xe001, 0xe700].into_iter().collect();

        let c = judge_glyphs(&wanted, &[primary.clone(), fallback.clone()], &[], &[], &[]);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("U+E700"), "{}", c.detail);
        // The one the fallback covers is a note, not a failure.
        assert!(c.detail.contains("U+E001 via Symbols Nerd Font"), "{}", c.detail);
        assert!(!c.detail.starts_with("3 codepoint"), "{}", c.detail);

        // Everything in the primary font: clean.
        let wanted: BTreeSet<u32> = [0xf014c].into_iter().collect();
        let c = judge_glyphs(&wanted, &[primary, fallback], &["config".into()], &[], &[]);
        assert_eq!(c.status, Status::Ok);
    }

    // --- 4. hyprland config errors --------------------------------------

    #[test]
    fn config_errors_are_a_problem_but_an_empty_reply_is_not() {
        assert_eq!(judge_config_errors("").status, Status::Ok);
        assert_eq!(judge_config_errors("\n\n").status, Status::Ok);
        assert_eq!(judge_config_errors("ok").status, Status::Ok);
        let c = judge_config_errors("Config error: invalid dispatcher 'dpms'\n");
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("invalid dispatcher"));
    }

    // --- 5. parse results ------------------------------------------------

    #[test]
    fn parse_results_fold_to_the_worst_status() {
        let ok = vec![("waybar".to_string(), Status::Ok, "fine".to_string())];
        assert_eq!(judge_parse_results(&ok).status, Status::Ok);

        let mixed = vec![
            ("waybar".to_string(), Status::Ok, "fine".to_string()),
            ("hyprlock keys".to_string(), Status::Warn, "3 unknown".to_string()),
        ];
        let c = judge_parse_results(&mixed);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("1 of 2 failed"), "{}", c.detail);

        let bad = vec![("rofi".to_string(), Status::Problem, "parse error".to_string())];
        assert_eq!(judge_parse_results(&bad).status, Status::Problem);
        assert_eq!(judge_parse_results(&[]).status, Status::Ok);
    }

    #[test]
    fn hyprlang_keys_include_commented_examples_from_the_sample() {
        let sample = "input-field {\n    rounding = 15\n    # dots_text_format = *\n    # dots_size = 0.4\n}\n$font = Monospace\n";
        let keys = hyprlang_keys(sample, true);
        assert!(keys.contains("rounding"));
        assert!(keys.contains("dots_text_format"), "a commented example is still a known key");
        assert!(keys.contains("dots_size"));
        // hyprlang variables are not keys.
        assert!(!keys.contains("$font"));

        // Live-only reading ignores commented lines.
        let ours = "input-field {\n    rounding = 12\n    # dots_size = 0.4\n    typo_key = 1\n}\n";
        let live = hyprlang_keys(ours, false);
        assert!(live.contains("rounding"));
        assert!(!live.contains("dots_size"));

        assert_eq!(unknown_hyprlang_keys(ours, sample), vec!["typo_key"]);
        assert!(unknown_hyprlang_keys("rounding = 1\n", sample).is_empty());
    }

    // --- 6. symlinks -----------------------------------------------------

    #[test]
    fn classifies_links_against_their_source() {
        let tmp = std::env::temp_dir().join(format!("dm-doctor-links-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).expect("tmpdir");
        let source = tmp.join("source");
        fs::write(&source, "x").expect("source");

        // Missing.
        assert_eq!(classify_link(&tmp.join("nothing"), &source).0, LinkState::Missing);

        // Live.
        let live = tmp.join("live");
        std::os::unix::fs::symlink(&source, &live).expect("link");
        assert_eq!(classify_link(&live, &source).0, LinkState::Live);

        // Wrong target.
        let wrong = tmp.join("wrong");
        std::os::unix::fs::symlink(tmp.join("elsewhere"), &wrong).expect("link");
        let (state, note) = classify_link(&wrong, &source);
        assert_eq!(state, LinkState::WrongTarget);
        assert!(note.contains("elsewhere"));

        // Broken: points at our source, but the source is gone.
        let gone = tmp.join("gone-source");
        let broken = tmp.join("broken");
        std::os::unix::fs::symlink(&gone, &broken).expect("link");
        assert_eq!(classify_link(&broken, &gone).0, LinkState::Broken);

        // Conflict: a real file where the link belongs.
        let real = tmp.join("real");
        fs::write(&real, "x").expect("real");
        assert_eq!(classify_link(&real, &source).0, LinkState::Conflict);

        fs::remove_dir_all(&tmp).expect("cleanup");
    }

    #[test]
    fn detects_a_link_that_points_at_its_own_parent() {
        let tmp = std::env::temp_dir().join(format!("dm-doctor-recur-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let kitty = tmp.join("config/kitty");
        fs::create_dir_all(&kitty).expect("tmpdir");

        // The real bug: `config/kitty/kitty -> config/kitty`.
        let loop_link = kitty.join("kitty");
        std::os::unix::fs::symlink(&kitty, &loop_link).expect("link");
        assert!(is_self_referential(&loop_link));
        assert!(!find_recursive_links(&tmp).is_empty());

        // A same-named link pointing somewhere else is not recursive.
        let other = tmp.join("config/other");
        fs::create_dir_all(&other).expect("dir");
        let sibling = other.join("other");
        std::os::unix::fs::symlink(&kitty, &sibling).expect("link");
        assert!(!is_self_referential(&sibling));

        // Nor is a differently-named link to the parent.
        let named = kitty.join("self");
        std::os::unix::fs::symlink(&kitty, &named).expect("link");
        assert!(!is_self_referential(&named));

        fs::remove_dir_all(&tmp).expect("cleanup");
    }

    #[test]
    fn symlink_judgement_escalates_for_broken_and_recursive() {
        let all_live = vec![("hypr".to_string(), LinkState::Live, String::new())];
        assert_eq!(judge_symlinks(&all_live, &[]).status, Status::Ok);

        // Missing is a Warn: the link was simply never made.
        let missing = vec![("rofi".to_string(), LinkState::Missing, String::new())];
        assert_eq!(judge_symlinks(&missing, &[]).status, Status::Warn);

        // Wrong target means the file you edit is not the file in use.
        let wrong = vec![("kitty".to_string(), LinkState::WrongTarget, "points at /tmp/x".to_string())];
        let c = judge_symlinks(&wrong, &[]);
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("wrong-target"));

        // A recursive link is a Problem even when every managed link is live.
        let c = judge_symlinks(&all_live, &["~/dotfiles/config/kitty/kitty".to_string()]);
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("RECURSIVE"), "{}", c.detail);
    }

    // --- 7. daemons ------------------------------------------------------

    #[test]
    fn daemons_are_matched_by_basename_and_name_what_breaks() {
        let expected: &[(&str, &str)] = &[
            ("waybar", "no status bar"),
            ("/usr/lib/polkit-kde-authentication-agent-1", "GUI privilege prompts fail silently"),
        ];
        // The polkit agent's name is longer than /proc/<pid>/comm keeps, which
        // is why it is matched on the cmdline basename.
        let running: BTreeSet<String> =
            ["waybar", "polkit-kde-authentication-agent-1"].iter().map(|s| s.to_string()).collect();
        assert_eq!(judge_daemons(expected, &running).status, Status::Ok);

        let running: BTreeSet<String> = ["waybar".to_string()].into_iter().collect();
        let c = judge_daemons(expected, &running);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("polkit-kde-authentication-agent-1"), "{}", c.detail);
        assert!(c.detail.contains("fail silently"), "{}", c.detail);
    }

    // --- 8. idle / lock chain --------------------------------------------

    #[test]
    fn reads_hypridle_commands_and_ignores_comments() {
        let conf = "general {\n    lock_cmd = pidof hyprlock || hyprlock       # avoid duplicates\n    before_sleep_cmd = loginctl lock-session\n    after_sleep_cmd = hyprctl dispatch 'hl.dsp.dpms(\"on\")'\n}\n\n# listener {\n#     on-timeout = brightnessctl -s set 10\n# }\n\nlistener {\n    timeout = 300\n    on-timeout = loginctl lock-session\n}\n";
        let cmds = parse_hypridle(conf);
        let pairs: Vec<(&str, &str)> =
            cmds.iter().map(|c| (c.key.as_str(), c.command.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                ("lock_cmd", "pidof hyprlock || hyprlock"),
                ("before_sleep_cmd", "loginctl lock-session"),
                ("after_sleep_cmd", "hyprctl dispatch 'hl.dsp.dpms(\"on\")'"),
                ("on-timeout", "loginctl lock-session"),
            ]
        );
        // `timeout = 300` is not a command, and the commented listener is out.
        assert!(!pairs.iter().any(|(k, _)| *k == "timeout"));
        assert!(!pairs.iter().any(|(_, v)| v.contains("brightnessctl")));
        assert_eq!(cmds[0].line, 2);
    }

    #[test]
    fn only_the_lua_dispatch_form_is_accepted() {
        // The working form under a Lua config.
        assert_eq!(hyprctl_dispatch_is_lua("hyprctl dispatch 'hl.dsp.dpms(\"off\")'"), Some(true));
        assert_eq!(hyprctl_dispatch_is_lua("/usr/bin/hyprctl dispatch 'hl.dsp.exit()'"), Some(true));
        assert_eq!(hyprctl_dispatch_is_lua("hyprctl --instance 0 dispatch 'hl.dsp.dpms(\"on\")'"), Some(true));
        // The keyword form from a .conf config: hyprctl prints `ok`, Hyprland
        // fails with "')' expected", nothing locks or blanks.
        assert_eq!(hyprctl_dispatch_is_lua("hyprctl dispatch dpms off"), Some(false));
        assert_eq!(hyprctl_dispatch_is_lua("hyprctl dispatch exit"), Some(false));
        // Not a dispatch at all.
        assert_eq!(hyprctl_dispatch_is_lua("hyprctl reload"), None);
        assert_eq!(hyprctl_dispatch_is_lua("loginctl lock-session"), None);
        assert_eq!(hyprctl_dispatch_is_lua("hyprctl dispatch"), None);
    }

    #[test]
    fn idle_chain_judgement_separates_bad_form_from_missing_binaries() {
        let good = vec![
            IdleCommand { key: "lock_cmd".into(), line: 2, command: "pidof hyprlock || hyprlock".into() },
            IdleCommand { key: "on-timeout".into(), line: 9, command: "hyprctl dispatch 'hl.dsp.dpms(\"off\")'".into() },
        ];
        assert_eq!(judge_idle_chain(&good, "hypridle.conf", &|_| true).status, Status::Ok);

        // The keyword form is a Problem: it fails in Lua mode.
        let bad_form = vec![IdleCommand {
            key: "on-timeout".into(),
            line: 9,
            command: "hyprctl dispatch dpms off".into(),
        }];
        let c = judge_idle_chain(&bad_form, "hypridle.conf", &|_| true);
        assert_eq!(c.status, Status::Problem);
        assert!(c.detail.contains("fails in Lua mode"), "{}", c.detail);

        // A missing binary is a Warn, reported with its line.
        let missing = vec![IdleCommand {
            key: "on-timeout".into(),
            line: 14,
            command: "brightnessctl -s set 10".into(),
        }];
        let c = judge_idle_chain(&missing, "hypridle.conf", &|b| b != "brightnessctl");
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("hypridle.conf:14"), "{}", c.detail);

        // No commands at all: nothing locks the session.
        let c = judge_idle_chain(&[], "hypridle.conf", &|_| true);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("nothing locks"), "{}", c.detail);
    }

    // --- 9. monitor mode -------------------------------------------------

    #[test]
    fn parses_hyprland_mode_strings() {
        assert_eq!(parse_mode("3440x1440@179.98Hz"), Some((3440, 1440, 179.98)));
        assert_eq!(parse_mode(" 1920x1080@60.00Hz "), Some((1920, 1080, 60.0)));
        assert_eq!(parse_mode("1920x1080@60"), Some((1920, 1080, 60.0)));
        assert_eq!(parse_mode("preferred"), None);
        assert_eq!(parse_mode("3440@179Hz"), None);
    }

    #[test]
    fn best_mode_is_compared_at_the_same_resolution() {
        let modes: Vec<String> = [
            "3440x1440@59.97Hz",
            "3440x1440@179.98Hz",
            "3440x1440@144.00Hz",
            "2560x1440@144.05Hz",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        // A higher rate at a *lower* resolution must not count.
        assert_eq!(best_refresh_at(&modes, 3440, 1440), Some(179.98));
        assert_eq!(best_refresh_at(&modes, 2560, 1440), Some(144.05));
        assert_eq!(best_refresh_at(&modes, 1280, 720), None);

        // The real failure: a 180 Hz panel running at the EDID-preferred 60.
        let at_60 = MonitorMode {
            name: "DP-3".into(),
            width: 3440,
            height: 1440,
            refresh: 59.97,
            available: modes.clone(),
        };
        let c = judge_monitors(&[at_60]);
        assert_eq!(c.status, Status::Warn);
        assert!(c.detail.contains("179.98Hz is available"), "{}", c.detail);

        // Hyprland reports 179.98100 live against a 179.98Hz mode; the
        // difference is rounding, not a downgrade.
        let at_best = MonitorMode {
            name: "DP-3".into(),
            width: 3440,
            height: 1440,
            refresh: 179.981,
            available: modes.clone(),
        };
        assert_eq!(judge_monitors(&[at_best]).status, Status::Ok);

        // A resolution with no matching mode listed is inconclusive, not fine.
        let odd = MonitorMode {
            name: "HEADLESS-1".into(),
            width: 800,
            height: 600,
            refresh: 60.0,
            available: modes,
        };
        assert_eq!(judge_monitors(&[odd]).status, Status::Warn);
        assert_eq!(judge_monitors(&[]).status, Status::Warn);
    }

    #[test]
    fn reads_the_fields_we_need_out_of_hyprctl_monitors() {
        let json = r#"[{
            "name": "DP-3", "width": 3440, "height": 1440, "refreshRate": 179.98100,
            "disabled": false,
            "availableModes": ["3440x1440@59.97Hz","3440x1440@179.98Hz"]
          },{
            "name": "HDMI-A-1", "width": 0, "height": 0, "refreshRate": 0,
            "disabled": true, "availableModes": []
          }]"#;
        let monitors = parse_monitors(json).expect("parses");
        // The disabled output has no mode worth judging.
        assert_eq!(monitors.len(), 1);
        assert_eq!(monitors[0].name, "DP-3");
        assert_eq!((monitors[0].width, monitors[0].height), (3440, 1440));
        assert!((monitors[0].refresh - 179.981).abs() < 1e-6);
        assert_eq!(monitors[0].available.len(), 2);
        assert!(parse_monitors("not json").is_err());
        assert!(parse_monitors("{}").is_err());
    }
}
