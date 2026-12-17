//! Wallpaper management (hyprpaper).
//!
//! Images live in `~/wallpapers/`. `hyprpaper.conf` holds one
//! `wallpaper { monitor = …  path = …  fit_mode = … }` block per monitor.
//! Applying rewrites that block's `path` and pushes the change to the running
//! hyprpaper over IPC (`hyprctl hyprpaper wallpaper`), so no restart is needed.
//! Normalizing renames files to clean kebab-case names and rewrites any
//! `hyprpaper.conf` references to them so nothing points at a stale file.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use image::DynamicImage;

use crate::config::{dotfiles_dir, home};
use crate::doctor::json;

/// File extensions treated as wallpapers.
const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp"];

/// Fit mode for a monitor block that doesn't exist yet.
const DEFAULT_FIT: &str = "cover";

/// Longest edge, in pixels, of a decoded preview thumbnail. Large enough to
/// stay sharp in a wide terminal pane, small enough to encode quickly.
const THUMB_MAX: (u32, u32) = (1600, 900);

/// Directory holding the wallpaper images.
pub fn wallpapers_dir() -> PathBuf {
    home().join("wallpapers")
}

/// Path to `hyprpaper.conf` inside the dotfiles repo.
fn conf_path() -> PathBuf {
    dotfiles_dir().join("config/hypr/hyprpaper.conf")
}

/// One image in the wallpapers directory.
pub struct Wallpaper {
    pub path: PathBuf,
    /// File name, including extension.
    pub name: String,
    /// File size in bytes.
    pub size: u64,
    /// Pixel dimensions, read from the header only.
    pub dims: Option<(u32, u32)>,
}

impl Wallpaper {
    /// Size formatted for display (e.g. `1.5 MB`).
    pub fn human_size(&self) -> String {
        let s = self.size as f64;
        if s >= 1_048_576.0 {
            format!("{:.1} MB", s / 1_048_576.0)
        } else {
            format!("{:.0} KB", s / 1024.0)
        }
    }
}

/// All wallpapers, sorted case-insensitively by name.
pub fn list() -> Vec<Wallpaper> {
    let mut out: Vec<Wallpaper> = fs::read_dir(wallpapers_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let ext = path.extension()?.to_str()?.to_lowercase();
            if !EXTENSIONS.contains(&ext.as_str()) {
                return None;
            }
            Some(Wallpaper {
                name: e.file_name().to_string_lossy().into_owned(),
                size: e.metadata().map(|m| m.len()).unwrap_or(0),
                dims: image::image_dimensions(&path).ok(),
                path,
            })
        })
        .collect();
    out.sort_by_key(|w| w.name.to_lowercase());
    out
}

/// A connected output, as Hyprland reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// Port name (`DP-1`). Not stable: it follows the physical connector.
    pub name: String,
    /// EDID description (`ASUSTek COMPUTER INC VG34VQ3B T1LMTF126400`).
    pub description: String,
    /// The selector written to `hyprpaper.conf` for a new block: `desc:<make>
    /// <model>`, so the config survives the cable moving to another port.
    pub key: String,
}

impl Monitor {
    /// Whether a `monitor = …` value from `hyprpaper.conf` selects this output.
    /// Accepts the port name and, like Hyprland, a `desc:` description prefix.
    pub fn matches(&self, selector: &str) -> bool {
        match selector.strip_prefix("desc:") {
            Some(d) => {
                let d = d.trim();
                !d.is_empty() && self.description.starts_with(d)
            }
            None => selector == self.name,
        }
    }

    /// A monitor known only from the config (Hyprland unreachable).
    fn from_selector(selector: String) -> Self {
        Monitor { name: selector.clone(), description: String::new(), key: selector }
    }
}

/// Build the config selector for each monitor: `desc:<make> <model>`, falling
/// back to the full description when two connected monitors share a model, and
/// to the port name when Hyprland reports no EDID data.
fn assign_keys(raw: Vec<(String, String, String, String)>) -> Vec<Monitor> {
    let short = |make: &str, model: &str| format!("{} {}", make.trim(), model.trim()).trim().to_string();
    raw.iter()
        .map(|(name, desc, make, model)| {
            let s = short(make, model);
            let shared = raw.iter().filter(|(_, _, mk, md)| short(mk, md) == s).count() > 1;
            let key = if !s.is_empty() && !shared && desc.starts_with(&s) {
                format!("desc:{s}")
            } else if !desc.trim().is_empty() {
                format!("desc:{}", desc.trim())
            } else {
                name.clone()
            };
            Monitor { name: name.clone(), description: desc.clone(), key }
        })
        .collect()
}

