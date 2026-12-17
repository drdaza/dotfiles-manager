//! Rendering. Pure function of `App` state → terminal frame.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs};
use ratatui::Frame;

use crate::app::{App, Tab};
use crate::config::LinkStatus;
use crate::hypr::Rgba;
use crate::look::{Field, FieldValue, Kind, Row};
use crate::preview;

use ratatui_image::StatefulImage;

/// Width of the value bars in the Hyprland editor.
const BAR_WIDTH: usize = 16;
/// Largest preview canvas, in pixels (keeps re-rendering quick).
const PREVIEW_MAX: (u32, u32) = (2400, 1600);

/// Draw the whole UI for one frame. Takes `&mut` only so the wallpaper
/// preview can encode itself to the area it's given; nothing else mutates.
pub fn draw(f: &mut Frame, app: &mut App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // tabs
            Constraint::Min(1),    // body
            Constraint::Length(4), // status bar (hint + message)
        ])
        .split(f.area());

    draw_tabs(f, app, chunks[0]);
    match app.tab {
        Tab::Configs => draw_configs(f, app, chunks[1]),
        Tab::Backups => draw_backups(f, app, chunks[1]),
        Tab::Appearance => draw_appearance(f, app, chunks[1]),
        Tab::Hyprland => draw_hyprland(f, app, chunks[1]),
        Tab::Wallpapers => draw_wallpapers(f, app, chunks[1]),
    }
    draw_status_bar(f, app, chunks[2]);
}

fn draw_tabs(f: &mut Frame, app: &App, area: Rect) {
    let titles = vec![
        Line::from(" Configs "),
        Line::from(" Backups "),
        Line::from(" Appearance "),
        Line::from(" Hyprland "),
        Line::from(" Wallpapers "),
    ];
    let selected = match app.tab {
        Tab::Configs => 0,
        Tab::Backups => 1,
        Tab::Appearance => 2,
        Tab::Hyprland => 3,
        Tab::Wallpapers => 4,
    };
    let tabs = Tabs::new(titles)
        .block(Block::default().borders(Borders::ALL).title(" dotfiles-manager "))
        .select(selected)
        .highlight_style(Style::default().fg(Color::Black).bg(Color::Cyan).add_modifier(Modifier::BOLD));
    f.render_widget(tabs, area);
}

fn draw_configs(f: &mut Frame, app: &App, area: Rect) {
    let items: Vec<ListItem> = app
        .configs
        .iter()
        .map(|row| {
            let color = status_color(&row.status);
            let sudo = if row.mapping.requires_sudo { "  [sudo]" } else { "" };
            let line = Line::from(vec![
                Span::styled(format!("{:<12}", row.mapping.name), Style::default().add_modifier(Modifier::BOLD)),
                Span::styled(format!("{:<14}", row.status.label()), Style::default().fg(color)),
                Span::styled(row.mapping.target_raw.to_string(), Style::default().fg(Color::DarkGray)),
                Span::styled(sudo.to_string(), Style::default().fg(Color::Yellow)),
            ]);
            ListItem::new(line)
        })
        .collect();

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(" Symlink status "))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▶ ");

    let mut state = ListState::default();
    state.select(Some(app.selected));
    f.render_stateful_widget(list, area, &mut state);
}

fn draw_backups(f: &mut Frame, app: &App, area: Rect) {
    if app.backups.is_empty() {
        let p = Paragraph::new("No backups found in $HOME (dotfiles-backup-*.tar.gz).")
            .block(Block::default().borders(Borders::ALL).title(" Backups "))
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(p, area);
        return;
    }

    let items: Vec<ListItem> = app
        .backups
        .iter()
        .map(|b| {
            let line = Line::from(vec![
                Span::styled(format!("{:<21}", b.stamp), Style::default().fg(Color::Cyan)),
                Span::styled(format!("{:>10}", b.human_size()), Style::default().fg(Color::White)),
                Span::styled(format!("   {}", b.name), Style::default().fg(Color::DarkGray)),
            ]);
            ListItem::new(line)
        })
        .collect();

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(" Backups (newest first) "))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▶ ");

    let mut state = ListState::default();
    state.select(Some(app.selected));
    f.render_stateful_widget(list, area, &mut state);
}

