//! Hyprland `general` settings editing: gaps, border size, and the border
//! colors / gradient angle — an interactive "theme designer" backend.
//!
//! Edits the Lua table in `config/hypr/hypr-conf/general.lua` with targeted
//! line rewrites: numeric fields keep their exact in-place formatting, and the
//! `active_border` / `inactive_border` lines are regenerated in the repo's
//! style. Changes are applied live with `hyprctl reload`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::config::dotfiles_dir;

/// Path to the Hyprland general settings file.
fn general_path() -> PathBuf {
    dotfiles_dir().join("config/hypr/hypr-conf/general.lua")
}

/// An editable numeric field and its allowed range.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum NumField {
    GapsIn,
    GapsOut,
    BorderSize,
    Angle,
}

impl NumField {
    /// The Lua key this field maps to.
    pub fn key(self) -> &'static str {
        match self {
            NumField::GapsIn => "gaps_in",
            NumField::GapsOut => "gaps_out",
            NumField::BorderSize => "border_size",
            NumField::Angle => "angle",
        }
    }

    /// Human label for the UI.
    pub fn label(self) -> &'static str {
        match self {
            NumField::GapsIn => "gaps in",
            NumField::GapsOut => "gaps out",
            NumField::BorderSize => "border size",
            NumField::Angle => "gradient angle",
        }
    }

    /// Inclusive max value (min is always 0).
    pub fn max(self) -> i64 {
        match self {
            NumField::GapsIn | NumField::GapsOut => 200,
            NumField::BorderSize => 20,
            NumField::Angle => 360,
        }
    }
}

/// An RGBA color, as Hyprland stores it (`rgba(RRGGBBAA)`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// Channel labels, in editing order.
    pub const CHANNELS: [&'static str; 4] = ["R", "G", "B", "A"];

    /// Read channel `i` (0=R, 1=G, 2=B, 3=A).
    pub fn channel(&self, i: usize) -> u8 {
        [self.r, self.g, self.b, self.a][i.min(3)]
    }

    /// Set channel `i` to `v`.
    pub fn set_channel(&mut self, i: usize, v: u8) {
        match i {
            0 => self.r = v,
            1 => self.g = v,
            2 => self.b = v,
            _ => self.a = v,
        }
    }

    /// Parse from a `rgba(RRGGBBAA)` or `rgb(RRGGBB)` token.
    pub fn parse(token: &str) -> Option<Rgba> {
        let inner = token
            .trim()
            .strip_prefix("rgba(")
            .or_else(|| token.trim().strip_prefix("rgb("))?
            .strip_suffix(')')?;
        let hex = inner.trim();
        let bytes = |s: &str| u8::from_str_radix(s, 16).ok();
        match hex.len() {
            8 => Some(Rgba {
                r: bytes(&hex[0..2])?,
                g: bytes(&hex[2..4])?,
                b: bytes(&hex[4..6])?,
                a: bytes(&hex[6..8])?,
            }),
            6 => Some(Rgba {
                r: bytes(&hex[0..2])?,
                g: bytes(&hex[2..4])?,
                b: bytes(&hex[4..6])?,
                a: 0xff,
            }),
            _ => None,
        }
    }

    /// Render back to a `rgba(RRGGBBAA)` token.
    pub fn to_lua(self) -> String {
        format!("rgba({:02x}{:02x}{:02x}{:02x})", self.r, self.g, self.b, self.a)
    }
}

/// Snapshot of the `general` block relevant to appearance.
#[derive(Clone, PartialEq)]
pub struct General {
    pub gaps_in: i64,
    pub gaps_out: i64,
    pub border_size: i64,
    pub active_angle: i64,
    /// Gradient stops of the active border.
    pub active_colors: Vec<Rgba>,
    /// Single inactive-border color.
    pub inactive: Rgba,
}

impl General {
    /// Read a numeric field's current value.
    pub fn get(&self, field: NumField) -> i64 {
        match field {
            NumField::GapsIn => self.gaps_in,
            NumField::GapsOut => self.gaps_out,
            NumField::BorderSize => self.border_size,
            NumField::Angle => self.active_angle,
        }
    }

    /// Set a numeric field's value (clamped to range).
    pub fn set(&mut self, field: NumField, value: i64) {
        let v = value.clamp(0, field.max());
        match field {
            NumField::GapsIn => self.gaps_in = v,
            NumField::GapsOut => self.gaps_out = v,
            NumField::BorderSize => self.border_size = v,
            NumField::Angle => self.active_angle = v,
        }
    }
}

