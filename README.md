# dotfiles-manager

A Rust + Ratatui TUI for managing my dotfiles (`~/dotfiles`). Kept in a
separate repo so config files stay free of build artifacts.

## Phase 1 — core utility (done)

- **Status dashboard** — every managed symlink at a glance: live / broken /
  wrong-link / conflict / missing.
- **Selective link/unlink** — install or remove individual configs.
- **Backup management** — list past `dotfiles-backup-*.tar.gz` archives, create
  a new one (via the repo's `backup.sh`), and restore or delete a selected
  archive (both behind a y/N confirmation).
- **`hyprctl reload`** integration.

## Phase 2 — appearance editor (in progress)

- **Kitty color schemes** ✅ — browse the 169 vendored themes, preview a theme's
  background/foreground and 16-color palette as live swatches, and apply one
  (rewrites the `include` line in `kitty.conf` and reloads running kitty via
  `SIGUSR1`).
- **Hyprland designer** ✅ — two layers:
  - _Bespoke (general.lua):_ `gaps_in`/`gaps_out`/`border_size`, gradient `angle`,
    and the active-gradient + inactive border colors edited via an RGB picker,
    with a **live mock-window preview**.
  - _Generic engine:_ **every other** `hypr-conf/*.lua` setting (decoration
    rounding/blur/opacity/shadow, cursor, input, layout, misc…) auto-exposed as
    typed editors — number sliders, bool toggles, color picker — grouped by
    section. ~50 settings with zero per-setting code.

  `a` commits all changes (targeted line rewrites that preserve formatting) and
  reloads Hyprland once.
- Kitty beyond themes (font, opacity, padding) — _planned_.
- Waybar — _planned_.

### How the generic engine works

`src/settings.rs` parses each config file into typed `Setting`s (`key = value`
with an inferred `Int`/`Float`/`Bool`/`Color`/`Text` value and its source line),
and writes a single value back by rewriting **just that line** — indentation,
trailing commas, and comments are preserved. Numbers render as sliders, bools as
toggles, colors open the RGB picker. The same engine will drive Kitty (a
whitespace `key value` dialect) and more.

## Usage

```sh
cargo run            # launch the TUI
cargo run -- status  # print the dashboard as plain text (no TTY needed)
```

### Keys

Shared:

| Key            | Action                   |
| -------------- | ------------------------ |
| `j` / `k` / ↑↓ | move selection           |
| `Tab`          | switch Configs ↔ Backups |
| `R`            | refresh from disk        |
| `q` / `Esc`    | quit                     |

Configs tab:

| Key           | Action                          |
| ------------- | ------------------------------- |
| `l` / `Enter` | link (install) selected config  |
| `u`           | unlink (remove) selected config |
| `r`           | `hyprctl reload`                |

Backups tab:

| Key     | Action                              |
| ------- | ----------------------------------- |
| `n`     | create a new backup                 |
| `Enter` | restore selected backup (confirm)   |
| `d`     | delete selected backup (confirm)    |

Appearance tab:

| Key             | Action                      |
| --------------- | --------------------------- |
| `PgUp` / `PgDn` | jump a page (169 themes)    |
| `a` / `Enter`   | apply highlighted theme     |

Hyprland tab (rows):

| Key                | Action                                   |
| ------------------ | ---------------------------------------- |
| `h` / `l` (`←`/`→`)| adjust selected number ∓1                |
| `H` / `L`          | adjust selected number ∓5                |
| `Enter`            | edit highlighted color (channel mode)    |
| `a`                | apply to `general.lua` + `hyprctl reload`|
| `z`                | revert unsaved edits                     |

Hyprland tab (RGB picker — when editing a color):

| Key                | Action                          |
| ------------------ | ------------------------------- |
| `j` / `k` (`↓`/`↑`)| select channel slider (R/G/B/A) |
| `h` / `l` (`←`/`→`)| slide value ∓1                  |
| `H` / `L`          | slide value ∓16                 |
| `Enter` / `Esc`    | leave the picker                |
| `a`                | apply to `general.lua` + reload |

The picker draws a gradient slider bar per channel (the full 0–255 spectrum for
that channel) with a caret at the current value; the right-hand mock-window
preview updates live as you slide.

## Roadmap

- **Phase 2** — appearance editor (Hyprland colors/gaps/wallpaper, Waybar CSS
  themes, Kitty color schemes) with live preview.
- **Phase 3** — git integration (sync status, pull + diff before apply).