/// Connected monitors from `hyprctl monitors -j`; falls back to the monitors
/// named in `hyprpaper.conf` when Hyprland isn't reachable.
pub fn monitors() -> Vec<Monitor> {
    let live = Command::new("hyprctl")
        .args(["monitors", "-j"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| json::parse(&String::from_utf8_lossy(&o.stdout)).ok())
        .and_then(|j| {
            let field = |m: &json::Json, k: &str| m.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let raw: Vec<_> = j
                .as_arr()?
                .iter()
                .filter_map(|m| {
                    let name = m.get("name")?.as_str()?.to_string();
                    Some((name, field(m, "description"), field(m, "make"), field(m, "model")))
                })
                .collect();
            (!raw.is_empty()).then(|| assign_keys(raw))
        });
    live.unwrap_or_else(|| {
        let conf = fs::read_to_string(conf_path()).unwrap_or_default();
        blocks(&conf).into_iter().filter_map(|b| b.monitor).map(Monitor::from_selector).collect()
    })
}

/// The configured wallpaper per monitor, keyed by the live port name when a
/// block's selector matches a connected monitor, else by the raw selector.
pub fn current(monitors: &[Monitor]) -> HashMap<String, PathBuf> {
    let conf = fs::read_to_string(conf_path()).unwrap_or_default();
    blocks(&conf)
        .into_iter()
        .filter_map(|b| {
            let sel = b.monitor?;
            let name = monitors.iter().find(|m| m.matches(&sel)).map_or(sel, |m| m.name.clone());
            Some((name, expand(&b.path?)))
        })
        .collect()
}

/// Set `path` as the wallpaper for `monitor`: rewrite `hyprpaper.conf`, then
/// switch the running hyprpaper over IPC.
pub fn apply(monitor: &Monitor, path: &Path) -> Result<String, String> {
    let conf_file = conf_path();
    let conf = fs::read_to_string(&conf_file).map_err(|e| format!("read hyprpaper.conf: {e}"))?;
    let fit = blocks(&conf)
        .into_iter()
        .find(|b| b.monitor.as_deref().is_some_and(|s| monitor.matches(s)))
        .and_then(|b| b.fit_mode)
        .unwrap_or_else(|| DEFAULT_FIT.to_string());
    let updated = set_path(&conf, monitor, &tilde(path));
    fs::write(&conf_file, updated).map_err(|e| format!("write hyprpaper.conf: {e}"))?;

    // IPC addresses the live output by its port name.
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mon = &monitor.name;
    let arg = format!("{mon},{},{fit}", path.display());
    match Command::new("hyprctl").args(["hyprpaper", "wallpaper", &arg]).output() {
        Ok(out) if out.status.success() => Ok(format!("{name} → {mon}")),
        Ok(out) => Err(format!(
            "saved, but hyprpaper didn't switch: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
        Err(e) => Err(format!("saved, but could not run hyprctl: {e}")),
    }
}

/// One parsed `wallpaper { … }` block.
#[derive(Debug, Default, PartialEq)]
struct Block {
    monitor: Option<String>,
    path: Option<String>,
    fit_mode: Option<String>,
}

/// Split a `key = value` line, ignoring comments.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (k, v) = line.split_once('=')?;
    Some((k.trim(), v.trim()))
}

/// Parse every `wallpaper { … }` block in the config.
fn blocks(conf: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut cur: Option<Block> = None;
    for line in conf.lines() {
        let t = line.trim();
        if t.starts_with("wallpaper") && t.ends_with('{') {
            cur = Some(Block::default());
        } else if t == "}" {
            out.extend(cur.take());
        } else if let (Some(b), Some((k, v))) = (cur.as_mut(), key_value(t)) {
            match k {
                "monitor" => b.monitor = Some(v.to_string()),
                "path" => b.path = Some(v.to_string()),
                "fit_mode" => b.fit_mode = Some(v.to_string()),
                _ => {}
            }
        }
    }
    out
}

/// Rewrite the `path` of the block that selects `monitor` (by port name or
/// `desc:`), appending a new block keyed by `monitor.key` if there is none.
/// Everything else is kept byte-for-byte.
fn set_path(conf: &str, monitor: &Monitor, raw_path: &str) -> String {
    let lines: Vec<&str> = conf.lines().collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len() + 5);
    let mut done = false;
    let mut i = 0;
    while i < lines.len() {
        let t = lines[i].trim();
        if !done && t.starts_with("wallpaper") && t.ends_with('{') {
            // Find the block's end and check whether it's this monitor's.
            let end = (i..lines.len()).find(|&j| lines[j].trim() == "}").unwrap_or(lines.len() - 1);
            let is_ours = lines[i..=end]
                .iter()
                .any(|l| matches!(key_value(l), Some(("monitor", sel)) if monitor.matches(sel)));
            if is_ours {
                for l in &lines[i..=end] {
                    match key_value(l) {
                        Some(("path", _)) => {
                            let indent = &l[..l.len() - l.trim_start().len()];
                            out.push(format!("{indent}path = {raw_path}"));
                        }
                        _ => out.push(l.to_string()),
                    }
                }
                done = true;
                i = end + 1;
                continue;
            }
        }
        out.push(lines[i].to_string());
        i += 1;
    }
    if !done {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push("wallpaper {".into());
        out.push(format!("    monitor = {}", monitor.key));
        out.push(format!("    path = {raw_path}"));
        out.push(format!("    fit_mode = {DEFAULT_FIT}"));
        out.push("}".into());
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

/// Expand a leading `~/` to the home directory.
fn expand(raw: &str) -> PathBuf {
    match raw.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(raw),
    }
}

/// Shorten a path under the home directory to `~/…`, matching the conf style.
fn tilde(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Words that describe the file rather than the picture.
const NOISE: &[&str] = &["hd", "fhd", "qhd", "uhd"];

/// A clean, kebab-case file name: lowercase, `-` separated, without the
/// resolution / site-id / "wallpaper" clutter download sites add.
///
/// `toji-fushiguro-3440x1440-15235.png` → `toji-fushiguro.png`,
/// `wp9137427-jujutsu-kaisen-minimalist-wallpapers.png` → `jujutsu-kaisen-minimalist.png`.
pub fn normalize(file_name: &str) -> String {
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, e.to_lowercase()),
        _ => (file_name, String::new()),
    };
    let ext = if ext == "jpeg" { "jpg".to_string() } else { ext };

    let lower = stem.to_lowercase();
    let mut tokens: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .filter(|t| !is_resolution(t) && !is_site_id(t) && !is_k_size(t) && !NOISE.contains(t))
        .collect();
    // Trailing long numbers are download ids (`…-15235`), not part of the name.
    while tokens.len() > 1 && tokens.last().is_some_and(|t| t.len() >= 4 && is_digits(t)) {
        tokens.pop();
    }
    // Drop "wallpaper(s)" unless it's all that names the picture (`wallpaper_1`).
    let named = |t: &str| !matches!(t, "wallpaper" | "wallpapers");
    if tokens.iter().any(|t| named(t) && !is_digits(t)) {
        tokens.retain(|t| named(t));
    }

    let stem = if tokens.is_empty() { "wallpaper".to_string() } else { tokens.join("-") };
    if ext.is_empty() {
        stem
    } else {
        format!("{stem}.{ext}")
    }
}

fn is_digits(t: &str) -> bool {
    !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit())
}

