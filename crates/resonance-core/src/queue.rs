use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};

use crate::config::state_dir;

#[derive(Debug, Clone, PartialEq)]
pub struct QueuedListen {
    pub id: i64,
    pub artist: String,
    pub title: String,
    pub album: Option<String>,
    pub listened_at: String,
    pub duration_ms: Option<i64>,
    pub attempts: i64,
    pub retry_after: f64,
}

pub struct ScrobbleQueue {
    db: Connection,
    has_pending: bool,
}

impl ScrobbleQueue {
    pub fn open_default() -> Result<Self> {
        let dir = state_dir();
        fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create state dir {}", dir.display()))?;
        Self::open_at(&dir.join("queue.sqlite3"))
    }

    pub fn open_at(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create state dir {}", parent.display()))?;
        }
        let db = Connection::open(path)
            .with_context(|| format!("failed to open SQLite queue at {}", path.display()))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS listens (
                id INTEGER PRIMARY KEY,
                artist TEXT NOT NULL,
                title TEXT NOT NULL,
                album TEXT,
                listened_at TEXT NOT NULL,
                duration_ms INTEGER,
                attempts INTEGER NOT NULL DEFAULT 0,
                retry_after REAL NOT NULL DEFAULT 0
            );",
        )?;
        let count: i64 = db.query_row("SELECT COUNT(*) FROM listens", [], |r| r.get(0))?;
        Ok(Self {
            db,
            has_pending: count > 0,
        })
    }

    pub fn has_pending(&self) -> bool {
        self.has_pending
    }

    pub fn pending_count(&self) -> Result<i64> {
        let count: i64 = self
            .db
            .query_row("SELECT COUNT(*) FROM listens", [], |r| r.get(0))?;
        Ok(count)
    }

    pub fn list_pending(&self, limit: usize) -> Result<Vec<QueuedListen>> {
        if !self.has_pending {
            return Ok(Vec::new());
        }
        let mut stmt = self.db.prepare(
            "SELECT id, artist, title, album, listened_at, duration_ms, attempts, retry_after
             FROM listens
             ORDER BY id
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(QueuedListen {
                    id: row.get(0)?,
                    artist: row.get(1)?,
                    title: row.get(2)?,
                    album: row.get(3)?,
                    listened_at: row.get(4)?,
                    duration_ms: row.get(5)?,
                    attempts: row.get(6)?,
                    retry_after: row.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn retry_all_now(&mut self) -> Result<usize> {
        let changed = self
            .db
            .execute("UPDATE listens SET retry_after = 0", [])?;
        Ok(changed)
    }

    pub fn add(
        &mut self,
        artist: &str,
        title: &str,
        album: &str,
        listened_at: &str,
        duration_ms: i64,
    ) -> Result<()> {
        let album_opt = (!album.is_empty()).then_some(album);
        let duration_opt = (duration_ms > 0).then_some(duration_ms);
        self.db.execute(
            "INSERT INTO listens(artist, title, album, listened_at, duration_ms) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![artist, title, album_opt, listened_at, duration_opt],
        )?;
        self.has_pending = true;
        Ok(())
    }

    pub fn due_batch(&mut self, now_epoch: f64, limit: usize) -> Result<Vec<QueuedListen>> {
        if !self.has_pending {
            return Ok(Vec::new());
        }
        let mut stmt = self.db.prepare(
            "SELECT id, artist, title, album, listened_at, duration_ms, attempts, retry_after
             FROM listens
             WHERE retry_after <= ?1
             ORDER BY id
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(params![now_epoch, limit as i64], |row| {
                Ok(QueuedListen {
                    id: row.get(0)?,
                    artist: row.get(1)?,
                    title: row.get(2)?,
                    album: row.get(3)?,
                    listened_at: row.get(4)?,
                    duration_ms: row.get(5)?,
                    attempts: row.get(6)?,
                    retry_after: row.get(7)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn mark_delivered(&mut self, id: i64) -> Result<()> {
        self.db
            .execute("DELETE FROM listens WHERE id = ?1", params![id])?;
        let remaining: Option<i64> = self
            .db
            .query_row("SELECT id FROM listens LIMIT 1", [], |r| r.get(0))
            .optional()?;
        self.has_pending = remaining.is_some();
        Ok(())
    }

    pub fn mark_failed(
        &mut self,
        id: i64,
        attempts: i64,
        now_epoch: f64,
        permanent_client_error: bool,
    ) -> Result<f64> {
        let delay = compute_retry_delay_secs(attempts, permanent_client_error);
        self.db.execute(
            "UPDATE listens SET attempts = attempts + 1, retry_after = ?1 WHERE id = ?2",
            params![now_epoch + delay, id],
        )?;
        self.has_pending = true;
        Ok(delay)
    }

    pub fn next_retry_after(&self) -> Result<Option<f64>> {
        if !self.has_pending {
            return Ok(None);
        }
        let next: Option<f64> = self
            .db
            .query_row("SELECT MIN(retry_after) FROM listens", [], |r| r.get(0))?;
        Ok(next)
    }
}

pub fn compute_retry_delay_secs(attempts: i64, permanent_client_error: bool) -> f64 {
    if permanent_client_error {
        return 3600.0;
    }
    let exp = attempts.clamp(0, 8) as u32;
    (15_i64 * (1_i64 << exp)).min(3600) as f64
}

pub fn now_unix_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "resonance-desktop-q-{}-{nanos}-{name}",
            std::process::id()
        ))
    }

    #[test]
    fn queue_lifecycle_retry_now_and_backoff() {
        let path = temp_db("queue.sqlite3");
        let mut q = ScrobbleQueue::open_at(&path).unwrap();
        assert!(!q.has_pending());
        assert_eq!(q.next_retry_after().unwrap(), None);

        q.add("Syd Matters", "To All of You", "", "2026-12-21T16:30:00Z", 283_266)
            .unwrap();
        assert!(q.has_pending());
        assert_eq!(q.list_pending(10).unwrap().len(), 1);

        let due = q.due_batch(1000.0, 10).unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].album, None);
        assert_eq!(due[0].duration_ms, Some(283_266));

        let delay = q.mark_failed(due[0].id, due[0].attempts, 1000.0, false).unwrap();
        assert_eq!(delay, 15.0);
        assert!(q.due_batch(1010.0, 10).unwrap().is_empty());

        q.retry_all_now().unwrap();
        assert_eq!(q.due_batch(1010.0, 10).unwrap().len(), 1);

        q.mark_delivered(due[0].id).unwrap();
        assert!(!q.has_pending());
        assert_eq!(q.next_retry_after().unwrap(), None);

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn exponential_backoff_bounds() {
        assert_eq!(compute_retry_delay_secs(0, false), 15.0);
        assert_eq!(compute_retry_delay_secs(1, false), 30.0);
        assert_eq!(compute_retry_delay_secs(4, false), 240.0);
        assert_eq!(compute_retry_delay_secs(8, false), 3600.0);
        assert_eq!(compute_retry_delay_secs(20, false), 3600.0);
        assert_eq!(compute_retry_delay_secs(0, true), 3600.0);
    }
}
