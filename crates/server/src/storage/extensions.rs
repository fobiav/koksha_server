//! The catalogue of extensions (spec 03 §3.13).

use koksha_proto::extension::{CatalogueEntry, ExtensionTeam};
use rusqlite::{OptionalExtension, Row, params};

use super::{Storage, StorageError};

/// An extension as it is kept here.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredExtension {
    pub entry: CatalogueEntry,
    /// The server it was taken from; `None`: published here.
    pub origin: Option<String>,
}

const COLUMNS: &str = "record, team, card, withdrawn, origin";

struct Raw(String, Option<String>, String, bool, Option<String>);

impl Raw {
    fn read(r: &Row) -> rusqlite::Result<Self> {
        Ok(Self(r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
    }

    fn parse(self) -> Result<StoredExtension, StorageError> {
        Ok(StoredExtension {
            entry: CatalogueEntry {
                record: serde_json::from_str(&self.0)?,
                team: self.1.map(|t| serde_json::from_str(&t)).transpose()?,
                card: serde_json::from_str(&self.2)?,
                withdrawn: self.3,
            },
            origin: self.4,
        })
    }
}

impl Storage {
    /// Newest first; `own`: only published here.
    pub fn extensions(&self, own: bool, limit: u32) -> Result<Vec<StoredExtension>, StorageError> {
        let raw: Vec<Raw> = {
            let conn = self.conn();
            let mut stmt = conn.prepare(&format!(
                "SELECT {COLUMNS} FROM extensions WHERE origin IS NULL OR NOT ?1
                 ORDER BY at DESC, owner, name LIMIT ?2"
            ))?;
            stmt.query_map(params![own, limit], Raw::read)?
                .collect::<Result<_, _>>()?
        };
        raw.into_iter().map(Raw::parse).collect()
    }

    pub fn extension(
        &self,
        owner: &str,
        name: &str,
    ) -> Result<Option<StoredExtension>, StorageError> {
        let raw = self
            .conn()
            .query_row(
                &format!("SELECT {COLUMNS} FROM extensions WHERE owner = ?1 AND name = ?2"),
                params![owner, name],
                Raw::read,
            )
            .optional()?;
        raw.map(Raw::parse).transpose()
    }

    /// The file; `None` if it is kept by another server.
    pub fn extension_source(
        &self,
        owner: &str,
        name: &str,
    ) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT source FROM extensions WHERE owner = ?1 AND name = ?2",
                params![owner, name],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn extensions_count(&self, owner: &str) -> Result<usize, StorageError> {
        let n: i64 = self.conn().query_row(
            "SELECT COUNT(*) FROM extensions WHERE owner = ?1",
            params![owner],
            |r| r.get(0),
        )?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// A version published here. The list of helpers stays.
    pub fn put_extension(
        &self,
        entry: &CatalogueEntry,
        source: &str,
        now: i64,
    ) -> Result<(), StorageError> {
        let r = &entry.record;
        self.conn().execute(
            "INSERT INTO extensions (owner, name, record, card, source, at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (owner, name) DO UPDATE SET
                 record = excluded.record, card = excluded.card, source = excluded.source,
                 origin = NULL, at = excluded.at",
            params![
                r.owner,
                r.name,
                serde_json::to_string(r)?,
                entry.card.to_string(),
                source,
                now
            ],
        )?;
        Ok(())
    }

    pub fn set_extension_team(&self, team: &ExtensionTeam) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE extensions SET team = ?3 WHERE owner = ?1 AND name = ?2",
            params![team.owner, team.name, serde_json::to_string(team)?],
        )?;
        Ok(())
    }

    pub fn delete_extension(&self, owner: &str, name: &str) -> Result<(), StorageError> {
        self.conn().execute(
            "DELETE FROM extensions WHERE owner = ?1 AND name = ?2",
            params![owner, name],
        )?;
        Ok(())
    }

    /// Everything a deleted account has published.
    pub fn delete_extensions_of(&self, owner: &str) -> Result<(), StorageError> {
        self.conn()
            .execute("DELETE FROM extensions WHERE owner = ?1", params![owner])?;
        Ok(())
    }

    /// Taken away by an administrator. The file is erased, the record stays, so that it is turned
    /// off where it is installed and cannot be published again.
    pub fn withdraw_extension(&self, owner: &str, name: &str) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE extensions SET withdrawn = 1, source = NULL WHERE owner = ?1 AND name = ?2",
            params![owner, name],
        )?;
        Ok(())
    }

    /// The catalogue of server `origin` as it is now. What was withdrawn here stays withdrawn.
    pub fn import_extensions(
        &self,
        origin: &str,
        entries: &[CatalogueEntry],
        now: i64,
    ) -> Result<(), StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let kept: Vec<(String, String)> = {
            let mut stmt = tx.prepare("SELECT owner, name FROM extensions WHERE origin = ?1")?;
            stmt.query_map(params![origin], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?
        };
        for (owner, name) in kept {
            let there = entries
                .iter()
                .any(|e| e.record.owner == owner && e.record.name == name);
            if !there {
                tx.execute(
                    "DELETE FROM extensions WHERE owner = ?1 AND name = ?2 AND NOT withdrawn",
                    params![owner, name],
                )?;
            }
        }
        for e in entries {
            let record = serde_json::to_string(&e.record)?;
            let team = e.team.as_ref().map(serde_json::to_string).transpose()?;
            tx.execute(
                "INSERT INTO extensions (owner, name, origin, record, team, card, withdrawn, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT (owner, name) DO UPDATE SET
                     at = CASE WHEN record = excluded.record THEN at ELSE excluded.at END,
                     record = excluded.record, team = excluded.team, card = excluded.card,
                     withdrawn = MAX(withdrawn, excluded.withdrawn)
                 WHERE origin = excluded.origin",
                params![
                    e.record.owner,
                    e.record.name,
                    origin,
                    record,
                    team,
                    e.card.to_string(),
                    e.withdrawn,
                    now
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }
}
