//! Generic typed config engine.
//!
//! Parses config files into a flat list of [`Setting`]s — each a `key = value`
//! (or `key value`) assignment with an inferred [`Value`] type and its source
//! line — and writes a single value back by rewriting just that line, leaving
//! all surrounding formatting (indentation, trailing commas, comments) intact.
//!
//! This is the breadth engine behind the editors: numbers become sliders,
//! bools become toggles, colors open the RGB picker, everything else is text.

use std::fs;
use std::path::{Path, PathBuf};

use crate::hypr::Rgba;

/// A typed configuration value.
#[derive(Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Color(Rgba),
    Text(String),
}

impl Value {
    /// Short type tag for the UI.
    pub fn kind(&self) -> &'static str {
        match self {
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Bool(_) => "bool",
            Value::Color(_) => "color",
            Value::Text(_) => "text",
        }
    }
}

/// How a file separates keys from values.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    /// `key = value,` — Hyprland Lua tables and hyprlang `.conf`.
    Equals,
    /// `key value` — kitty.conf style (whitespace separated).
    /// Used by the Kitty settings editor.
    #[allow(dead_code)]
    Space,
}

/// One editable assignment found in a config file.
#[derive(Clone, PartialEq)]
pub struct Setting {
    /// File this setting lives in (for write-back).
    pub file: PathBuf,
    /// Dotted nesting path of enclosing tables (e.g. `decoration.blur`).
    pub section: String,
    /// The assignment's key.
    pub key: String,
    /// 0-based line index within the file.
    pub line: usize,
    /// Current typed value.
    pub value: Value,
}

impl Setting {
    /// `section.key` (or just `key` at the top level), for display/dedup.
    pub fn path(&self) -> String {
        if self.section.is_empty() {
            self.key.clone()
        } else {
            format!("{}.{}", self.section, self.key)
        }
    }
}

/// Load and parse a set of `(file, dialect)` sources into one flat list.
/// Files that can't be read are skipped.
pub fn load(sources: &[(PathBuf, Dialect)]) -> Vec<Setting> {
    sources
        .iter()
        .filter_map(|(path, dialect)| {
            fs::read_to_string(path).ok().map(|text| parse(path, &text, *dialect))
        })
        .flatten()
        .collect()
}

/// Parse a file's text into settings, tracking nested-table sections.
pub fn parse(file: &Path, text: &str, dialect: Dialect) -> Vec<Setting> {
    let mut stack: Vec<String> = Vec::new(); // table names; "" = anonymous
    let mut out = Vec::new();

    for (i, raw) in text.lines().enumerate() {
        let line = strip_comment(raw.trim());
        let opens = line.matches('{').count();
        let closes = line.matches('}').count();
        let net = opens as i64 - closes as i64;

        if let Some((lhs, rhs)) = split_assign(line, dialect) {
            let key = lhs.trim().to_string();
            let val = rhs.trim().trim_end_matches(',').trim();

            if val.starts_with('{') {
                // A table value: either opens a sub-table (multi-line) or is a
                // single-line table we treat as complex and skip.
                if net > 0 {
                    stack.push(key);
                    push_anon(&mut stack, net - 1);
                }
                continue;
            }

            if !key.is_empty() {
                if let Some(value) = parse_value(val) {
                    let section = stack.iter().filter(|s| !s.is_empty()).cloned()
                        .collect::<Vec<_>>().join(".");
                    out.push(Setting { file: file.to_path_buf(), section, key, line: i, value });
                }
            }
            // A scalar assignment can still close braces on the same line.
            if net < 0 {
                pop(&mut stack, -net);
            }
            continue;
        }

        // Non-assignment line: adjust the table stack by its net braces.
        if net > 0 {
            push_anon(&mut stack, net);
        } else if net < 0 {
            pop(&mut stack, -net);
        }
    }

    out
}

