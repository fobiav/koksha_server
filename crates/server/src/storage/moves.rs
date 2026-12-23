//! Account moves (spec 09 §9.4): records and changing the address in contacts.

use koksha_proto::migration::{Mirror, MoveRecord};
use rusqlite::{OptionalExtension, params};

use super::{Storage, StorageError};

impl Storage {
    /// The record of moving from address `from`, if known.
    pub fn move_from(&self, from: &str) -> Result<Option<MoveRecord>, StorageError> {
        let s: Option<String> = self
            .conn()
            .query_row(
                "SELECT record FROM moves WHERE from_addr = ?1",
                params![from],
                |r| r.get(0),
            )
            .optional()?;
        Ok(s.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Remembers a record if it is newer than the known one. `false`: this or a newer one was
    /// known.
    pub fn put_move(&self, record: &MoveRecord) -> Result<bool, StorageError> {
        Ok(self.conn().execute(
            "INSERT INTO moves (from_addr, to_addr, at, record) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(from_addr) DO UPDATE
                 SET to_addr = excluded.to_addr, at = excluded.at, record = excluded.record
             WHERE excluded.at > moves.at",
            params![
                record.from,
                record.to,
                record.at,
                serde_json::to_string(record)?
            ],
        )? > 0)
    }

    /// Replaces address `from` with `to` in contacts and blocks of own users and deletes contact
    /// requests with `from`. Returns affected users and the addresses of the other sides of the
    /// deleted requests.
    pub fn move_address(
        &self,
        from: &str,
        to: &str,
    ) -> Result<(Vec<i64>, Vec<String>), StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let mut owners: Vec<i64> = Vec::new();
        for (table, column) in [("contacts", "contact"), ("blocks", "blocked")] {
            {
                let mut st =
                    tx.prepare(&format!("SELECT owner_id FROM {table} WHERE {column} = ?1"))?;
                for id in st.query_map(params![from], |r| r.get(0))? {
                    owners.push(id?);
                }
            }
            // If the owner already has the new address, the old row is just deleted.
            tx.execute(
                &format!("UPDATE OR IGNORE {table} SET {column} = ?2 WHERE {column} = ?1"),
                params![from, to],
            )?;
            tx.execute(
                &format!("DELETE FROM {table} WHERE {column} = ?1"),
                params![from],
            )?;
        }
        let mut parties: Vec<String> = Vec::new();
        {
            let mut st = tx.prepare(
                "SELECT CASE WHEN from_user = ?1 THEN to_user ELSE from_user END
                 FROM contact_requests WHERE from_user = ?1 OR to_user = ?1",
            )?;
            for a in st.query_map(params![from], |r| r.get(0))? {
                parties.push(a?);
            }
        }
        tx.execute(
            "DELETE FROM contact_requests WHERE from_user = ?1 OR to_user = ?1",
            params![from],
        )?;
        tx.commit()?;
        owners.sort_unstable();
        owners.dedup();
        Ok((owners, parties))
    }

    /// Groups where `user` is a member and this server is the owner (by the domain in `room_id`).
    pub fn owned_groups_with(&self, user: &str, domain: &str) -> Result<Vec<String>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT r.id FROM rooms r JOIN room_members m ON m.room_id = r.id
             WHERE m.user = ?1 AND m.membership = 'join' AND r.kind = 'group'
               AND r.id LIKE '%@' || ?2",
        )?;
        let rows = st.query_map(params![user, domain], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

// --- backup server (spec 09 §9.3) --------------------------------------------

impl Storage {
    /// The chosen backup server and the time the mirror was last delivered.
    pub fn backup_server(
        &self,
        user_id: i64,
    ) -> Result<Option<(String, Option<i64>)>, StorageError> {
        let row: Option<(Option<String>, Option<i64>)> = self
            .conn()
            .query_row(
                "SELECT backup_server, mirror_synced_at FROM users WHERE id = ?1",
                params![user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.and_then(|(s, at)| s.map(|s| (s, at))))
    }

    /// Chooses (the mirror is marked for sending at once) or removes the backup server.
    pub fn set_backup_server(
        &self,
        user_id: i64,
        server: Option<&str>,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET backup_server = ?2, mirror_synced_at = NULL,
                              mirror_dirty = (?2 IS NOT NULL) WHERE id = ?1",
            params![user_id, server],
        )?;
        Ok(())
    }

    /// Whether the home server picks the backup one instead of the person.
    pub fn backup_auto(&self, user_id: i64) -> Result<bool, StorageError> {
        Ok(self.conn().query_row(
            "SELECT backup_auto FROM users WHERE id = ?1",
            params![user_id],
            |r| r.get(0),
        )?)
    }

    pub fn set_backup_auto(&self, user_id: i64, auto: bool) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET backup_auto = ?2 WHERE id = ?1",
            params![user_id, auto],
        )?;
        Ok(())
    }