/// `3440x1440`.
fn is_resolution(t: &str) -> bool {
    t.split_once('x').is_some_and(|(w, h)| is_digits(w) && is_digits(h))
}

/// `wp9137427`-style site ids.
fn is_site_id(t: &str) -> bool {
    t.strip_prefix("wp").is_some_and(|n| n.len() >= 4 && is_digits(n))
}

/// `4k`, `8k`.
fn is_k_size(t: &str) -> bool {
    t.strip_suffix('k').is_some_and(is_digits)
}

/// The renames needed to normalize `names`, as `(from, to)` pairs. Never
/// targets an existing name: clashes get a `-2`, `-3`, … suffix.
pub fn rename_plan(names: &[String]) -> Vec<(String, String)> {
    let mut taken: HashSet<String> = names.iter().cloned().collect();
    let mut plan = Vec::new();
    for name in names {
        let target = normalize(name);
        if &target == name {
            continue;
        }
        let (stem, ext) = match target.rsplit_once('.') {
            Some((s, e)) => (s.to_string(), format!(".{e}")),
            None => (target.clone(), String::new()),
        };
        let mut candidate = target;
        let mut n = 2;
        while taken.contains(&candidate) {
            candidate = format!("{stem}-{n}{ext}");
            n += 1;
        }
        taken.insert(candidate.clone());
        plan.push((name.clone(), candidate));
    }
    plan
}