/// Write `value` back to `setting`'s line, preserving all surrounding text.
pub fn write_value(setting: &Setting, value: &Value) -> Result<(), String> {
    let text = fs::read_to_string(&setting.file)
        .map_err(|e| format!("read {}: {e}", setting.file.display()))?;
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let line = lines
        .get(setting.line)
        .ok_or_else(|| "line out of range".to_string())?;

    lines[setting.line] = rewrite_line(line, value)?;

    let mut body = lines.join("\n");
    if text.ends_with('\n') {
        body.push('\n');
    }
    fs::write(&setting.file, body).map_err(|e| format!("write {}: {e}", setting.file.display()))
}

/// Replace just the value token on an assignment line.
fn rewrite_line(line: &str, value: &Value) -> Result<String, String> {
    let sep = line.find('=').map(|i| (i, 1)).or_else(|| {
        // Space dialect: split after the key's run of non-space characters.
        let trimmed_start = line.len() - line.trim_start().len();
        let after_key = line[trimmed_start..].find(char::is_whitespace)?;
        Some((trimmed_start + after_key, 0))
    });
    let (sep_idx, sep_len) = sep.ok_or_else(|| "no assignment on line".to_string())?;

    let prefix = &line[..sep_idx + sep_len];
    let rest = &line[sep_idx + sep_len..];
    let lead_ws: String = rest.chars().take_while(|c| c.is_whitespace()).collect();
    let after = &rest[lead_ws.len()..];

    // Keep a trailing comma + anything after it (e.g. inline comments).
    let (_old, trailing) = match after.rfind(',') {
        Some(c) => (&after[..c], &after[c..]),
        None => (after, ""),
    };

    let quoted = after.starts_with('"');
    Ok(format!("{prefix}{lead_ws}{}{trailing}", render_value(value, quoted)))
}

/// Render a value into source text, re-quoting if the original was quoted.
fn render_value(value: &Value, quoted: bool) -> String {
    match value {
        Value::Int(n) => n.to_string(),
        Value::Float(f) => format_float(*f),
        Value::Bool(b) => b.to_string(),
        Value::Color(c) => quote(c.to_lua(), quoted),
        Value::Text(t) => quote(t.clone(), quoted),
    }
}

fn quote(s: String, quoted: bool) -> String {
    if quoted {
        format!("\"{s}\"")
    } else {
        s
    }
}

/// Format a float keeping at least one decimal place (so `1.0` stays a float).
fn format_float(f: f64) -> String {
    let s = format!("{f:.2}");
    let s = s.trim_end_matches('0');
    if s.ends_with('.') {
        format!("{s}0")
    } else {
        s.to_string()
    }
}

/// Infer a typed value from a value token.
fn parse_value(val: &str) -> Option<Value> {
    match val {
        "true" => return Some(Value::Bool(true)),
        "false" => return Some(Value::Bool(false)),
        _ => {}
    }
    if val.starts_with("rgba(") || val.starts_with("rgb(") {
        return Rgba::parse(val).map(Value::Color);
    }
    if let Some(inner) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        // A quoted rgba string is still a color.
        if let Some(c) = Rgba::parse(inner) {
            return Some(Value::Color(c));
        }
        return Some(Value::Text(inner.to_string()));
    }
    if let Ok(n) = val.parse::<i64>() {
        return Some(Value::Int(n));
    }
    if val.contains('.') {
        if let Ok(f) = val.parse::<f64>() {
            return Some(Value::Float(f));
        }
    }
    if val.is_empty() {
        None
    } else {
        Some(Value::Text(val.to_string()))
    }
}

/// Split a line into (key, value) for the given dialect, if it is an
/// assignment. Returns `None` for table-close lines, comments, etc.
fn split_assign(line: &str, dialect: Dialect) -> Option<(&str, &str)> {
    match dialect {
        Dialect::Equals => {
            let (lhs, rhs) = line.split_once('=')?;
            // Reject `==`, `>=`, function calls, etc. by requiring a bare key.
            if lhs.trim().is_empty() || !is_key(lhs.trim()) {
                return None;
            }
            Some((lhs, rhs))
        }
        Dialect::Space => {
            let line = line.trim();
            let key_end = line.find(char::is_whitespace)?;
            let key = &line[..key_end];
            if !is_key(key) {
                return None;
            }
            Some((key, &line[key_end..]))
        }
    }
}