    /// Who needs a backup server assigned: there is none or it has been silent since `down_before`.
    /// Moved and disabled accounts are skipped.
    pub fn without_backup(
        &self,
        domain: &str,
        down_before: i64,
        limit: u32,
    ) -> Result<Vec<(i64, Option<String>)>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT u.id, u.backup_server FROM users u
             LEFT JOIN fed_servers s ON s.domain = u.backup_server
             WHERE u.backup_auto = 1 AND u.disabled = 0
               AND (u.backup_server IS NULL OR s.first_fail_at < ?1)
               AND NOT EXISTS (SELECT 1 FROM moves WHERE from_addr = u.username || '@' || ?3)
             ORDER BY u.id LIMIT ?2",
        )?;
        let rows = st.query_map(params![down_before, limit, domain], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// All backup servers of own users.
    pub fn backup_servers(&self) -> Result<Vec<String>, StorageError> {
        let conn = self.conn();
        let mut st = conn
            .prepare("SELECT DISTINCT backup_server FROM users WHERE backup_server IS NOT NULL")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Foreign mirrors here, their size, and own users with a backup server.
    pub fn mirror_totals(&self) -> Result<(u32, u64, u32), StorageError> {
        Ok(self.conn().query_row(
            "SELECT (SELECT COUNT(*) FROM mirrors),
                    (SELECT COALESCE(SUM(LENGTH(body)), 0) FROM mirrors),
                    (SELECT COUNT(*) FROM users WHERE mirror_synced_at IS NOT NULL)",
            [],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.unsigned_abs(), r.get(2)?)),
        )?)
    }

    /// Mirror data changed: send it again (if a backup server is chosen).
    pub fn mark_mirror_dirty(&self, user_id: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET mirror_dirty = 1 WHERE id = ?1 AND backup_server IS NOT NULL",
            params![user_id],
        )?;
        Ok(())
    }

    /// Users whose mirrors have to be sent: `(id, backup server)`.
    pub fn dirty_mirrors(&self, limit: u32) -> Result<Vec<(i64, String)>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT id, backup_server FROM users
             WHERE mirror_dirty = 1 AND backup_server IS NOT NULL LIMIT ?1",
        )?;
        let rows = st.query_map(params![limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The mirror reached `server` (if the backup server was not changed meanwhile).
    pub fn mirror_synced(&self, user_id: i64, server: &str, at: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET mirror_dirty = 0, mirror_synced_at = ?3
             WHERE id = ?1 AND backup_server = ?2",
            params![user_id, server, at],
        )?;
        Ok(())
    }

    /// A foreign mirror by address.
    pub fn mirror(&self, user: &str) -> Result<Option<Mirror>, StorageError> {
        let s: Option<String> = self
            .conn()
            .query_row(
                "SELECT body FROM mirrors WHERE user = ?1",
                params![user],
                |r| r.get(0),
            )
            .optional()?;
        Ok(s.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Saves a mirror if it is not older than the stored one. `false`: it is older.
    pub fn put_mirror(&self, origin: &str, mirror: &Mirror) -> Result<bool, StorageError> {
        Ok(self.conn().execute(
            "INSERT INTO mirrors (user, origin, updated_at, body) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user) DO UPDATE
                 SET origin = excluded.origin, updated_at = excluded.updated_at, body = excluded.body
             WHERE excluded.updated_at >= mirrors.updated_at",
            params![
                mirror.user,
                origin,
                mirror.updated_at,
                serde_json::to_string(mirror)?
            ],
        )? > 0)
    }

    pub fn delete_mirror(&self, user: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .execute("DELETE FROM mirrors WHERE user = ?1", params![user])?
            > 0)
    }
}
