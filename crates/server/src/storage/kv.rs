//! Simple service values "key — value" (server creation date and so on).

use rusqlite::{OptionalExtension, params};

use super::{Storage, StorageError};

impl Storage {
    pub fn kv_get(&self, key: &str) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row("SELECT value FROM kv WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()?)
    }

    pub fn kv_set(&self, key: &str, value: &str) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::storage::Storage;

    #[test]
    fn set_and_get() {
        let s = Storage::in_memory().expect("open");
        assert_eq!(s.kv_get("a").expect("get"), None);
        s.kv_set("a", "1").expect("set");
        s.kv_set("a", "2").expect("set");
        assert_eq!(s.kv_get("a").expect("get").as_deref(), Some("2"));
    }
}
