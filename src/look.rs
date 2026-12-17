//! The Hyprland "look": every visual setting the Hyprland tab edits — gaps,
//! border, rounding, opacity, shadow, blur, and animations — as one value.
//!
//! Sources, all under `config/hypr/hypr-conf/`:
//! - `general.lua`     gaps, border size and colors (via [`hypr`]),
//! - `decoration.lua`  rounding, opacity, shadow, blur (via the generic
//!   [`settings`] engine, filtered to a curated list),
//! - `animations.lua`  the global switch and the `hl.animation` leaves.
//!
//! Edits go live immediately through `hyprctl eval` (Hyprland's Lua config
//! has no `keyword`), so the real desktop is the preview. Nothing touches the
//! files until the user keeps the look; reverting re-sends the saved look.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::config::dotfiles_dir;
use crate::hypr::{self, General, Rgba};
use crate::kitty::ThemePreview;
use crate::settings::{self, format_float, Dialect, Setting, Value};

fn conf_dir() -> PathBuf {
    dotfiles_dir().join("config/hypr/hypr-conf")
}

/// One editable property of the look.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    GapsIn,
    GapsOut,
    Rounding,
    RoundingPower,
    BorderSize,
    /// A gradient stop of the focused-window border, by index.
    ActiveColor(usize),
    Angle,
    Inactive,
    ActiveOpacity,
    InactiveOpacity,
    ShadowEnabled,
    ShadowRange,
    ShadowPower,
    ShadowColor,
    BlurEnabled,
    BlurSize,
    BlurPasses,
    BlurVibrancy,
    AnimEnabled,
    AnimDuration,
    WindowStyle,
    WorkspaceStyle,
}

/// How a field is edited and drawn.
pub enum Kind {
    /// A number with its range and h/l (`step`) / H/L (`big`) increments.
    Num { min: f64, max: f64, step: f64, big: f64 },
    Bool,
    Color,
    /// One of a fixed list, cycled with h/l.
    Choice(&'static [&'static str]),
}

const WINDOW_STYLES: &[&str] = &["popin 87%", "popin 60%", "slide", "gnomed"];
const WORKSPACE_STYLES: &[&str] = &["fade", "slide", "slidevert", "slidefade 20%"];

/// Animation leaves each style choice rewrites.
const WINDOW_LEAVES: &[&str] = &["windowsIn", "windowsOut"];
const WORKSPACE_LEAVES: &[&str] = &["workspaces", "workspacesIn", "workspacesOut"];

impl Field {
    pub fn label(self) -> String {
        match self {
            Field::GapsIn => "gaps inside".into(),
            Field::GapsOut => "gaps outside".into(),
            Field::Rounding => "corner radius".into(),
            Field::RoundingPower => "corner shape".into(),
            Field::BorderSize => "thickness".into(),
            Field::ActiveColor(i) => format!("focused color {}", i + 1),
            Field::Angle => "gradient angle".into(),
            Field::Inactive => "unfocused color".into(),
            Field::ActiveOpacity => "focused".into(),
            Field::InactiveOpacity => "unfocused".into(),
            Field::ShadowEnabled | Field::BlurEnabled | Field::AnimEnabled => "enabled".into(),
            Field::ShadowRange => "spread".into(),
            Field::ShadowPower => "falloff".into(),
            Field::ShadowColor => "color".into(),
            Field::BlurSize => "radius".into(),
            Field::BlurPasses => "passes".into(),
            Field::BlurVibrancy => "vibrancy".into(),
            Field::AnimDuration => "duration".into(),
            Field::WindowStyle => "window style".into(),
            Field::WorkspaceStyle => "workspace style".into(),
        }
    }

