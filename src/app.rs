//! Application state and the actions wired to key presses.

use std::collections::HashMap;
use std::process::Command;

use crate::backups::{self, Backup};
use std::path::PathBuf;

use crate::config::{LinkStatus, Mapping, MAPPINGS};
use crate::hypr::Rgba;
use crate::kitty::{self, ThemePreview};
use crate::look::{Field, Kind, Look, Row};
use crate::wallpaper::{self, Monitor, Thumbnails, Wallpaper};

use ratatui_image::picker::Picker;
use ratatui_image::protocol::StatefulProtocol;
use image::RgbaImage;

/// Which panel is currently focused.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Configs,
    Backups,
    Appearance,
    Hyprland,
    Wallpapers,
}

/// How far a page-jump moves the selection.
const PAGE: usize = 10;

/// A destructive action awaiting y/n confirmation. Holds the backup index it
/// applies to (the list is stable between prompt and confirmation).
#[derive(Clone, Copy)]
pub enum Pending {
    Restore(usize),
    Delete(usize),
    /// Rename all wallpapers to their normalized names.
    Normalize,
    /// Quitting with a live, unsaved Hyprland look: y keeps it, n reverts.
    QuitLook,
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
    /// Working (possibly edited) Hyprland look; pushed live as it changes.
    pub look: Option<Look>,
    /// The look as saved in the dotfiles, for dirty detection and revert.
    pub look_saved: Option<Look>,
    /// Whether edits go straight to the running Hyprland.
    pub live: bool,
    /// Palette of the active kitty theme (preview window contents, color sync).
    pub palette: Option<ThemePreview>,
    /// Rendered look preview, keyed by everything that went into it.
    pub look_img: Option<(String, StatefulProtocol)>,
    /// Wallpaper scaled to the preview canvas, keyed by path and size.
    pub look_bg: Option<(String, RgbaImage)>,
    /// Whether the selected color row is in channel-editing mode.
    pub editing_color: bool,
    /// Which RGBA channel (0..4) is being edited.
    pub color_channel: usize,
    /// Images in `~/wallpapers/` (Wallpapers tab).
    pub wallpapers: Vec<Wallpaper>,
    /// Pending `(from, to)` renames that would normalize the names.
    pub wp_renames: Vec<(String, String)>,
    /// Connected monitors, and which one the Wallpapers tab targets.
    pub monitors: Vec<Monitor>,
    pub monitor: usize,
    /// Configured wallpaper per monitor, from `hyprpaper.conf`.
    pub wp_current: HashMap<PathBuf, Vec<String>>,
    /// Background thumbnail decoder.
    pub thumbs: Thumbnails,
    /// Detected terminal graphics protocol + font size for previews.
    pub picker: Picker,
    /// Encoded preview of the highlighted wallpaper, keyed by its path.
    pub wp_preview: Option<(PathBuf, StatefulProtocol)>,
    pub selected: usize,
    /// Transient one-line message shown in the status bar.
    pub message: String,
    /// A destructive action awaiting confirmation, if any.
    pub pending: Option<Pending>,
    pub should_quit: bool,
}

