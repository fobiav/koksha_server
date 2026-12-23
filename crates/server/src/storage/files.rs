//! Information about uploaded files (the bytes are in [`crate::files::FileStore`]).

use rusqlite::{OptionalExtension, params};

use super::{Storage, StorageError};

impl Storage {
    /// Records a file; uploading the same bytes again changes nothing.
    pub fn add_file(
        &self,
        id: &str,
        size: u64,
        uploader: i64,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT OR IGNORE INTO files (id, size, uploader, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, i64::try_from(size).unwrap_or(i64::MAX), uploader, now],
        )?;
        Ok(())
    }

    /// A person's own uploads, newest first: `(id, size, created_at)`.
    pub fn files_of(&self, uploader: i64) -> Result<Vec<(String, u64, i64)>, StorageError> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, size, created_at FROM files WHERE uploader = ?1
             ORDER BY created_at DESC, id",
        )?;
        let rows = stmt
            .query_map(params![uploader], |r| {
                let size: i64 = r.get(1)?;
                Ok((r.get(0)?, u64::try_from(size).unwrap_or(0), r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// How many bytes a person has uploaded.
    pub fn files_used(&self, uploader: i64) -> Result<u64, StorageError> {
        let used: i64 = self.conn().query_row(
            "SELECT COALESCE(SUM(size), 0) FROM files WHERE uploader = ?1",
            params![uploader],
            |r| r.get(0),
        )?;
        Ok(u64::try_from(used).unwrap_or(0))
    }

    /// Deletes one's own upload. `Ok(None)`: no such file or it is not theirs; `Ok(Some(true))`:
    /// the bytes can be erased (the cache of other servers' files does not refer to them).
    pub fn remove_file(&self, id: &str, uploader: i64) -> Result<Option<bool>, StorageError> {
        let conn = self.conn();
        let n = conn.execute(
            "DELETE FROM files WHERE id = ?1 AND uploader = ?2",
            params![id, uploader],
        )?;
        if n == 0 {
            return Ok(None);
        }
        let cached: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM remote_files WHERE id = ?1)",
            params![id],
            |r| r.get(0),
        )?;
        Ok(Some(!cached))
    }

    /// Size of a file, if it exists.
    pub fn file_size(&self, id: &str) -> Result<Option<u64>, StorageError> {
        let size: Option<i64> = self
            .conn()
            .query_row("SELECT size FROM files WHERE id = ?1", params![id], |r| {
                r.get(0)
            })
            .optional()?;
        Ok(size.map(|s| u64::try_from(s).unwrap_or(0)))
    }

    /// Size of another server's file from the cache; marks it as used.
    pub fn cached_file(&self, id: &str, now: i64) -> Result<Option<u64>, StorageError> {
        let conn = self.conn();
        let size: Option<i64> = conn
            .query_row(
                "SELECT size FROM remote_files WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        if size.is_some() {
            conn.execute(
                "UPDATE remote_files SET used_at = ?2 WHERE id = ?1",
                params![id, now],
            )?;
        }
        Ok(size.map(|s| u64::try_from(s).unwrap_or(0)))
    }

    /// Another server's file was downloaded into the cache.
    pub fn cache_file(
        &self,
        id: &str,
        domain: &str,
        size: u64,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO remote_files (id, domain, size, used_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET used_at = excluded.used_at",
            params![id, domain, i64::try_from(size).unwrap_or(i64::MAX), now],
        )?;
        Ok(())
    }

    /// Removes from the cache files not used since `before`. Returns those whose bytes can be
    /// erased (they are not our uploads).
    pub fn prune_file_cache(&self, before: i64) -> Result<Vec<String>, StorageError> {
        let conn = self.conn();
        let ids = conn
            .prepare(
                "SELECT id FROM remote_files WHERE used_at < ?1
                   AND id NOT IN (SELECT id FROM files)",
            )?
            .query_map(params![before], |r| r.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        conn.execute(
            "DELETE FROM remote_files WHERE used_at < ?1",
            params![before],
        )?;
        Ok(ids)
    }
}