    /// One line explaining what the setting does.
    pub fn help(self) -> &'static str {
        match self {
            Field::GapsIn => "Space around each window, between neighbors (px).",
            Field::GapsOut => "Space between windows and the screen edge (px).",
            Field::Rounding => "Corner radius in px. 0 = square corners.",
            Field::RoundingPower => "Corner curve: 2 = circular, higher = squarer (squircle).",
            Field::BorderSize => "Border thickness in px.",
            Field::ActiveColor(_) => "A stop of the focused window's border gradient. Enter: color picker.",
            Field::Angle => "Direction the focused border gradient runs, in degrees.",
            Field::Inactive => "Border color of unfocused windows. Enter: color picker.",
            Field::ActiveOpacity => "Opacity of the focused window. 1.00 = solid.",
            Field::InactiveOpacity => "Opacity of unfocused windows. 1.00 = solid.",
            Field::ShadowEnabled => "Drop a shadow behind windows.",
            Field::ShadowRange => "How far the shadow spreads, in px.",
            Field::ShadowPower => "How fast the shadow fades: 1 = soft, 4 = sharp.",
            Field::ShadowColor => "Shadow color; its alpha sets the strength. Enter: color picker.",
            Field::BlurEnabled => "Blur what shows through translucent windows.",
            Field::BlurSize => "Blur radius. Bigger = more frosted.",
            Field::BlurPasses => "Blur passes: smoother, but heavier on the GPU.",
            Field::BlurVibrancy => "Boosts the saturation of the blurred background.",
            Field::AnimEnabled => "Turn every animation on or off.",
            Field::AnimDuration => "Scales all animation durations together. Lower = snappier.",
            Field::WindowStyle => "How windows appear and close.",
            Field::WorkspaceStyle => "How switching workspaces animates.",
        }
    }

    pub fn kind(self) -> Kind {
        let num = |min, max, step, big| Kind::Num { min, max, step, big };
        match self {
            Field::GapsIn => num(0.0, 60.0, 1.0, 5.0),
            Field::GapsOut => num(0.0, 100.0, 1.0, 5.0),
            Field::Rounding => num(0.0, 40.0, 1.0, 5.0),
            Field::RoundingPower => num(2.0, 10.0, 1.0, 2.0),
            Field::BorderSize => num(0.0, 20.0, 1.0, 2.0),
            Field::Angle => num(0.0, 360.0, 5.0, 45.0),
            Field::ActiveOpacity | Field::InactiveOpacity => num(0.1, 1.0, 0.05, 0.1),
            Field::ShadowRange => num(0.0, 100.0, 1.0, 10.0),
            Field::ShadowPower => num(1.0, 4.0, 1.0, 1.0),
            Field::BlurSize => num(1.0, 20.0, 1.0, 3.0),
            Field::BlurPasses => num(1.0, 6.0, 1.0, 1.0),
            Field::BlurVibrancy => num(0.0, 1.0, 0.05, 0.1),
            Field::AnimDuration => num(0.25, 4.0, 0.1, 0.5),
            Field::ShadowEnabled | Field::BlurEnabled | Field::AnimEnabled => Kind::Bool,
            Field::ActiveColor(_) | Field::Inactive | Field::ShadowColor => Kind::Color,
            Field::WindowStyle => Kind::Choice(WINDOW_STYLES),
            Field::WorkspaceStyle => Kind::Choice(WORKSPACE_STYLES),
        }
    }

    /// The `decoration.lua` setting path backing this field, if any.
    fn deco_path(self) -> Option<&'static str> {
        Some(match self {
            Field::Rounding => "decoration.rounding",
            Field::RoundingPower => "decoration.rounding_power",
            Field::ActiveOpacity => "decoration.active_opacity",
            Field::InactiveOpacity => "decoration.inactive_opacity",
            Field::ShadowEnabled => "decoration.shadow.enabled",
            Field::ShadowRange => "decoration.shadow.range",
            Field::ShadowPower => "decoration.shadow.render_power",
            Field::ShadowColor => "decoration.shadow.color",
            Field::BlurEnabled => "decoration.blur.enabled",
            Field::BlurSize => "decoration.blur.size",
            Field::BlurPasses => "decoration.blur.passes",
            Field::BlurVibrancy => "decoration.blur.vibrancy",
            _ => return None,
        })
    }
}

/// A row of the editor: a group header or an editable field.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Row {
    Header(&'static str),
    Field(Field),
}

/// A field's current value, for drawing.
pub enum FieldValue {
    Num(f64),
    Bool(bool),
    Color(Rgba),
    Choice(String),
}