/// Rename every wallpaper to its normalized name and point `hyprpaper.conf`
/// at the new names. Returns a summary message.
pub fn normalize_all() -> Result<String, String> {
    let dir = wallpapers_dir();
    let names: Vec<String> = list().into_iter().map(|w| w.name).collect();
    let plan = rename_plan(&names);
    if plan.is_empty() {
        return Ok("all names are already clean".into());
    }

    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut failed = 0;
    for (from, to) in &plan {
        let (src, dst) = (dir.join(from), dir.join(to));
        // Re-check on disk: never overwrite, even if something appeared meanwhile.
        if dst.exists() || fs::rename(&src, &dst).is_err() {
            failed += 1;
        } else {
            done.push((src, dst));
        }
    }

    let conf_file = conf_path();
    if let Ok(conf) = fs::read_to_string(&conf_file) {
        let updated = rewrite_refs(&conf, &done);
        if updated != conf {
            fs::write(&conf_file, updated).map_err(|e| format!("renamed, but write hyprpaper.conf: {e}"))?;
        }
    }

    match failed {
        0 => Ok(format!("renamed {} wallpaper(s)", done.len())),
        n => Err(format!("renamed {}, {n} failed", done.len())),
    }
}

/// Replace any config value that points at a renamed file. Values may be a
/// bare path (`path = …`, `preload = …`) or comma-separated (`DP-1,…`).
fn rewrite_refs(conf: &str, renames: &[(PathBuf, PathBuf)]) -> String {
    let mut out: Vec<String> = conf
        .lines()
        .map(|line| {
            let Some((_, value)) = key_value(line) else { return line.to_string() };
            let parts: Vec<String> = value
                .split(',')
                .map(|part| {
                    let p = part.trim();
                    match renames.iter().find(|(from, _)| expand(p) == *from) {
                        Some((_, to)) if p.starts_with("~/") => tilde(to),
                        Some((_, to)) => to.display().to_string(),
                        None => part.to_string(),
                    }
                })
                .collect();
            let new_value = parts.join(",");
            if new_value == value {
                line.to_string()
            } else {
                let at = line.find(value).unwrap_or(line.len());
                format!("{}{new_value}", &line[..at])
            }
        })
        .collect();
    if conf.ends_with('\n') {
        out.push(String::new());
    }
    out.join("\n")
}

/// Decodes preview thumbnails on a background thread so moving through the
/// list never blocks on a multi-megabyte PNG.
pub struct Thumbnails {
    tx: Sender<PathBuf>,
    rx: Receiver<(PathBuf, Result<DynamicImage, String>)>,
    requested: HashSet<PathBuf>,
    cache: HashMap<PathBuf, Result<DynamicImage, String>>,
}

