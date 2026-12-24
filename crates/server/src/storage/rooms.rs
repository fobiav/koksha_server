//! Rooms, members, read marks.

use koksha_proto::room::{
    ChannelInfo, Membership, Proposal, Reader, Role, RoomKind, RoomMember, RoomState, RoomSummary,
};
use rusqlite::{OptionalExtension, Row, params};

use super::{Storage, StorageError};

/// A room from the database.
#[derive(Debug, Clone)]
pub struct RoomRow {
    pub id: String,
    pub kind: RoomKind,
    pub name: Option<String>,
    pub avatar: Option<String>,
    pub created_at: i64,
    /// Channel properties (for a channel of a space).
    pub channel: Option<ChannelInfo>,
}

/// A new room.
pub struct NewRoom<'a> {
    pub id: &'a str,
    pub kind: RoomKind,
    pub name: Option<&'a str>,
    /// The key that prevents creating a direct chat or Saved messages twice.
    pub dm_key: Option<&'a str>,
    /// Members with roles; all join at once.
    pub members: &'a [(String, Role)],
    pub now: i64,
    pub channel: Option<&'a ChannelInfo>,
}

// Enums are stored as strings, the same as in the protocol's JSON.
fn to_text<T: serde::Serialize>(v: &T) -> Result<String, StorageError> {
    Ok(serde_json::to_value(v)?
        .as_str()
        .map(str::to_owned)
        .unwrap_or_default())
}

