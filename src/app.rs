//! Application state and the actions wired to key presses.

use std::process::Command;

use crate::backups::{self, Backup};
use std::path::PathBuf;

use crate::config::{dotfiles_dir, LinkStatus, Mapping, MAPPINGS};
use crate::hypr::{self, General, NumField, Rgba};
use crate::kitty::{self, ThemePreview};
use crate::settings::{self, Dialect, Setting, Value};

/// Which panel is currently focused.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Configs,
    Backups,
    Appearance,
    Hyprland,
}

/// How far a page-jump moves the selection.
const PAGE: usize = 10;

/// One editable row in the Hyprland designer.
#[derive(Clone, PartialEq, Eq)]
pub enum HyprRow {
    /// A numeric field (gaps, border size, gradient angle) — bespoke general.lua.
    Num(NumField),
    /// A gradient stop of the active border, by index — bespoke general.lua.
    ActiveColor(usize),
    /// The inactive border color — bespoke general.lua.
    Inactive,
    /// A non-selectable section header for the generic settings below it.
    Header(String),
    /// A generic setting from any other hypr-conf file, by index.
    Generic(usize),
}

impl HyprRow {
    /// Whether this row can hold the selection (headers cannot).
    fn selectable(&self) -> bool {
        !matches!(self, HyprRow::Header(_))
    }
}

/// Round to two decimals, keeping float steps from accumulating drift.
fn round2(f: f64) -> f64 {
    (f * 100.0).round() / 100.0
}

/// The generic Hyprland config sources: every `hypr-conf/*.lua` except
/// `general.lua`, which is handled by the bespoke gaps/border/gradient widgets.
pub fn hypr_generic_sources() -> Vec<(PathBuf, Dialect)> {
    let dir = dotfiles_dir().join("config/hypr/hypr-conf");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "lua")
                && p.file_name().is_some_and(|n| n != "general.lua")
        })
        .collect();
    files.sort();
    files.into_iter().map(|p| (p, Dialect::Equals)).collect()
}

/// A destructive action awaiting y/n confirmation. Holds the backup index it
/// applies to (the list is stable between prompt and confirmation).
#[derive(Clone, Copy)]
pub enum Pending {
    Restore(usize),
    Delete(usize),
}

/// A computed row in the Configs view: a mapping plus its current status.
pub struct ConfigRow {
    pub mapping: &'static Mapping,
    pub status: LinkStatus,
}

/// Top-level TUI state.
pub struct App {
    pub tab: Tab,
    pub configs: Vec<ConfigRow>,
    pub backups: Vec<Backup>,
    /// Available kitty theme names (Appearance tab).
    pub themes: Vec<String>,
    /// The currently applied kitty theme, if any.
    pub current_theme: Option<String>,
    /// Cached color preview of the highlighted theme.
    pub theme_preview: Option<ThemePreview>,
    /// Working (possibly edited) Hyprland general settings.
    pub hypr_work: Option<General>,
    /// Last-saved Hyprland settings, for dirty detection.
    pub hypr_saved: Option<General>,
    /// Generic settings from the other hypr-conf files (working copy).
    pub hypr_settings: Vec<Setting>,
    /// Last-saved generic settings, for dirty detection.
    pub hypr_settings_saved: Vec<Setting>,
    /// Whether the selected color row is in channel-editing mode.
    pub editing_color: bool,
    /// Which RGBA channel (0..4) is being edited.
    pub color_channel: usize,
    pub selected: usize,
    /// Transient one-line message shown in the status bar.
    pub message: String,
    /// A destructive action awaiting confirmation, if any.
    pub pending: Option<Pending>,
    pub should_quit: bool,
}

impl App {
    /// Build the app and take an initial snapshot of the filesystem.
    pub fn new() -> Self {
        let mut app = App {
            tab: Tab::Configs,
            configs: Vec::new(),
            backups: Vec::new(),
            themes: Vec::new(),
            current_theme: None,
            theme_preview: None,
            hypr_work: None,
            hypr_saved: None,
            hypr_settings: Vec::new(),
            hypr_settings_saved: Vec::new(),
            editing_color: false,
            color_channel: 0,
            selected: 0,
            message: "ready".into(),
            pending: None,
            should_quit: false,
        };
        app.refresh();
        app
    }

    /// Re-scan symlink statuses and backup archives from disk.
    pub fn refresh(&mut self) {
        self.configs = MAPPINGS
            .iter()
            .map(|m| ConfigRow { mapping: m, status: m.status() })
            .collect();
        self.backups = backups::list();
        self.themes = kitty::list_themes();
        self.current_theme = kitty::current_theme();
        self.load_hypr();
        self.clamp_selection();
        self.update_preview();
    }

