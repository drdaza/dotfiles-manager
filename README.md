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
- **Hyprland look** ✅ — only the settings that change how the desktop looks,
  grouped (Windows, Border, Opacity, Shadow, Blur, Animations), each with a
  one-line explanation:
  - **Live by default:** every change is pushed to the running Hyprland with
    `hyprctl eval`, so your real desktop is the preview. `a` keeps the look
    (writes only the changed lines to `hypr-conf/*.lua`, comments intact);
    `z` reverts. Quitting with unsaved live changes asks keep / revert / stay.
    `t` turns live off to experiment in the preview only.
  - **Pixel preview:** three tiled windows drawn over your current wallpaper
    at 1:1 pixel scale — gaps, border gradient, corner radius and shape,
    shadow, opacity and blur use the real pixel values — shown as an image
    (kitty graphics protocol).
  - **Kitty sync:** `s` takes the border gradient, unfocused border and shadow
    color from the active kitty theme so terminal and window chrome match.
  - **Animations:** global switch, one duration scale for every animation,
    and the window / workspace transition styles.
- **Wallpapers** ✅ — browse `~/wallpapers/` with a real image preview (kitty
  graphics protocol; sixel or half-blocks elsewhere), set one per monitor
  (rewrites that monitor's `wallpaper { }` block in `hyprpaper.conf` and switches
  the running hyprpaper over IPC — no restart), and normalize file names
  (`toji-fushiguro-3440x1440-15235.png` → `toji-fushiguro.png`) with the conf
  references updated to match.
- Kitty beyond themes (font, opacity, padding) — _planned_.
- Waybar — _planned_.

### How the generic engine works

`src/settings.rs` parses each config file into typed `Setting`s (`key = value`
with an inferred `Int`/`Float`/`Bool`/`Color`/`Text` value and its source line),
and writes a single value back by rewriting **just that line** — indentation,
trailing commas, and comments are preserved. The Hyprland tab reads
`decoration.lua` through it and shows a curated subset (`src/look.rs`); the same
engine will drive Kitty (a whitespace `key value` dialect) and more.

## System doctor (`doctor`) — freshness checks

`dotfiles-manager doctor` prints a **read-only** health report for the machine:
what is stale, what is silently broken, and how far behind the updates are. It
never changes anything — no `pacman -Sy`/`-Syu`, no removals, no sudo, no
timers touched. Where a remedy exists it is printed as a command **string** for
you to run yourself.

```sh
cargo run -- doctor          # colourised report
cargo run -- doctor --json   # machine-readable (for scripts / a waybar dot)
```

Exit code is the worst status found: **0** all ok · **1** any warn · **2** any
problem (a bad option exits 64).

Phase 1 covers the *freshness* group:

| Check                  | Source                                                            | Thresholds             |
| ---------------------- | ----------------------------------------------------------------- | ---------------------- |
| last full upgrade      | newest `starting full system upgrade` in `/var/log/pacman.log`     | >14 d warn · >30 d red |
| pending repo updates   | `checkupdates` (never touches the real sync db)                     | >100 warn              |
| pending AUR updates    | `yay -Qua`                                                         | >100 warn              |
| mirrorlist age         | mtime of `/etc/pacman.d/mirrorlist` + `reflector.timer`            | >30 d warn             |
| reboot required        | `uname -r` vs `pacman -Q linux`, `/usr/lib/modules/<running>`, and `/proc/driver/nvidia/version` vs `nvidia-open-dkms` | any mismatch = red |
| `.pacnew` files        | `find /etc -name '*.pacnew'`                                        | any = warn             |
| mirrorlist servers     | uncommented `Server =` lines in `/etc/pacman.d/mirrorlist`         | none = red             |
| multilib repo          | `[multilib]` in `/etc/pacman.conf` vs `lib32-*` in `pacman -Qq`     | missing while lib32 installed = red |
| orphan packages        | `pacman -Qdtq`                                                     | listed only — **never** auto-removable |
| pacman cache size      | `du -sk /var/cache/pacman/pkg` + `paccache.timer`                   | >5 GiB warn            |
| failed units           | `systemctl --failed`, `systemctl --user --failed`                   | any = red              |
| boot time              | `systemd-analyze`                                                  | informational          |

A missing tool, an unreadable file or a failed query degrades to **warn** with
the reason — never to a silent "ok".

