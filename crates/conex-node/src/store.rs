use std::path::Path;
use std::sync::Mutex;

use conex_proto::ConexError;
use rusqlite::{Connection, params};

/// Local-first SQLite store for `conex-node`.
///
/// Persists backend ID mappings and a bounded recovery event ring per scope.
/// When a consumer requests a cursor older than the retained window, returns
/// `ErrorCode::ResyncRequired` instead of silently dropping history.
pub struct NodeStore {
    conn: Mutex<Connection>,
    max_events_per_scope: usize,
}

impl NodeStore {
    pub fn open(path: impl AsRef<Path>, max_events_per_scope: usize) -> Result<Self, ConexError> {
        let conn = Connection::open(path)
            .map_err(|e| ConexError::internal(format!("open node sqlite: {e}")))?;
        Self::init(conn, max_events_per_scope.max(1))
    }

    pub fn in_memory(max_events_per_scope: usize) -> Result<Self, ConexError> {
        let conn = Connection::open_in_memory()
            .map_err(|e| ConexError::internal(format!("open in-memory node sqlite: {e}")))?;
        Self::init(conn, max_events_per_scope.max(1))
    }

    fn init(conn: Connection, max_events_per_scope: usize) -> Result<Self, ConexError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE IF NOT EXISTS id_mappings (
                 conex_id TEXT PRIMARY KEY,
                 adapter TEXT NOT NULL,
                 backend_id TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS bounded_events (
                 scope TEXT NOT NULL,
                 cursor INTEGER NOT NULL,
                 payload TEXT NOT NULL,
                 PRIMARY KEY (scope, cursor)
             );",
        )
        .map_err(|e| ConexError::internal(format!("init node schema: {e}")))?;
        Ok(Self {
            conn: Mutex::new(conn),
            max_events_per_scope,
        })
    }

    pub fn put_mapping(
        &self,
        conex_id: &str,
        adapter: &str,
        backend_id: &str,
    ) -> Result<(), ConexError> {
        let conn = self.conn.lock().expect("node store lock");
        conn.execute(
            "INSERT INTO id_mappings (conex_id, adapter, backend_id)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(conex_id) DO UPDATE SET backend_id = excluded.backend_id",
            params![conex_id, adapter, backend_id],
        )
        .map_err(|e| ConexError::internal(format!("put mapping: {e}")))?;
        Ok(())
    }

    pub fn append_event(
        &self,
        scope: &str,
        payload: &serde_json::Value,
    ) -> Result<u64, ConexError> {
        let conn = self.conn.lock().expect("node store lock");
        let next_cursor: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(cursor), 0) + 1 FROM bounded_events WHERE scope = ?1",
                params![scope],
                |r| r.get(0),
            )
            .map_err(|e| ConexError::internal(format!("next cursor: {e}")))?;

        let raw = serde_json::to_string(payload)
            .map_err(|e| ConexError::internal(format!("encode event: {e}")))?;
        conn.execute(
            "INSERT INTO bounded_events (scope, cursor, payload) VALUES (?1, ?2, ?3)",
            params![scope, next_cursor, raw],
        )
        .map_err(|e| ConexError::internal(format!("insert event: {e}")))?;

        // Enforce bounded retention window per scope.
        let min_keep = next_cursor - self.max_events_per_scope as i64 + 1;
        if min_keep > 1 {
            conn.execute(
                "DELETE FROM bounded_events WHERE scope = ?1 AND cursor < ?2",
                params![scope, min_keep],
            )
            .map_err(|e| ConexError::internal(format!("prune events: {e}")))?;
        }
        Ok(next_cursor as u64)
    }

    pub fn events_since(
        &self,
        scope: &str,
        after_cursor: u64,
    ) -> Result<Vec<(u64, serde_json::Value)>, ConexError> {
        let conn = self.conn.lock().expect("node store lock");
        let oldest: Option<i64> = conn
            .query_row(
                "SELECT MIN(cursor) FROM bounded_events WHERE scope = ?1",
                params![scope],
                |r| r.get(0),
            )
            .map_err(|e| ConexError::internal(format!("min cursor: {e}")))?;

        if let Some(min_cursor) = oldest
            && (after_cursor as i64) + 1 < min_cursor
        {
            return Err(ConexError::resync_required(format!(
                "cursor {after_cursor} predates retained window starting at {min_cursor}"
            )));
        }

        let mut stmt = conn
            .prepare(
                "SELECT cursor, payload FROM bounded_events
                 WHERE scope = ?1 AND cursor > ?2 ORDER BY cursor ASC",
            )
            .map_err(|e| ConexError::internal(format!("prepare events: {e}")))?;
        let rows = stmt
            .query_map(params![scope, after_cursor as i64], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, String>(1)?))
            })
            .map_err(|e| ConexError::internal(format!("query events: {e}")))?;

        let mut out = Vec::new();
        for row in rows {
            let (cursor, raw) =
                row.map_err(|e| ConexError::internal(format!("read event row: {e}")))?;
            let val: serde_json::Value = serde_json::from_str(&raw)
                .map_err(|e| ConexError::internal(format!("decode event: {e}")))?;
            out.push((cursor, val));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use conex_proto::ErrorCode;

    #[test]
    fn bounded_event_ring_signals_resync_required_on_gap() {
        let store = NodeStore::in_memory(3).unwrap();
        for i in 1..=5 {
            let c = store
                .append_event("conv-1", &serde_json::json!({ "n": i }))
                .unwrap();
            assert_eq!(c, i);
        }
        // Retained window is [3, 4, 5]; asking after cursor 2 succeeds (starts at 3).
        let ok = store.events_since("conv-1", 2).unwrap();
        assert_eq!(ok.len(), 3);
        assert_eq!(ok[0].0, 3);

        // Asking after cursor 1 misses event 2 -> explicit ResyncRequired.
        let err = store.events_since("conv-1", 1).unwrap_err();
        assert_eq!(err.code, ErrorCode::ResyncRequired);
    }
}
