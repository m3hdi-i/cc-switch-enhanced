//! Replay ledger: chain hash of the conversation up to a message -> the exact
//! JSON bytes forwarded upstream for it. First writer wins, so replaying the
//! recorded values keeps already-cached prefixes byte-identical.

use crate::error::AppError;
use rusqlite::{params, Connection};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub type ChainHash = [u8; 32];
pub const LEDGER_FILE: &str = "headroom-ledger.db";
pub const MAX_IDLE_SECS: i64 = 48 * 3600;
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;
const PRUNE_INTERVAL_SECS: u64 = 3600;

pub struct Ledger {
    conn: Mutex<Connection>,
    last_prune: Mutex<Instant>,
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn init_schema(conn: &Connection) -> Result<(), AppError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS entries (
            hash BLOB PRIMARY KEY,
            forwarded TEXT NOT NULL,
            bytes INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            last_used_at INTEGER NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_entries_last_used ON entries(last_used_at);",
    )?;
    Ok(())
}

impl Ledger {
    fn from_conn(conn: Connection) -> Result<Ledger, AppError> {
        init_schema(&conn)?;
        Ok(Ledger {
            conn: Mutex::new(conn),
            last_prune: Mutex::new(Instant::now()),
        })
    }

    pub fn open(path: &Path) -> Result<Ledger, AppError> {
        let conn = Connection::open(path)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        let ledger = Self::from_conn(conn)?;
        ledger.prune(now_unix(), MAX_IDLE_SECS, MAX_BYTES)?;
        Ok(ledger)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Ledger, AppError> {
        Self::from_conn(Connection::open_in_memory()?)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, AppError> {
        self.conn
            .lock()
            .map_err(|_| AppError::Database("headroom ledger mutex poisoned".into()))
    }

    pub fn get_many(
        &self,
        hashes: &[ChainHash],
    ) -> Result<Vec<Option<serde_json::Value>>, AppError> {
        let now = now_unix();
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut out = Vec::with_capacity(hashes.len());
        {
            let mut sel = tx.prepare_cached("SELECT forwarded FROM entries WHERE hash = ?1")?;
            let mut touch =
                tx.prepare_cached("UPDATE entries SET last_used_at = ?2 WHERE hash = ?1")?;
            for h in hashes {
                let text: Option<String> = match sel.query_row(params![&h[..]], |r| r.get(0)) {
                    Ok(t) => Some(t),
                    Err(rusqlite::Error::QueryReturnedNoRows) => None,
                    Err(e) => return Err(e.into()),
                };
                match text {
                    Some(t) => {
                        touch.execute(params![&h[..], now])?;
                        out.push(Some(serde_json::from_str(&t).map_err(|e| {
                            AppError::Database(format!("ledger value corrupt: {e}"))
                        })?));
                    }
                    None => out.push(None),
                }
            }
        }
        tx.commit()?;
        Ok(out)
    }

    pub fn record(&self, entries: &[(ChainHash, serde_json::Value)]) -> Result<(), AppError> {
        let now = now_unix();
        {
            let mut conn = self.lock()?;
            let tx = conn.transaction()?;
            {
                let mut ins = tx.prepare_cached(
                    "INSERT OR IGNORE INTO entries (hash, forwarded, bytes, created_at, last_used_at)
                     VALUES (?1, ?2, ?3, ?4, ?4)",
                )?;
                for (h, v) in entries {
                    let text = serde_json::to_string(v)
                        .map_err(|e| AppError::Database(format!("ledger encode: {e}")))?;
                    ins.execute(params![&h[..], text, text.len() as i64, now])?;
                }
            }
            tx.commit()?;
        }
        let due = {
            let mut last = self
                .last_prune
                .lock()
                .map_err(|_| AppError::Database("headroom ledger mutex poisoned".into()))?;
            if last.elapsed().as_secs() >= PRUNE_INTERVAL_SECS {
                *last = Instant::now();
                true
            } else {
                false
            }
        };
        if due {
            self.prune(now, MAX_IDLE_SECS, MAX_BYTES)?;
        }
        Ok(())
    }

    pub fn prune(
        &self,
        now_unix: i64,
        max_idle_secs: i64,
        max_bytes: u64,
    ) -> Result<usize, AppError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let mut deleted = tx.execute(
            "DELETE FROM entries WHERE last_used_at < ?1",
            params![now_unix - max_idle_secs],
        )?;
        let total: i64 = tx.query_row("SELECT COALESCE(SUM(bytes), 0) FROM entries", [], |r| {
            r.get(0)
        })?;
        let mut excess = total - max_bytes.min(i64::MAX as u64) as i64;
        if excess > 0 {
            let victims: Vec<(Vec<u8>, i64)> = {
                let mut st = tx.prepare(
                    "SELECT hash, bytes FROM entries ORDER BY last_used_at ASC, created_at ASC",
                )?;
                let rows = st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
                let mut v = Vec::new();
                for row in rows {
                    if excess <= 0 {
                        break;
                    }
                    let (h, b): (Vec<u8>, i64) = row?;
                    excess -= b;
                    v.push((h, b));
                }
                v
            };
            for (h, _) in victims {
                deleted += tx.execute("DELETE FROM entries WHERE hash = ?1", params![h])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn h(n: u8) -> ChainHash {
        [n; 32]
    }

    fn set_last_used(l: &Ledger, hash: ChainHash, ts: i64) {
        l.conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE entries SET last_used_at = ?2 WHERE hash = ?1",
                params![&hash[..], ts],
            )
            .unwrap();
    }

    #[test]
    fn ledger_is_send_sync() {
        fn assert<T: Send + Sync>() {}
        assert::<Ledger>();
    }

    #[test]
    fn record_then_get_many_round_trips_bytes() {
        let l = Ledger::open_in_memory().unwrap();
        let v: serde_json::Value =
            serde_json::from_str(r#"{"z":1,"a":{"y":[3,{"q":1,"b":2}],"c":"x"},"m":null}"#)
                .unwrap();
        l.record(&[(h(1), v.clone())]).unwrap();
        let got = l.get_many(&[h(1)]).unwrap();
        assert_eq!(
            serde_json::to_string(got[0].as_ref().unwrap()).unwrap(),
            serde_json::to_string(&v).unwrap()
        );
    }

    #[test]
    fn first_writer_wins() {
        let l = Ledger::open_in_memory().unwrap();
        l.record(&[(h(1), json!({"v":"A"}))]).unwrap();
        l.record(&[(h(1), json!({"v":"B"}))]).unwrap();
        assert_eq!(l.get_many(&[h(1)]).unwrap(), vec![Some(json!({"v":"A"}))]);
    }

    #[test]
    fn get_many_preserves_order_and_misses() {
        let l = Ledger::open_in_memory().unwrap();
        l.record(&[(h(1), json!(1)), (h(2), json!(2))]).unwrap();
        let got = l.get_many(&[h(1), h(9), h(2)]).unwrap();
        assert_eq!(got, vec![Some(json!(1)), None, Some(json!(2))]);
    }

    #[test]
    fn prune_removes_idle_and_enforces_cap() {
        let l = Ledger::open_in_memory().unwrap();
        let now = 1_000_000_000i64;
        l.record(&[
            (h(1), json!("aaaa")),
            (h(2), json!("bbbb")),
            (h(3), json!("cccc")),
        ])
        .unwrap();
        set_last_used(&l, h(1), now - 49 * 3600);
        set_last_used(&l, h(2), now - 3600);
        set_last_used(&l, h(3), now);
        assert_eq!(l.prune(now, MAX_IDLE_SECS, u64::MAX).unwrap(), 1);
        // each row is 6 bytes; cap of 8 fits only one, so the older (h2) goes.
        assert_eq!(l.prune(now, MAX_IDLE_SECS, 8).unwrap(), 1);
        // get_many touches last_used_at with the real clock; just check presence.
        let c = l.conn.lock().unwrap();
        let n: i64 = c
            .query_row("SELECT COUNT(*) FROM entries", [], |r| r.get(0))
            .unwrap();
        let left: Vec<u8> = c
            .query_row("SELECT hash FROM entries", [], |r| r.get(0))
            .unwrap();
        assert_eq!((n, left), (1, h(3).to_vec()));
    }

    #[test]
    fn get_many_refreshes_last_used() {
        let l = Ledger::open_in_memory().unwrap();
        l.record(&[(h(1), json!(1))]).unwrap();
        set_last_used(&l, h(1), 5);
        l.get_many(&[h(1)]).unwrap();
        let ts: i64 = l
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT last_used_at FROM entries", [], |r| r.get(0))
            .unwrap();
        assert!(ts > 1_000_000);
    }

    #[test]
    fn open_creates_file_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join(LEDGER_FILE);
        {
            let l = Ledger::open(&p).unwrap();
            l.record(&[(h(7), json!({"k":[1,2]}))]).unwrap();
        }
        assert!(p.exists());
        let l = Ledger::open(&p).unwrap();
        assert_eq!(l.get_many(&[h(7)]).unwrap(), vec![Some(json!({"k":[1,2]}))]);
    }

    #[test]
    fn concurrent_record_is_safe() {
        let dir = tempfile::tempdir().unwrap();
        let l = std::sync::Arc::new(Ledger::open(&dir.path().join(LEDGER_FILE)).unwrap());
        let handles: Vec<_> = (0..8u8)
            .map(|t| {
                let l = l.clone();
                std::thread::spawn(move || {
                    let entries: Vec<_> = (0..20u8).map(|i| (h(i), json!({"t": t}))).collect();
                    l.record(&entries).unwrap();
                    l.get_many(&[h(0), h(19)]).unwrap();
                })
            })
            .collect();
        for j in handles {
            j.join().unwrap();
        }
        let hashes: Vec<_> = (0..20u8).map(h).collect();
        for v in l.get_many(&hashes).unwrap() {
            let t = v.unwrap()["t"].as_u64().unwrap();
            assert!(t < 8);
        }
    }
}
