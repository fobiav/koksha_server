//! Database schema migrations.
//!
//! Each migration is an item of [`MIGRATIONS`] with a consecutive number. The number of the last
//! applied one is stored in `PRAGMA user_version`. Old migrations never change, new ones are only
//! added.

use rusqlite::Connection;

use super::StorageError;

/// A migration: number and SQL.
pub struct Migration {
    pub version: u32,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        sql: "CREATE TABLE kv (
                  key   TEXT PRIMARY KEY,
                  value TEXT NOT NULL
              );",
    },
    // Accounts, devices, sessions.
    Migration {
        version: 2,
        sql: "CREATE TABLE users (
                  id            INTEGER PRIMARY KEY,
                  username      TEXT NOT NULL UNIQUE,
                  salt          TEXT NOT NULL,
                  kdf           TEXT NOT NULL,
                  auth_hash     TEXT NOT NULL,
                  identity_key  TEXT NOT NULL,
                  profile       TEXT NOT NULL,
                  key_backup    TEXT NOT NULL,
                  prefs         TEXT NOT NULL DEFAULT '{}',
                  created_at    INTEGER NOT NULL
              );
              CREATE TABLE devices (
                  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  device_id   TEXT NOT NULL,
                  name        TEXT NOT NULL,
                  created_at  INTEGER NOT NULL,
                  PRIMARY KEY (user_id, device_id)
              );
              CREATE TABLE sessions (
                  id            TEXT PRIMARY KEY,
                  token_hash    TEXT NOT NULL UNIQUE,
                  user_id       INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  device_id     TEXT NOT NULL,
                  created_at    INTEGER NOT NULL,
                  last_seen_at  INTEGER NOT NULL
              );
              CREATE INDEX idx_sessions_user ON sessions(user_id);",
    },
    Migration {
        version: 3,
        // Users in rooms and contacts are recorded as `name@domain` addresses: with federation
        // there are users of other servers too.
        sql: "CREATE TABLE contacts (
                  owner_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  contact   TEXT NOT NULL,
                  added_at  INTEGER NOT NULL,
                  PRIMARY KEY (owner_id, contact)
              );
              CREATE TABLE contact_requests (
                  id          TEXT PRIMARY KEY,
                  from_user   TEXT NOT NULL,
                  to_user     TEXT NOT NULL,
                  note        TEXT,
                  created_at  INTEGER NOT NULL,
                  UNIQUE (from_user, to_user)
              );
              CREATE INDEX idx_contact_requests_to ON contact_requests(to_user);
              CREATE TABLE blocks (
                  owner_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  blocked     TEXT NOT NULL,
                  created_at  INTEGER NOT NULL,
                  PRIMARY KEY (owner_id, blocked)
              );
              CREATE TABLE rooms (
                  id          TEXT PRIMARY KEY,
                  kind        TEXT NOT NULL,
                  name        TEXT,
                  avatar      TEXT,
                  dm_key      TEXT UNIQUE,
                  last_seq    INTEGER NOT NULL DEFAULT 0,
                  created_at  INTEGER NOT NULL
              );
              CREATE TABLE room_members (
                  room_id     TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                  user        TEXT NOT NULL,
                  role        TEXT NOT NULL,
                  membership  TEXT NOT NULL,
                  since       INTEGER NOT NULL,
                  PRIMARY KEY (room_id, user)
              );
              CREATE INDEX idx_room_members_user ON room_members(user, membership);
              CREATE TABLE room_events (
                  id          INTEGER PRIMARY KEY,
                  event_id    TEXT NOT NULL UNIQUE,
                  room_id     TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                  seq         INTEGER NOT NULL,
                  sender      TEXT NOT NULL,
                  kind        TEXT NOT NULL,
                  content     TEXT NOT NULL,
                  origin_ts   INTEGER NOT NULL,
                  redacted    INTEGER NOT NULL DEFAULT 0,
                  UNIQUE (room_id, seq)
              );
              CREATE TABLE read_marks (
                  room_id  TEXT NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
                  user     TEXT NOT NULL,
                  seq      INTEGER NOT NULL,
                  PRIMARY KEY (room_id, user)
              );
              CREATE TABLE txns (
                  user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  txn_id    TEXT NOT NULL,
                  event_id  TEXT NOT NULL,
                  created_at INTEGER NOT NULL,
                  PRIMARY KEY (user_id, txn_id)
              );
              CREATE TABLE stream (
                  pos         INTEGER PRIMARY KEY AUTOINCREMENT,
                  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  event_row   INTEGER REFERENCES room_events(id) ON DELETE CASCADE,
                  payload     TEXT,
                  created_at  INTEGER NOT NULL
              );
              CREATE INDEX idx_stream_user ON stream(user_id, pos);",
    },
    Migration {
        version: 4,
        sql: "CREATE TABLE files (
                  id          TEXT PRIMARY KEY,
                  size        INTEGER NOT NULL,
                  uploader    INTEGER REFERENCES users(id) ON DELETE SET NULL,
                  created_at  INTEGER NOT NULL
              );
              CREATE TABLE device_keys (
                  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  device_id   TEXT NOT NULL,
                  keys        TEXT NOT NULL,
                  updated_at  INTEGER NOT NULL,
                  PRIMARY KEY (user_id, device_id)
              );
              CREATE TABLE one_time_keys (
                  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  device_id   TEXT NOT NULL,
                  key_id      TEXT NOT NULL,
                  key         TEXT NOT NULL,
                  fallback    INTEGER NOT NULL DEFAULT 0,
                  PRIMARY KEY (user_id, device_id, fallback, key_id)
              );
              CREATE TABLE key_backups (
                  user_id     INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
                  version     INTEGER NOT NULL,
                  blob        TEXT NOT NULL
              );",
    },
    Migration {
        version: 5,
        sql: "CREATE TABLE fed_servers (
                  domain        TEXT PRIMARY KEY,
                  registration  TEXT,
                  last_ok_at    INTEGER,
                  failures      INTEGER NOT NULL DEFAULT 0,
                  first_fail_at INTEGER,
                  next_try_at   INTEGER NOT NULL DEFAULT 0
              );
              CREATE TABLE fed_outbox (
                  id          INTEGER PRIMARY KEY AUTOINCREMENT,
                  destination TEXT NOT NULL,
                  item        TEXT NOT NULL,
                  created_at  INTEGER NOT NULL
              );
              CREATE INDEX fed_outbox_dest ON fed_outbox (destination, id);
              CREATE TABLE fed_txns (
                  origin      TEXT NOT NULL,
                  txn_id      TEXT NOT NULL,
                  response    TEXT NOT NULL,
                  at          INTEGER NOT NULL,
                  PRIMARY KEY (origin, txn_id)
              );
              CREATE TABLE remote_users (
                  address      TEXT PRIMARY KEY,
                  identity_key TEXT NOT NULL,
                  profile      TEXT NOT NULL,
                  fetched_at   INTEGER NOT NULL
              );",
    },
    Migration {
        version: 6,
        // Cache of other servers' files (spec 03 §3.5): the bytes are in the same FileStore.
        sql: "CREATE TABLE remote_files (
                  id       TEXT PRIMARY KEY,
                  domain   TEXT NOT NULL,
                  size     INTEGER NOT NULL,
                  used_at  INTEGER NOT NULL
              );
              CREATE INDEX remote_files_used ON remote_files (used_at);",
    },
    Migration {
        version: 7,
        // Recovery phrase and copy of account data (spec 09 §9.1, §9.2).
        sql: "ALTER TABLE users ADD COLUMN recovery_hash TEXT;
              ALTER TABLE users ADD COLUMN recovery_backup TEXT;
              CREATE TABLE account_backups (
                  user_id  INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
                  version  INTEGER NOT NULL,
                  data     TEXT NOT NULL
              );",
    },
    Migration {
        version: 8,
        // Known account moves (spec 09 §9.4), own and foreign.
        sql: "CREATE TABLE moves (
                  from_addr  TEXT PRIMARY KEY,
                  to_addr    TEXT NOT NULL,
                  at         INTEGER NOT NULL,
                  record     TEXT NOT NULL
              );
              CREATE INDEX moves_to ON moves (to_addr);",
    },
    Migration {
        version: 9,
        // Backup server (spec 09 §9.3): own choice and mirrors of others.
        sql: "ALTER TABLE users ADD COLUMN backup_server TEXT;
              ALTER TABLE users ADD COLUMN mirror_dirty INTEGER NOT NULL DEFAULT 0;
              ALTER TABLE users ADD COLUMN mirror_synced_at INTEGER;
              CREATE TABLE mirrors (
                  user        TEXT PRIMARY KEY,
                  origin      TEXT NOT NULL,
                  updated_at  INTEGER NOT NULL,
                  body        TEXT NOT NULL
              );",
    },
    Migration {
        version: 10,
        // Hidden read marks and last seen time (spec 03 §3.8).
        sql: "ALTER TABLE read_marks ADD COLUMN public_seq INTEGER NOT NULL DEFAULT 0;
              UPDATE read_marks SET public_seq = seq;
              ALTER TABLE users ADD COLUMN last_seen INTEGER;",
    },
    Migration {
        version: 11,
        // Scheduled and disappearing messages (spec 03 §3.4.2).
        sql: "CREATE TABLE scheduled (
                  id          TEXT PRIMARY KEY,
                  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  room_id     TEXT NOT NULL,
                  kind        TEXT NOT NULL,
                  content     TEXT NOT NULL,
                  send_at     INTEGER NOT NULL,
                  created_at  INTEGER NOT NULL
              );
              CREATE INDEX scheduled_due ON scheduled (send_at);
              CREATE INDEX scheduled_user ON scheduled (user_id, send_at);
              CREATE TABLE expiring (
                  event_id    TEXT PRIMARY KEY,
                  room_id     TEXT NOT NULL,
                  viewer      TEXT NOT NULL,
                  expires_at  INTEGER NOT NULL
              );
              CREATE INDEX expiring_due ON expiring (expires_at);",
    },
    Migration {
        version: 12,
        // Spaces with channels (spec 03 §3.9): channel properties, invite codes, expected joins of
        // own users to spaces of other servers.
        sql: "ALTER TABLE rooms ADD COLUMN parent TEXT;
              ALTER TABLE rooms ADD COLUMN voice INTEGER NOT NULL DEFAULT 0;
              ALTER TABLE rooms ADD COLUMN private INTEGER NOT NULL DEFAULT 0;
              ALTER TABLE rooms ADD COLUMN position INTEGER NOT NULL DEFAULT 0;
              CREATE INDEX rooms_parent ON rooms (parent);
              CREATE TABLE space_codes (
                  space_id    TEXT PRIMARY KEY,
                  code        TEXT NOT NULL,
                  created_at  INTEGER NOT NULL
              );
              CREATE TABLE space_joins (
                  user        TEXT NOT NULL,
                  space_id    TEXT NOT NULL,
                  until       INTEGER NOT NULL,
                  PRIMARY KEY (user, space_id)
              );",
    },
    Migration {
        version: 13,
        // Pinned messages of rooms (spec 03 §3.4.4).
        sql: "CREATE TABLE pins (
                  room_id     TEXT NOT NULL,
                  target      TEXT NOT NULL,
                  seq         INTEGER NOT NULL,
                  PRIMARY KEY (room_id, target)
              );",
    },
    Migration {
        version: 14,
        // The right to invite and proposals (spec 03 §3.9), conversations deleted only for oneself,
        // reading times, personal invites (§3.2).
        sql: "ALTER TABLE room_members ADD COLUMN can_invite INTEGER NOT NULL DEFAULT 0;
              CREATE TABLE proposals (
                  room_id     TEXT NOT NULL,
                  user        TEXT NOT NULL,
                  by_user     TEXT NOT NULL,
                  at          INTEGER NOT NULL,
                  PRIMARY KEY (room_id, user)
              );
              CREATE TABLE cleared (
                  room_id     TEXT NOT NULL,
                  user        TEXT NOT NULL,
                  seq         INTEGER NOT NULL,
                  PRIMARY KEY (room_id, user)
              );
              CREATE TABLE read_log (
                  room_id     TEXT NOT NULL,
                  user        TEXT NOT NULL,
                  seq         INTEGER NOT NULL,
                  at          INTEGER NOT NULL,
                  PRIMARY KEY (room_id, user, seq)
              );
              CREATE INDEX read_log_at ON read_log (at);
              CREATE TABLE user_invites (
                  user_id     INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
                  code        TEXT NOT NULL UNIQUE
              );",
    },
    Migration {
        version: 15,
        // Whoever chose a backup server themselves keeps it.
        sql: "ALTER TABLE users ADD COLUMN backup_auto INTEGER NOT NULL DEFAULT 1;
              UPDATE users SET backup_auto = 0 WHERE backup_server IS NOT NULL;
              ALTER TABLE users ADD COLUMN admin INTEGER NOT NULL DEFAULT 0;
              ALTER TABLE users ADD COLUMN disabled INTEGER NOT NULL DEFAULT 0;
              ALTER TABLE fed_servers ADD COLUMN first_ok_at INTEGER;
              ALTER TABLE fed_servers ADD COLUMN last_fail_at INTEGER;
              UPDATE fed_servers SET first_ok_at = last_ok_at;",
    },
    Migration {
        version: 16,
        // One-time invites (spec 03 §3.1.2). Those who registered earlier may create them.
        sql: "ALTER TABLE users ADD COLUMN can_invite INTEGER NOT NULL DEFAULT 1;
              CREATE TABLE one_time_invites (
                  code        TEXT PRIMARY KEY,
                  user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
                  created_at  INTEGER NOT NULL
              );
              CREATE INDEX one_time_invites_user ON one_time_invites (user_id);",
    },
    Migration {
        version: 17,
        // The right to create channels in a space (spec 03 §3.9).
        sql: "ALTER TABLE room_members ADD COLUMN can_create_channels INTEGER NOT NULL DEFAULT 0;",
    },
    Migration {
        version: 18,
        // Deleted accounts, own and of other servers (spec 09 §9.5).
        sql: "CREATE TABLE deleted_users (
                  address     TEXT PRIMARY KEY,
                  at          INTEGER NOT NULL
              );",
    },
    Migration {
        version: 19,
        // The catalogue of extensions, own and of known servers (spec 03 §3.13).
        sql: "CREATE TABLE extensions (
                  owner       TEXT NOT NULL,
                  name        TEXT NOT NULL,
                  -- The server it was taken from; NULL: published here.
                  origin      TEXT,
                  record      TEXT NOT NULL,
                  team        TEXT,
                  card        TEXT NOT NULL,
                  -- NULL: of another server, asked for when needed.
                  source      TEXT,
                  withdrawn   INTEGER NOT NULL DEFAULT 0,
                  at          INTEGER NOT NULL,
                  PRIMARY KEY (owner, name)
              );
              CREATE INDEX extensions_origin ON extensions (origin);",
    },
];

/// Applies all migrations newer than the current version, each in its own transaction.
pub fn apply(conn: &mut Connection) -> Result<(), StorageError> {
    let current: u32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    for m in MIGRATIONS.iter().filter(|m| m.version > current) {
        let wrap = |source| StorageError::Migration {
            version: m.version,
            source,
        };
        let tx = conn.transaction().map_err(wrap)?;
        tx.execute_batch(m.sql).map_err(wrap)?;
        tx.pragma_update(None, "user_version", m.version)
            .map_err(wrap)?;
        tx.commit().map_err(wrap)?;
        tracing::info!(version = m.version, "migration applied");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_go_in_order() {
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(
                m.version as usize,
                i + 1,
                "migration numbers are consecutive from 1"
            );
        }
    }

    #[test]
    fn apply_is_idempotent() {
        let mut conn = Connection::open_in_memory().expect("open");
        apply(&mut conn).expect("first");
        apply(&mut conn).expect("second");
        let v: u32 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .expect("version");
        assert_eq!(v as usize, MIGRATIONS.len());
    }
}
