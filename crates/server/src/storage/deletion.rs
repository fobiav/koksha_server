//! Deleting accounts (spec 09 §9.5).

use rusqlite::{OptionalExtension, params};

use super::{Storage, StorageError};

impl Storage {
    /// Whether the account with this address was deleted (own or of another server).
    pub fn is_deleted(&self, address: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM deleted_users WHERE address = ?1",
                params![address],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Remembers that the address is deleted, forgets its profile and mirror, removes it from
    /// contacts, blocks and contact requests. Returns own users who had it there.
    pub fn forget_address(&self, address: &str, now: i64) -> Result<ForgottenBy, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR IGNORE INTO deleted_users (address, at) VALUES (?1, ?2)",
            params![address, now],
        )?;
        let owners = tx
            .prepare("SELECT owner_id FROM contacts WHERE contact = ?1")?
            .query_map(params![address], |r| r.get(0))?
            .collect::<Result<Vec<i64>, _>>()?;
        let requests = tx
            .prepare(
                "SELECT CASE WHEN from_user = ?1 THEN to_user ELSE from_user END
                 FROM contact_requests WHERE from_user = ?1 OR to_user = ?1",
            )?
            .query_map(params![address], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        for sql in [
            "DELETE FROM contacts WHERE contact = ?1",
            "DELETE FROM blocks WHERE blocked = ?1",
            "DELETE FROM contact_requests WHERE from_user = ?1 OR to_user = ?1",
            "DELETE FROM proposals WHERE user = ?1 OR by_user = ?1",
            "DELETE FROM space_joins WHERE user = ?1",
            "DELETE FROM remote_users WHERE address = ?1",
            "DELETE FROM mirrors WHERE user = ?1",
        ] {
            tx.execute(sql, params![address])?;
        }
        tx.commit()?;
        Ok(ForgottenBy { owners, requests })
    }

    /// Erases everything a person wrote, in all rooms here (as if they deleted each message).
    pub fn erase_messages_of(&self, sender: &str) -> Result<usize, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM pins WHERE target IN (SELECT event_id FROM room_events WHERE sender = ?1)",
            params![sender],
        )?;
        let n = tx.execute(
            "UPDATE room_events SET content = '{}', redacted = 1
             WHERE sender = ?1 AND redacted = 0 AND kind IN ('message', 'edit', 'reaction')",
            params![sender],
        )?;
        tx.commit()?;
        Ok(n)
    }

    /// Deletes an own user with everything that belongs to them.
    pub fn delete_user(&self, user_id: i64) -> Result<(), StorageError> {
        self.conn()
            .execute("DELETE FROM users WHERE id = ?1", params![user_id])?;
        Ok(())
    }
}

/// Who knew a deleted address.
pub struct ForgottenBy {
    /// Had it in contacts.
    pub owners: Vec<i64>,
    /// The other sides of contact requests.
    pub requests: Vec<String>,
}