fn draw_appearance(f: &mut Frame, app: &App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(area);

    // Left: scrollable theme list, current theme marked.
    let items: Vec<ListItem> = app
        .themes
        .iter()
        .map(|name| {
            let is_current = app.current_theme.as_deref() == Some(name.as_str());
            let marker = if is_current { "● " } else { "  " };
            let style = if is_current {
                Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            ListItem::new(Line::from(vec![
                Span::styled(marker, Style::default().fg(Color::Green)),
                Span::styled(name.clone(), style),
            ]))
        })
        .collect();

    let count_title = format!(" Kitty themes ({}) ", app.themes.len());
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(count_title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▶ ");
    let mut state = ListState::default();
    state.select(Some(app.selected));
    f.render_stateful_widget(list, cols[0], &mut state);

    draw_theme_preview(f, app, cols[1]);
}

fn draw_theme_preview(f: &mut Frame, app: &App, area: Rect) {
    let name = app.themes.get(app.selected).map(String::as_str).unwrap_or("—");
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" Preview: {name} "));

    let Some(p) = &app.theme_preview else {
        f.render_widget(block, area);
        return;
    };

    let bg = rgb(p.background);
    let fg = rgb(p.foreground);

    // A swatch row: eight 3-wide blocks colored by their background.
    let swatch_row = |range: std::ops::Range<usize>| -> Line {
        let spans: Vec<Span> = range
            .map(|i| Span::styled("   ", Style::default().bg(rgb(p.colors[i]))))
            .collect();
        Line::from(spans)
    };

    let lines = vec![
        Line::from(Span::styled(
            "  The quick brown fox jumps  ",
            Style::default().fg(fg),
        )),
        Line::from(Span::styled(
            "  0123456789 == != => |>  ",
            Style::default().fg(fg).add_modifier(Modifier::DIM),
        )),
        Line::from(""),
        Line::from(Span::styled("  normal:", Style::default().fg(fg))),
        swatch_row(0..8),
        Line::from(Span::styled("  bright:", Style::default().fg(fg))),
        swatch_row(8..16),
        Line::from(""),
        Line::from(Span::styled(
            format!("  bg {}   fg {}", hex(p.background), hex(p.foreground)),
            Style::default().fg(fg).add_modifier(Modifier::DIM),
        )),
    ];

    let p = Paragraph::new(lines).block(block).style(Style::default().bg(bg));
    f.render_widget(p, area);
}

/// Convert a raw RGB triple to a Ratatui color.
fn rgb((r, g, b): (u8, u8, u8)) -> Color {
    Color::Rgb(r, g, b)
}

/// Format a raw RGB triple as `#rrggbb`.
fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// The dark base swatches blend translucent colors over.
const PREVIEW_BASE: (u8, u8, u8) = (0x16, 0x16, 0x1e);

fn draw_hyprland(f: &mut Frame, app: &mut App, area: Rect) {
    if app.look.is_none() {
        let p = Paragraph::new("Could not read hypr-conf/general.lua.")
            .block(Block::default().borders(Borders::ALL).title(" Hyprland "))
            .style(Style::default().fg(Color::Red));
        f.render_widget(p, area);
        return;
    }

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
        .split(area);

    // The picker needs more room than the help box.
    let detail_h = if app.editing_color { 7 } else { 5 };
    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(detail_h)])
        .split(cols[0]);

    draw_look_rows(f, app, left[0]);
    draw_look_detail(f, app, left[1]);
    draw_look_preview(f, app, cols[1]);
}

/// A field value as comparable text (to mark rows changed since the last save).
fn value_text(v: &Option<FieldValue>) -> String {
    match v {
        Some(FieldValue::Num(n)) => format!("{n:.4}"),
        Some(FieldValue::Bool(b)) => b.to_string(),
        Some(FieldValue::Color(c)) => c.to_lua(),
        Some(FieldValue::Choice(c)) => c.clone(),
        None => String::new(),
    }
}

/// Left column: grouped settings, each drawn by its kind.
fn draw_look_rows(f: &mut Frame, app: &App, area: Rect) {
    let Some(look) = &app.look else { return };
    let items: Vec<ListItem> = look
        .rows()
        .into_iter()
        .map(|row| match row {
            Row::Header(name) => ListItem::new(Line::from(Span::styled(
                format!("▸ {name}"),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ))),
            Row::Field(field) => {
                let value = look.get(field);
                let saved = app.look_saved.as_ref().and_then(|s| s.get(field));
                let changed = value_text(&value) != value_text(&saved);
                ListItem::new(field_line(field, value, changed))
            }
        })
        .collect();

    let mut title = String::from(" Hyprland look");
    if app.look_dirty() {
        title.push_str(" ● unsaved");
    }
    title.push_str(if app.live { " · live " } else { " · preview only " });
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▶ ");
    let mut state = ListState::default();
    state.select(Some(app.selected));
    f.render_stateful_widget(list, area, &mut state);
}