### Layout

`src/doctor/` keeps evidence-gathering, judgement and rendering apart:

- `mod.rs` — `Status` / `Check` / `run_all()` and the command runner (explicit
  argument lists, no shell, stdin closed; checks run on their own threads so the
  two network queries overlap).
- `freshness.rs` — one `fn() -> Check` per check, each delegating to a pure
  `judge_*` function that takes plain strings/numbers, so all thresholds and
  parsers are unit-tested against fixtures with no shelling out.
- `time.rs` — pacman timestamp parsing and civil-date → epoch arithmetic (no
  date crate).
- `report.rs` — the colourised writer (respects `NO_COLOR` and non-TTY output)
  and the hand-rolled JSON.

### `update` and `.pacnew` files

`dotfiles-manager update [--dry-run] [--yes]` runs the maintenance routine
(news gate → mirrors → `-Syu` → cache → `.pacnew` → reboot check → orphans).
Each `.pacnew` is classified before anything is offered:

- `mirrorlist.pacnew` → **discard**: an all-commented template; only
  `sudo rm` is offered (own `y/N`, not covered by `--yes`).
- hand-edited configs (`pacman.conf`, `locale.gen`, `fstab`, `sudoers`,
  `mkinitcpio.conf`, `default/grub`, …) → **review only**: a `diff -u` /
  `nvim -d` command is printed; overwrite is never offered, since it loses
  `[multilib]`, enabled locales, mounts, etc.
- anything else → `sudo DIFFPROG=nvim pacdiff`, with its keys explained first.
  pacdiff is withheld while a review-only file is pending.

Afterwards (also in `--dry-run`) a read-only check confirms the mirrorlist
still has servers and `[multilib]` is enabled if `lib32-` packages are
installed, printing the fix if not.

Not yet implemented: the **Arch news** check (needs network + an RSS parser),
config health, disk/stale detection and the `update` routine.

## Usage

```sh
cargo run                  # launch the TUI
cargo run -- status        # print the dashboard as plain text (no TTY needed)
cargo run -- doctor        # read-only system health report (exit 0/1/2)
cargo run -- doctor --json # same, as JSON
```

### Keys

Shared:

| Key            | Action                   |
| -------------- | ------------------------ |
| `j` / `k` / ↑↓ | move selection           |
| `Tab`          | next tab                 |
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

Hyprland tab:

| Key                 | Action                                          |
| ------------------- | ----------------------------------------------- |
| `h` / `l` (`←`/`→`) | change value (numbers step, toggles, choices)   |
| `H` / `L`           | bigger step                                     |
| `Enter`             | color picker / toggle / next choice             |
| `s`                 | take colors from the active kitty theme         |
| `t`                 | live on/off                                     |
| `a`                 | keep: write changes to `hypr-conf/*.lua`        |
| `z`                 | revert to the saved look                        |

Hyprland tab (RGB picker — when editing a color):

| Key                | Action                          |
| ------------------ | ------------------------------- |
| `j` / `k` (`↓`/`↑`)| select channel slider (R/G/B/A) |
| `h` / `l` (`←`/`→`)| slide value ∓1                  |
| `H` / `L`          | slide value ∓16                 |
| `Enter` / `Esc`    | leave the picker                |
| `a`                | keep the look                   |

The picker draws a gradient slider bar per channel (the full 0–255 spectrum for
that channel) with a caret at the current value; the preview (and, when live,
the desktop) updates as you slide.

Wallpapers tab (● = current on the target monitor, ○ = on another monitor):

| Key             | Action                                          |
| --------------- | ----------------------------------------------- |
| `a` / `Enter`   | set highlighted wallpaper on the target monitor |
| `m`             | cycle target monitor                            |
| `N`             | normalize all file names (confirm)              |
| `PgUp` / `PgDn` | jump a page                                     |

## Roadmap

- **Doctor** — config health (binaries/fonts/glyphs referenced by configs,
  symlink sanity, expected daemons), disk/stale detection, Arch news, and an
  `update` command that runs the Arch maintenance routine in the right order.
- **Phase 2** — appearance editor (Hyprland colors/gaps/wallpaper, Waybar CSS
  themes, Kitty color schemes) with live preview.
- **Phase 3** — git integration (sync status, pull + diff before apply).
