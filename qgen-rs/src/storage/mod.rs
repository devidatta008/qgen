pub mod repo;

use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::error::{QgenError, Result};
use crate::security::{refuse_symlink_target, set_private_file_perms};

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
}

impl Db {
    /// Open (or create) SQLite database at `path`, configure WAL + foreign keys, and run migrations.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let db = tokio::task::spawn_blocking(move || -> Result<Self> {
            refuse_symlink_target(&path)?;
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let conn = Connection::open(&path)?;
            set_private_file_perms(&path)?;
            init_connection(&conn)?;
            Ok(Self {
                conn: Arc::new(Mutex::new(conn)),
            })
        })
        .await
        .map_err(|e| QgenError::Config(format!("DB open join error: {e}")))??;
        Ok(db)
    }

    /// Open an isolated in-memory SQLite database (useful for tests).
    pub async fn open_in_memory() -> Result<Self> {
        let db = tokio::task::spawn_blocking(|| -> Result<Self> {
            let conn = Connection::open_in_memory()?;
            init_connection(&conn)?;
            Ok(Self {
                conn: Arc::new(Mutex::new(conn)),
            })
        })
        .await
        .map_err(|e| QgenError::Config(format!("DB open join error: {e}")))??;
        Ok(db)
    }

    /// Run a synchronous SQLite closure safely off the Tokio worker pool.
    pub async fn with_conn<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
        T: Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let mut guard = conn
                .lock()
                .map_err(|_| QgenError::Config("SQLite connection mutex poisoned".to_string()))?;
            f(&mut guard)
        })
        .await
        .map_err(|e| QgenError::Config(format!("DB task join error: {e}")))?
    }
}

fn init_connection(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA secure_delete = ON;
         CREATE TABLE IF NOT EXISTS schema_migrations (
             version INTEGER PRIMARY KEY,
             applied_at TEXT NOT NULL
         );",
    )?;
    run_migrations(conn)
}

fn run_migrations(conn: &Connection) -> Result<()> {
    let applied_v1: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version = 1)",
        [],
        |row| row.get(0),
    )?;

    if !applied_v1 {
        conn.execute_batch(
            "BEGIN;
             CREATE TABLE chapters (
                 chapter_id TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 source_hash TEXT NOT NULL,
                 doc_json TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );

             CREATE TABLE concept_packs (
                 chapter_id TEXT PRIMARY KEY,
                 source_hash TEXT NOT NULL,
                 pack_json TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 FOREIGN KEY(chapter_id) REFERENCES chapters(chapter_id) ON DELETE CASCADE
             );

             CREATE TABLE generation_slots (
                 run_key TEXT NOT NULL,
                 slot_index INTEGER NOT NULL,
                 status TEXT NOT NULL,
                 slot_json TEXT NOT NULL,
                 question_id TEXT,
                 updated_at TEXT NOT NULL,
                 PRIMARY KEY (run_key, slot_index)
             );

             CREATE TABLE questions (
                 id TEXT PRIMARY KEY,
                 chapter_id TEXT NOT NULL,
                 question_type TEXT NOT NULL,
                 status TEXT NOT NULL,
                 item_json TEXT NOT NULL,
                 created_at TEXT NOT NULL
             );
             CREATE INDEX idx_questions_chapter_status ON questions(chapter_id, status);

             CREATE TABLE audit_logs (
                 question_id TEXT PRIMARY KEY,
                 chapter_id TEXT NOT NULL,
                 report_json TEXT NOT NULL,
                 updated_at TEXT NOT NULL,
                 FOREIGN KEY(question_id) REFERENCES questions(id) ON DELETE CASCADE
             );

             CREATE TABLE embeddings (
                 question_id TEXT PRIMARY KEY,
                 chapter_id TEXT NOT NULL,
                 dim INTEGER NOT NULL,
                 vector_blob BLOB NOT NULL,
                 FOREIGN KEY(question_id) REFERENCES questions(id) ON DELETE CASCADE
             );
             CREATE INDEX idx_embeddings_chapter ON embeddings(chapter_id);

             CREATE TABLE usage_ledger (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 chapter_id TEXT NOT NULL,
                 tier TEXT NOT NULL,
                 model TEXT NOT NULL,
                 prompt_tokens INTEGER NOT NULL,
                 completion_tokens INTEGER NOT NULL,
                 cost_usd REAL NOT NULL,
                 created_at TEXT NOT NULL
             );
             CREATE INDEX idx_usage_chapter ON usage_ledger(chapter_id);

             INSERT INTO schema_migrations(version, applied_at)
             VALUES (1, datetime('now'));
             COMMIT;",
        )?;
    }

    Ok(())
}
