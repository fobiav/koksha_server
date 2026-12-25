//! Storage is the only layer that accesses the SQLite database.
//!
//! Handlers and other modules do not write SQL, they call methods of [`Storage`]. Methods are
//! grouped by area in submodules (`kv.rs`, `users.rs`, `sessions.rs` …). The schema changes only by
//! migrations in [`migrations`].

mod contacts;
mod deletion;
mod extensions;
mod federation;
mod files;
mod keys;
mod kv;
pub mod migrations;
mod moves;
mod rooms;
mod scheduled;
mod sessions;
mod stream;
mod timeline;
mod users;

pub use extensions::StoredExtension;
pub use federation::FedServerRow;
pub use rooms::{NewRoom, RoomRow};
pub use scheduled::{ExpiredRow, ScheduledRow};
pub use sessions::SessionRow;
pub use stream::StreamRow;
pub use timeline::{Appended, NewEvent};
pub use users::{Created, InviteOwner, NewUser, UserOverview, UserRow};

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rusqlite::Connection;

/// Storage error.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("file system: {0}")]
    Io(#[from] std::io::Error),
    #[error("migration {version}: {source}")]
    Migration {
        version: u32,
        source: rusqlite::Error,
    },
    #[error("JSON in the database: {0}")]
    Json(#[from] serde_json::Error),
}

/// Access to the database. Cheap to clone, all clones use one connection.
#[derive(Clone)]
pub struct Storage {
    conn: Arc<Mutex<Connection>>,
}

impl Storage {
    /// Opens (or creates) the database in the data directory and applies migrations.
    pub fn open(data_dir: &Path) -> Result<Self, StorageError> {
        std::fs::create_dir_all(data_dir)?;
        let conn = Connection::open(data_dir.join("koksha.db"))?;
        Self::init(conn)
    }

    /// An in-memory database for tests.
    pub fn in_memory() -> Result<Self, StorageError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, StorageError> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA busy_timeout = 3000;",
        )?;
        migrations::apply(&mut conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Current schema version.
    pub fn schema_version(&self) -> Result<u32, StorageError> {
        Ok(self
            .conn()
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    pub(crate) fn conn(&self) -> MutexGuard<'_, Connection> {
        // A poisoned mutex means a thread failed in the middle of a request; SQLite rolls back the
        // unfinished transaction itself, so we go on.
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }
}
