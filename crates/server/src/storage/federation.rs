//! Federation: known servers, the outgoing queue, accepted transactions, profiles of other servers'
//! users (spec 04).

use koksha_proto::user::SignedProfile;
use rusqlite::{OptionalExtension, Row, params};

use super::{Storage, StorageError};

/// What the server knows about another server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FedServerRow {
    pub domain: String,
    pub registration: Option<String>,
    pub last_ok_at: Option<i64>,
    pub failures: i64,
    pub first_fail_at: Option<i64>,
    pub next_try_at: i64,
    /// When it was met and when it last did not answer: this shows how reliable the server is.
    pub first_ok_at: Option<i64>,
    pub last_fail_at: Option<i64>,
}

const SERVER_COLUMNS: &str = "domain, registration, last_ok_at, failures, first_fail_at,
    next_try_at, first_ok_at, last_fail_at";

fn server_from_row(r: &Row<'_>) -> rusqlite::Result<FedServerRow> {
    Ok(FedServerRow {
        domain: r.get(0)?,
        registration: r.get(1)?,
        last_ok_at: r.get(2)?,
        failures: r.get(3)?,
        first_fail_at: r.get(4)?,
        next_try_at: r.get(5)?,
        first_ok_at: r.get(6)?,
        last_fail_at: r.get(7)?,
    })
}

