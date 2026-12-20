use std::path::Path;
use std::sync::Mutex;

use conex_proto::ConexError;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSummary {
    pub model: String,
    pub calls: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Annotation {
    pub entity_id: String,
    pub note: String,
    pub updated_at_ms: u64,
}

/// Local-first SQLite store for `conex-hub`.
///
/// Persists only hashed API keys, revoked grants, user annotations, and token usage
/// counters. Conversation and prompt bodies are NEVER persisted here.
pub struct HubStore {
    conn: Mutex<Connection>,
}

impl HubStore {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ConexError> {
        let conn = Connection::open(path)
            .map_err(|e| ConexError::internal(format!("open hub sqlite: {e}")))?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self, ConexError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| ConexError::internal(format!("open in-memory sqlite: {e}")))?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, ConexError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS api_keys (
                 key_hash TEXT PRIMARY KEY,
                 label TEXT NOT NULL,
                 revoked INTEGER NOT NULL DEFAULT 0,
                 created_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS llm_usage (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 model TEXT NOT NULL,
                 prompt_tokens INTEGER NOT NULL,
                 completion_tokens INTEGER NOT NULL,
                 total_tokens INTEGER NOT NULL,
                 recorded_at_ms INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS annotations (
                 entity_id TEXT PRIMARY KEY,
                 note TEXT NOT NULL,
                 updated_at_ms INTEGER NOT NULL
             );",
        )
        .map_err(|e| ConexError::internal(format!("init hub schema: {e}")))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn hash_key(raw: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        hex::encode(hasher.finalize())
    }

    pub fn upsert_api_key(&self, raw_key: &str, label: &str, now_ms: u64) -> Result<(), ConexError> {
        let hash = Self::hash_key(raw_key);
        let conn = self.conn.lock().expect("hub store lock");
        conn.execute(
            "INSERT INTO api_keys (key_hash, label, revoked, created_at_ms)
             VALUES (?1, ?2, 0, ?3)
             ON CONFLICT(key_hash) DO UPDATE SET label = excluded.label, revoked = 0",
            params![hash, label, now_ms as i64],
        )
        .map_err(|e| ConexError::internal(format!("upsert api key: {e}")))?;
        Ok(())
    }

    pub fn verify_api_key(&self, raw_key: &str) -> bool {
        let hash = Self::hash_key(raw_key);
        let conn = self.conn.lock().expect("hub store lock");
        conn.query_row(
            "SELECT revoked FROM api_keys WHERE key_hash = ?1",
            params![hash],
            |row| row.get::<_, i64>(0),
        )
        .map(|revoked| revoked == 0)
        .unwrap_or(false)
    }

    pub fn revoke_api_key(&self, raw_key: &str) -> Result<(), ConexError> {
        let hash = Self::hash_key(raw_key);
        let conn = self.conn.lock().expect("hub store lock");
        conn.execute(
            "UPDATE api_keys SET revoked = 1 WHERE key_hash = ?1",
            params![hash],
        )
        .map_err(|e| ConexError::internal(format!("revoke api key: {e}")))?;
        Ok(())
    }

    pub fn record_usage(
        &self,
        model: &str,
        prompt_tokens: u64,
        completion_tokens: u64,
        total_tokens: u64,
        now_ms: u64,
    ) -> Result<(), ConexError> {
        let conn = self.conn.lock().expect("hub store lock");
        conn.execute(
            "INSERT INTO llm_usage (model, prompt_tokens, completion_tokens, total_tokens, recorded_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                model,
                prompt_tokens as i64,
                completion_tokens as i64,
                total_tokens as i64,
                now_ms as i64
            ],
        )
        .map_err(|e| ConexError::internal(format!("record llm usage: {e}")))?;
        Ok(())
    }

    pub fn usage_summary(&self) -> Result<Vec<UsageSummary>, ConexError> {
        let conn = self.conn.lock().expect("hub store lock");
        let mut stmt = conn
            .prepare(
                "SELECT model, COUNT(*), SUM(prompt_tokens), SUM(completion_tokens), SUM(total_tokens)
                 FROM llm_usage GROUP BY model ORDER BY model ASC",
            )
            .map_err(|e| ConexError::internal(format!("query usage: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(UsageSummary {
                    model: row.get(0)?,
                    calls: row.get::<_, i64>(1)? as u64,
                    prompt_tokens: row.get::<_, i64>(2)? as u64,
                    completion_tokens: row.get::<_, i64>(3)? as u64,
                    total_tokens: row.get::<_, i64>(4)? as u64,
                })
            })
            .map_err(|e| ConexError::internal(format!("map usage: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| ConexError::internal(format!("read usage row: {e}")))?);
        }
        Ok(out)
    }

    pub fn upsert_annotation(
        &self,
        entity_id: &str,
        note: &str,
        now_ms: u64,
    ) -> Result<Annotation, ConexError> {
        let conn = self.conn.lock().expect("hub store lock");
        conn.execute(
            "INSERT INTO annotations (entity_id, note, updated_at_ms)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(entity_id) DO UPDATE SET note = excluded.note, updated_at_ms = excluded.updated_at_ms",
            params![entity_id, note, now_ms as i64],
        )
        .map_err(|e| ConexError::internal(format!("upsert annotation: {e}")))?;
        Ok(Annotation {
            entity_id: entity_id.to_string(),
            note: note.to_string(),
            updated_at_ms: now_ms,
        })
    }

    pub fn list_annotations(&self) -> Result<Vec<Annotation>, ConexError> {
        let conn = self.conn.lock().expect("hub store lock");
        let mut stmt = conn
            .prepare("SELECT entity_id, note, updated_at_ms FROM annotations ORDER BY entity_id ASC")
            .map_err(|e| ConexError::internal(format!("query annotations: {e}")))?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Annotation {
                    entity_id: row.get(0)?,
                    note: row.get(1)?,
                    updated_at_ms: row.get::<_, i64>(2)? as u64,
                })
            })
            .map_err(|e| ConexError::internal(format!("map annotations: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| ConexError::internal(format!("read annotation row: {e}")))?);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_key_hash_revocation_usage_and_annotations() {
        let store = HubStore::in_memory().unwrap();
        store.upsert_api_key("sk-test-123", "laptop", 1000).unwrap();
        assert!(store.verify_api_key("sk-test-123"));
        assert!(!store.verify_api_key("sk-wrong"));

        store.revoke_api_key("sk-test-123").unwrap();
        assert!(!store.verify_api_key("sk-test-123"));

        store.record_usage("qwen-local", 10, 20, 30, 1001).unwrap();
        store.record_usage("qwen-local", 5, 15, 20, 1002).unwrap();
        let summary = store.usage_summary().unwrap();
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].calls, 2);
        assert_eq!(summary[0].total_tokens, 50);

        store
            .upsert_annotation("node-home", "Primary workstation", 2000)
            .unwrap();
        let notes = store.list_annotations().unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].note, "Primary workstation");
    }
}
