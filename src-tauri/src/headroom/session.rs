//! Reset of Headroom's dashboard "session" (persisted in its savings file).
//!
//! Headroom only rolls the session over after 60 minutes without requests. A session whose
//! `last_activity_at` is null counts as expired, so nulling it makes the dashboard start empty.

use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

fn expand(raw: &str) -> Option<PathBuf> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t == "~" {
        return Some(crate::config::get_home_dir());
    }
    if let Some(rest) = t.strip_prefix("~/") {
        return Some(crate::config::get_home_dir().join(rest));
    }
    Some(PathBuf::from(t))
}

/// Savings file path, resolved the way Headroom does.
pub fn savings_path() -> PathBuf {
    let env = |k: &str| std::env::var(k).ok().and_then(|v| expand(&v));
    if let Some(p) = env("HEADROOM_SAVINGS_PATH") {
        return p;
    }
    if let Some(dir) = env("HEADROOM_WORKSPACE_DIR") {
        return dir.join("proxy_savings.json");
    }
    crate::config::get_home_dir()
        .join(".headroom")
        .join("proxy_savings.json")
}

/// Null `display_session.last_activity_at` in the savings file at `path`.
/// Returns whether the file was rewritten; missing/unparsable/other shapes are left alone.
pub fn reset_session_at(path: &Path) -> std::io::Result<bool> {
    // Resolve symlinks so the rename replaces the real file, not the link.
    let path = match std::fs::canonicalize(path) {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let path = path.as_path();
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let Ok(mut doc) = serde_json::from_str::<Value>(&text) else {
        return Ok(false);
    };
    let Some(session) = doc
        .get_mut("display_session")
        .and_then(Value::as_object_mut)
    else {
        return Ok(false);
    };
    session.insert("last_activity_at".into(), Value::Null);
    let out = if text.contains('\n') {
        serde_json::to_string_pretty(&doc)
    } else {
        serde_json::to_string(&doc)
    }
    .map_err(std::io::Error::other)?;

    // Note: a second Headroom instance saving between our read and the rename would have its
    // last save overwritten until its next save (acceptable; the file is never corrupted).
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    // NamedTempFile is created 0600 on Unix, so the data is never world-readable.
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    // Unix only: on Windows the only permission bit is read-only, and copying it would make
    // the replace (and the temp file's cleanup) fail.
    #[cfg(unix)]
    tmp.as_file()
        .set_permissions(std::fs::metadata(path)?.permissions())?;
    tmp.write_all(out.as_bytes())?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| e.error)?;
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(true)
}

/// Fail-open reset of the real savings file, called right before spawning Headroom.
pub fn reset_dashboard_session() {
    let path = savings_path();
    if let Err(e) = reset_session_at(&path) {
        log::warn!(
            "Headroom dashboard session reset failed ({}): {e}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::EnvVars;
    use serde_json::json;

    fn write(dir: &Path, v: &str) -> PathBuf {
        let p = dir.join("proxy_savings.json");
        std::fs::write(&p, v).unwrap();
        p
    }

    #[test]
    fn nulls_last_activity_and_preserves_rest() {
        let d = tempfile::tempdir().unwrap();
        let p = write(
            d.path(),
            r#"{"zeta":1,"display_session":{"started_at":"t0","last_activity_at":"t1","n":3},"alpha":[1,2]}"#,
        );
        assert!(reset_session_at(&p).unwrap());
        let text = std::fs::read_to_string(&p).unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            v,
            json!({"zeta":1,"display_session":{"started_at":"t0","last_activity_at":null,"n":3},"alpha":[1,2]})
        );
        assert!(text.find("zeta").unwrap() < text.find("display_session").unwrap());
        assert!(text.find("display_session").unwrap() < text.find("alpha").unwrap());
        assert!(!d.path().read_dir().unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
    }

    #[test]
    fn untouched_cases() {
        let d = tempfile::tempdir().unwrap();
        assert!(!reset_session_at(&d.path().join("nope.json")).unwrap());
        for body in ["{not json", r#"{"a":1}"#, r#"{"display_session":5}"#] {
            let p = write(d.path(), body);
            assert!(!reset_session_at(&p).unwrap());
            assert_eq!(std::fs::read_to_string(&p).unwrap(), body);
        }
    }

    #[cfg(unix)]
    #[test]
    fn preserves_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let p = write(d.path(), r#"{"display_session":{"last_activity_at":"x"}}"#);
        // 0640 differs from the temp file's own 0600, so this proves the copy happens.
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        assert!(reset_session_at(&p).unwrap());
        assert_eq!(
            std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }

    #[cfg(unix)]
    #[test]
    fn rewrites_symlink_target_and_keeps_link() {
        let d = tempfile::tempdir().unwrap();
        let real = write(d.path(), r#"{"display_session":{"last_activity_at":"x"}}"#);
        let link = d.path().join("link.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(reset_session_at(&link).unwrap());
        assert!(std::fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&real).unwrap()).unwrap();
        assert!(v["display_session"]["last_activity_at"].is_null());
    }

    #[test]
    #[serial_test::serial]
    fn path_resolution_order() {
        let home = tempfile::tempdir().unwrap();
        let _env = EnvVars::new()
            .set("CC_SWITCH_TEST_HOME", home.path())
            .remove("HEADROOM_SAVINGS_PATH")
            .remove("HEADROOM_WORKSPACE_DIR");
        assert_eq!(
            savings_path(),
            home.path().join(".headroom/proxy_savings.json")
        );
        let _ws = EnvVars::new().set("HEADROOM_WORKSPACE_DIR", " ~/ws ");
        assert_eq!(savings_path(), home.path().join("ws/proxy_savings.json"));
        let _sp = EnvVars::new().set("HEADROOM_SAVINGS_PATH", "/x/y.json");
        assert_eq!(savings_path(), PathBuf::from("/x/y.json"));
        let _blank = EnvVars::new().set("HEADROOM_SAVINGS_PATH", "  ");
        assert_eq!(savings_path(), home.path().join("ws/proxy_savings.json"));
    }
}
