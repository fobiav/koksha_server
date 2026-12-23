//! Sessions: a sign-in on a device. The database stores only a hash of the token.

use rusqlite::{OptionalExtension, params};

use super::{Storage, StorageError};

#[derive(Debug, Clone)]
pub struct SessionRow {
    pub id: String,
    pub user_id: i64,
    pub device_id: String,
    pub device_name: String,
    pub created_at: i64,
    pub last_seen_at: i64,
}

/// How often to update `last_seen_at` (to avoid writing to the database on every request).
const TOUCH_INTERVAL_MS: i64 = 60_000;

impl Storage {
    pub fn create_session(
        &self,
        id: &str,
        token_hash: &str,
        user_id: i64,
        device_id: &str,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO sessions (id, token_hash, user_id, device_id, created_at, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![id, token_hash, user_id, device_id, now],
        )?;
        Ok(())
    }

    /// A session by the token hash; also marks it as alive.
    pub fn session_by_token_hash(
        &self,
        token_hash: &str,
        now: i64,
    ) -> Result<Option<SessionRow>, StorageError> {
        let conn = self.conn();
        let row = conn
            .query_row(
                "SELECT s.id, s.user_id, s.device_id, COALESCE(d.name, ''), s.created_at, s.last_seen_at
                 FROM sessions s LEFT JOIN devices d ON d.user_id = s.user_id AND d.device_id = s.device_id
                 WHERE s.token_hash = ?1",
                params![token_hash],
                |r| {
                    Ok(SessionRow {
                        id: r.get(0)?,
                        user_id: r.get(1)?,
                        device_id: r.get(2)?,
                        device_name: r.get(3)?,
                        created_at: r.get(4)?,
                        last_seen_at: r.get(5)?,
                    })
                },
            )
            .optional()?;
        if let Some(s) = &row
            && now - s.last_seen_at > TOUCH_INTERVAL_MS
        {
            conn.execute(
                "UPDATE sessions SET last_seen_at = ?2 WHERE id = ?1",
                params![s.id, now],
            )?;
        }
        Ok(row)
    }

    pub fn sessions_of(&self, user_id: i64) -> Result<Vec<SessionRow>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT s.id, s.user_id, s.device_id, COALESCE(d.name, ''), s.created_at, s.last_seen_at
             FROM sessions s LEFT JOIN devices d ON d.user_id = s.user_id AND d.device_id = s.device_id
             WHERE s.user_id = ?1 ORDER BY s.last_seen_at DESC",
        )?;
        let rows = st.query_map(params![user_id], |r| {
            Ok(SessionRow {
                id: r.get(0)?,
                user_id: r.get(1)?,
                device_id: r.get(2)?,
                device_name: r.get(3)?,
                created_at: r.get(4)?,
                last_seen_at: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Deletes a user's session. `false`: they have no such session.
    pub fn delete_session(&self, user_id: i64, session_id: &str) -> Result<bool, StorageError> {
        let n = self.conn().execute(
            "DELETE FROM sessions WHERE id = ?1 AND user_id = ?2",
            params![session_id, user_id],
        )?;
        Ok(n > 0)
    }

    /// Deletes all sessions of a user except the given one (after a password change).
    pub fn delete_other_sessions(&self, user_id: i64, keep: &str) -> Result<(), StorageError> {
        self.conn().execute(
            "DELETE FROM sessions WHERE user_id = ?1 AND id <> ?2",
            params![user_id, keep],
        )?;
        Ok(())
    }
}
