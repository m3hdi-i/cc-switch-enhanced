//! First-launch import of the official CC Switch data into this fork's own data dir.
//!
//! The fork keeps its data in `~/.cc-switch-enhanced` so it can be installed next to the
//! official app. On the first launch, if the official `~/.cc-switch` holds a database, the
//! user may copy it over. The official directory is only ever read.

use std::fs;
use std::path::Path;
use std::time::Duration;

use rusqlite::backup::Backup;
use rusqlite::{Connection, OpenFlags};

use crate::error::AppError;

/// Data directory name of the official app (under the home directory).
pub const UPSTREAM_DIR_NAME: &str = ".cc-switch";
/// Data directory name of this fork (under the home directory).
pub const FORK_DIR_NAME: &str = ".cc-switch-enhanced";

const DB_FILE: &str = "cc-switch.db";
const DB_STAGING_FILE: &str = "cc-switch.db.importing";
const IMPORT_MARKER_FILE: &str = ".imported-from-cc-switch";
const UPSTREAM_DEFAULT_PORT: i64 = 15721;
const FORK_DEFAULT_PORT: i64 = 15731;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportReport {
    pub files_copied: usize,
    pub ports_rewritten: usize,
}

/// True iff the fork has no database yet and the official app has one.
pub fn should_offer_import(new_dir: &Path, old_dir: &Path) -> bool {
    !new_dir.join(DB_FILE).exists() && old_dir.join(DB_FILE).exists()
}

/// Marks that `new_dir` was just filled by an import. The import is followed by a restart,
/// so the follow-up work (route resync) happens on the next launch, which reads the marker.
pub fn mark_imported(new_dir: &Path) -> Result<(), AppError> {
    let marker = new_dir.join(IMPORT_MARKER_FILE);
    fs::write(&marker, b"").map_err(|e| AppError::io(&marker, e))
}

/// True iff an import left its marker in `new_dir`; the marker is removed, so this returns
/// true for one launch only.
pub fn take_import_marker(new_dir: &Path) -> bool {
    fs::remove_file(new_dir.join(IMPORT_MARKER_FILE)).is_ok()
}

/// Copy the official app's data into `new_dir`. `old_dir` is never modified.
///
/// The database goes through SQLite's online backup API (so WAL contents are included) and
/// is only moved to its final name once everything else has been copied, which keeps
/// `should_offer_import` true after a failed attempt.
pub fn import_from_upstream(old_dir: &Path, new_dir: &Path) -> Result<ImportReport, AppError> {
    fs::create_dir_all(new_dir).map_err(|e| AppError::io(new_dir, e))?;

    let staging = new_dir.join(DB_STAGING_FILE);
    let result = import_inner(old_dir, new_dir, &staging);
    if result.is_err() {
        let _ = fs::remove_file(&staging);
    }
    result
}

fn import_inner(old_dir: &Path, new_dir: &Path, staging: &Path) -> Result<ImportReport, AppError> {
    let db_err = |e: rusqlite::Error| AppError::Database(e.to_string());

    // A previous failed attempt may have left a staging file behind.
    let _ = fs::remove_file(staging);

    // Opening a WAL database creates `-wal` / `-shm` next to it. Remember which sidecars were
    // already there (official app running or crashed) and remove only the ones we create.
    let sidecars: Vec<_> = ["cc-switch.db-wal", "cc-switch.db-shm"]
        .iter()
        .map(|name| {
            let path = old_dir.join(name);
            let existed = path.exists();
            (path, existed)
        })
        .collect();
    let backup_result = backup_db(&old_dir.join(DB_FILE), staging);
    for (path, existed) in &sidecars {
        if !existed {
            let _ = fs::remove_file(path);
        }
    }
    backup_result.map_err(db_err)?;

    let ports_rewritten = {
        let conn = Connection::open(staging).map_err(db_err)?;
        // Older databases may not have the table yet; upstream migrations create it later.
        let has_table: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'proxy_config')",
                [],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        let changed = if has_table {
            conn.execute(
                "UPDATE proxy_config SET listen_port = ?1 WHERE listen_port = ?2",
                rusqlite::params![FORK_DEFAULT_PORT, UPSTREAM_DEFAULT_PORT],
            )
            .map_err(db_err)?
        } else {
            0
        };
        // Fold the journal back into the single staging file before it is renamed.
        let _ = conn.pragma_update(None, "journal_mode", "DELETE");
        changed
    };

    let mut files_copied = 0;
    copy_dir(old_dir, new_dir, true, &mut files_copied)?;

    fs::rename(staging, new_dir.join(DB_FILE)).map_err(|e| AppError::io(staging, e))?;
    files_copied += 1;

    Ok(ImportReport {
        files_copied,
        ports_rewritten,
    })
}

