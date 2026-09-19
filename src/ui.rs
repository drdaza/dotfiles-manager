//! Rendering. Pure function of `App` state → terminal frame.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph, Tabs};
use ratatui::Frame;

use crate::app::{App, HyprRow, Tab};
use crate::config::LinkStatus;
use crate::hypr::{General, Rgba};
use crate::settings::Value;

/// Width of the value bars in the Hyprland editor.
const BAR_WIDTH: usize = 20;

/// Draw the whole UI for one frame.
pub fn draw(f: &mut Frame, app: &App) {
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
    }
    draw_status_bar(f, app, chunks[2]);
}

fn draw_tabs(f: &mut Frame, app: &App, area: Rect) {
    let titles = vec![
        Line::from(" Configs "),
        Line::from(" Backups "),
        Line::from(" Appearance "),
        Line::from(" Hyprland "),
    ];
    let selected = match app.tab {
        Tab::Configs => 0,
        Tab::Backups => 1,
        Tab::Appearance => 2,
        Tab::Hyprland => 3,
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

/// The dark base the preview blends translucent colors over.
const PREVIEW_BASE: (u8, u8, u8) = (0x16, 0x16, 0x1e);
/// The mock window's interior fill.
const PREVIEW_FILL: (u8, u8, u8) = (0x26, 0x26, 0x33);

fn draw_hyprland(f: &mut Frame, app: &App, area: Rect) {
    let Some(g) = &app.hypr_work else {
        let p = Paragraph::new("Could not read general.lua.")
            .block(Block::default().borders(Borders::ALL).title(" Hyprland "))
            .style(Style::default().fg(Color::Red));
        f.render_widget(p, area);
        return;
    };

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(48), Constraint::Percentage(52)])
        .split(area);

    // The picker needs more room than the plain hint box.
    let detail_h = if app.editing_color { 7 } else { 5 };
    let left = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(detail_h)])
        .split(cols[0]);

    draw_hypr_rows(f, app, g, left[0]);
    draw_hypr_detail(f, app, g, left[1]);
    draw_hypr_preview(f, g, cols[1]);
}

/// Left column: the list of editable settings (numbers and color swatches).
fn draw_hypr_rows(f: &mut Frame, app: &App, g: &General, area: Rect) {
    let items: Vec<ListItem> = app
        .hypr_rows()
        .iter()
        .map(|row| match row {
            HyprRow::Header(name) => ListItem::new(Line::from(Span::styled(
                format!("▸ {name}"),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            ))),
            HyprRow::Num(field) => {
                let value = g.get(*field);
                ListItem::new(num_line(field.label(), value, field.max()))
            }
            HyprRow::ActiveColor(i) => ListItem::new(color_row(&format!("active color {}", i + 1), g.active_colors[*i])),
            HyprRow::Inactive => ListItem::new(color_row("inactive border", g.inactive)),
            HyprRow::Generic(i) => ListItem::new(generic_line(&app.hypr_settings[*i].key, &app.hypr_settings[*i].value)),
        })
        .collect();

    let dirty = if app.hypr_dirty() { " ● modified" } else { "" };
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(format!(" general{dirty} ")))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("▶ ");
    let mut state = ListState::default();
    state.select(Some(app.selected));
    f.render_stateful_widget(list, area, &mut state);
}

/// One color row: label, a solid swatch, and the rgba token.
fn color_row(label: &str, c: Rgba) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label:<18}"), Style::default().add_modifier(Modifier::BOLD)),
        Span::styled("  ", Style::default().bg(blend(c, PREVIEW_BASE))),
        Span::styled(format!(" {}", c.to_lua()), Style::default().fg(Color::DarkGray)),
    ])
}