/// One field row: label, then a widget for its kind. `changed` marks edits
/// not yet kept.
fn field_line(field: Field, value: Option<FieldValue>, changed: bool) -> Line<'static> {
    let mark = if changed { Span::styled("•", Style::default().fg(Color::Yellow)) } else { Span::raw(" ") };
    let label = Span::styled(format!("{:<16}", field.label()), Style::default().add_modifier(Modifier::BOLD));
    let mut spans = vec![mark, label];
    match (field.kind(), value) {
        (Kind::Num { min, max, .. }, Some(FieldValue::Num(v))) => {
            let text = match field {
                Field::AnimDuration => format!("{:>4.0}%", v * 100.0),
                Field::ActiveOpacity | Field::InactiveOpacity | Field::BlurVibrancy => format!("{v:>5.2}"),
                _ => format!("{v:>5.0}"),
            };
            let frac = ((v - min) / (max - min)).clamp(0.0, 1.0);
            let filled = (frac * BAR_WIDTH as f64).round() as usize;
            spans.push(Span::styled(format!("{text} "), Style::default().fg(Color::Cyan)));
            spans.push(Span::styled("█".repeat(filled), Style::default().fg(Color::Blue)));
            spans.push(Span::styled("░".repeat(BAR_WIDTH - filled), Style::default().fg(Color::DarkGray)));
        }
        (_, Some(FieldValue::Bool(b))) => {
            let (txt, col) = if b { ("● on", Color::Green) } else { ("○ off", Color::DarkGray) };
            spans.push(Span::styled(txt, Style::default().fg(col)));
        }
        (_, Some(FieldValue::Color(c))) => {
            spans.push(Span::styled("    ", Style::default().bg(blend(c, PREVIEW_BASE))));
            spans.push(Span::styled(format!(" {}", c.to_lua()), Style::default().fg(Color::DarkGray)));
        }
        (_, Some(FieldValue::Choice(c))) => {
            let c = if c.is_empty() { "default".to_string() } else { c };
            spans.push(Span::styled(format!("‹ {c} ›"), Style::default().fg(Color::Cyan)));
        }
        _ => {}
    }
    Line::from(spans)
}

/// Left column bottom: the RGB picker while editing a color, otherwise what
/// the highlighted setting does.
fn draw_look_detail(f: &mut Frame, app: &App, area: Rect) {
    if app.editing_color {
        if let Some(c) = app.current_color() {
            draw_rgb_picker(f, app.color_channel, c, area);
            return;
        }
    }
    let (title, help) = match app.current_field() {
        Some(field) => (format!(" {} ", field.label()), field.help()),
        None => (" help ".into(), ""),
    };
    let how = if app.live {
        "Changes show on your desktop right away · a keep · z revert"
    } else {
        "Live is off: changes only show in the preview · t turns it on"
    };
    let lines = vec![
        Line::from(Span::styled(help, Style::default().fg(Color::Gray))),
        Line::from(""),
        Line::from(Span::styled(how, Style::default().fg(Color::DarkGray))),
    ];
    let block = Block::default().borders(Borders::ALL).title(title);
    f.render_widget(Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: true }).block(block), area);
}