impl App {
    /// Build the app and take an initial snapshot of the filesystem.
    pub fn new(picker: Picker) -> Self {
        let mut app = App {
            tab: Tab::Configs,
            configs: Vec::new(),
            backups: Vec::new(),
            themes: Vec::new(),
            current_theme: None,
            theme_preview: None,
            look: None,
            look_saved: None,
            live: true,
            palette: None,
            look_img: None,
            look_bg: None,
            editing_color: false,
            color_channel: 0,
            wallpapers: Vec::new(),
            wp_renames: Vec::new(),
            monitors: Vec::new(),
            monitor: 0,
            wp_current: HashMap::new(),
            thumbs: Thumbnails::new(),
            picker,
            wp_preview: None,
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
        self.palette = self.current_theme.as_deref().and_then(kitty::preview);
        self.load_look();
        self.load_wallpapers();
        self.clamp_selection();
        self.update_preview();
    }

    /// Load the Hyprland look from disk, keeping any unsaved edits in progress.
    fn load_look(&mut self) {
        let keep_edits = self.look_dirty();
        let disk = Look::read().ok();
        self.look_saved = disk.clone();
        if !keep_edits {
            self.look = disk;
        }
    }

    /// Re-scan wallpapers, monitors, and which wallpaper each monitor shows.
    fn load_wallpapers(&mut self) {
        self.wallpapers = wallpaper::list();
        let names: Vec<String> = self.wallpapers.iter().map(|w| w.name.clone()).collect();
        self.wp_renames = wallpaper::rename_plan(&names);
        self.monitors = wallpaper::monitors();
        self.monitor = self.monitor.min(self.monitors.len().saturating_sub(1));
        self.wp_current.clear();
        for (mon, path) in wallpaper::current(&self.monitors) {
            self.wp_current.entry(path).or_default().push(mon);
        }
    }

    /// The monitor the Wallpapers tab currently targets.
    pub fn target_monitor(&self) -> Option<&str> {
        self.monitors.get(self.monitor).map(|m| m.name.as_str())
    }

    /// The normalized name `name` would be renamed to, if it changes.
    pub fn renamed_to(&self, name: &str) -> Option<&str> {
        self.wp_renames.iter().find(|(from, _)| from == name).map(|(_, to)| to.as_str())
    }

    /// Whether the working look differs from what's saved.
    pub fn look_dirty(&self) -> bool {
        matches!((&self.look, &self.look_saved), (Some(w), Some(s)) if w != s)
    }

    /// The Hyprland editor rows, in display order.
    pub fn look_rows(&self) -> Vec<Row> {
        self.look.as_ref().map(Look::rows).unwrap_or_default()
    }

    /// The highlighted Hyprland field, if the selection is on one.
    pub fn current_field(&self) -> Option<Field> {
        match self.look_rows().get(self.selected)? {
            Row::Field(f) => Some(*f),
            Row::Header(_) => None,
        }
    }

    /// The wallpaper behind the target monitor, for the look preview.
    pub fn desktop_wallpaper(&self) -> Option<PathBuf> {
        let mon = self.target_monitor()?;
        self.wp_current
            .iter()
            .find(|(_, mons)| mons.iter().any(|m| m == mon))
            .map(|(p, _)| p.clone())
    }

    /// Number of rows in the currently focused list.
    fn len(&self) -> usize {
        match self.tab {
            Tab::Configs => self.configs.len(),
            Tab::Backups => self.backups.len(),
            Tab::Appearance => self.themes.len(),
            Tab::Hyprland => self.look_rows().len(),
            Tab::Wallpapers => self.wallpapers.len(),
        }
    }

    /// Recompute the cached theme preview for the current selection.
    fn update_preview(&mut self) {
        self.theme_preview = match self.tab {
            Tab::Appearance => self.themes.get(self.selected).and_then(|n| kitty::preview(n)),
            _ => None,
        };
        if self.tab == Tab::Hyprland {
            if let Some(p) = self.desktop_wallpaper() {
                self.thumbs.request(&p);
            }
        }
        if self.tab == Tab::Wallpapers {
            // Highlighted image first, then the rest, so the list warms up.
            let paths: Vec<PathBuf> = self.wallpapers.iter().map(|w| w.path.clone()).collect();
            if let Some(p) = paths.get(self.selected) {
                self.thumbs.request(p);
            }
            for p in &paths {
                self.thumbs.request(p);
            }
        }
        self.poll_thumbnails();
    }

    /// Pick up decoded thumbnails and (re)build the highlighted image's preview.
    /// Called every loop tick; cheap when nothing changed.
    pub fn poll_thumbnails(&mut self) {
        self.thumbs.collect();
        let Some(path) = (self.tab == Tab::Wallpapers)
            .then(|| self.wallpapers.get(self.selected))
            .flatten()
            .map(|w| w.path.clone())
        else {
            self.wp_preview = None;
            return;
        };
        if self.wp_preview.as_ref().is_some_and(|(p, _)| *p == path) {
            return;
        }
        self.wp_preview = match self.thumbs.get(&path) {
            Some(Ok(img)) => Some((path, self.picker.new_resize_protocol(img.clone()))),
            _ => None,
        };
    }

    /// Whether a thumbnail is still decoding (the loop polls faster then).
    pub fn loading(&self) -> bool {
        self.thumbs.busy()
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
        let rows = (self.tab == Tab::Hyprland).then(|| self.look_rows());
        let mut idx = self.selected as i64;
        for _ in 0..len {
            idx = (idx + dir).rem_euclid(len as i64);
            match &rows {
                Some(r) if matches!(r[idx as usize], Row::Header(_)) => continue,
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
        let rows = self.look_rows();
        let len = rows.len();
        if len == 0 {
            return;
        }
        let mut idx = self.selected.min(len - 1);
        for _ in 0..len {
            if !matches!(rows[idx], Row::Header(_)) {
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
            Tab::Hyprland => Tab::Wallpapers,
            Tab::Wallpapers => Tab::Configs,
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
        // Land on the target monitor's current wallpaper.
        if self.tab == Tab::Wallpapers {
            if let Some(mon) = self.target_monitor() {
                let cur = self.wallpapers.iter().position(|w| {
                    self.wp_current.get(&w.path).is_some_and(|m| m.iter().any(|x| x == mon))
                });
                self.selected = cur.unwrap_or(0);
            }
        }
        self.snap_selectable();
        self.update_preview();
    }

    /// Set the highlighted wallpaper on the target monitor.
    pub fn apply_wallpaper(&mut self) {
        let (Some(mon), Some(w)) = (self.monitors.get(self.monitor), self.wallpapers.get(self.selected)) else {
            return;
        };
        self.message = match wallpaper::apply(mon, &w.path) {
            Ok(msg) => format!("✓ {msg}"),
            Err(e) => format!("✗ {e}"),
        };
        self.load_wallpapers();
    }

    /// Cycle which monitor the Wallpapers tab targets.
    pub fn cycle_monitor(&mut self) {
        if !self.monitors.is_empty() {
            self.monitor = (self.monitor + 1) % self.monitors.len();
            self.message = format!("target monitor: {}", self.monitors[self.monitor].name);
        }
    }

    /// Ask to normalize all wallpaper names (sets a pending confirmation).
    pub fn request_normalize(&mut self) {
        if self.wp_renames.is_empty() {
            self.message = "all wallpaper names are already clean".into();
        } else {
            self.pending = Some(Pending::Normalize);
        }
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
            self.palette = self.current_theme.as_deref().and_then(kitty::preview);
        }
    }

    /// The color the highlighted row edits, if it is a color row.
    pub fn current_color(&self) -> Option<Rgba> {
        self.look.as_ref()?.color(self.current_field()?)
    }

    /// After any edit: send the look to Hyprland when live mode is on.
    fn edited(&mut self) {
        if !self.live {
            return;
        }
        if let Some(look) = &self.look {
            if let Err(e) = look.push_live() {
                self.message = format!("✗ live update failed: {e}");
            }
        }
    }

    /// h/l on the highlighted row: numbers slide, bools toggle, choices cycle.
    pub fn look_adjust(&mut self, steps: i64, coarse: bool) {
        let (Some(f), Some(look)) = (self.current_field(), self.look.as_mut()) else { return };
        look.adjust(f, steps, coarse);
        self.edited();
    }

    /// Enter on a row: open the picker for colors, toggle bools, cycle choices.
    pub fn look_activate(&mut self) {
        let Some(f) = self.current_field() else { return };
        match f.kind() {
            Kind::Color => {
                self.editing_color = true;
                self.color_channel = 0;
            }
            Kind::Bool | Kind::Choice(_) => self.look_adjust(1, false),
            Kind::Num { .. } => {}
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
        let channel = self.color_channel;
        let (Some(f), Some(look)) = (self.current_field(), self.look.as_mut()) else { return };
        if let Some(c) = look.color_mut(f) {
            let v = (c.channel(channel) as i64 + delta).clamp(0, 255) as u8;
            c.set_channel(channel, v);
            self.edited();
        }
    }

    /// Recolor borders and shadow from the active kitty theme.
    pub fn sync_kitty(&mut self) {
        let (Some(p), Some(look)) = (&self.palette, self.look.as_mut()) else {
            self.message = "no kitty theme active to sync from".into();
            return;
        };
        look.sync_kitty(p);
        self.message = format!(
            "colors from {} — a keep · z revert",
            self.current_theme.as_deref().unwrap_or("kitty")
        );
        self.edited();
    }

    /// Turn live mode on/off. Turning it off puts the saved look back on the
    /// desktop; turning it on shows the working look.
    pub fn toggle_live(&mut self) {
        self.live = !self.live;
        let shown = if self.live { &self.look } else { &self.look_saved };
        let res = shown.as_ref().map(Look::push_live);
        self.message = match res {
            Some(Err(e)) => format!("✗ {e}"),
            _ if self.live => "live: edits show on the desktop as you make them".into(),
            _ => "live off: edits only show in the preview".into(),
        };
    }

    /// Keep the look: write it to the dotfiles (and make sure it's live).
    pub fn keep_look(&mut self) {
        let (Some(look), Some(saved)) = (&self.look, &self.look_saved) else { return };
        if look == saved {
            self.message = "nothing to keep — no changes".into();
            return;
        }
        let res = look.save(saved).and_then(|_| look.push_live());
        self.message = match res {
            Ok(()) => "✓ look saved to hypr-conf".into(),
            Err(e) => format!("✗ {e}"),
        };
        // Re-read so line numbers and saved speeds match the files.
        self.look = None;
        self.look_saved = None;
        self.load_look();
    }

    /// Throw away unsaved edits and put the saved look back on the desktop.
    pub fn revert_look(&mut self) {
        self.look = self.look_saved.clone();
        self.editing_color = false;
        self.message = match self.look.as_ref().map(Look::push_live) {
            Some(Err(e)) => format!("✗ revert: {e}"),
            _ => "reverted to the saved look".into(),
        };
    }

    /// q/Esc: quit, asking first if an unsaved look is live on the desktop.
    pub fn request_quit(&mut self) {
        if self.look_dirty() {
            self.pending = Some(Pending::QuitLook);
        } else {
            self.should_quit = true;
        }
    }

    /// Answer to the quit prompt: keep (`true`) or revert the live look, then quit.
    pub fn quit_with_look(&mut self, keep: bool) {
        self.pending = None;
        if keep {
            self.keep_look();
        } else {
            self.revert_look();
        }
        self.should_quit = true;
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
            Pending::QuitLook => None,
            Pending::Normalize => {
                // Keep the highlight on the same picture across the rename.
                let name = self.wallpapers.get(self.selected).map(|w| w.name.clone());
                let res = wallpaper::normalize_all();
                self.thumbs.clear();
                self.wp_preview = None;
                self.refresh();
                if let Some(name) = name {
                    let new = wallpaper::normalize(&name);
                    if let Some(i) = self.wallpapers.iter().position(|w| w.name == new || w.name == name) {
                        self.selected = i;
                    }
                }
                self.update_preview();
                Some(res)
            }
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
            Pending::QuitLook => Some(
                "Your Hyprland changes are live but not saved. Keep them? [y]es · [n]o, revert · any key: stay".into(),
            ),
            Pending::Normalize => Some(format!(
                "Rename {} wallpaper(s) to the names shown after →? Updates hyprpaper.conf.  [y/N]",
                self.wp_renames.len()
            )),
        }
    }

    /// Context-sensitive key hints for the status bar.
    pub fn hint(&self) -> &'static str {
        match self.tab {
            Tab::Configs => "j/k move · l link · u unlink · r hyprctl reload · R refresh · Tab → Backups · q quit",
            Tab::Backups => "j/k move · n new · Enter restore · d delete · R refresh · Tab → Appearance · q quit",
            Tab::Appearance => "j/k move · PgUp/PgDn jump · Enter apply theme · R refresh · Tab → Hyprland · q quit",
            Tab::Hyprland if self.editing_color => "j/k channel · h/l ±1 · H/L ±16 · Enter/Esc done · a keep",
            Tab::Hyprland => "j/k move · h/l change · H/L big step · Enter edit · s kitty colors · t live · a keep · z revert · Tab → Wallpapers",
            Tab::Wallpapers => "j/k move · Enter set wallpaper · m monitor · N normalize names · R refresh · Tab → Configs · q quit",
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
