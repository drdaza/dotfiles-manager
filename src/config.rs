//! Data model: the dotfiles symlink map plus status detection and actions.
//!
//! Mirrors `~/dotfiles/scripts/install.sh`. Sources are relative to the
//! dotfiles repo root (`$HOME/dotfiles`); targets are absolute paths.

use std::fs;
use std::path::{Path, PathBuf};

/// One managed symlink: a file/dir in the dotfiles repo linked to a location.
pub struct Mapping {
    /// Human label shown in the UI, e.g. `"zsh"`.
    pub name: &'static str,
    /// Path inside the dotfiles repo, relative to its root.
    pub source_rel: &'static str,
    /// Absolute target path, with a leading `~` expanded at runtime.
    pub target_raw: &'static str,
    /// Whether linking requires root (SDDM system paths). Phase 1 only reports
    /// status for these; it does not attempt privileged actions.
    pub requires_sudo: bool,
}

/// The full set of managed mappings, mirroring install.sh.
pub const MAPPINGS: &[Mapping] = &[
    Mapping { name: "zsh",        source_rel: "shell/.zshrc",    target_raw: "~/.zshrc",          requires_sudo: false },
    Mapping { name: "bash",       source_rel: "shell/.bashrc",   target_raw: "~/.bashrc",         requires_sudo: false },
    Mapping { name: "p10k",       source_rel: "shell/.p10k.zsh", target_raw: "~/.p10k.zsh",       requires_sudo: false },
    Mapping { name: "git",        source_rel: "git/.gitconfig",  target_raw: "~/.gitconfig",      requires_sudo: false },
    Mapping { name: "hypr",       source_rel: "config/hypr",     target_raw: "~/.config/hypr",    requires_sudo: false },
    Mapping { name: "kitty",      source_rel: "config/kitty",    target_raw: "~/.config/kitty",   requires_sudo: false },
    Mapping { name: "waybar",     source_rel: "config/waybar",   target_raw: "~/.config/waybar",  requires_sudo: false },
    Mapping { name: "sddm-theme", source_rel: "sddm/themes/minimal-dark", target_raw: "/usr/share/sddm/themes/minimal-dark", requires_sudo: true },
    Mapping { name: "sddm-conf",  source_rel: "sddm/sddm.conf",  target_raw: "/etc/sddm.conf",    requires_sudo: true },
];

/// Live status of a single mapping's target on disk.
#[derive(Clone, PartialEq, Eq)]
pub enum LinkStatus {
    /// Target is a symlink pointing at our source, and the source exists.
    Live,
    /// Target symlinks to our source, but the source is missing (dangling).
    Broken,
    /// Target is a symlink, but points somewhere other than our source.
    WrongTarget(PathBuf),
    /// Target exists as a real file or directory (not a symlink).
    Conflict,
    /// Nothing exists at the target path.
    Missing,
}

impl LinkStatus {
    /// Short icon + label for the dashboard.
    pub fn label(&self) -> &'static str {
        match self {
            LinkStatus::Live => "● live",
            LinkStatus::Broken => "● broken",
            LinkStatus::WrongTarget(_) => "● wrong-link",
            LinkStatus::Conflict => "● conflict",
            LinkStatus::Missing => "○ missing",
        }
    }
}

/// Absolute path of the dotfiles repo root (`$HOME/dotfiles`).
pub fn dotfiles_dir() -> PathBuf {
    home().join("dotfiles")
}

/// The user's home directory, from `$HOME`.
pub fn home() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".into()))
}

/// Expand a leading `~` in a target path to the home directory.
fn expand(target_raw: &str) -> PathBuf {
    match target_raw.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None => PathBuf::from(target_raw),
    }
}

impl Mapping {
    /// Absolute path this mapping links *to*.
    pub fn target(&self) -> PathBuf {
        expand(self.target_raw)
    }

    /// Absolute path of the source inside the dotfiles repo.
    pub fn source(&self) -> PathBuf {
        dotfiles_dir().join(self.source_rel)
    }

    /// Inspect the filesystem and classify the current link status.
    pub fn status(&self) -> LinkStatus {
        let target = self.target();
        let source = self.source();
        match fs::symlink_metadata(&target) {
            Err(_) => LinkStatus::Missing,
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    match fs::read_link(&target) {
                        Ok(dest) if dest == source => {
                            if source.exists() {
                                LinkStatus::Live
                            } else {
                                LinkStatus::Broken
                            }
                        }
                        Ok(dest) => LinkStatus::WrongTarget(dest),
                        Err(_) => LinkStatus::Broken,
                    }
                } else {
                    LinkStatus::Conflict
                }
            }
        }
    }

    /// Create (or refresh) the symlink for this mapping.
    ///
    /// A pre-existing real file/dir is moved aside to `<target>.backup`.
    /// Returns a human-readable summary on success.
    pub fn link(&self) -> Result<String, String> {
        if self.requires_sudo {
            return Err(format!("{}: needs root; link manually with install.sh", self.name));
        }
        let target = self.target();
        let source = self.source();

        if !source.exists() {
            return Err(format!("source missing: {}", source.display()));
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }

        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                fs::remove_file(&target)
                    .map_err(|e| format!("remove old link: {e}"))?;
            }
            Ok(_) => {
                let backup = with_backup_suffix(&target);
                fs::rename(&target, &backup)
                    .map_err(|e| format!("backup existing: {e}"))?;
            }
            Err(_) => {}
        }

        symlink(&source, &target).map_err(|e| format!("symlink: {e}"))?;
        Ok(format!("linked {} → {}", self.name, target.display()))
    }

    /// Remove the symlink for this mapping (only if it is our symlink).
    pub fn unlink(&self) -> Result<String, String> {
        if self.requires_sudo {
            return Err(format!("{}: needs root; remove manually", self.name));
        }
        let target = self.target();
        match fs::symlink_metadata(&target) {
            Ok(meta) if meta.file_type().is_symlink() => {
                fs::remove_file(&target).map_err(|e| format!("unlink: {e}"))?;
                Ok(format!("removed link {}", target.display()))
            }
            Ok(_) => Err(format!("{} is not a symlink; left untouched", target.display())),
            Err(_) => Err(format!("{} not present", target.display())),
        }
    }
}

/// Append a non-clobbering `.backup` suffix to a path.
fn with_backup_suffix(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(".backup");
    PathBuf::from(s)
}

#[cfg(unix)]
fn symlink(source: &Path, target: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, target)
}
