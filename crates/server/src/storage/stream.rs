//! A user's stream: what to send to the client over WebSocket and in `/sync`.
//!
//! A room event is stored as a reference (`event_row`): after redaction the client gets the erased
//! content. The rest is the JSON of the stream message.

use koksha_proto::Event;
use koksha_proto::room::RoomEvent;
use rusqlite::params;

use super::timeline::event_from_row;
use super::{Storage, StorageError};

/// A stream row before the message is built.
pub enum StreamRow {
    Event(RoomEvent),
    Payload(String),
}

impl Storage {
    /// Puts a message in the stream of each of `users`. Returns `(user_id, pos)`.
    pub fn push_stream(
        &self,
        users: &[i64],
        event: &Event,
        now: i64,
    ) -> Result<Vec<(i64, i64)>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut out = Vec::with_capacity(users.len());
        for &user_id in users {
            let pos: i64 = match event {
                Event::Event { event } => tx.query_row(
                    "INSERT INTO stream (user_id, event_row, created_at)
                     SELECT ?1, id, ?3 FROM room_events WHERE event_id = ?2
                     RETURNING pos",
                    params![user_id, event.event_id, now],
                    |r| r.get(0),
                )?,
                other => tx.query_row(
                    "INSERT INTO stream (user_id, payload, created_at) VALUES (?1, ?2, ?3)
                     RETURNING pos",
                    params![user_id, serde_json::to_string(other)?, now],
                    |r| r.get(0),
                )?,
            };
            out.push((user_id, pos));
        }
        tx.commit()?;
        Ok(out)
    }

    /// Messages with a position above `since`, in order.
    pub fn stream_since(
        &self,
        user_id: i64,
        since: i64,
        limit: u32,
    ) -> Result<Vec<(i64, StreamRow)>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT s.pos, s.payload,
                    e.event_id, e.room_id, e.sender, e.kind, e.content, e.origin_ts, e.seq, e.redacted
             FROM stream s LEFT JOIN room_events e ON e.id = s.event_row
             WHERE s.user_id = ?1 AND s.pos > ?2
             ORDER BY s.pos LIMIT ?3",
        )?;
        let rows = st.query_map(params![user_id, since, limit], |r| {
            let pos: i64 = r.get(0)?;
            let payload: Option<String> = r.get(1)?;
            let row = match payload {
                Some(p) => StreamRow::Payload(p),
                None => StreamRow::Event(event_from_row(r, 2)?),
            };
            Ok((pos, row))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The last position in the user's stream (0 — empty).
    pub fn stream_head(&self, user_id: i64) -> Result<i64, StorageError> {
        Ok(self.conn().query_row(
            "SELECT COALESCE(MAX(pos), 0) FROM stream WHERE user_id = ?1",
            params![user_id],
            |r| r.get(0),
        )?)
    }

    /// Deletes old stream items: a client that was away longer rereads everything.
    pub fn prune_stream(&self, older_than: i64) -> Result<usize, StorageError> {
        Ok(self.conn().execute(
            "DELETE FROM stream WHERE created_at < ?1",
            params![older_than],
        )?)
    }
}