/// Right column: the look rendered at real pixel size over the wallpaper.
/// Re-rendered only when an input changes (look, size, wallpaper, theme).
fn draw_look_preview(f: &mut Frame, app: &mut App, area: Rect) {
    let block = Block::default().borders(Borders::ALL).title(" Preview — real pixel size ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    let Some(look) = &app.look else { return };
    if inner.width < 4 || inner.height < 2 {
        return;
    }

    let (fw, fh) = app.picker.font_size();
    let w = (inner.width as u32 * fw as u32).min(PREVIEW_MAX.0);
    let h = (inner.height as u32 * fh as u32).min(PREVIEW_MAX.1);

    // The wallpaper scaled to the canvas, cached across edits.
    let wall = app.desktop_wallpaper();
    let bg_key = wall.as_ref().map(|p| format!("{}:{w}x{h}", p.display()));
    if let (Some(path), Some(key)) = (&wall, &bg_key) {
        if app.look_bg.as_ref().map(|(k, _)| k) != Some(key) {
            if let Some(Ok(img)) = app.thumbs.get(path) {
                app.look_bg = Some((key.clone(), preview::cover(img, w, h)));
            }
        }
    }
    let bg = app.look_bg.as_ref().filter(|(k, _)| Some(k) == bg_key.as_ref()).map(|(_, img)| img);

    let key = format!(
        "{}|{w}x{h}|{}|{}",
        look.to_lua(),
        bg.map(|_| bg_key.as_deref().unwrap_or("")).unwrap_or("none"),
        app.current_theme.as_deref().unwrap_or("")
    );
    if app.look_img.as_ref().map(|(k, _)| k) != Some(&key) {
        let img = preview::render(look, bg, app.palette.as_ref(), w, h);
        let proto = app.picker.new_resize_protocol(image::DynamicImage::ImageRgba8(img));
        app.look_img = Some((key, proto));
    }
    if let Some((_, proto)) = app.look_img.as_mut() {
        f.render_stateful_widget(StatefulImage::default(), inner, proto);
    }
}

/// A painted RGB(A) picker: one gradient slider bar per channel showing the
/// full 0–255 spectrum for that channel, with a caret at the current value.
fn draw_rgb_picker(f: &mut Frame, sel: usize, c: Rgba, area: Rect) {
    let block = Block::default().borders(Borders::ALL).title(" rgb picker ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width < 12 || inner.height < 4 {
        return;
    }

    let label_w = 2u16;
    let value_w = 4u16;
    let bar_x = inner.x + label_w;
    let bar_w = inner.width.saturating_sub(label_w + value_w);
    if bar_w < 2 {
        return;
    }

    let buf = f.buffer_mut();
    for i in 0..4usize {
        let y = inner.y + i as u16;
        if y >= inner.bottom() {
            break;
        }
        let selected = i == sel;

        // Channel label, highlighted when this bar is selected.
        let (lfg, lbg) = if selected {
            (Color::Black, Color::Cyan)
        } else {
            (Color::Gray, Color::Reset)
        };
        put_str(buf, inner.x, y, Rgba::CHANNELS[i], lfg, lbg);

        // Gradient bar: cell px shows the color with channel i swept 0→255.
        for px in 0..bar_w {
            let v = (px as f64 / (bar_w - 1) as f64 * 255.0).round() as u8;
            let mut cc = c;
            cc.set_channel(i, v);
            let (r, gg, b) = blend_rgb(cc, PREVIEW_BASE);
            set_cell(buf, bar_x + px, y, Color::Rgb(r, gg, b));
        }

        // Caret at the current value, in a contrasting color.
        let cur = c.channel(i);
        let mpx = (cur as f64 / 255.0 * (bar_w - 1) as f64).round() as u16;
        let (r, gg, b) = blend_rgb(c, PREVIEW_BASE);
        let caret = if luminance(r, gg, b) > 140.0 { Color::Black } else { Color::White };
        if let Some(cell) = buf.cell_mut((bar_x + mpx, y)) {
            cell.set_symbol("│");
            cell.set_fg(caret);
        }

        // Numeric value at the right.
        put_str(buf, inner.right() - value_w + 1, y, &format!("{cur:>3}"), Color::Gray, Color::Reset);
    }

    // Swatch + rgba token under the bars, if there's a spare row.
    let sy = inner.y + 4;
    if sy < inner.bottom() {
        for px in 0..6u16 {
            set_cell(buf, inner.x + px, sy, blend(c, PREVIEW_BASE));
        }
        put_str(buf, inner.x + 7, sy, &c.to_lua(), Color::Gray, Color::Reset);
    }
}

/// Write a string into the buffer cell-by-cell at `(x, y)`.
fn put_str(buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, s: &str, fg: Color, bg: Color) {
    for (i, ch) in s.chars().enumerate() {
        if let Some(cell) = buf.cell_mut((x + i as u16, y)) {
            cell.set_symbol(&ch.to_string());
            cell.set_fg(fg);
            cell.set_bg(bg);
        }
    }
}

/// Perceived luminance (0–255) of an RGB color.
fn luminance(r: u8, g: u8, b: u8) -> f64 {
    0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64
}

/// Set a single cell to a solid background color.
fn set_cell(buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, color: Color) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(" ");
        cell.set_bg(color);
    }
}

/// Blend a translucent color over an opaque base, yielding RGB components.
fn blend_rgb(c: Rgba, base: (u8, u8, u8)) -> (u8, u8, u8) {
    let a = c.a as f64 / 255.0;
    let mix = |fg: u8, bg: u8| (fg as f64 * a + bg as f64 * (1.0 - a)).round() as u8;
    (mix(c.r, base.0), mix(c.g, base.1), mix(c.b, base.2))
}

