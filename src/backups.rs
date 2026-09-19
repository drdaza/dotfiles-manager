//! Discovery of timestamped backup archives created by `backup.sh`.
//!
//! Backups live in `$HOME` as `dotfiles-backup-YYYYMMDD_HHMMSS.tar.gz`.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use crate::config::{dotfiles_dir, home, MAPPINGS};

/// One backup archive on disk.
pub struct Backup {
    /// File name, e.g. `dotfiles-backup-20260530_172100.tar.gz`.
    pub name: String,
    /// Parsed `YYYYMMDD_HHMMSS` stamp, formatted for display.
    pub stamp: String,
    /// Archive size in bytes.
    pub size: u64,
}

impl Backup {
    /// Absolute path of this archive in `$HOME`.
    pub fn path(&self) -> PathBuf {
        home().join(&self.name)
    }

    /// Delete this archive from disk.
    pub fn delete(&self) -> Result<String, String> {
        fs::remove_file(self.path()).map_err(|e| format!("delete: {e}"))?;
        Ok(format!("deleted {}", self.name))
    }

    /// Restore configs from this archive, mirroring `restore.sh`:
    /// remove our managed symlinks, then extract the tarball into `$HOME`.
    pub fn restore(&self) -> Result<String, String> {
        // Drop our own symlinks first so extraction can't clobber link targets.
        for m in MAPPINGS.iter().filter(|m| !m.requires_sudo) {
            let target = m.target();
            if let Ok(meta) = fs::symlink_metadata(&target) {
                if meta.file_type().is_symlink() {
                    let _ = fs::remove_file(&target);
                }
            }
        }

        let status = Command::new("tar")
            .arg("-xzf")
            .arg(self.path())
            .arg("-C")
            .arg(home())
            .status()
            .map_err(|e| format!("run tar: {e}"))?;

        if status.success() {
            Ok(format!("restored from {}", self.name))
        } else {
            Err(format!("tar extract failed for {}", self.name))
        }
    }

    /// Human-friendly size (e.g. `1.2 MB`).
    pub fn human_size(&self) -> String {
        let b = self.size as f64;
        const KB: f64 = 1024.0;
        const MB: f64 = KB * 1024.0;
        const GB: f64 = MB * 1024.0;
        if b >= GB {
            format!("{:.1} GB", b / GB)
        } else if b >= MB {
            format!("{:.1} MB", b / MB)
        } else if b >= KB {
            format!("{:.1} KB", b / KB)
        } else {
            format!("{b} B")
        }
    }
}

/// List backups in `$HOME`, newest first (by file name, which sorts by time).
pub fn list() -> Vec<Backup> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(home()) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("dotfiles-backup-") || !name.ends_with(".tar.gz") {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let stamp = format_stamp(&name);
        out.push(Backup { name, stamp, size });
    }
    // File names embed a sortable timestamp; reverse for newest-first.
    out.sort_by(|a, b| b.name.cmp(&a.name));
    out
}

/// Create a new backup by invoking the repo's `scripts/backup.sh`, the single
/// source of truth for which files get archived. Returns the new file's name.
pub fn create() -> Result<String, String> {
    let script = dotfiles_dir().join("scripts/backup.sh");
    if !script.exists() {
        return Err(format!("backup.sh not found at {}", script.display()));
    }

    // Snapshot existing names so we can identify the one backup.sh just wrote.
    let before: std::collections::HashSet<String> =
        list().into_iter().map(|b| b.name).collect();

    let output = Command::new("bash")
        .arg(&script)
        .output()
        .map_err(|e| format!("run backup.sh: {e}"))?;

    if !output.status.success() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!("backup.sh failed: {}", err.trim()));
    }

    match list().into_iter().find(|b| !before.contains(&b.name)) {
        Some(b) => Ok(format!("created {}", b.name)),
        None => Ok("backup created".into()),
    }
}

/// Turn `dotfiles-backup-20260530_172100.tar.gz` into `2026-05-30 17:21:00`.
fn format_stamp(name: &str) -> String {
    let raw = name
        .strip_prefix("dotfiles-backup-")
        .and_then(|s| s.strip_suffix(".tar.gz"))
        .unwrap_or(name);
    // Expect YYYYMMDD_HHMMSS.
    let bytes = raw.as_bytes();
    if raw.len() == 15 && bytes[8] == b'_' {
        format!(
            "{}-{}-{} {}:{}:{}",
            &raw[0..4],
            &raw[4..6],
            &raw[6..8],
            &raw[9..11],
            &raw[11..13],
            &raw[13..15],
        )
    } else {
        raw.to_string()
    }
}
