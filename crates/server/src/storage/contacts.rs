//! Contacts, contact requests and blocks.
//!
//! The owner is always a user of this server (`owner_id`), the other party is an address that may
//! be on another server.

use koksha_proto::contacts::{Contact, ContactRequest};
use rusqlite::{OptionalExtension, Row, params};

use super::{Storage, StorageError};

fn request_from_row(r: &Row<'_>) -> rusqlite::Result<ContactRequest> {
    Ok(ContactRequest {
        id: r.get(0)?,
        from: r.get(1)?,
        to: r.get(2)?,
        note: r.get(3)?,
        created_at: r.get(4)?,
    })
}

const REQUEST_COLUMNS: &str = "id, from_user, to_user, note, created_at";

impl Storage {
    pub fn contacts_of(&self, owner_id: i64) -> Result<Vec<Contact>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT contact, added_at FROM contacts WHERE owner_id = ?1 ORDER BY added_at",
        )?;
        let rows = st.query_map(params![owner_id], |r| {
            Ok(Contact {
                user: r.get(0)?,
                added_at: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn has_contact(&self, owner_id: i64, contact: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM contacts WHERE owner_id = ?1 AND contact = ?2",
                params![owner_id, contact],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn add_contact(&self, owner_id: i64, contact: &str, now: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT OR IGNORE INTO contacts (owner_id, contact, added_at) VALUES (?1, ?2, ?3)",
            params![owner_id, contact, now],
        )?;
        Ok(())
    }

    pub fn remove_contact(&self, owner_id: i64, contact: &str) -> Result<bool, StorageError> {
        Ok(self.conn().execute(
            "DELETE FROM contacts WHERE owner_id = ?1 AND contact = ?2",
            params![owner_id, contact],
        )? > 0)
    }

    /// Saves a request; a repeated request to the same person updates the note.
    pub fn put_contact_request(&self, req: &ContactRequest) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO contact_requests (id, from_user, to_user, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(from_user, to_user) DO UPDATE SET note = excluded.note",
            params![req.id, req.from, req.to, req.note, req.created_at],
        )?;
        Ok(())
    }

    pub fn contact_request(&self, id: &str) -> Result<Option<ContactRequest>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {REQUEST_COLUMNS} FROM contact_requests WHERE id = ?1"),
                params![id],
                request_from_row,
            )
            .optional()?)
    }

    pub fn contact_request_between(
        &self,
        from: &str,
        to: &str,
    ) -> Result<Option<ContactRequest>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                &format!(
                    "SELECT {REQUEST_COLUMNS} FROM contact_requests WHERE from_user = ?1 AND to_user = ?2"
                ),
                params![from, to],
                request_from_row,
            )
            .optional()?)
    }

    /// Requests where the user is the sender or the recipient.
    pub fn contact_requests_of(&self, address: &str) -> Result<Vec<ContactRequest>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(&format!(
            "SELECT {REQUEST_COLUMNS} FROM contact_requests
             WHERE from_user = ?1 OR to_user = ?1 ORDER BY created_at"
        ))?;
        let rows = st.query_map(params![address], request_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn delete_contact_request(&self, id: &str) -> Result<(), StorageError> {
        self.conn()
            .execute("DELETE FROM contact_requests WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn blocked_by(&self, owner_id: i64) -> Result<Vec<String>, StorageError> {
        let conn = self.conn();
        let mut st =
            conn.prepare("SELECT blocked FROM blocks WHERE owner_id = ?1 ORDER BY created_at")?;
        let rows = st.query_map(params![owner_id], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn is_blocked(&self, owner_id: i64, address: &str) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT 1 FROM blocks WHERE owner_id = ?1 AND blocked = ?2",
                params![owner_id, address],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn set_blocked(
        &self,
        owner_id: i64,
        address: &str,
        blocked: bool,
        now: i64,
    ) -> Result<(), StorageError> {
        let conn = self.conn();
        if blocked {
            conn.execute(
                "INSERT OR IGNORE INTO blocks (owner_id, blocked, created_at) VALUES (?1, ?2, ?3)",
                params![owner_id, address, now],
            )?;
        } else {
            conn.execute(
                "DELETE FROM blocks WHERE owner_id = ?1 AND blocked = ?2",
                params![owner_id, address],
            )?;
        }
        Ok(())
    }
}
