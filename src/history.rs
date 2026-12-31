use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use parking_lot::Mutex;
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub id: i64,
    pub text: String,
    pub language: String,
    pub created_at: DateTime<Local>,
    pub duration_secs: f32,
    pub audio_path: PathBuf,
    pub audio_size_bytes: u64,
    pub stop_reason: String,
}

impl HistoryEntry {
    pub fn formatted_timestamp(&self) -> String {
        self.created_at.format("%Y-%m-%d  %H:%M:%S").to_string()
    }
}

pub struct HistoryDb {
    conn: Mutex<Connection>,
    path: PathBuf,
}

impl HistoryDb {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)
            .with_context(|| format!("Failed to open SQLite database at {}", db_path.display()))?;

        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             CREATE TABLE IF NOT EXISTS transcriptions (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 text TEXT NOT NULL,
                 language TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 duration_secs REAL NOT NULL,
                 audio_path TEXT NOT NULL,
                 audio_size_bytes INTEGER NOT NULL DEFAULT 0,
                 stop_reason TEXT NOT NULL DEFAULT 'manual'
             );
             CREATE INDEX IF NOT EXISTS idx_transcriptions_created_at
                 ON transcriptions(created_at DESC);",
        )?;

        info!("Opened history database at {}", db_path.display());
        Ok(Self {
            conn: Mutex::new(conn),
            path: db_path.to_path_buf(),
        })
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn insert(
        &self,
        text: &str,
        language: &str,
        duration_secs: f32,
        audio_path: &Path,
        stop_reason: &str,
    ) -> Result<HistoryEntry> {
        let now = Local::now();
        let created_iso = now.to_rfc3339();
        let audio_size = fs::metadata(audio_path).map(|m| m.len()).unwrap_or(0);
        let audio_str = audio_path.to_string_lossy().to_string();

        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO transcriptions (text, language, created_at, duration_secs, audio_path, audio_size_bytes, stop_reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                text,
                language,
                created_iso,
                duration_secs as f64,
                audio_str,
                audio_size as i64,
                stop_reason
            ],
        )?;
        let id = conn.last_insert_rowid();

        Ok(HistoryEntry {
            id,
            text: text.to_string(),
            language: language.to_string(),
            created_at: now,
            duration_secs,
            audio_path: audio_path.to_path_buf(),
            audio_size_bytes: audio_size,
            stop_reason: stop_reason.to_string(),
        })
    }

    pub fn list(&self, limit: usize) -> Result<Vec<HistoryEntry>> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare(
            "SELECT id, text, language, created_at, duration_secs, audio_path, audio_size_bytes, stop_reason
             FROM transcriptions
             ORDER BY id DESC
             LIMIT ?1",
        )?;

        let rows = stmt.query_map(params![limit as i64], |row| {
            let id: i64 = row.get(0)?;
            let text: String = row.get(1)?;
            let language: String = row.get(2)?;
            let created_str: String = row.get(3)?;
            let duration_secs: f64 = row.get(4)?;
            let audio_str: String = row.get(5)?;
            let audio_size_bytes: i64 = row.get(6)?;
            let stop_reason: String = row.get(7)?;

            let created_at = DateTime::parse_from_rfc3339(&created_str)
                .map(|dt| dt.with_timezone(&Local))
                .unwrap_or_else(|_| Local::now());

            Ok(HistoryEntry {
                id,
                text,
                language,
                created_at,
                duration_secs: duration_secs as f32,
                audio_path: PathBuf::from(audio_str),
                audio_size_bytes: audio_size_bytes.max(0) as u64,
                stop_reason,
            })
        })?;

        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    }

    pub fn delete(&self, id: i64) -> Result<()> {
        let conn = self.conn.lock();
        let audio_path: Option<String> = conn
            .query_row(
                "SELECT audio_path FROM transcriptions WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .ok();

        conn.execute("DELETE FROM transcriptions WHERE id = ?1", params![id])?;
        drop(conn);

        if let Some(p) = audio_path {
            let path = PathBuf::from(p);
            if path.is_file()
                && let Err(e) = fs::remove_file(&path)
            {
                warn!("Could not remove audio file {}: {e}", path.display());
            }
        }
        Ok(())
    }

    pub fn clear_all(&self) -> Result<()> {
        let conn = self.conn.lock();
        let mut stmt = conn.prepare("SELECT audio_path FROM transcriptions")?;
        let paths: Vec<String> = stmt
            .query_map([], |row| row.get(0))?
            .filter_map(|r| r.ok())
            .collect();
        drop(stmt);

        conn.execute("DELETE FROM transcriptions", [])?;
        drop(conn);

        for p in paths {
            let path = PathBuf::from(p);
            if path.is_file() {
                let _ = fs::remove_file(&path);
            }
        }
        Ok(())
    }
}

pub fn export_audio_file(entry: &HistoryEntry, dest: &Path) -> Result<()> {
    if !entry.audio_path.is_file() {
        anyhow::bail!("Source audio file not found: {}", entry.audio_path.display());
    }
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(&entry.audio_path, dest).with_context(|| {
        format!(
            "Failed to export audio from {} to {}",
            entry.audio_path.display(),
            dest.display()
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_history_insert_list_delete_removes_audio() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "voiceflow_hist_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&tmp_dir).unwrap();
        let db = HistoryDb::open(&tmp_dir.join("voiceflow.db")).unwrap();

        let wav = tmp_dir.join("sample.wav");
        fs::write(&wav, b"RIFF0000WAVE").unwrap();

        let inserted = db
            .insert("سلام test", "fa", 2.5, &wav, "manual")
            .unwrap();
        let entries = db.list(10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "سلام test");
        assert_eq!(entries[0].language, "fa");
        assert!(wav.is_file());

        db.delete(inserted.id).unwrap();
        assert!(db.list(10).unwrap().is_empty());
        assert!(!wav.exists());

        let _ = fs::remove_dir_all(&tmp_dir);
    }
}
