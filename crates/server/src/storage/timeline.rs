//! Room events and repeats of sending (`txn_id`).

use koksha_proto::room::{ProposalContent, RoomEvent, event_type};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::Value;

use super::{Storage, StorageError};

/// A new event.
pub struct NewEvent<'a> {
    pub event_id: &'a str,
    pub room_id: &'a str,
    pub sender: &'a str,
    pub kind: &'a str,
    pub content: &'a Value,
    pub now: i64,
    /// Who sent it and with which `txn_id`, to repeat a request safely.
    pub txn: Option<(i64, &'a str)>,
}

/// Result of adding an event.
pub enum Appended {
    New(RoomEvent),
    /// This `txn_id` was used already: here is the previous `event_id`.
    Repeat(String),
}

const EVENT_COLUMNS: &str = "event_id, room_id, sender, kind, content, origin_ts, seq, redacted";

pub(super) fn event_from_row(r: &Row<'_>, at: usize) -> rusqlite::Result<RoomEvent> {
    let content: String = r.get(at + 4)?;
    Ok(RoomEvent {
        event_id: r.get(at)?,
        room_id: r.get(at + 1)?,
        sender: r.get(at + 2)?,
        kind: r.get(at + 3)?,
        content: serde_json::from_str(&content).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                at + 4,
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        })?,
        origin_ts: r.get(at + 5)?,
        seq: r.get(at + 6)?,
        redacted: r.get(at + 7)?,
    })
}

/// The `pin` event changes the list of pinned messages, the same way at the room's owner and in
/// copies on other servers.
fn apply_pin(
    tx: &rusqlite::Transaction<'_>,
    e: &NewEvent<'_>,
    seq: i64,
) -> Result<(), StorageError> {
    let Some(target) = e.content.get("target").and_then(|v| v.as_str()) else {
        return Ok(());
    };
    if e.content.get("on").and_then(|v| v.as_bool()) == Some(false) {
        tx.execute(
            "DELETE FROM pins WHERE room_id = ?1 AND target = ?2",
            params![e.room_id, target],
        )?;
    } else {
        tx.execute(
            "INSERT OR REPLACE INTO pins (room_id, target, seq) VALUES (?1, ?2, ?3)",
            params![e.room_id, target, seq],
        )?;
    }
    Ok(())
}

/// Proposals to add a person work the same way, from `proposal` events.
fn apply_proposal(tx: &rusqlite::Transaction<'_>, e: &NewEvent<'_>) -> Result<(), StorageError> {
    let Ok(p) = serde_json::from_value::<ProposalContent>(e.content.clone()) else {
        return Ok(());
    };
    if p.open {
        tx.execute(
            "INSERT OR IGNORE INTO proposals (room_id, user, by_user, at) VALUES (?1, ?2, ?3, ?4)",
            params![e.room_id, p.user, e.sender, e.now],
        )?;
    } else {
        tx.execute(
            "DELETE FROM proposals WHERE room_id = ?1 AND user = ?2",
            params![e.room_id, p.user],
        )?;
    }
    Ok(())
}