/// One `hl.animation({ … })` line.
#[derive(Clone, PartialEq, Debug)]
pub struct Leaf {
    pub name: String,
    pub enabled: bool,
    /// Speed as saved in the file (the duration scale applies on top).
    pub speed: f64,
    pub bezier: String,
    pub style: Option<String>,
    line: usize,
}

/// The animations file: global switch plus every leaf.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Anim {
    /// `animations = { enabled = … }` and its line, if present.
    pub enabled: Option<(bool, usize)>,
    pub leaves: Vec<Leaf>,
    /// Multiplier applied to every leaf's speed (1.0 = as saved).
    pub scale: f64,
}

impl Anim {
    fn leaf_speed(&self, leaf: &Leaf) -> f64 {
        (leaf.speed * self.scale * 100.0).round() / 100.0
    }

    /// The style shared by `leaves` (the first one that has a style).
    fn style_of(&self, leaves: &[&str]) -> Option<String> {
        self.leaves
            .iter()
            .filter(|l| leaves.contains(&l.name.as_str()))
            .find_map(|l| l.style.clone())
    }

    fn set_style(&mut self, leaves: &[&str], style: &str) {
        for l in self.leaves.iter_mut().filter(|l| leaves.contains(&l.name.as_str())) {
            l.style = Some(style.to_string());
        }
    }

    fn has_any(&self, leaves: &[&str]) -> bool {
        self.leaves.iter().any(|l| leaves.contains(&l.name.as_str()))
    }
}

/// Everything the Hyprland tab edits.
#[derive(Clone, PartialEq)]
pub struct Look {
    pub general: General,
    /// `decoration.lua` settings (only the curated ones are shown).
    pub deco: Vec<Setting>,
    pub anim: Anim,
}

impl Look {
    /// Read the look from the dotfiles.
    pub fn read() -> Result<Look, String> {
        let general = hypr::read()?;
        let deco = settings::load(&[(conf_dir().join("decoration.lua"), Dialect::Equals)]);
        let anim = fs::read_to_string(conf_dir().join("animations.lua"))
            .map(|t| parse_anim(&t))
            .unwrap_or_default();
        Ok(Look { general, deco, anim })
    }

    /// Editor rows in display order; fields missing from the files are left out.
    pub fn rows(&self) -> Vec<Row> {
        use Field::*;
        let mut border = vec![BorderSize];
        border.extend((0..self.general.active_colors.len()).map(ActiveColor));
        border.extend([Angle, Inactive]);
        let groups: Vec<(&'static str, Vec<Field>)> = vec![
            ("Windows", vec![GapsIn, GapsOut, Rounding, RoundingPower]),
            ("Border", border),
            ("Opacity", vec![ActiveOpacity, InactiveOpacity]),
            ("Shadow", vec![ShadowEnabled, ShadowRange, ShadowPower, ShadowColor]),
            ("Blur", vec![BlurEnabled, BlurSize, BlurPasses, BlurVibrancy]),
            ("Animations", vec![AnimEnabled, AnimDuration, WindowStyle, WorkspaceStyle]),
        ];
        let mut rows = Vec::new();
        for (name, fields) in groups {
            let present: Vec<Field> = fields.into_iter().filter(|f| self.get(*f).is_some()).collect();
            if !present.is_empty() {
                rows.push(Row::Header(name));
                rows.extend(present.into_iter().map(Row::Field));
            }
        }
        rows
    }

    fn deco(&self, path: &str) -> Option<&Setting> {
        self.deco.iter().find(|s| s.path() == path)
    }

    fn deco_mut(&mut self, path: &str) -> Option<&mut Setting> {
        self.deco.iter_mut().find(|s| s.path() == path)
    }

    /// A number-valued field as f64 (bools read as 0/1), or `None` if absent.
    pub fn num(&self, f: Field) -> Option<f64> {
        match self.get(f)? {
            FieldValue::Num(n) => Some(n),
            FieldValue::Bool(b) => Some(if b { 1.0 } else { 0.0 }),
            _ => None,
        }
    }

    /// A bool field, `false` when absent.
    pub fn flag(&self, f: Field) -> bool {
        matches!(self.get(f), Some(FieldValue::Bool(true)))
    }