fn from_text<T: serde::de::DeserializeOwned>(s: &str) -> rusqlite::Result<T> {
    serde_json::from_value(serde_json::Value::String(s.to_owned())).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn room_from_row(r: &Row<'_>) -> rusqlite::Result<RoomRow> {
    Ok(RoomRow {
        id: r.get(0)?,
        kind: from_text(&r.get::<_, String>(1)?)?,
        name: r.get(2)?,
        avatar: r.get(3)?,
        created_at: r.get(4)?,
        channel: match r.get::<_, Option<String>>(5)? {
            Some(parent) => Some(ChannelInfo {
                parent,
                voice: r.get(6)?,
                private: r.get(7)?,
                position: r.get(8)?,
            }),
            None => None,
        },
    })
}

const ROOM_COLS: &str = "id, kind, name, avatar, created_at, parent, voice, private, position";

fn member_from_row(r: &Row<'_>) -> rusqlite::Result<RoomMember> {
    Ok(RoomMember {
        user: r.get(0)?,
        role: from_text(&r.get::<_, String>(1)?)?,
        membership: from_text(&r.get::<_, String>(2)?)?,
        can_invite: r.get(3)?,
        can_create_channels: r.get(4)?,
    })
}

impl Storage {
    pub fn create_room(&self, room: &NewRoom<'_>) -> Result<(), StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO rooms (id, kind, name, dm_key, created_at, parent, voice, private, position)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                room.id,
                to_text(&room.kind)?,
                room.name,
                room.dm_key,
                room.now,
                room.channel.map(|c| c.parent.as_str()),
                room.channel.is_some_and(|c| c.voice),
                room.channel.is_some_and(|c| c.private),
                room.channel.map_or(0, |c| c.position),
            ],
        )?;
        let join = to_text(&Membership::Join)?;
        for (user, role) in room.members {
            tx.execute(
                "INSERT INTO room_members (room_id, user, role, membership, since)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![room.id, user, to_text(role)?, join, room.now],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn room(&self, id: &str) -> Result<Option<RoomRow>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {ROOM_COLS} FROM rooms WHERE id = ?1"),
                params![id],
                room_from_row,
            )
            .optional()?)
    }

    pub fn room_by_dm_key(&self, key: &str) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT id FROM rooms WHERE dm_key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// Channel properties (a copy applies them from the `channel` event).
    pub fn set_channel(&self, id: &str, c: &ChannelInfo) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE rooms SET parent = ?2, voice = ?3, private = ?4, position = ?5 WHERE id = ?1",
            params![id, c.parent, c.voice, c.private, c.position],
        )?;
        Ok(())
    }

    /// Channels of a space, in order.
    pub fn channels_of(&self, space_id: &str) -> Result<Vec<RoomRow>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {ROOM_COLS} FROM rooms WHERE parent = ?1 ORDER BY position, created_at"
        ))?;
        let rows = st.query_map(params![space_id], room_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Invite code of a space.
    pub fn space_code(&self, space_id: &str) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT code FROM space_codes WHERE space_id = ?1",
                params![space_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_space_code(&self, space_id: &str, code: &str, now: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO space_codes (space_id, code, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (space_id) DO UPDATE SET code = ?2, created_at = ?3",
            params![space_id, code, now],
        )?;
        Ok(())
    }

    /// Our user asked to join a space of another server (until `until`).
    pub fn expect_space_join(
        &self,
        user: &str,
        space_id: &str,
        until: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO space_joins (user, space_id, until) VALUES (?1, ?2, ?3)
             ON CONFLICT (user, space_id) DO UPDATE SET until = ?3",
            params![user, space_id, until],
        )?;
        Ok(())
    }

    /// Whether such a join is expected (and forget about it).
    pub fn take_space_join(
        &self,
        user: &str,
        space_id: &str,
        now: i64,
    ) -> Result<bool, StorageError> {
        let n = self.conn().execute(
            "DELETE FROM space_joins WHERE user = ?1 AND space_id = ?2 AND until >= ?3",
            params![user, space_id, now],
        )?;
        Ok(n > 0)
    }

    pub fn set_room_name(&self, id: &str, name: Option<&str>) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE rooms SET name = ?2 WHERE id = ?1",
            params![id, name],
        )?;
        Ok(())
    }

    pub fn set_room_avatar(&self, id: &str, avatar: Option<&str>) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE rooms SET avatar = ?2 WHERE id = ?1",
            params![id, avatar],
        )?;
        Ok(())
    }

    /// All members, including those who left or were removed.
    pub fn members(&self, room_id: &str) -> Result<Vec<RoomMember>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT user, role, membership, can_invite, can_create_channels FROM room_members WHERE room_id = ?1 ORDER BY since, user",
        )?;
        let rows = st.query_map(params![room_id], member_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Addresses of members who are in the room now.
    pub fn joined_members(&self, room_id: &str) -> Result<Vec<String>, StorageError> {
        Ok(self
            .members(room_id)?
            .into_iter()
            .filter(|m| m.membership == Membership::Join)
            .map(|m| m.user)
            .collect())
    }

    pub fn member(&self, room_id: &str, user: &str) -> Result<Option<RoomMember>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT user, role, membership, can_invite, can_create_channels FROM room_members WHERE room_id = ?1 AND user = ?2",
                params![room_id, user],
                member_from_row,
            )
            .optional()?)
    }

    /// Records membership and role (adds the member if there was none).
    pub fn set_member(
        &self,
        room_id: &str,
        user: &str,
        role: Role,
        membership: Membership,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO room_members (room_id, user, role, membership, since)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(room_id, user) DO UPDATE SET
                 can_invite = can_invite AND excluded.membership = 'join',
                 can_create_channels = can_create_channels AND excluded.membership = 'join',
                 role = excluded.role, membership = excluded.membership, since = excluded.since",
            params![room_id, user, to_text(&role)?, to_text(&membership)?, now],
        )?;
        Ok(())
    }

    /// The right to invite without being an administrator.
    pub fn set_can_invite(&self, room_id: &str, user: &str, on: bool) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE room_members SET can_invite = ?3 WHERE room_id = ?1 AND user = ?2",
            params![room_id, user, on],
        )?;
        Ok(())
    }

    /// The right to create channels without being an administrator.
    pub fn set_can_create_channels(
        &self,
        room_id: &str,
        user: &str,
        on: bool,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE room_members SET can_create_channels = ?3 WHERE room_id = ?1 AND user = ?2",
            params![room_id, user, on],
        )?;
        Ok(())
    }

    /// Proposals to add a person, oldest first.
    pub fn proposals(&self, room_id: &str) -> Result<Vec<Proposal>, StorageError> {
        let conn = self.conn();
        let mut st =
            conn.prepare("SELECT user, by_user, at FROM proposals WHERE room_id = ?1 ORDER BY at")?;
        let rows = st.query_map(params![room_id], |r| {
            Ok(Proposal {
                user: r.get(0)?,
                by: r.get(1)?,
                at: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Up to which event the person deleted the conversation for themselves (0 — did not).
    pub fn cleared_seq(&self, room_id: &str, user: &str) -> Result<i64, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT seq FROM cleared WHERE room_id = ?1 AND user = ?2",
                params![room_id, user],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    /// Deletes the conversation for oneself: everything in it by now.
    pub fn clear_room_for(&self, room_id: &str, user: &str) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO cleared (room_id, user, seq)
             SELECT id, ?2, last_seq FROM rooms WHERE id = ?1
             ON CONFLICT(room_id, user) DO UPDATE SET seq = excluded.seq",
            params![room_id, user],
        )?;
        Ok(())
    }

    /// Deletes a room with everything that belongs to it.
    pub fn delete_room(&self, room_id: &str) -> Result<(), StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for table in [
            "room_events",
            "room_members",
            "read_marks",
            "read_log",
            "pins",
            "proposals",
            "cleared",
            "scheduled",
            "expiring",
        ] {
            tx.execute(
                &format!("DELETE FROM {table} WHERE room_id = ?1"),
                params![room_id],
            )?;
        }
        tx.execute(
            "DELETE FROM space_codes WHERE space_id = ?1",
            params![room_id],
        )?;
        tx.execute("DELETE FROM rooms WHERE id = ?1", params![room_id])?;
        tx.commit()?;
        Ok(())
    }

    /// Who publicly read the event number `seq` (except the author) and when.
    pub fn readers(
        &self,
        room_id: &str,
        seq: i64,
        author: &str,
    ) -> Result<Vec<Reader>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare_cached(
            "SELECT r.user, (SELECT MIN(l.at) FROM read_log l
                             WHERE l.room_id = r.room_id AND l.user = r.user AND l.seq >= ?2) AS at
             FROM read_marks r
             JOIN room_members m ON m.room_id = r.room_id AND m.user = r.user
             WHERE r.room_id = ?1 AND r.public_seq >= ?2 AND r.user <> ?3
               AND m.membership = 'join'
             ORDER BY at IS NULL, at",
        )?;
        let rows = st.query_map(params![room_id, seq, author], |r| {
            Ok(Reader {
                user: r.get(0)?,
                at: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Forgets the times of old reads.
    pub fn prune_read_log(&self, older_than: i64) -> Result<usize, StorageError> {
        Ok(self
            .conn()
            .execute("DELETE FROM read_log WHERE at < ?1", params![older_than])?)
    }

    pub fn set_role(&self, room_id: &str, user: &str, role: Role) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE room_members SET role = ?3 WHERE room_id = ?1 AND user = ?2",
            params![room_id, user, to_text(&role)?],
        )?;
        Ok(())
    }

    /// Rooms where the user is a member now.
    pub fn rooms_of(&self, user: &str) -> Result<Vec<String>, StorageError> {
        let conn = self.conn();
        let mut st = conn
            .prepare("SELECT room_id FROM room_members WHERE user = ?1 AND membership = 'join'")?;
        let rows = st.query_map(params![user], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Whether there is a group where both are members now.
    pub fn share_group(&self, a: &str, b: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM room_members x
                 JOIN room_members y ON y.room_id = x.room_id
                 JOIN rooms r ON r.id = x.room_id
                 WHERE r.kind IN ('group', 'space') AND x.user = ?1 AND y.user = ?2
                   AND x.membership = 'join' AND y.membership = 'join'
                 LIMIT 1",
                params![a, b],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Whether there is a room (of any kind) where both are members now.
    pub fn share_room(&self, a: &str, b: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM room_members x
                 JOIN room_members y ON y.room_id = x.room_id
                 WHERE x.user = ?1 AND y.user = ?2
                   AND x.membership = 'join' AND y.membership = 'join'
                 LIMIT 1",
                params![a, b],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Moves the "read up to" mark only forward. `public`: whether to show it to others
    /// (`public_seq` moves too). `true`: the own mark changed.
    pub fn set_read(
        &self,
        room_id: &str,
        user: &str,
        seq: i64,
        public: bool,
        now: i64,
    ) -> Result<bool, StorageError> {
        let public_seq = if public { seq } else { 0 };
        let conn = self.conn();
        let moved = conn.execute(
            "INSERT INTO read_marks (room_id, user, seq, public_seq) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(room_id, user) DO UPDATE SET seq = excluded.seq,
                 public_seq = MAX(read_marks.public_seq, excluded.public_seq)
             WHERE excluded.seq > read_marks.seq",
            params![room_id, user, seq, public_seq],
        )? > 0;
        if moved && public {
            conn.execute(
                "INSERT OR IGNORE INTO read_log (room_id, user, seq, at) VALUES (?1, ?2, ?3, ?4)",
                params![room_id, user, seq, now],
            )?;
        }
        Ok(moved)
    }

    /// Public read marks of room members (except zero ones).
    pub fn receipts(&self, room_id: &str) -> Result<Vec<(String, i64)>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare_cached(
            "SELECT r.user, r.public_seq FROM read_marks r
             JOIN room_members m ON m.room_id = r.room_id AND m.user = r.user
             WHERE r.room_id = ?1 AND r.public_seq > 0 AND m.membership = 'join'
             ORDER BY r.public_seq DESC",
        )?;
        let rows = st.query_map(params![room_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The largest public read mark of other members.
    fn others_read_seq(&self, room_id: &str, user: &str) -> Result<i64, StorageError> {
        Ok(self.conn().query_row(
            "SELECT COALESCE(MAX(public_seq), 0) FROM read_marks
             WHERE room_id = ?1 AND user <> ?2",
            params![room_id, user],
            |r| r.get(0),
        )?)
    }

    pub fn read_seq(&self, room_id: &str, user: &str) -> Result<i64, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT seq FROM read_marks WHERE room_id = ?1 AND user = ?2",
                params![room_id, user],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    fn unread(&self, room_id: &str, user: &str, after: i64) -> Result<u32, StorageError> {
        Ok(self.conn().query_row(
            "SELECT COUNT(*) FROM room_events
             WHERE room_id = ?1 AND seq > ?3 AND redacted = 0 AND (
                 (kind = 'message' AND sender <> ?2)
                 -- A missed call needs attention too.
                 OR (kind = 'call.log' AND json_extract(content, '$.duration') = 0
                     AND json_extract(content, '$.by') <> ?2
                     AND NOT EXISTS (SELECT 1 FROM json_each(content, '$.users') WHERE value = ?2)))",
            params![room_id, user, after],
            |r| r.get(0),
        )?)
    }

    /// State of a room.
    pub fn room_state(&self, room_id: &str) -> Result<Option<RoomState>, StorageError> {
        let Some(room) = self.room(room_id)? else {
            return Ok(None);
        };
        Ok(Some(RoomState {
            members: self.members(room_id)?,
            room_id: room.id,
            kind: room.kind,
            name: room.name,
            avatar: room.avatar,
            created_at: room.created_at,
            channel: room.channel,
        }))
    }

    /// A room as seen by member `user`: for the room list and the stream.
    pub fn room_summary(
        &self,
        room_id: &str,
        user: &str,
    ) -> Result<Option<RoomSummary>, StorageError> {
        let Some(room) = self.room(room_id)? else {
            return Ok(None);
        };
        let members = self.members(room_id)?;
        let Some(me) = members.iter().find(|m| m.user == user) else {
            return Ok(None);
        };
        let joined: Vec<&RoomMember> = members
            .iter()
            .filter(|m| m.membership == Membership::Join)
            .collect();
        let peer = (room.kind == RoomKind::Dm)
            .then(|| {
                members
                    .iter()
                    .find(|m| m.user != user)
                    .map(|m| m.user.clone())
            })
            .flatten();
        let read_seq = self.read_seq(room_id, user)?;
        Ok(Some(RoomSummary {
            my_role: me.role,
            member_count: u32::try_from(joined.len()).unwrap_or(u32::MAX),
            last_event: self.last_event(room_id, self.cleared_seq(room_id, user)?)?,
            can_invite: me.can_invite || me.role >= Role::Admin,
            can_create_channels: room.kind == RoomKind::Space
                && (me.can_create_channels || me.role >= Role::Admin),
            proposals: if me.role >= Role::Admin {
                self.proposals(room_id)?
                    .len()
                    .try_into()
                    .unwrap_or(u32::MAX)
            } else {
                0
            },
            unread: self.unread(room_id, user, read_seq)?,
            others_read_seq: self.others_read_seq(room_id, user)?,
            read_seq,
            peer,
            room_id: room.id,
            kind: room.kind,
            name: room.name,
            avatar: room.avatar,
            channel: room.channel,
        }))
    }
}