/// Blend a translucent color over an opaque base, yielding a terminal color.
fn blend(c: Rgba, base: (u8, u8, u8)) -> Color {
    let (r, g, b) = blend_rgb(c, base);
    Color::Rgb(r, g, b)
}

fn draw_wallpapers(f: &mut Frame, app: &mut App, area: Rect) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(46), Constraint::Percentage(54)])
        .split(area);

    let monitor = app.target_monitor().unwrap_or("no monitor").to_string();

    // Left: wallpaper list. ● marks the target monitor's current wallpaper
    // (○ = shown on another monitor); a dim "→ name" previews normalization.
    let items: Vec<ListItem> = app
        .wallpapers
        .iter()
        .map(|w| {
            let on = app.wp_current.get(&w.path);
            let here = on.is_some_and(|m| m.contains(&monitor));
            let (marker, style) = match (here, on.is_some()) {
                (true, _) => ("● ", Style::default().fg(Color::Green).add_modifier(Modifier::BOLD)),
                (false, true) => ("○ ", Style::default().fg(Color::Green)),
                _ => ("  ", Style::default()),
            };
            let mut spans = vec![
                Span::styled(marker, Style::default().fg(Color::Green)),
                Span::styled(w.name.clone(), style),
            ];
            if let Some(to) = app.renamed_to(&w.name) {
                spans.push(Span::styled(format!("  → {to}"), Style::default().fg(Color::DarkGray)));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();

    let title = format!(" Wallpapers ({}) · {monitor} ", app.wallpapers.len());
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▶ ");
    let mut state = ListState::default();
    state.select(Some(app.selected));
    f.render_stateful_widget(list, cols[0], &mut state);

    // Right: the image itself above a short info box.
    let right = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(3), Constraint::Length(5)])
        .split(cols[1]);

    let Some(w) = app.wallpapers.get(app.selected) else {
        let p = Paragraph::new(format!("No images in {}", crate::wallpaper::wallpapers_dir().display()))
            .block(Block::default().borders(Borders::ALL).title(" Preview "))
            .style(Style::default().fg(Color::DarkGray));
        f.render_widget(p, cols[1]);
        return;
    };

    let dims = w.dims.map(|(x, y)| format!("{x}×{y}")).unwrap_or_else(|| "?".into());
    let info = vec![
        Line::from(Span::styled(w.name.clone(), Style::default().add_modifier(Modifier::BOLD))),
        Line::from(Span::styled(format!("{dims} · {}", w.human_size()), Style::default().fg(Color::Gray))),
        Line::from(Span::styled(
            match app.renamed_to(&w.name) {
                Some(to) => format!("N would rename to {to}"),
                None => "name is clean".into(),
            },
            Style::default().fg(Color::DarkGray),
        )),
    ];
    f.render_widget(Paragraph::new(info).block(Block::default().borders(Borders::ALL).title(" Info ")), right[1]);

    let block = Block::default().borders(Borders::ALL).title(" Preview ");
    let inner = block.inner(right[0]);
    f.render_widget(block, right[0]);
    match &mut app.wp_preview {
        Some((path, proto)) if *path == w.path => {
            f.render_stateful_widget(StatefulImage::default(), inner, proto);
        }
        _ => {
            let msg = match app.thumbs.get(&w.path) {
                Some(Err(e)) => format!("can't decode: {e}"),
                _ => "loading…".into(),
            };
            f.render_widget(Paragraph::new(msg).style(Style::default().fg(Color::DarkGray)), inner);
        }
    }
}

fn draw_status_bar(f: &mut Frame, app: &App, area: Rect) {
    // While a destructive action is pending, the prompt takes over the bar.
    let (second_line, title) = match app.confirm_prompt() {
        Some(prompt) => (
            Line::from(Span::styled(
                prompt,
                Style::default().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD),
            )),
            " Confirm ",
        ),
        None => (
            Line::from(Span::styled(app.message.clone(), Style::default().fg(Color::White))),
            " Status ",
        ),
    };

    let lines = vec![
        Line::from(Span::styled(app.hint(), Style::default().fg(Color::DarkGray))),
        second_line,
    ];
    let p = Paragraph::new(lines).block(Block::default().borders(Borders::ALL).title(title));
    f.render_widget(p, area);
}

/// Map a status to the foreground color used for its label.
fn status_color(status: &LinkStatus) -> Color {
    match status {
        LinkStatus::Live => Color::Green,
        LinkStatus::Broken => Color::Red,
        LinkStatus::WrongTarget(_) => Color::Magenta,
        LinkStatus::Conflict => Color::Yellow,
        LinkStatus::Missing => Color::DarkGray,
    }
}