    /// A color field.
    pub fn color(&self, f: Field) -> Option<Rgba> {
        match self.get(f)? {
            FieldValue::Color(c) => Some(c),
            _ => None,
        }
    }

    /// The current value of `f`, or `None` if the config doesn't define it.
    pub fn get(&self, f: Field) -> Option<FieldValue> {
        let g = &self.general;
        Some(match f {
            Field::GapsIn => FieldValue::Num(g.gaps_in as f64),
            Field::GapsOut => FieldValue::Num(g.gaps_out as f64),
            Field::BorderSize => FieldValue::Num(g.border_size as f64),
            Field::Angle => FieldValue::Num(g.active_angle as f64),
            Field::ActiveColor(i) => FieldValue::Color(*g.active_colors.get(i)?),
            Field::Inactive => FieldValue::Color(g.inactive),
            Field::AnimEnabled => FieldValue::Bool(self.anim.enabled?.0),
            Field::AnimDuration if self.anim.leaves.is_empty() => return None,
            Field::AnimDuration => FieldValue::Num(self.anim.scale),
            Field::WindowStyle if !self.anim.has_any(WINDOW_LEAVES) => return None,
            Field::WindowStyle => FieldValue::Choice(self.anim.style_of(WINDOW_LEAVES).unwrap_or_default()),
            Field::WorkspaceStyle if !self.anim.has_any(WORKSPACE_LEAVES) => return None,
            Field::WorkspaceStyle => {
                FieldValue::Choice(self.anim.style_of(WORKSPACE_LEAVES).unwrap_or_default())
            }
            _ => match &self.deco(f.deco_path()?)?.value {
                Value::Int(n) => FieldValue::Num(*n as f64),
                Value::Float(x) => FieldValue::Num(*x),
                Value::Bool(b) => FieldValue::Bool(*b),
                Value::Color(c) => FieldValue::Color(*c),
                Value::Text(_) => return None,
            },
        })
    }

    /// Step a field: numbers move by `steps` × step (`big` when `coarse`),
    /// bools toggle, choices cycle. Colors are edited via [`Look::color_mut`].
    pub fn adjust(&mut self, f: Field, steps: i64, coarse: bool) {
        match (f.kind(), self.get(f)) {
            (Kind::Num { min, max, step, big }, Some(FieldValue::Num(cur))) => {
                let inc = if coarse { big } else { step };
                let v = (cur + steps as f64 * inc).clamp(min, max);
                self.set_num(f, (v * 100.0).round() / 100.0);
            }
            (Kind::Bool, Some(FieldValue::Bool(b))) => self.set_bool(f, !b),
            (Kind::Choice(opts), Some(FieldValue::Choice(cur))) => {
                let i = opts.iter().position(|o| *o == cur);
                let next = match i {
                    Some(i) => (i as i64 + steps.signum()).rem_euclid(opts.len() as i64) as usize,
                    None => 0,
                };
                let leaves = if f == Field::WindowStyle { WINDOW_LEAVES } else { WORKSPACE_LEAVES };
                self.anim.set_style(leaves, opts[next]);
            }
            _ => {}
        }
    }

    fn set_num(&mut self, f: Field, v: f64) {
        let g = &mut self.general;
        match f {
            Field::GapsIn => g.gaps_in = v as i64,
            Field::GapsOut => g.gaps_out = v as i64,
            Field::BorderSize => g.border_size = v as i64,
            Field::Angle => g.active_angle = v as i64,
            Field::AnimDuration => self.anim.scale = v,
            _ => {
                if let Some(s) = f.deco_path().and_then(|p| self.deco_mut(p)) {
                    s.value = match s.value {
                        Value::Int(_) => Value::Int(v.round() as i64),
                        _ => Value::Float(v),
                    };
                }
            }
        }
    }

    fn set_bool(&mut self, f: Field, b: bool) {
        if f == Field::AnimEnabled {
            if let Some((v, _)) = self.anim.enabled.as_mut() {
                *v = b;
            }
        } else if let Some(s) = f.deco_path().and_then(|p| self.deco_mut(p)) {
            s.value = Value::Bool(b);
        }
    }

