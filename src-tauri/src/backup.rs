//! Database backups. Immich's server makes them (the desktop patch points it at
//! the bundled `pg_dump`); this lists them and asks for new ones.
//!
//! A backup is the database only: albums, people, dates, edits. The photos are
//! the files in the library folder.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::api;
use crate::layout::Layout;

const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Serialize)]
pub struct Backup {
    pub name: String,
    pub bytes: u64,
    /// Seconds since 1970.
    pub made: u64,
}

#[derive(Serialize)]
pub struct Backups {
    pub folder: String,
    /// Newest first.
    pub items: Vec<Backup>,
}

fn folder(library: &Path) -> PathBuf {
    Layout::own_media(library).join("backups")
}

pub fn list(library: &Path) -> Backups {
    let folder = folder(library);
    let mut items: Vec<Backup> = std::fs::read_dir(&folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            // `.tmp` is one still being written.
            if !name.ends_with(".sql.gz") || !name.contains("immich-db-backup-") {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let made = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
            Some(Backup { name, bytes: meta.len(), made })
        })
        .collect();
    items.sort_by(|a, b| b.made.cmp(&a.made));
    Backups { folder: crate::layout::plain(&folder), items }
}

pub fn is_stale(library: &Path) -> bool {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
    list(library)
        .items
        .first()
        .is_none_or(|newest| now.as_secs().saturating_sub(newest.made) > STALE_AFTER.as_secs())
}

/// Queue a backup job. It finishes on its own; the list shows it when it has.
pub fn start(port: u16, api_key: &str) -> Result<(), String> {
    if api_key.is_empty() {
        return Err("No API key yet. Add one under Overview first.".into());
    }
    let response = api::request_with(
        port,
        "POST",
        "/api/jobs",
        Some(r#"{"name":"backup-database"}"#),
        &[("x-api-key", api_key)],
    )
    .map_err(|error| format!("The server is not running: {error}"))?;
    match response.status {
        200..=299 => Ok(()),
        401 | 403 => Err("Immich rejected the API key. It needs an administrator\'s key.".into()),
        status => Err(format!("The server answered {status}")),
    }
}

pub fn open_folder(library: &Path) -> Result<(), String> {
    let folder = folder(library);
    std::fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    Command::new(program)
        .arg(folder)
        .spawn()
        .map(drop)
        .map_err(|error| format!("Could not open the folder: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_finished_dumps_are_listed() {
        let library = std::env::temp_dir().join(format!("immich-backups-{}", std::process::id()));
        let dir = folder(&library);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(is_stale(&library));
        for name in [".immich", "immich-db-backup-1.sql.gz.tmp", "immich-db-backup-2.sql.gz"] {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        let found = list(&library);
        assert_eq!(found.items.len(), 1);
        assert!(!is_stale(&library));
        let _ = std::fs::remove_dir_all(&library);
    }
}