/// Online-backup `src` into a fresh `dst`. Both connections are closed on return.
fn backup_db(src: &Path, dst: &Path) -> rusqlite::Result<()> {
    let src = Connection::open_with_flags(
        src,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let mut dst = Connection::open(dst)?;
    let backup = Backup::new(&src, &mut dst)?;
    backup.run_to_completion(64, Duration::from_millis(0), None)
}

/// Whether an entry is left out of the import. `top_level` entries only.
fn is_skipped(name: &str, is_dir: bool, top_level: bool) -> bool {
    if is_dir {
        // The official app's own logs and DB backups; the fork makes its own.
        return top_level && (name == "logs" || name == "backups");
    }
    name == DB_FILE
        || name == DB_STAGING_FILE
        || name.ends_with(".db-wal")
        || name.ends_with(".db-shm")
        || name.starts_with("headroom-ledger.db")
}

fn copy_dir(from: &Path, to: &Path, top_level: bool, copied: &mut usize) -> Result<(), AppError> {
    for entry in fs::read_dir(from).map_err(|e| AppError::io(from, e))? {
        let entry = entry.map_err(|e| AppError::io(from, e))?;
        let path = entry.path();
        let file_type = entry.file_type().map_err(|e| AppError::io(&path, e))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if file_type.is_symlink() {
            log::warn!("Import skipped symlink {}", path.display());
            continue;
        }
        if is_skipped(&name_str, file_type.is_dir(), top_level) {
            continue;
        }
        let target = to.join(&name);
        if file_type.is_dir() {
            fs::create_dir_all(&target).map_err(|e| AppError::io(&target, e))?;
            copy_dir(&path, &target, false, copied)?;
        } else if file_type.is_file() {
            fs::copy(&path, &target).map_err(|e| AppError::io(&path, e))?;
            *copied += 1;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// Builds a WAL-mode DB like the official app does. Returns the still-open connection;
    /// dropping it closes the DB and removes the `-wal` / `-shm` files.
    fn make_db(path: &Path, ports: &[i64]) -> Connection {
        let conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute(
            "CREATE TABLE proxy_config (app_type TEXT PRIMARY KEY, listen_port INTEGER NOT NULL)",
            [],
        )
        .unwrap();
        for (i, port) in ports.iter().enumerate() {
            conn.execute(
                "INSERT INTO proxy_config (app_type, listen_port) VALUES (?1, ?2)",
                rusqlite::params![format!("app{i}"), port],
            )
            .unwrap();
        }
        conn
    }

    fn list_files(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path.strip_prefix(root).unwrap().to_path_buf());
                }
            }
        }
        out.sort();
        out
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn offers_import_only_when_new_missing_and_old_present() {
        for (new_has, old_has, expected) in [
            (false, false, false),
            (false, true, true),
            (true, false, false),
            (true, true, false),
        ] {
            let new_dir = tempfile::tempdir().unwrap();
            let old_dir = tempfile::tempdir().unwrap();
            if new_has {
                fs::write(new_dir.path().join("cc-switch.db"), b"x").unwrap();
            }
            if old_has {
                fs::write(old_dir.path().join("cc-switch.db"), b"x").unwrap();
            }
            assert_eq!(
                should_offer_import(new_dir.path(), old_dir.path()),
                expected,
                "new_has={new_has} old_has={old_has}"
            );
        }
    }

    #[test]
    fn import_copies_db_and_files_but_not_logs_or_ledger() {
        let old = tempfile::tempdir().unwrap();
        let new_root = tempfile::tempdir().unwrap();
        let new_dir = new_root.path().join(".cc-switch-enhanced");

        drop(make_db(&old.path().join("cc-switch.db"), &[15721, 9999]));
        assert!(!old.path().join("cc-switch.db-wal").exists());
        write(&old.path().join("settings.json"), "{}");
        write(&old.path().join("skills/a/SKILL.md"), "# a");
        write(&old.path().join("logs/x.log"), "log");
        write(&old.path().join("backups/x.db"), "backup");
        write(&old.path().join("headroom-ledger.db"), "ledger");
        write(&old.path().join("headroom-ledger.db-wal"), "ledger-wal");

        let files_before = list_files(old.path());
        let db_before = fs::read(old.path().join("cc-switch.db")).unwrap();

        let report = import_from_upstream(old.path(), &new_dir).unwrap();

        assert!(new_dir.join("cc-switch.db").is_file());
        assert!(new_dir.join("settings.json").is_file());
        assert!(new_dir.join("skills/a/SKILL.md").is_file());
        assert!(!new_dir.join("logs").exists());
        assert!(!new_dir.join("backups").exists());
        assert!(!new_dir.join("headroom-ledger.db").exists());
        assert!(!new_dir.join("headroom-ledger.db-wal").exists());
        assert!(!new_dir.join("cc-switch.db.importing").exists());

        // The old dir is untouched.
        assert_eq!(list_files(old.path()), files_before);
        assert_eq!(
            fs::read(old.path().join("cc-switch.db")).unwrap(),
            db_before
        );

        assert_eq!(report.ports_rewritten, 1);
        assert_eq!(report.files_copied, 3);
        let conn = Connection::open(new_dir.join("cc-switch.db")).unwrap();
        let port = |app: &str| -> i64 {
            conn.query_row(
                "SELECT listen_port FROM proxy_config WHERE app_type = ?1",
                [app],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(port("app0"), 15731);
        assert_eq!(port("app1"), 9999);
    }

    #[test]
    fn import_keeps_preexisting_wal_sidecars_and_includes_their_data() {
        let old = tempfile::tempdir().unwrap();
        let new_dir = tempfile::tempdir().unwrap();
        // The official app is "running": its connection stays open, so -wal/-shm exist.
        let _live = make_db(&old.path().join("cc-switch.db"), &[15721]);
        let wal = old.path().join("cc-switch.db-wal");
        let shm = old.path().join("cc-switch.db-shm");
        assert!(wal.exists() && shm.exists());

        let report = import_from_upstream(old.path(), new_dir.path()).unwrap();

        assert!(wal.exists() && shm.exists());
        assert_eq!(report.ports_rewritten, 1);
        assert!(!new_dir.path().join("cc-switch.db-wal").exists());
        assert!(!new_dir.path().join("cc-switch.db-shm").exists());
    }

    #[test]
    fn import_tolerates_a_db_without_proxy_config() {
        let old = tempfile::tempdir().unwrap();
        let new_dir = tempfile::tempdir().unwrap();
        let conn = Connection::open(old.path().join("cc-switch.db")).unwrap();
        conn.execute("CREATE TABLE providers (id TEXT PRIMARY KEY)", [])
            .unwrap();
        drop(conn);

        let report = import_from_upstream(old.path(), new_dir.path()).unwrap();

        assert_eq!(report.ports_rewritten, 0);
        assert!(new_dir.path().join("cc-switch.db").is_file());
    }

    #[test]
    fn failed_import_leaves_no_database_behind() {
        let old = tempfile::tempdir().unwrap();
        let new_dir = tempfile::tempdir().unwrap();
        // Not an SQLite file.
        fs::write(old.path().join("cc-switch.db"), b"not a database at all").unwrap();

        assert!(import_from_upstream(old.path(), new_dir.path()).is_err());
        assert!(should_offer_import(new_dir.path(), old.path()));
        assert!(!new_dir.path().join("cc-switch.db.importing").exists());
    }

    #[test]
    #[serial_test::serial]
    fn default_data_dir_is_fork_dir() {
        let home = tempfile::tempdir().unwrap();
        let _env = crate::test_support::EnvVars::new().set("CC_SWITCH_TEST_HOME", home.path());
        let dir = crate::config::get_app_config_dir();
        assert!(dir.ends_with(".cc-switch-enhanced"), "{}", dir.display());
    }

    #[test]
    fn import_marker_is_taken_exactly_once() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!take_import_marker(dir.path()));
        mark_imported(dir.path()).unwrap();
        assert!(take_import_marker(dir.path()));
        assert!(!take_import_marker(dir.path()));
    }
}
