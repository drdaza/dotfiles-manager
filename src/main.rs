//! dotfiles-manager — a Ratatui TUI for managing dotfiles symlinks.
//!
//! Phase 1: status dashboard, selective link/unlink, backup listing, and
//! `hyprctl reload` integration. `doctor` adds a read-only system health
//! report (see `src/doctor/`).

mod app;
mod backups;
mod config;
mod doctor;
mod hypr;
mod kitty;
mod settings;
mod ui;

use std::io::{self, Stdout};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use app::App;

/// Exit code for a usage error, kept away from the doctor's 0/1/2 severities.
const EX_USAGE: i32 = 64;

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        // Non-interactive escape hatch: `dotfiles-manager status` prints the
        // dashboard to stdout and exits (handy for scripts and headless checks).
        Some("status") => {
            print_status();
            return Ok(());
        }
        // Read-only system health report; exit code is the worst status.
        Some("doctor") => return run_doctor(&args[1..]),
        // The Arch maintenance routine: the one subcommand that may run a
        // privileged command, and only after an explicit y per step.
        Some("update") => return run_update(&args[1..]),
        // Anything else falls through to the TUI, as it always has.
        _ => {}
    }

    let mut terminal = setup_terminal()?;
    let result = run(&mut terminal);
    restore_terminal(&mut terminal)?;
    result
}

/// `dotfiles-manager doctor [--json]`: run the checks, print, exit 0/1/2.
fn run_doctor(flags: &[String]) -> io::Result<()> {
    let mut json = false;
    for flag in flags {
        match flag.as_str() {
            "--json" => json = true,
            other => {
                eprintln!("doctor: unknown option `{other}` (expected --json)");
                std::process::exit(EX_USAGE);
            }
        }
    }

    let checks = doctor::run_all();
    if json {
        doctor::report::print_json(&checks);
    } else {
        doctor::report::print_human(&checks);
    }

    // Flush explicitly: process::exit does not run stdout's destructor.
    io::Write::flush(&mut io::stdout())?;
    std::process::exit(doctor::worst(&checks).exit_code());
}

/// `dotfiles-manager update [--dry-run] [--yes]`.
fn run_update(flags: &[String]) -> io::Result<()> {
    let mut opts = doctor::update::Options { dry_run: false, assume_yes: false };
    for flag in flags {
        match flag.as_str() {
            "--dry-run" | "-n" => opts.dry_run = true,
            "--yes" | "-y" => opts.assume_yes = true,
            other => {
                eprintln!("update: unknown option `{other}` (expected --dry-run, --yes)");
                std::process::exit(EX_USAGE);
            }
        }
    }
    let code = doctor::update::run_update(&opts);
    io::Write::flush(&mut io::stdout())?;
    std::process::exit(code);
}

type Tui = Terminal<CrosstermBackend<Stdout>>;

fn setup_terminal() -> io::Result<Tui> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;
    Terminal::new(CrosstermBackend::new(stdout))
}

fn restore_terminal(terminal: &mut Tui) -> io::Result<()> {
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;
    terminal.show_cursor()
}

/// Print the symlink dashboard and backup list as plain text.
fn print_status() {
    use config::MAPPINGS;
    println!("Configs:");
    for m in MAPPINGS {
        let sudo = if m.requires_sudo { " [sudo]" } else { "" };
        println!("  {:<12} {:<14} {}{}", m.name, m.status().label(), m.target_raw, sudo);
    }
    println!("\nBackups:");
    let list = backups::list();
    if list.is_empty() {
        println!("  (none)");
    }
    for b in list {
        println!("  {:<21} {:>10}  {}", b.stamp, b.human_size(), b.name);
    }

    let themes = kitty::list_themes();
    let current = kitty::current_theme();
    println!(
        "\nKitty theme: {} ({} available)",
        current.as_deref().unwrap_or("(inline colors)"),
        themes.len()
    );

    if let Ok(g) = hypr::read() {
        println!("\nHyprland general (bespoke):");
        println!("  gaps_in={}  gaps_out={}  border_size={}", g.gaps_in, g.gaps_out, g.border_size);
        let active: Vec<String> = g.active_colors.iter().map(|c| c.to_lua()).collect();
        println!("  active_border:   {} @{}°", active.join(" → "), g.active_angle);
        println!("  inactive_border: {}", g.inactive.to_lua());
    }

    let generic = settings::load(&app::hypr_generic_sources());
    println!("\nHyprland generic settings ({}):", generic.len());
    for s in &generic {
        let v = match &s.value {
            settings::Value::Int(n) => n.to_string(),
            settings::Value::Float(f) => format!("{f}"),
            settings::Value::Bool(b) => b.to_string(),
            settings::Value::Color(c) => c.to_lua(),
            settings::Value::Text(t) => format!("\"{t}\""),
        };
        println!("  {:<28} = {:<14} [{}]", s.path(), v, s.value.kind());
    }
}