/// Parse the general settings from `general.lua`.
pub fn read() -> Result<General, String> {
    let text = fs::read_to_string(general_path()).map_err(|e| format!("read general.lua: {e}"))?;
    let active_line = text
        .lines()
        .find(|l| l.contains("active_border") && !l.contains("inactive"));
    let active_colors: Vec<Rgba> = active_line
        .map(|l| all_rgba(l).iter().filter_map(|t| Rgba::parse(t)).collect())
        .unwrap_or_default();

    Ok(General {
        gaps_in: int_for_key(&text, "gaps_in").unwrap_or(0),
        gaps_out: int_for_key(&text, "gaps_out").unwrap_or(0),
        border_size: int_for_key(&text, "border_size").unwrap_or(0),
        active_angle: active_line.and_then(int_after_angle).unwrap_or(0),
        active_colors: if active_colors.is_empty() {
            vec![Rgba { r: 0x59, g: 0x59, b: 0x59, a: 0xaa }]
        } else {
            active_colors
        },
        inactive: rgba_on_line(&text, "inactive_border")
            .and_then(|t| Rgba::parse(&t))
            .unwrap_or(Rgba { r: 0x59, g: 0x59, b: 0x59, a: 0xaa }),
    })
}

/// Write all editable fields back to `general.lua` and reload Hyprland.
pub fn apply(g: &General) -> Result<String, String> {
    let path = general_path();
    let text = fs::read_to_string(&path).map_err(|e| format!("read general.lua: {e}"))?;

    let updated: Vec<String> = text
        .lines()
        .map(|line| {
            for field in [NumField::GapsIn, NumField::GapsOut, NumField::BorderSize] {
                if line_is_key(line, field.key()) {
                    return replace_int_after_eq(line, g.get(field));
                }
            }
            if line.contains("active_border") && !line.contains("inactive") {
                return rebuild_after_eq(line, &active_value(g));
            }
            if line.contains("inactive_border") {
                return rebuild_after_eq(line, &format!(" \"{}\",", g.inactive.to_lua()));
            }
            line.to_string()
        })
        .collect();

    let mut body = updated.join("\n");
    if text.ends_with('\n') {
        body.push('\n');
    }
    fs::write(&path, body).map_err(|e| format!("write general.lua: {e}"))?;

    match reload() {
        Ok(()) => Ok("applied (hyprctl reload OK)".into()),
        Err(e) => Ok(format!("saved, but reload failed: {e}")),
    }
}

/// Build the value part of the `active_border` line (the `{ colors … }` table).
fn active_value(g: &General) -> String {
    let colors = g
        .active_colors
        .iter()
        .map(|c| format!("\"{}\"", c.to_lua()))
        .collect::<Vec<_>>()
        .join(", ");
    format!(" {{ colors = {{ {colors} }}, angle = {} }},", g.active_angle)
}