impl Storage {
    /// A successful exchange with a server: reset the failure counter.
    pub fn fed_ok(
        &self,
        domain: &str,
        registration: Option<&str>,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO fed_servers (domain, registration, last_ok_at, failures, first_fail_at, next_try_at, first_ok_at)
             VALUES (?1, ?2, ?3, 0, NULL, 0, ?3)
             ON CONFLICT(domain) DO UPDATE SET
                 registration = COALESCE(excluded.registration, registration),
                 last_ok_at = excluded.last_ok_at, first_ok_at = COALESCE(first_ok_at, excluded.last_ok_at), failures = 0, first_fail_at = NULL, next_try_at = 0",
            params![domain, registration, now],
        )?;
        Ok(())
    }

    /// A failed delivery: the next attempt not before `next_try_at`. Returns the number of failures
    /// in a row.
    pub fn fed_failed(
        &self,
        domain: &str,
        now: i64,
        next_try_at: i64,
    ) -> Result<i64, StorageError> {
        Ok(self.conn().query_row(
            "INSERT INTO fed_servers (domain, failures, first_fail_at, next_try_at, last_fail_at) VALUES (?1, 1, ?2, ?3, ?2)
             ON CONFLICT(domain) DO UPDATE SET
                 failures = failures + 1,
                 first_fail_at = COALESCE(first_fail_at, ?2),
                 last_fail_at = ?2,
                 next_try_at = ?3
             RETURNING failures",
            params![domain, now, next_try_at],
            |r| r.get(0),
        )?)
    }

    /// A server did not answer a check. The delivery queue keeps its own count
    /// ([`Storage::fed_failed`]).
    pub fn fed_down(&self, domain: &str, now: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE fed_servers SET first_fail_at = COALESCE(first_fail_at, ?2), last_fail_at = ?2
             WHERE domain = ?1",
            params![domain, now],
        )?;
        Ok(())
    }

    pub fn fed_server(&self, domain: &str) -> Result<Option<FedServerRow>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                &format!("SELECT {SERVER_COLUMNS} FROM fed_servers WHERE domain = ?1"),
                params![domain],
                server_from_row,
            )
            .optional()?)
    }

    /// Servers with a successful exchange after `since`, most recent first.
    pub fn fed_peers(&self, since: i64, limit: u32) -> Result<Vec<FedServerRow>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SERVER_COLUMNS} FROM fed_servers
             WHERE last_ok_at >= ?1 ORDER BY last_ok_at DESC LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![since, limit], server_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Puts an item (JSON) in the queue for server `destination`.
    pub fn outbox_push(
        &self,
        destination: &str,
        item: &str,
        now: i64,
    ) -> Result<i64, StorageError> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO fed_outbox (destination, item, created_at) VALUES (?1, ?2, ?3)",
            params![destination, item, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Servers that have something to send and whose attempt time has come.
    pub fn outbox_due(&self, now: i64) -> Result<Vec<String>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT DISTINCT o.destination FROM fed_outbox o
             LEFT JOIN fed_servers s ON s.domain = o.destination
             WHERE COALESCE(s.next_try_at, 0) <= ?1",
        )?;
        let rows = stmt.query_map(params![now], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The first `limit` items of a server's queue: `(id, JSON)`.
    pub fn outbox_batch(
        &self,
        destination: &str,
        limit: u32,
    ) -> Result<Vec<(i64, String)>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, item FROM fed_outbox WHERE destination = ?1 ORDER BY id LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![destination, limit], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Removes delivered items (up to `last_id` inclusive).
    pub fn outbox_done(&self, destination: &str, last_id: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "DELETE FROM fed_outbox WHERE destination = ?1 AND id <= ?2",
            params![destination, last_id],
        )?;
        Ok(())
    }

    /// How many items wait for a server.
    pub fn outbox_len(&self, destination: &str) -> Result<i64, StorageError> {
        Ok(self.conn().query_row(
            "SELECT COUNT(*) FROM fed_outbox WHERE destination = ?1",
            params![destination],
            |r| r.get(0),
        )?)
    }

    /// The answer to an already accepted transaction (for repeats).
    pub fn fed_txn(&self, origin: &str, txn_id: &str) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT response FROM fed_txns WHERE origin = ?1 AND txn_id = ?2",
                params![origin, txn_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn fed_txn_put(
        &self,
        origin: &str,
        txn_id: &str,
        response: &str,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT OR REPLACE INTO fed_txns (origin, txn_id, response, at) VALUES (?1, ?2, ?3, ?4)",
            params![origin, txn_id, response, now],
        )?;
        Ok(())
    }

    pub fn prune_fed_txns(&self, before: i64) -> Result<usize, StorageError> {
        Ok(self
            .conn()
            .execute("DELETE FROM fed_txns WHERE at < ?1", params![before])?)
    }

    /// The last verified profile of another server's user.
    pub fn remote_user(&self, address: &str) -> Result<Option<SignedProfile>, StorageError> {
        let json: Option<String> = self
            .conn()
            .query_row(
                "SELECT profile FROM remote_users WHERE address = ?1",
                params![address],
                |r| r.get(0),
            )
            .optional()?;
        Ok(json.map(|j| serde_json::from_str(&j)).transpose()?)
    }

    pub fn remote_user_put(&self, profile: &SignedProfile, now: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT OR REPLACE INTO remote_users (address, identity_key, profile, fetched_at) VALUES (?1, ?2, ?3, ?4)",
            params![profile.user, profile.identity_key, serde_json::to_string(profile)?, now],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::storage::Storage;

    #[test]
    fn backoff_and_queue() {
        let s = Storage::in_memory().expect("open");
        s.outbox_push("b.org", "1", 10).expect("push");
        s.outbox_push("b.org", "2", 10).expect("push");
        assert_eq!(s.outbox_due(10).expect("due"), vec!["b.org".to_owned()]);
        assert_eq!(s.fed_failed("b.org", 10, 40).expect("fail"), 1);
        assert!(s.outbox_due(20).expect("due").is_empty());
        assert_eq!(s.outbox_due(40).expect("due").len(), 1);
        let batch = s.outbox_batch("b.org", 10).expect("batch");
        assert_eq!(batch.len(), 2);
        s.outbox_done("b.org", batch[0].0).expect("done");
        assert_eq!(s.outbox_len("b.org").expect("len"), 1);
        s.fed_ok("b.org", Some("open"), 50).expect("ok");
        let row = s.fed_server("b.org").expect("row").expect("some");
        assert_eq!(
            (row.failures, row.first_fail_at, row.last_ok_at),
            (0, None, Some(50))
        );
        assert_eq!(s.fed_peers(0, 10).expect("peers").len(), 1);
    }
}