impl Storage {
    /// Adds an event with the next `seq` of the room.
    pub fn append_event(&self, e: &NewEvent<'_>) -> Result<Appended, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if let Some((user_id, txn_id)) = e.txn {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT event_id FROM txns WHERE user_id = ?1 AND txn_id = ?2",
                    params![user_id, txn_id],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                return Ok(Appended::Repeat(id));
            }
            tx.execute(
                "INSERT INTO txns (user_id, txn_id, event_id, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![user_id, txn_id, e.event_id, e.now],
            )?;
        }
        let seq: i64 = tx.query_row(
            "UPDATE rooms SET last_seq = last_seq + 1 WHERE id = ?1 RETURNING last_seq",
            params![e.room_id],
            |r| r.get(0),
        )?;
        tx.execute(
            "INSERT INTO room_events (event_id, room_id, seq, sender, kind, content, origin_ts)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                e.event_id,
                e.room_id,
                seq,
                e.sender,
                e.kind,
                serde_json::to_string(e.content)?,
                e.now
            ],
        )?;
        if e.kind == event_type::PIN {
            apply_pin(&tx, e, seq)?;
        }
        if e.kind == event_type::PROPOSAL {
            apply_proposal(&tx, e)?;
        }
        tx.commit()?;
        Ok(Appended::New(RoomEvent {
            event_id: e.event_id.to_owned(),
            room_id: e.room_id.to_owned(),
            sender: e.sender.to_owned(),
            kind: e.kind.to_owned(),
            content: e.content.clone(),
            origin_ts: e.now,
            seq,
            redacted: false,
        }))
    }

    pub fn event(&self, event_id: &str) -> Result<Option<RoomEvent>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {EVENT_COLUMNS} FROM room_events WHERE event_id = ?1"),
                params![event_id],
                |r| event_from_row(r, 0),
            )
            .optional()?)
    }

    /// The last event of the room newer than `after`.
    pub fn last_event(&self, room_id: &str, after: i64) -> Result<Option<RoomEvent>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                &format!(
                    "SELECT {EVENT_COLUMNS} FROM room_events WHERE room_id = ?1 AND seq > ?2
                     ORDER BY seq DESC LIMIT 1"
                ),
                params![room_id, after],
                |r| event_from_row(r, 0),
            )
            .optional()?)
    }

    /// Events with `after < seq < before`, newest first.
    pub fn events_before(
        &self,
        room_id: &str,
        before: i64,
        after: i64,
        limit: u32,
    ) -> Result<Vec<RoomEvent>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {EVENT_COLUMNS} FROM room_events
             WHERE room_id = ?1 AND seq < ?2 AND seq > ?4 ORDER BY seq DESC LIMIT ?3"
        ))?;
        let rows = st.query_map(params![room_id, before, limit, after], |r| {
            event_from_row(r, 0)
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Erases the content of an event (it stays in the history as "deleted").
    pub fn redact_event(&self, event_id: &str) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE room_events SET content = '{}', redacted = 1 WHERE event_id = ?1",
            params![event_id],
        )?;
        self.conn()
            .execute("DELETE FROM pins WHERE target = ?1", params![event_id])?;
        Ok(())
    }

    /// Pinned messages of a room, recently pinned first.
    pub fn pins(&self, room_id: &str) -> Result<Vec<RoomEvent>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {EVENT_COLUMNS} FROM room_events
             WHERE event_id IN (SELECT target FROM pins WHERE room_id = ?1)
             ORDER BY (SELECT p.seq FROM pins p WHERE p.target = room_events.event_id
                       AND p.room_id = ?1) DESC"
        ))?;
        let rows = st.query_map(params![room_id], |r| event_from_row(r, 0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Whether `sender` has written messages in the room.
    pub fn has_messages_from(&self, room_id: &str, sender: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM room_events WHERE room_id = ?1 AND sender = ?2 AND kind = 'message' LIMIT 1",
                params![room_id, sender],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The `event_id` already created by this user with this `txn_id`.
    pub fn txn_event(&self, user_id: i64, txn_id: &str) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT event_id FROM txns WHERE user_id = ?1 AND txn_id = ?2",
                params![user_id, txn_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Remembers a `txn_id` for an action without an event (for example, `to-device`). `false`:
    /// this `txn_id` was used already.
    pub fn remember_txn(
        &self,
        user_id: i64,
        txn_id: &str,
        marker: &str,
        now: i64,
    ) -> Result<bool, StorageError> {
        Ok(self.conn().execute(
            "INSERT OR IGNORE INTO txns (user_id, txn_id, event_id, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![user_id, txn_id, marker, now],
        )? > 0)
    }

    /// Forgets old `txn_id`s (repeating a request makes sense within minutes).
    pub fn prune_txns(&self, older_than: i64) -> Result<usize, StorageError> {
        Ok(self.conn().execute(
            "DELETE FROM txns WHERE created_at < ?1",
            params![older_than],
        )?)
    }
}