/// Whether `s` looks like a plain identifier key (letters, digits, `_`, `-`).
fn is_key(s: &str) -> bool {
    !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && s.chars().next().map(|c| c.is_ascii_alphabetic()).unwrap_or(false)
}

/// Drop a trailing line comment (`#` or `--`).
fn strip_comment(line: &str) -> &str {
    let mut cut = line.len();
    if let Some(i) = line.find('#') {
        cut = cut.min(i);
    }
    if let Some(i) = line.find("--") {
        cut = cut.min(i);
    }
    line[..cut].trim_end()
}

fn push_anon(stack: &mut Vec<String>, n: i64) {
    for _ in 0..n {
        stack.push(String::new());
    }
}

fn pop(stack: &mut Vec<String>, n: i64) {
    for _ in 0..n {
        stack.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const DECORATION: &str = "\
hl.config({
    decoration = {
        rounding = 10,
        active_opacity = 1.0,
        inactive_opacity = 0.95,
        dim_inactive = true,

        blur = {
            enabled = true,
            size = 3,
            passes = 2,
        },
    },
})";

    fn parse_str(text: &str) -> Vec<Setting> {
        parse(&PathBuf::from("x.lua"), text, Dialect::Equals)
    }

    #[test]
    fn parses_nested_sections_and_types() {
        let s = parse_str(DECORATION);
        let get = |path: &str| s.iter().find(|x| x.path() == path).unwrap();

        assert!(matches!(get("decoration.rounding").value, Value::Int(10)));
        assert!(matches!(get("decoration.active_opacity").value, Value::Float(_)));
        assert!(matches!(get("decoration.dim_inactive").value, Value::Bool(true)));
        // Nested one level deeper.
        assert!(matches!(get("decoration.blur.enabled").value, Value::Bool(true)));
        assert!(matches!(get("decoration.blur.size").value, Value::Int(3)));
    }

    #[test]
    fn rewrites_only_the_value_keeping_formatting() {
        assert_eq!(rewrite_line("        rounding = 10,", &Value::Int(14)).unwrap(), "        rounding = 10,".replace("10", "14"));
        assert_eq!(rewrite_line("        active_opacity = 1.0,", &Value::Float(0.8)).unwrap(), "        active_opacity = 0.8,");
        assert_eq!(rewrite_line("        enabled = true,", &Value::Bool(false)).unwrap(), "        enabled = false,");
    }

    #[test]
    fn float_formatting_stays_float() {
        assert_eq!(format_float(1.0), "1.0");
        assert_eq!(format_float(0.95), "0.95");
        assert_eq!(format_float(0.5), "0.5");
    }

    #[test]
    fn requoting_colors_and_text() {
        // Quoted source keeps quotes; bare stays bare.
        assert_eq!(
            rewrite_line("        inactive_border = \"rgba(595959aa)\",", &Value::Color(Rgba { r: 1, g: 2, b: 3, a: 4 })).unwrap(),
            "        inactive_border = \"rgba(01020304)\","
        );
        assert_eq!(
            rewrite_line("        layout = \"dwindle\",", &Value::Text("master".into())).unwrap(),
            "        layout = \"master\","
        );
    }

    #[test]
    fn ignores_table_open_and_close_lines() {
        // No scalar settings should be produced for pure structural lines.
        let s = parse_str("hl.config({\n    general = {\n    },\n})");
        assert!(s.is_empty());
    }

    #[test]
    fn space_dialect_for_kitty() {
        let kitty = "font_size 14.5\nbackground_opacity 0.95\ncursor_shape block";
        let s = parse(&PathBuf::from("kitty.conf"), kitty, Dialect::Space);
        assert!(matches!(s.iter().find(|x| x.key == "font_size").unwrap().value, Value::Float(_)));
        assert!(matches!(s.iter().find(|x| x.key == "background_opacity").unwrap().value, Value::Float(_)));
        assert!(matches!(&s.iter().find(|x| x.key == "cursor_shape").unwrap().value, Value::Text(t) if t == "block"));
    }
}