/// Run `hyprctl reload`.
fn reload() -> Result<(), String> {
    match Command::new("hyprctl").arg("reload").output() {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

/// Whether a line's first `key = ...` assignment is for `key`.
fn line_is_key(line: &str, key: &str) -> bool {
    let t = line.trim_start();
    t.strip_prefix(key)
        .map(|rest| rest.trim_start().starts_with('='))
        .unwrap_or(false)
}

/// Extract the integer assigned to `key` on its line.
fn int_for_key(text: &str, key: &str) -> Option<i64> {
    let line = text.lines().find(|l| line_is_key(l, key))?;
    parse_leading_int(line.split_once('=')?.1)
}

/// Extract the integer following `angle =` on a line.
fn int_after_angle(line: &str) -> Option<i64> {
    let (_, after) = line.split_once("angle")?;
    parse_leading_int(after.trim_start().strip_prefix('=')?)
}

/// Parse the first run of digits at the start of `s` (after whitespace).
fn parse_leading_int(s: &str) -> Option<i64> {
    let digits: String = s
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse().ok()
}

/// Rewrite the integer after `=` on a numeric line, preserving the prefix
/// (spacing/alignment) and whatever trails the number (e.g. `,`).
fn replace_int_after_eq(line: &str, value: i64) -> String {
    let Some(eq) = line.find('=') else {
        return line.to_string();
    };
    let (prefix, rest) = line.split_at(eq + 1); // prefix includes '='
    let lead_ws: String = rest.chars().take_while(|c| *c == ' ').collect();
    let after_ws = &rest[lead_ws.len()..];
    let digit_len = after_ws.chars().take_while(|c| c.is_ascii_digit()).count();
    let trailing = &after_ws[digit_len..];
    format!("{prefix}{lead_ws}{value}{trailing}")
}

/// Keep the line's prefix through `=` and replace everything after it.
fn rebuild_after_eq(line: &str, value: &str) -> String {
    match line.find('=') {
        Some(i) => format!("{}{}", &line[..=i], value),
        None => line.to_string(),
    }
}

/// Extract the first `rgba(...)` on the line containing `key`.
fn rgba_on_line(text: &str, key: &str) -> Option<String> {
    let line = text.lines().find(|l| l.contains(key))?;
    all_rgba(line).into_iter().next()
}

/// Collect every `rgba(....)` token in a string.
fn all_rgba(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find("rgba(") {
        let tail = &rest[start..];
        if let Some(close) = tail.find(')') {
            out.push(tail[..=close].to_string());
            rest = &tail[close + 1..];
        } else {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
hl.config({
    general = {
        gaps_in     = 5,
        gaps_out    = 20,
        border_size = 1,

        col = {
            active_border   = { colors = { \"rgba(333333ee)\", \"rgba(eeeeeeee)\" }, angle = 45 },
            inactive_border = \"rgba(595959aa)\",
        },
    },
})";

    #[test]
    fn parses_everything() {
        let g = parse(SAMPLE);
        assert_eq!((g.gaps_in, g.gaps_out, g.border_size), (5, 20, 1));
        assert_eq!(g.active_angle, 45);
        assert_eq!(g.active_colors.len(), 2);
        assert_eq!(g.active_colors[0].to_lua(), "rgba(333333ee)");
        assert_eq!(g.active_colors[1].to_lua(), "rgba(eeeeeeee)");
        assert_eq!(g.inactive.to_lua(), "rgba(595959aa)");
    }

    #[test]
    fn rgba_roundtrips() {
        let c = Rgba::parse("rgba(333333ee)").unwrap();
        assert_eq!((c.r, c.g, c.b, c.a), (0x33, 0x33, 0x33, 0xee));
        assert_eq!(c.to_lua(), "rgba(333333ee)");
        let rgb = Rgba::parse("rgb(ffffff)").unwrap();
        assert_eq!(rgb.a, 0xff);
    }

    #[test]
    fn numeric_rewrite_preserves_formatting() {
        assert_eq!(replace_int_after_eq("        gaps_out    = 20,", 35), "        gaps_out    = 35,");
        assert!(!line_is_key("            active_border   = {}", "border_size"));
    }

    #[test]
    fn rewrites_color_lines_in_repo_style() {
        // Apply-style transform on the in-memory sample (no file IO).
        let mut g = parse(SAMPLE);
        g.active_colors[0] = Rgba { r: 0x11, g: 0x22, b: 0x33, a: 0xff };
        g.active_angle = 90;
        g.inactive = Rgba { r: 0xab, g: 0xcd, b: 0xef, a: 0x80 };

        let out: Vec<String> = SAMPLE
            .lines()
            .map(|line| {
                if line.contains("active_border") && !line.contains("inactive") {
                    rebuild_after_eq(line, &active_value(&g))
                } else if line.contains("inactive_border") {
                    rebuild_after_eq(line, &format!(" \"{}\",", g.inactive.to_lua()))
                } else {
                    line.to_string()
                }
            })
            .collect();
        let joined = out.join("\n");
        assert!(joined.contains(
            "active_border   = { colors = { \"rgba(112233ff)\", \"rgba(eeeeeeee)\" }, angle = 90 },"
        ));
        assert!(joined.contains("inactive_border = \"rgba(abcdef80)\","));

        // Re-parsing the output yields the edited values (full round-trip).
        let g2 = parse(&joined);
        assert_eq!(g2.active_colors[0].to_lua(), "rgba(112233ff)");
        assert_eq!(g2.active_angle, 90);
        assert_eq!(g2.inactive.to_lua(), "rgba(abcdef80)");
    }

    /// Test helper mirroring `read()` but on an in-memory string.
    fn parse(text: &str) -> General {
        let active_line = text
            .lines()
            .find(|l| l.contains("active_border") && !l.contains("inactive"));
        General {
            gaps_in: int_for_key(text, "gaps_in").unwrap_or(0),
            gaps_out: int_for_key(text, "gaps_out").unwrap_or(0),
            border_size: int_for_key(text, "border_size").unwrap_or(0),
            active_angle: active_line.and_then(int_after_angle).unwrap_or(0),
            active_colors: active_line
                .map(|l| all_rgba(l).iter().filter_map(|t| Rgba::parse(t)).collect())
                .unwrap_or_default(),
            inactive: rgba_on_line(text, "inactive_border")
                .and_then(|t| Rgba::parse(&t))
                .unwrap(),
        }
    }
}
