//! Kitty color-scheme management.
//!
//! Themes are vendored as `.conf` files under
//! `config/kitty/kitty-themes/themes/`. `kitty.conf` selects one via a trailing
//! `include ./kitty-themes/themes/<Name>.conf` line; because that include comes
//! after the inline color definitions, it overrides them. Applying a theme
//! rewrites that line and asks running kitty instances to reload (SIGUSR1).

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::config::dotfiles_dir;

/// Directory holding the kitty config inside the dotfiles repo.
fn kitty_dir() -> PathBuf {
    dotfiles_dir().join("config/kitty")
}

/// Path to `kitty.conf`.
fn kitty_conf_path() -> PathBuf {
    kitty_dir().join("kitty.conf")
}

/// Directory of vendored theme `.conf` files.
fn themes_dir() -> PathBuf {
    kitty_dir().join("kitty-themes/themes")
}

/// The include line marker that selects a theme.
const INCLUDE_PREFIX: &str = "include ./kitty-themes/themes/";

/// All available theme names (file stems), sorted case-insensitively.
pub fn list_themes() -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(themes_dir()) {
        Ok(entries) => entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                name.strip_suffix(".conf").map(|s| s.to_string())
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort_by_key(|n| n.to_lowercase());
    names
}

/// The currently applied theme, parsed from an *active* include line in
/// `kitty.conf` (a commented include means inline colors are in use).
pub fn current_theme() -> Option<String> {
    let conf = fs::read_to_string(kitty_conf_path()).ok()?;
    for line in conf.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(INCLUDE_PREFIX) {
            return rest.strip_suffix(".conf").map(|s| s.to_string());
        }
    }
    None
}

/// Apply `name` by rewriting the theme include line, then reload running kitty.
pub fn apply(name: &str) -> Result<String, String> {
    let conf_path = kitty_conf_path();
    let theme_file = themes_dir().join(format!("{name}.conf"));
    if !theme_file.exists() {
        return Err(format!("theme not found: {name}"));
    }
    let conf = fs::read_to_string(&conf_path).map_err(|e| format!("read kitty.conf: {e}"))?;

    let new_line = format!("{INCLUDE_PREFIX}{name}.conf");
    let mut replaced = false;
    let mut out: Vec<String> = conf
        .lines()
        .map(|line| {
            // Replace any existing include line (commented or not).
            let bare = line.trim_start().trim_start_matches('#').trim_start();
            if bare.starts_with(INCLUDE_PREFIX) {
                replaced = true;
                new_line.clone()
            } else {
                line.to_string()
            }
        })
        .collect();
    if !replaced {
        out.push(new_line);
    }

    let mut body = out.join("\n");
    if conf.ends_with('\n') {
        body.push('\n');
    }
    fs::write(&conf_path, body).map_err(|e| format!("write kitty.conf: {e}"))?;

    match reload() {
        true => Ok(format!("applied {name} (kitty reloaded)")),
        false => Ok(format!("applied {name} (no running kitty to reload)")),
    }
}

/// Ask running kitty instances to reload their config via SIGUSR1.
/// Returns whether at least one process received the signal.
fn reload() -> bool {
    Command::new("pkill")
        .args(["-USR1", "-x", "kitty"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Parsed color values for previewing a theme in-TUI. Colors are raw RGB so
/// this module stays independent of the UI layer.
pub struct ThemePreview {
    pub background: (u8, u8, u8),
    pub foreground: (u8, u8, u8),
    /// The 16 ANSI colors, `color0`..`color15`.
    pub colors: [(u8, u8, u8); 16],
}

/// Parse a theme's `.conf` for its background, foreground, and 16 ANSI colors.
pub fn preview(name: &str) -> Option<ThemePreview> {
    let text = fs::read_to_string(themes_dir().join(format!("{name}.conf"))).ok()?;
    let mut background = (0, 0, 0);
    let mut foreground = (200, 200, 200);
    let mut colors = [(0u8, 0, 0); 16];

    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(key), Some(val)) = (parts.next(), parts.next()) else {
            continue;
        };
        let Some(rgb) = parse_hex(val) else { continue };
        match key {
            "background" => background = rgb,
            "foreground" => foreground = rgb,
            _ => {
                if let Some(idx) = key.strip_prefix("color").and_then(|n| n.parse::<usize>().ok()) {
                    if idx < 16 {
                        colors[idx] = rgb;
                    }
                }
            }
        }
    }
    Some(ThemePreview { background, foreground, colors })
}

/// Parse `#rrggbb` into an RGB triple.
fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}