    /// Mutable access to a color field, for the RGB picker.
    pub fn color_mut(&mut self, f: Field) -> Option<&mut Rgba> {
        match f {
            Field::ActiveColor(i) => self.general.active_colors.get_mut(i),
            Field::Inactive => Some(&mut self.general.inactive),
            _ => match &mut self.deco_mut(f.deco_path()?)?.value {
                Value::Color(c) => Some(c),
                _ => None,
            },
        }
    }

    /// Recolor borders and shadow from a kitty theme so terminal and window
    /// chrome match: blue → magenta gradient, bright-black unfocused border,
    /// shadow in the theme background (keeping the current shadow strength).
    pub fn sync_kitty(&mut self, t: &ThemePreview) {
        let solid = |(r, g, b): (u8, u8, u8)| Rgba { r, g, b, a: 0xff };
        self.general.active_colors = vec![solid(t.colors[4]), solid(t.colors[5])];
        self.general.inactive = solid(t.colors[8]);
        if let Some(c) = self.color_mut(Field::ShadowColor) {
            let a = c.a;
            *c = Rgba { a, ..solid(t.background) };
        }
    }

    /// The whole look as a Lua chunk for `hyprctl eval`.
    pub fn to_lua(&self) -> String {
        let g = &self.general;
        let colors: Vec<String> = g.active_colors.iter().map(|c| format!("\"{}\"", c.to_lua())).collect();
        let mut config = format!(
            "general = {{ gaps_in = {}, gaps_out = {}, border_size = {}, col = {{ active_border = {{ colors = {{ {} }}, angle = {} }}, inactive_border = \"{}\" }} }}",
            g.gaps_in,
            g.gaps_out,
            g.border_size,
            colors.join(", "),
            g.active_angle,
            g.inactive.to_lua()
        );
        let deco: Vec<(Vec<&str>, String)> = self
            .deco
            .iter()
            .map(|s| {
                let mut path: Vec<&str> = s.section.split('.').filter(|p| !p.is_empty()).collect();
                path.push(&s.key);
                (path, lua_value(&s.value))
            })
            .collect();
        if !deco.is_empty() {
            config.push_str(", ");
            config.push_str(&nested_lua(&deco));
        }
        if let Some((on, _)) = self.anim.enabled {
            config.push_str(&format!(", animations = {{ enabled = {on} }}"));
        }

        let mut out = format!("hl.config({{ {config} }})");
        for l in &self.anim.leaves {
            out.push_str(&format!(
                "\nhl.animation({{ leaf = \"{}\", enabled = {}, speed = {}, bezier = \"{}\"{} }})",
                l.name,
                l.enabled,
                format_speed(self.anim.leaf_speed(l)),
                l.bezier,
                l.style.as_ref().map(|s| format!(", style = \"{s}\"")).unwrap_or_default()
            ));
        }
        out
    }

    /// Send the look to the running Hyprland.
    pub fn push_live(&self) -> Result<(), String> {
        let out = Command::new("hyprctl")
            .args(["eval", &self.to_lua()])
            .output()
            .map_err(|e| format!("could not run hyprctl: {e}"))?;
        let text = String::from_utf8_lossy(&out.stdout);
        if out.status.success() && !text.contains("error") {
            Ok(())
        } else {
            Err(text.trim().lines().next().unwrap_or("hyprctl eval failed").to_string())
        }
    }

    /// Write every field that differs from `saved` back to its file.
    pub fn save(&self, saved: &Look) -> Result<(), String> {
        if self.general != saved.general {
            hypr::write(&self.general)?;
        }
        for (cur, old) in self.deco.iter().zip(&saved.deco) {
            if cur.value != old.value {
                settings::write_value(cur, &cur.value)?;
            }
        }
        if self.anim != saved.anim {
            let path = conf_dir().join("animations.lua");
            let text = fs::read_to_string(&path).map_err(|e| format!("read animations.lua: {e}"))?;
            fs::write(&path, write_anim(&text, &self.anim)).map_err(|e| format!("write animations.lua: {e}"))?;
        }
        Ok(())
    }
}