/// A numeric row with a proportional bar (value over `max`).
fn num_line(label: &str, value: i64, max: i64) -> Line<'static> {
    let filled = (((value as f64 / max as f64) * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
    let bar: String = "█".repeat(filled) + &"░".repeat(BAR_WIDTH - filled);
    Line::from(vec![
        Span::styled(format!("{label:<18}"), Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(format!("{value:>5} "), Style::default().fg(Color::Cyan)),
        Span::styled(bar, Style::default().fg(Color::Blue)),
    ])
}

/// A generic setting row, rendered by value type.
fn generic_line(key: &str, value: &Value) -> Line<'static> {
    let label = Span::styled(format!("{key:<18}"), Style::default().add_modifier(Modifier::BOLD));
    match value {
        Value::Int(n) => Line::from(vec![label, Span::styled(n.to_string(), Style::default().fg(Color::Cyan))]),
        Value::Float(f) => {
            let filled = ((f.clamp(0.0, 1.0) * BAR_WIDTH as f64).round() as usize).min(BAR_WIDTH);
            let bar: String = "█".repeat(filled) + &"░".repeat(BAR_WIDTH - filled);
            Line::from(vec![
                label,
                Span::styled(format!("{f:>5.2} "), Style::default().fg(Color::Cyan)),
                Span::styled(bar, Style::default().fg(Color::Blue)),
            ])
        }
        Value::Bool(b) => {
            let (txt, col) = if *b { ("● on", Color::Green) } else { ("○ off", Color::DarkGray) };
            Line::from(vec![label, Span::styled(txt, Style::default().fg(col))])
        }
        Value::Color(c) => color_row(key, *c),
        Value::Text(t) => Line::from(vec![label, Span::styled(t.clone(), Style::default().fg(Color::DarkGray))]),
    }
}

/// Left column bottom: the RGB picker (when editing a color) or a hint.
fn draw_hypr_detail(f: &mut Frame, app: &App, _g: &General, area: Rect) {
    let color = app.current_color();

    if app.editing_color {
        if let Some(c) = color {
            draw_rgb_picker(f, app.color_channel, c, area);
            return;
        }
    }

    let lines = vec![
        Line::from(Span::styled("Enter: edit highlighted color", Style::default().fg(Color::Gray))),
        Line::from(Span::styled("Right panel previews changes live.", Style::default().fg(Color::DarkGray))),
        Line::from(Span::styled("a: apply to Hyprland (writes + reloads)", Style::default().fg(Color::DarkGray))),
    ];
    let block = Block::default().borders(Borders::ALL).title(" edit ");
    f.render_widget(Paragraph::new(lines).block(block), area);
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

/// Right column: a live mock-window preview painted from the working values —
/// active (gradient) and inactive windows, outer margin = gaps_out, the gap
/// between them = gaps_in, border thickness = border_size.
fn draw_hypr_preview(f: &mut Frame, g: &General, area: Rect) {
    let block = Block::default().borders(Borders::ALL).title(" Live preview ");
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width < 8 || inner.height < 5 {
        return;
    }

    // Scale Hyprland's pixel values down to terminal cells (indicative, not 1:1).
    let margin = (g.gaps_out as u16 / 8).min(inner.width / 4).min(inner.height / 4);
    let region = Rect {
        x: inner.x + margin,
        y: inner.y + margin,
        width: inner.width.saturating_sub(2 * margin),
        height: inner.height.saturating_sub(2 * margin),
    };
    if region.width < 6 || region.height < 3 {
        return;
    }
    let gap_in = (g.gaps_in as u16 / 4).clamp(1, region.width / 3);
    let left_w = (region.width - gap_in) / 2;
    let right_w = region.width - gap_in - left_w;
    let bt = (g.border_size as u16).min(3);

    let active = Rect { x: region.x, y: region.y, width: left_w, height: region.height };
    let inactive = Rect { x: region.x + left_w + gap_in, y: region.y, width: right_w, height: region.height };

    let buf = f.buffer_mut();
    // Background fill (represents the wallpaper/desktop).
    for y in inner.top()..inner.bottom() {
        for x in inner.left()..inner.right() {
            set_cell(buf, x, y, Color::Rgb(PREVIEW_BASE.0, PREVIEW_BASE.1, PREVIEW_BASE.2));
        }
    }

    // Active window: gradient border.
    paint_window(buf, active, bt, |x, y| {
        let t = gradient_t(active, x, y, g.active_angle);
        blend(sample_gradient(&g.active_colors, t), PREVIEW_BASE)
    });
    // Inactive window: solid border.
    let inactive_col = blend(g.inactive, PREVIEW_BASE);
    paint_window(buf, inactive, bt, |_, _| inactive_col);
}

/// Paint a window rectangle: a `bt`-thick border (via `border`) around the fill.
fn paint_window(buf: &mut ratatui::buffer::Buffer, r: Rect, bt: u16, border: impl Fn(u16, u16) -> Color) {
    let fill = Color::Rgb(PREVIEW_FILL.0, PREVIEW_FILL.1, PREVIEW_FILL.2);
    for y in r.top()..r.bottom() {
        for x in r.left()..r.right() {
            let on_border = bt > 0
                && (x < r.left() + bt || x >= r.right().saturating_sub(bt)
                    || y < r.top() + bt || y >= r.bottom().saturating_sub(bt));
            let color = if on_border { border(x, y) } else { fill };
            set_cell(buf, x, y, color);
        }
    }
}

/// Set a single cell to a solid background color.
fn set_cell(buf: &mut ratatui::buffer::Buffer, x: u16, y: u16, color: Color) {
    if let Some(cell) = buf.cell_mut((x, y)) {
        cell.set_symbol(" ");
        cell.set_bg(color);
    }
}

/// Gradient position 0..1 for a cell, biased by the gradient angle
/// (0°→horizontal, 90°→vertical, in between→diagonal).
fn gradient_t(r: Rect, x: u16, y: u16, angle: i64) -> f64 {
    let px = (x - r.left()) as f64 / (r.width.max(2) - 1) as f64;
    let py = (y - r.top()) as f64 / (r.height.max(2) - 1) as f64;
    let f = (angle.clamp(0, 90) as f64) / 90.0;
    px * (1.0 - f) + py * f
}

/// Sample a multi-stop gradient at position `t` (0..1).
fn sample_gradient(colors: &[Rgba], t: f64) -> Rgba {
    match colors.len() {
        0 => Rgba { r: 0, g: 0, b: 0, a: 0xff },
        1 => colors[0],
        n => {
            let seg = t.clamp(0.0, 1.0) * (n - 1) as f64;
            let i = (seg.floor() as usize).min(n - 2);
            lerp(colors[i], colors[i + 1], seg - i as f64)
        }
    }
}

/// Linear interpolation between two colors.
fn lerp(a: Rgba, b: Rgba, f: f64) -> Rgba {
    let mix = |x: u8, y: u8| (x as f64 + (y as f64 - x as f64) * f).round() as u8;
    Rgba { r: mix(a.r, b.r), g: mix(a.g, b.g), b: mix(a.b, b.b), a: mix(a.a, b.a) }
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