    /// Load Hyprland settings from disk, keeping any unsaved edits in progress.
    fn load_hypr(&mut self) {
        let keep_edits = self.hypr_dirty();
        let disk = hypr::read().ok();
        let generic = settings::load(&hypr_generic_sources());
        self.hypr_saved = disk.clone();
        self.hypr_settings_saved = generic.clone();
        if !keep_edits {
            self.hypr_work = disk;
            self.hypr_settings = generic;
        }
    }

    /// Whether the working Hyprland settings differ from what's saved.
    pub fn hypr_dirty(&self) -> bool {
        let bespoke = matches!((&self.hypr_work, &self.hypr_saved), (Some(w), Some(s)) if w != s);
        bespoke || self.hypr_settings != self.hypr_settings_saved
    }

    /// The editable rows of the Hyprland designer, in display order.
    pub fn hypr_rows(&self) -> Vec<HyprRow> {
        let Some(w) = &self.hypr_work else { return Vec::new() };
        let mut rows = vec![
            HyprRow::Header("general".into()),
            HyprRow::Num(NumField::GapsIn),
            HyprRow::Num(NumField::GapsOut),
            HyprRow::Num(NumField::BorderSize),
            HyprRow::Num(NumField::Angle),
        ];
        rows.extend((0..w.active_colors.len()).map(HyprRow::ActiveColor));
        rows.push(HyprRow::Inactive);

        // Generic settings, grouped by section with a header per group.
        let mut last_section: Option<&str> = None;
        for (i, s) in self.hypr_settings.iter().enumerate() {
            let section = if s.section.is_empty() { "misc" } else { &s.section };
            if last_section != Some(section) {
                rows.push(HyprRow::Header(section.to_string()));
                last_section = Some(section);
            }
            rows.push(HyprRow::Generic(i));
        }
        rows
    }

    /// The currently highlighted Hyprland row.
    pub fn current_row(&self) -> Option<HyprRow> {
        self.hypr_rows().get(self.selected).cloned()
    }

    /// Number of rows in the currently focused list.
    fn len(&self) -> usize {
        match self.tab {
            Tab::Configs => self.configs.len(),
            Tab::Backups => self.backups.len(),
            Tab::Appearance => self.themes.len(),
            Tab::Hyprland => self.hypr_rows().len(),
        }
    }

    /// Recompute the cached theme preview for the current selection.
    fn update_preview(&mut self) {
        self.theme_preview = match self.tab {
            Tab::Appearance => self.themes.get(self.selected).and_then(|n| kitty::preview(n)),
            _ => None,
        };
    }

    fn clamp_selection(&mut self) {
        let len = self.len();
        if len == 0 {
            self.selected = 0;
        } else if self.selected >= len {
            self.selected = len - 1;
        }
    }

    pub fn next(&mut self) {
        self.step(1);
    }

    pub fn prev(&mut self) {
        self.step(-1);
    }

    /// Move the selection by `dir`, skipping non-selectable header rows.
    fn step(&mut self, dir: i64) {
        let len = self.len();
        if len == 0 {
            return;
        }
        let rows = (self.tab == Tab::Hyprland).then(|| self.hypr_rows());
        let mut idx = self.selected as i64;
        for _ in 0..len {
            idx = (idx + dir).rem_euclid(len as i64);
            match &rows {
                Some(r) if !r[idx as usize].selectable() => continue,
                _ => break,
            }
        }
        self.selected = idx as usize;
        self.update_preview();
    }

    /// Jump down a page (saturating at the end of the list).
    pub fn page_down(&mut self) {
        let len = self.len();
        if len > 0 {
            self.selected = (self.selected + PAGE).min(len - 1);
        }
        self.snap_selectable();
        self.update_preview();
    }

    /// Jump up a page (saturating at the top).
    pub fn page_up(&mut self) {
        self.selected = self.selected.saturating_sub(PAGE);
        self.snap_selectable();
        self.update_preview();
    }

    /// Nudge the selection forward off a header onto a real row.
    fn snap_selectable(&mut self) {
        if self.tab != Tab::Hyprland {
            return;
        }
        let rows = self.hypr_rows();
        let len = rows.len();
        if len == 0 {
            return;
        }
        let mut idx = self.selected.min(len - 1);
        for _ in 0..len {
            if rows[idx].selectable() {
                break;
            }
            idx = (idx + 1) % len;
        }
        self.selected = idx;
    }

    pub fn switch_tab(&mut self) {
        self.tab = match self.tab {
            Tab::Configs => Tab::Backups,
            Tab::Backups => Tab::Appearance,
            Tab::Appearance => Tab::Hyprland,
            Tab::Hyprland => Tab::Configs,
        };
        self.selected = 0;
        self.editing_color = false;
        // Land on the active theme when entering the Appearance tab.
        if self.tab == Tab::Appearance {
            if let Some(cur) = &self.current_theme {
                if let Some(i) = self.themes.iter().position(|t| t == cur) {
                    self.selected = i;
                }
            }
        }
        self.snap_selectable();
        self.update_preview();
    }