/// Render a value as Lua source.
fn lua_value(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Float(f) => format_float(*f),
        Value::Bool(b) => b.to_string(),
        Value::Color(c) => format!("\"{}\"", c.to_lua()),
        Value::Text(t) => format!("\"{t}\""),
    }
}

/// Build nested Lua tables from `(path, value)` pairs, keeping first-seen order:
/// `[(["a","b"], "1"), (["a","c"], "2")]` → `a = { b = 1, c = 2 }`.
fn nested_lua(pairs: &[(Vec<&str>, String)]) -> String {
    let mut keys: Vec<&str> = Vec::new();
    for (path, _) in pairs {
        if !keys.contains(&path[0]) {
            keys.push(path[0]);
        }
    }
    let parts: Vec<String> = keys
        .into_iter()
        .map(|k| {
            let group: Vec<&(Vec<&str>, String)> = pairs.iter().filter(|(p, _)| p[0] == k).collect();
            match group.as_slice() {
                [(p, v)] if p.len() == 1 => format!("{k} = {v}"),
                _ => {
                    let inner: Vec<(Vec<&str>, String)> = group
                        .iter()
                        .filter(|(p, _)| p.len() > 1)
                        .map(|(p, v)| (p[1..].to_vec(), v.clone()))
                        .collect();
                    format!("{k} = {{ {} }}", nested_lua(&inner))
                }
            }
        })
        .collect();
    parts.join(", ")
}