impl Thumbnails {
    pub fn new() -> Self {
        let (tx, worker_rx) = mpsc::channel::<PathBuf>();
        let (worker_tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for path in worker_rx {
                let img = image::open(&path)
                    .map(|i| i.thumbnail(THUMB_MAX.0, THUMB_MAX.1))
                    .map_err(|e| e.to_string());
                if worker_tx.send((path, img)).is_err() {
                    break;
                }
            }
        });
        Thumbnails { tx, rx, requested: HashSet::new(), cache: HashMap::new() }
    }

    /// Queue `path` for decoding unless it's already cached or queued.
    pub fn request(&mut self, path: &Path) {
        if self.requested.insert(path.to_path_buf()) {
            let _ = self.tx.send(path.to_path_buf());
        }
    }

    /// Move finished thumbnails into the cache. Returns whether any arrived.
    pub fn collect(&mut self) -> bool {
        let mut any = false;
        while let Ok((path, img)) = self.rx.try_recv() {
            self.cache.insert(path, img);
            any = true;
        }
        any
    }

    /// Whether any requested thumbnail is still decoding.
    pub fn busy(&self) -> bool {
        self.requested.len() > self.cache.len()
    }

    pub fn get(&self, path: &Path) -> Option<&Result<DynamicImage, String>> {
        self.cache.get(path)
    }

    /// Forget everything (after renames, cached paths are stale).
    pub fn clear(&mut self) {
        self.collect();
        self.requested.retain(|p| !self.cache.contains_key(p));
        self.cache.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_download_site_names() {
        let cases = [
            ("toji-fushiguro-3440x1440-15235.png", "toji-fushiguro.png"),
            ("itachi-uchiha-moon-3840x2160-25777.jpg", "itachi-uchiha-moon.jpg"),
            ("wp9137427-jujutsu-kaisen-minimalist-wallpapers.png", "jujutsu-kaisen-minimalist.png"),
            ("wallpaper_1.png", "wallpaper-1.png"),
            ("IMG 2034 (copy).JPEG", "img-2034-copy.jpg"),
            ("Mountain_Lake 4K UHD.webp", "mountain-lake.webp"),
            ("gengar.jpg", "gengar.jpg"),
            ("3440x1440.png", "wallpaper.png"),
        ];
        for (input, want) in cases {
            assert_eq!(normalize(input), want, "input: {input}");
        }
    }

    #[test]
    fn rename_plan_skips_clean_names_and_avoids_clashes() {
        let names: Vec<String> = ["a-1920x1080.png", "a.png", "b_2.png", "c.png"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            rename_plan(&names),
            vec![
                ("a-1920x1080.png".to_string(), "a-2.png".to_string()),
                ("b_2.png".to_string(), "b-2.png".to_string()),
            ]
        );
    }

    const CONF: &str = "preload = ~/wallpapers/old.png\n\n# comment\nwallpaper {\n    monitor = DP-3\n    path = ~/wallpapers/old.png\n    fit_mode = cover\n}\n";

    #[test]
    fn parses_blocks() {
        assert_eq!(
            blocks(CONF),
            vec![Block {
                monitor: Some("DP-3".into()),
                path: Some("~/wallpapers/old.png".into()),
                fit_mode: Some("cover".into()),
            }]
        );
    }

    fn asus(port: &str) -> Monitor {
        assign_keys(vec![(
            port.into(),
            "ASUSTek COMPUTER INC VG34VQ3B T1LMTF126400".into(),
            "ASUSTek COMPUTER INC".into(),
            "VG34VQ3B".into(),
        )])
        .remove(0)
    }

    #[test]
    fn set_path_rewrites_only_the_monitor_block() {
        let out = set_path(CONF, &Monitor::from_selector("DP-3".into()), "~/wallpapers/new.png");
        assert_eq!(out, CONF.replace("    path = ~/wallpapers/old.png", "    path = ~/wallpapers/new.png"));
    }

    #[test]
    fn set_path_appends_missing_monitor() {
        let out = set_path(CONF, &asus("HDMI-A-1"), "~/wallpapers/x.png");
        assert!(out.starts_with(CONF));
        assert!(out.ends_with(
            "\nwallpaper {\n    monitor = desc:ASUSTek COMPUTER INC VG34VQ3B\n    path = ~/wallpapers/x.png\n    fit_mode = cover\n}\n"
        ));
    }

    #[test]
    fn desc_block_follows_the_monitor_across_ports() {
        let conf = CONF.replace("monitor = DP-3", "monitor = desc:ASUSTek COMPUTER INC VG34VQ3B");
        // The cable moved: the same panel is now DP-1, and the block still matches.
        let out = set_path(&conf, &asus("DP-1"), "~/wallpapers/new.png");
        assert_eq!(out, conf.replace("old.png\n    fit", "new.png\n    fit"));
    }

    #[test]
    fn monitor_matching_and_keys() {
        let m = asus("DP-1");
        assert_eq!(m.key, "desc:ASUSTek COMPUTER INC VG34VQ3B");
        assert!(m.matches("DP-1"));
        assert!(!m.matches("DP-3"));
        assert!(m.matches("desc:ASUSTek COMPUTER INC VG34VQ3B"));
        assert!(m.matches("desc:ASUSTek COMPUTER INC VG34VQ3B T1LMTF126400"));
        assert!(!m.matches("desc:Dell"));
        assert!(!m.matches("desc:"));
    }

    #[test]
    fn identical_models_get_full_descriptions() {
        let ms = assign_keys(vec![
            ("DP-1".into(), "ACME X1 SN1".into(), "ACME".into(), "X1".into()),
            ("DP-2".into(), "ACME X1 SN2".into(), "ACME".into(), "X1".into()),
            ("HDMI-A-1".into(), String::new(), String::new(), String::new()),
        ]);
        let keys: Vec<_> = ms.iter().map(|m| m.key.as_str()).collect();
        assert_eq!(keys, ["desc:ACME X1 SN1", "desc:ACME X1 SN2", "HDMI-A-1"]);
    }

    #[test]
    fn rewrite_refs_follows_renames() {
        let old = home().join("wallpapers/old.png");
        let new = home().join("wallpapers/new.png");
        let conf = format!("{CONF}wallpaper = DP-1,{}\n", old.display());
        let out = rewrite_refs(&conf, &[(old, new.clone())]);
        assert_eq!(
            out,
            format!("{}wallpaper = DP-1,{}\n", CONF.replace("old.png", "new.png"), new.display())
        );
    }
}
