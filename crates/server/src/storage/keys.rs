//! Device encryption keys and room key backup.

use koksha_proto::keys::{DeviceKeys, KeyBackupBlob, OneTimeKey};
use rusqlite::{OptionalExtension, params};

use super::{Storage, StorageError};

impl Storage {
    pub fn set_device_keys(
        &self,
        user_id: i64,
        keys: &DeviceKeys,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO device_keys (user_id, device_id, keys, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user_id, device_id) DO UPDATE SET keys = excluded.keys, updated_at = excluded.updated_at",
            params![user_id, keys.device_id, serde_json::to_string(keys)?, now],
        )?;
        Ok(())
    }

    pub fn device_keys_of(&self, user_id: i64) -> Result<Vec<DeviceKeys>, StorageError> {
        let rows: Vec<String> = {
            let conn = self.conn();
            let mut st =
                conn.prepare("SELECT keys FROM device_keys WHERE user_id = ?1 ORDER BY device_id")?;
            st.query_map(params![user_id], |r| r.get(0))?
                .collect::<Result<_, _>>()?
        };
        Ok(rows
            .iter()
            .map(|s| serde_json::from_str(s))
            .collect::<Result<_, _>>()?)
    }

    /// Adds one-time keys (a repeated `key_id` is skipped) and replaces the fallback one. Returns
    /// the number of the device's one-time keys.
    pub fn add_one_time_keys(
        &self,
        user_id: i64,
        device_id: &str,
        keys: &[OneTimeKey],
        fallback: Option<&OneTimeKey>,
    ) -> Result<u32, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for k in keys {
            tx.execute(
                "INSERT OR IGNORE INTO one_time_keys (user_id, device_id, key_id, key, fallback)
                 VALUES (?1, ?2, ?3, ?4, 0)",
                params![user_id, device_id, k.key_id, k.key],
            )?;
        }
        if let Some(k) = fallback {
            tx.execute(
                "DELETE FROM one_time_keys WHERE user_id = ?1 AND device_id = ?2 AND fallback = 1",
                params![user_id, device_id],
            )?;
            tx.execute(
                "INSERT INTO one_time_keys (user_id, device_id, key_id, key, fallback)
                 VALUES (?1, ?2, ?3, ?4, 1)",
                params![user_id, device_id, k.key_id, k.key],
            )?;
        }
        let count = count_one_time(&tx, user_id, device_id)?;
        tx.commit()?;
        Ok(count)
    }

    pub fn one_time_count(&self, user_id: i64, device_id: &str) -> Result<u32, StorageError> {
        count_one_time(&self.conn(), user_id, device_id)
    }

    /// Takes one one-time key (it is deleted) or, if there are none, the fallback one (it stays).
    /// Returns the key and how many one-time keys are left.
    pub fn claim_one_time_key(
        &self,
        user_id: i64,
        device_id: &str,
    ) -> Result<Option<(OneTimeKey, u32)>, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let key = tx
            .query_row(
                "SELECT key_id, key, fallback FROM one_time_keys
                 WHERE user_id = ?1 AND device_id = ?2
                 ORDER BY fallback, key_id LIMIT 1",
                params![user_id, device_id],
                |r| {
                    Ok((
                        OneTimeKey {
                            key_id: r.get(0)?,
                            key: r.get(1)?,
                        },
                        r.get::<_, bool>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((key, fallback)) = key else {
            return Ok(None);
        };
        if !fallback {
            tx.execute(
                "DELETE FROM one_time_keys
                 WHERE user_id = ?1 AND device_id = ?2 AND key_id = ?3 AND fallback = 0",
                params![user_id, device_id, key.key_id],
            )?;
        }
        let left = count_one_time(&tx, user_id, device_id)?;
        tx.commit()?;
        Ok(Some((key, left)))
    }

    pub fn key_backup(&self, user_id: i64) -> Result<Option<KeyBackupBlob>, StorageError> {
        let s: Option<String> = self
            .conn()
            .query_row(
                "SELECT blob FROM key_backups WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(s.map(|s| serde_json::from_str(&s)).transpose()?)
    }

    /// Writes the backup only if its version is above the stored one. `false`: the version is
    /// outdated.
    pub fn put_key_backup(&self, user_id: i64, blob: &KeyBackupBlob) -> Result<bool, StorageError> {
        Ok(self.conn().execute(
            "INSERT INTO key_backups (user_id, version, blob) VALUES (?1, ?2, ?3)
             ON CONFLICT(user_id) DO UPDATE SET version = excluded.version, blob = excluded.blob
             WHERE excluded.version > key_backups.version",
            params![user_id, blob.version, serde_json::to_string(blob)?],
        )? > 0)
    }
}

fn count_one_time(
    conn: &rusqlite::Connection,
    user_id: i64,
    device_id: &str,
) -> Result<u32, StorageError> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FROM one_time_keys WHERE user_id = ?1 AND device_id = ?2 AND fallback = 0",
        params![user_id, device_id],
        |r| r.get(0),
    )?)
}