/// Speeds without trailing zeros: `4.10` → `4.1`, `10.00` → `10`.
fn format_speed(f: f64) -> String {
    let s = format!("{f:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The raw value of `key = …` inside a Lua table literal on one line:
/// a quoted string's contents, or the bare token up to `,` / `}`.
/// Returns the value and its byte range (quotes included).
fn field(line: &str, key: &str) -> Option<(String, std::ops::Range<usize>)> {
    let mut from = 0;
    while let Some(i) = line[from..].find(key).map(|i| i + from) {
        let before_ok = i == 0 || matches!(line.as_bytes()[i - 1], b' ' | b'{' | b',' | b'(');
        let rest = &line[i + key.len()..];
        let eq = rest.len() - rest.trim_start().len();
        if before_ok && rest.trim_start().starts_with('=') {
            let after_eq = &rest[eq + 1..];
            let ws = after_eq.len() - after_eq.trim_start().len();
            let start = i + key.len() + eq + 1 + ws;
            let tail = &line[start..];
            return if let Some(q) = tail.strip_prefix('"') {
                let end = q.find('"')?;
                Some((q[..end].to_string(), start..start + end + 2))
            } else {
                let end = tail.find([',', '}']).unwrap_or(tail.len());
                Some((tail[..end].trim().to_string(), start..start + tail[..end].trim_end().len()))
            };
        }
        from = i + key.len();
    }
    None
}

/// Replace the value of `key` on a line (`raw` is inserted verbatim).
fn set_field(line: &str, key: &str, raw: &str) -> String {
    match field(line, key) {
        Some((_, r)) => format!("{}{raw}{}", &line[..r.start], &line[r.end..]),
        None => line.to_string(),
    }
}

/// Parse `animations.lua`.
fn parse_anim(text: &str) -> Anim {
    let mut anim = Anim { scale: 1.0, ..Anim::default() };
    for (i, line) in text.lines().enumerate() {
        let t = line.trim_start();
        if t.starts_with("--") {
            continue;
        }
        if t.starts_with("hl.animation(") {
            let get = |k| field(line, k).map(|(v, _)| v);
            if let (Some(name), Some(speed)) = (get("leaf"), get("speed").and_then(|s| s.parse().ok())) {
                anim.leaves.push(Leaf {
                    name,
                    enabled: get("enabled").as_deref() != Some("false"),
                    speed,
                    bezier: get("bezier").unwrap_or_else(|| "default".into()),
                    style: get("style"),
                    line: i,
                });
            }
        } else if t.contains("animations") && anim.enabled.is_none() {
            if let Some((v, _)) = field(line, "enabled") {
                anim.enabled = Some((v == "true", i));
            }
        }
    }
    anim
}

/// Rewrite `animations.lua` with the anim's values, line by line.
fn write_anim(text: &str, anim: &Anim) -> String {
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if let Some((on, i)) = anim.enabled {
        if let Some(l) = lines.get_mut(i) {
            *l = set_field(l, "enabled", &on.to_string());
        }
    }
    for leaf in &anim.leaves {
        let Some(l) = lines.get_mut(leaf.line) else { continue };
        let mut new = set_field(l, "speed", &format_speed(anim.leaf_speed(leaf)));
        if let Some(style) = &leaf.style {
            if field(&new, "style").is_some() {
                new = set_field(&new, "style", &format!("\"{style}\""));
            } else if let Some(close) = new.rfind('}') {
                let head = new[..close].trim_end();
                new = format!("{head}, style = \"{style}\" {}", &new[close..]);
            }
        }
        *l = new;
    }
    let mut out = lines.join("\n");
    if text.ends_with('\n') {
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANIM: &str = "hl.config({ animations = { enabled = true } })\n\n\
hl.animation({ leaf = \"windows\",    enabled = true, speed = 4.79, bezier = \"easeOutQuint\"  })\n\
hl.animation({ leaf = \"windowsIn\",  enabled = true, speed = 4.1,  bezier = \"easeOutQuint\", style = \"popin 87%\" })\n\
hl.animation({ leaf = \"workspaces\", enabled = true, speed = 1.94, bezier = \"almostLinear\" })\n";

    #[test]
    fn parses_animation_leaves() {
        let a = parse_anim(ANIM);
        assert_eq!(a.enabled, Some((true, 0)));
        assert_eq!(a.leaves.len(), 3);
        assert_eq!(a.leaves[1].name, "windowsIn");
        assert_eq!(a.leaves[1].speed, 4.1);
        assert_eq!(a.leaves[1].style.as_deref(), Some("popin 87%"));
        assert_eq!(a.leaves[2].style, None);
    }

    #[test]
    fn writes_scaled_speeds_and_styles_keeping_layout() {
        let mut a = parse_anim(ANIM);
        a.scale = 0.5;
        a.enabled = Some((false, 0));
        a.set_style(WINDOW_LEAVES, "slide");
        a.set_style(WORKSPACE_LEAVES, "slidevert");
        let out = write_anim(ANIM, &a);
        assert_eq!(
            out,
            "hl.config({ animations = { enabled = false } })\n\n\
hl.animation({ leaf = \"windows\",    enabled = true, speed = 2.4, bezier = \"easeOutQuint\"  })\n\
hl.animation({ leaf = \"windowsIn\",  enabled = true, speed = 2.05,  bezier = \"easeOutQuint\", style = \"slide\" })\n\
hl.animation({ leaf = \"workspaces\", enabled = true, speed = 0.97, bezier = \"almostLinear\", style = \"slidevert\" })\n"
        );
    }

    #[test]
    fn field_matches_whole_keys_only() {
        // `enabled` must not match inside another key, and `leaf` not inside a value.
        let line = "hl.animation({ leaf = \"fadeLayersIn\", enabled = true, speed = 1.79 })";
        assert_eq!(field(line, "leaf").map(|f| f.0).as_deref(), Some("fadeLayersIn"));
        assert_eq!(field(line, "speed").map(|f| f.0).as_deref(), Some("1.79"));
        assert_eq!(set_field(line, "speed", "2"), line.replace("1.79", "2"));
    }

    #[test]
    fn nests_decoration_tables() {
        let pairs = vec![
            (vec!["decoration", "rounding"], "8".to_string()),
            (vec!["decoration", "shadow", "enabled"], "true".to_string()),
            (vec!["decoration", "shadow", "range"], "10".to_string()),
        ];
        assert_eq!(
            nested_lua(&pairs),
            "decoration = { rounding = 8, shadow = { enabled = true, range = 10 } }"
        );
    }

    #[test]
    fn speed_formatting() {
        assert_eq!(format_speed(4.10), "4.1");
        assert_eq!(format_speed(10.0), "10");
        assert_eq!(format_speed(2.395), "2.4");
    }
}
