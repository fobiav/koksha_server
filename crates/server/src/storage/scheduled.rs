//! Scheduled and disappearing messages (spec 03 §3.4.2).

use koksha_proto::room::ScheduledMessage;
use rusqlite::{OptionalExtension, params};

use super::{Storage, StorageError};

/// A scheduled message with its author.
pub struct ScheduledRow {
    pub user_id: i64,
    pub msg: ScheduledMessage,
}

/// A disappearing message whose term is over.
pub struct ExpiredRow {
    pub event_id: String,
    pub room_id: String,
    /// Who opened it: the server erases the message on their behalf.
    pub viewer: String,
}

const COLUMNS: &str = "id, user_id, room_id, kind, content, send_at, created_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(ScheduledRow, String)> {
    Ok((
        ScheduledRow {
            user_id: r.get(1)?,
            msg: ScheduledMessage {
                id: r.get(0)?,
                room_id: r.get(2)?,
                kind: r.get(3)?,
                content: serde_json::Value::Null,
                send_at: r.get(5)?,
                created_at: r.get(6)?,
            },
        },
        r.get(4)?,
    ))
}

fn parse(rows: Vec<(ScheduledRow, String)>) -> Result<Vec<ScheduledRow>, StorageError> {
    rows.into_iter()
        .map(|(mut s, content)| {
            s.msg.content = serde_json::from_str(&content)?;
            Ok(s)
        })
        .collect()
}

impl Storage {
    /// Saves a scheduled message; `false`: such an `id` exists already (repeated request).
    pub fn put_scheduled(&self, user_id: i64, m: &ScheduledMessage) -> Result<bool, StorageError> {
        Ok(self.conn().execute(
            "INSERT OR IGNORE INTO scheduled (id, user_id, room_id, kind, content, send_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                m.id,
                user_id,
                m.room_id,
                m.kind,
                m.content.to_string(),
                m.send_at,
                m.created_at
            ],
        )? > 0)
    }

    pub fn scheduled_of(&self, user_id: i64) -> Result<Vec<ScheduledMessage>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM scheduled WHERE user_id = ?1 ORDER BY send_at"
        ))?;
        let rows = st
            .query_map(params![user_id], row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(parse(rows)?.into_iter().map(|r| r.msg).collect())
    }

    pub fn scheduled(&self, id: &str) -> Result<Option<ScheduledRow>, StorageError> {
        let conn = self.conn();
        let found = conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM scheduled WHERE id = ?1"),
                params![id],
                row,
            )
            .optional()?;
        Ok(parse(found.into_iter().collect())?.pop())
    }

    pub fn count_scheduled(&self, user_id: i64) -> Result<usize, StorageError> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM scheduled WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(usize::MAX))
    }

    pub fn delete_scheduled(&self, id: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .execute("DELETE FROM scheduled WHERE id = ?1", params![id])?
            > 0)
    }

    /// Scheduled messages whose time has come (up to `limit`).
    pub fn due_scheduled(&self, now: i64, limit: u32) -> Result<Vec<ScheduledRow>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM scheduled WHERE send_at <= ?1 ORDER BY send_at LIMIT ?2"
        ))?;
        let rows = st
            .query_map(params![now, limit], row)?
            .collect::<Result<Vec<_>, _>>()?;
        parse(rows)
    }

    /// Remembers the term of a disappearing message; only the first opening sets it. Returns the
    /// term (new or previous).
    pub fn set_expiry(
        &self,
        event_id: &str,
        room_id: &str,
        viewer: &str,
        expires_at: i64,
    ) -> Result<i64, StorageError> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR IGNORE INTO expiring (event_id, room_id, viewer, expires_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![event_id, room_id, viewer, expires_at],
        )?;
        Ok(conn.query_row(
            "SELECT expires_at FROM expiring WHERE event_id = ?1",
            params![event_id],
            |r| r.get(0),
        )?)
    }

    /// Takes disappearing messages whose term is over (the rows are deleted).
    pub fn take_expired(&self, now: i64, limit: u32) -> Result<Vec<ExpiredRow>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let rows = {
            let mut st = tx.prepare(
                "SELECT event_id, room_id, viewer FROM expiring WHERE expires_at <= ?1
                 ORDER BY expires_at LIMIT ?2",
            )?;
            st.query_map(params![now, limit], |r| {
                Ok(ExpiredRow {
                    event_id: r.get(0)?,
                    room_id: r.get(1)?,
                    viewer: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        for r in &rows {
            tx.execute(
                "DELETE FROM expiring WHERE event_id = ?1",
                params![r.event_id],
            )?;
        }
        tx.commit()?;
        Ok(rows)
    }
}