    /// Apply the highlighted kitty theme.
    pub fn apply_theme(&mut self) {
        if self.tab != Tab::Appearance {
            return;
        }
        if let Some(name) = self.themes.get(self.selected).cloned() {
            self.message = match kitty::apply(&name) {
                Ok(msg) => format!("✓ {msg}"),
                Err(e) => format!("✗ {e}"),
            };
            self.current_theme = kitty::current_theme();
        }
    }

    /// The color the highlighted row edits, if it is a color row.
    pub fn current_color(&self) -> Option<Rgba> {
        match self.current_row()? {
            HyprRow::ActiveColor(i) => self.hypr_work.as_ref()?.active_colors.get(i).copied(),
            HyprRow::Inactive => self.hypr_work.as_ref().map(|w| w.inactive),
            HyprRow::Generic(i) => match &self.hypr_settings.get(i)?.value {
                Value::Color(c) => Some(*c),
                _ => None,
            },
            _ => None,
        }
    }

    /// Adjust the highlighted row by `steps` (numbers slide, bools toggle).
    pub fn hypr_adjust(&mut self, steps: i64) {
        match self.current_row() {
            Some(HyprRow::Num(field)) => {
                if let Some(w) = self.hypr_work.as_mut() {
                    w.set(field, w.get(field) + steps);
                }
            }
            Some(HyprRow::Generic(i)) => {
                if let Some(s) = self.hypr_settings.get_mut(i) {
                    // No range clamp: configs hold legitimately negative values
                    // (e.g. sensitivity, force_default_wallpaper).
                    match &mut s.value {
                        Value::Int(n) => *n += steps,
                        Value::Float(f) => *f = round2(*f + steps as f64 * 0.05),
                        Value::Bool(b) if steps != 0 => *b = !*b,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    /// Enter on a row: open the picker for colors, toggle bools.
    pub fn hypr_activate(&mut self) {
        match self.current_row() {
            Some(HyprRow::ActiveColor(_) | HyprRow::Inactive) => self.begin_color_edit(),
            Some(HyprRow::Generic(i)) => match self.hypr_settings.get_mut(i).map(|s| &mut s.value) {
                Some(Value::Color(_)) => self.begin_color_edit(),
                Some(Value::Bool(b)) => *b = !*b,
                _ => {}
            },
            _ => {}
        }
    }

    /// Enter channel-editing mode if the highlighted row is a color.
    pub fn begin_color_edit(&mut self) {
        if self.current_color().is_some() {
            self.editing_color = true;
            self.color_channel = 0;
        }
    }

    /// Leave channel-editing mode.
    pub fn end_color_edit(&mut self) {
        self.editing_color = false;
    }

    /// Move between RGBA channels while editing a color.
    pub fn cycle_channel(&mut self, delta: i64) {
        self.color_channel = (self.color_channel as i64 + delta).rem_euclid(4) as usize;
    }

    /// Adjust the active channel of the highlighted color by `delta`.
    pub fn adjust_channel(&mut self, delta: i64) {
        let Some(row) = self.current_row() else { return };
        let channel = self.color_channel;
        let color: Option<&mut Rgba> = match row {
            HyprRow::ActiveColor(i) => self.hypr_work.as_mut().and_then(|w| w.active_colors.get_mut(i)),
            HyprRow::Inactive => self.hypr_work.as_mut().map(|w| &mut w.inactive),
            HyprRow::Generic(i) => match self.hypr_settings.get_mut(i).map(|s| &mut s.value) {
                Some(Value::Color(c)) => Some(c),
                _ => None,
            },
            _ => None,
        };
        if let Some(c) = color {
            let v = (c.channel(channel) as i64 + delta).clamp(0, 255) as u8;
            c.set_channel(channel, v);
        }
    }

    /// Write all changed Hyprland settings (generic + bespoke) and reload once.
    pub fn apply_hypr(&mut self) {
        if self.tab != Tab::Hyprland {
            return;
        }
        // Generic settings: write only the ones whose value changed.
        let mut failed = 0;
        for (cur, saved) in self.hypr_settings.iter().zip(self.hypr_settings_saved.iter()) {
            if cur.value != saved.value && settings::write_value(cur, &cur.value).is_err() {
                failed += 1;
            }
        }
        // Bespoke general.lua (gaps, border, gradient) + the single reload.
        let reload = match &self.hypr_work {
            Some(w) => match hypr::apply(w) {
                Ok(m) => m,
                Err(e) => format!("general.lua: {e}"),
            },
            None => "no general.lua".into(),
        };
        self.hypr_saved = self.hypr_work.clone();
        self.hypr_settings_saved = self.hypr_settings.clone();
        self.message = if failed > 0 {
            format!("✗ {failed} setting(s) failed · {reload}")
        } else {
            format!("✓ {reload}")
        };
    }

    /// Discard unsaved Hyprland edits, restoring the last-saved values.
    pub fn revert_hypr(&mut self) {
        if self.tab == Tab::Hyprland {
            self.hypr_work = self.hypr_saved.clone();
            self.hypr_settings = self.hypr_settings_saved.clone();
            self.editing_color = false;
            self.message = "reverted edits".into();
        }
    }

    /// Link (install) the selected config.
    pub fn link_selected(&mut self) {
        if self.tab != Tab::Configs {
            return;
        }
        if let Some(row) = self.configs.get(self.selected) {
            self.message = match row.mapping.link() {
                Ok(msg) => format!("✓ {msg}"),
                Err(e) => format!("✗ {e}"),
            };
            self.refresh();
        }
    }

    /// Unlink (remove) the selected config.
    pub fn unlink_selected(&mut self) {
        if self.tab != Tab::Configs {
            return;
        }
        if let Some(row) = self.configs.get(self.selected) {
            self.message = match row.mapping.unlink() {
                Ok(msg) => format!("✓ {msg}"),
                Err(e) => format!("✗ {e}"),
            };
            self.refresh();
        }
    }

    /// Create a new backup via the repo's `backup.sh`.
    pub fn create_backup(&mut self) {
        if self.tab != Tab::Backups {
            return;
        }
        self.message = match backups::create() {
            Ok(msg) => format!("✓ {msg}"),
            Err(e) => format!("✗ {e}"),
        };
        self.refresh();
    }

    /// Ask to restore the selected backup (sets a pending confirmation).
    pub fn request_restore(&mut self) {
        if self.tab == Tab::Backups && self.selected < self.backups.len() {
            self.pending = Some(Pending::Restore(self.selected));
        }
    }

    /// Ask to delete the selected backup (sets a pending confirmation).
    pub fn request_delete(&mut self) {
        if self.tab == Tab::Backups && self.selected < self.backups.len() {
            self.pending = Some(Pending::Delete(self.selected));
        }
    }

    /// Carry out the pending action after a `y` confirmation.
    pub fn confirm_pending(&mut self) {
        let Some(pending) = self.pending.take() else { return };
        let result = match pending {
            Pending::Restore(i) => self.backups.get(i).map(|b| b.restore()),
            Pending::Delete(i) => self.backups.get(i).map(|b| b.delete()),
        };
        if let Some(res) = result {
            self.message = match res {
                Ok(msg) => format!("✓ {msg}"),
                Err(e) => format!("✗ {e}"),
            };
        }
        self.refresh();
    }

    /// Dismiss the pending action without doing anything.
    pub fn cancel_pending(&mut self) {
        self.pending = None;
        self.message = "cancelled".into();
    }

    /// The confirmation prompt text for the current pending action, if any.
    pub fn confirm_prompt(&self) -> Option<String> {
        match self.pending? {
            Pending::Restore(i) => self
                .backups
                .get(i)
                .map(|b| format!("Restore {}? Overwrites current configs.  [y/N]", b.name)),
            Pending::Delete(i) => self
                .backups
                .get(i)
                .map(|b| format!("Delete {}? This cannot be undone.  [y/N]", b.name)),
        }
    }

    /// Context-sensitive key hints for the status bar.
    pub fn hint(&self) -> &'static str {
        match self.tab {
            Tab::Configs => "j/k move · l link · u unlink · r hyprctl reload · R refresh · Tab → Backups · q quit",
            Tab::Backups => "j/k move · n new · Enter restore · d delete · R refresh · Tab → Appearance · q quit",
            Tab::Appearance => "j/k move · PgUp/PgDn jump · Enter apply theme · R refresh · Tab → Hyprland · q quit",
            Tab::Hyprland if self.editing_color => "j/k channel · h/l ±1 · H/L ±16 · Enter/Esc done · a apply+reload",
            Tab::Hyprland => "j/k row · h/l ±1 · H/L ±5 · Enter edit/toggle · a apply+reload · z revert · Tab → Configs",
        }
    }

    /// Run `hyprctl reload` to apply Hyprland config changes live.
    pub fn hypr_reload(&mut self) {
        self.message = match Command::new("hyprctl").arg("reload").output() {
            Ok(out) if out.status.success() => "✓ hyprctl reload OK".into(),
            Ok(out) => {
                let err = String::from_utf8_lossy(&out.stderr);
                format!("✗ hyprctl reload failed: {}", err.trim())
            }
            Err(e) => format!("✗ could not run hyprctl: {e}"),
        };
    }
}