fn run(terminal: &mut Tui) -> io::Result<()> {
    let mut app = App::new();
    while !app.should_quit {
        terminal.draw(|f| ui::draw(f, &app))?;

        // Poll so the loop stays responsive without busy-spinning.
        if !event::poll(Duration::from_millis(200))? {
            continue;
        }
        if let Event::Key(key) = event::read()? {
            if key.kind != KeyEventKind::Press {
                continue;
            }
            handle_key(&mut app, key.code);
        }
    }
    Ok(())
}

/// Translate a key press into an app action, respecting any pending
/// confirmation and the currently focused tab.
fn handle_key(app: &mut App, code: KeyCode) {
    use app::Tab;

    // A destructive action is awaiting confirmation: only y/n matter.
    if app.pending.is_some() {
        match code {
            KeyCode::Char('y') | KeyCode::Char('Y') => app.confirm_pending(),
            _ => app.cancel_pending(),
        }
        return;
    }

    // Color channel-editing mode captures all keys (h/l pick channel,
    // j/k change value) until dismissed.
    if app.tab == Tab::Hyprland && app.editing_color {
        match code {
            // Vertical picks the channel slider; horizontal slides its value.
            KeyCode::Char('k') | KeyCode::Up => app.cycle_channel(-1),
            KeyCode::Char('j') | KeyCode::Down => app.cycle_channel(1),
            KeyCode::Char('l') | KeyCode::Right | KeyCode::Char('+') => app.adjust_channel(1),
            KeyCode::Char('h') | KeyCode::Left | KeyCode::Char('-') => app.adjust_channel(-1),
            KeyCode::Char('L') => app.adjust_channel(16),
            KeyCode::Char('H') => app.adjust_channel(-16),
            KeyCode::Char('a') => app.apply_hypr(),
            KeyCode::Enter | KeyCode::Esc => app.end_color_edit(),
            _ => {}
        }
        return;
    }

    // Keys shared by every tab.
    match code {
        KeyCode::Char('q') | KeyCode::Esc => app.should_quit = true,
        KeyCode::Char('j') | KeyCode::Down => app.next(),
        KeyCode::Char('k') | KeyCode::Up => app.prev(),
        KeyCode::Tab | KeyCode::BackTab => app.switch_tab(),
        KeyCode::Char('R') => {
            app.refresh();
            app.message = "refreshed".into();
        }
        // Tab-specific keys.
        _ => match app.tab {
            Tab::Configs => match code {
                KeyCode::Char('l') | KeyCode::Enter => app.link_selected(),
                KeyCode::Char('u') => app.unlink_selected(),
                KeyCode::Char('r') => app.hypr_reload(),
                _ => {}
            },
            Tab::Backups => match code {
                KeyCode::Char('n') => app.create_backup(),
                KeyCode::Enter => app.request_restore(),
                KeyCode::Char('d') => app.request_delete(),
                _ => {}
            },
            Tab::Appearance => match code {
                KeyCode::Char('a') | KeyCode::Enter => app.apply_theme(),
                KeyCode::PageDown => app.page_down(),
                KeyCode::PageUp => app.page_up(),
                _ => {}
            },
            Tab::Hyprland => match code {
                KeyCode::Char('l') | KeyCode::Right | KeyCode::Char('+') => app.hypr_adjust(1),
                KeyCode::Char('h') | KeyCode::Left | KeyCode::Char('-') => app.hypr_adjust(-1),
                KeyCode::Char('L') => app.hypr_adjust(5),
                KeyCode::Char('H') => app.hypr_adjust(-5),
                KeyCode::Enter => app.hypr_activate(),
                KeyCode::Char('a') => app.apply_hypr(),
                KeyCode::Char('z') => app.revert_hypr(),
                _ => {}
            },
        },
    }
}
