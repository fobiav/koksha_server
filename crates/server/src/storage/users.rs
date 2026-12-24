//! Users and their devices.

use koksha_proto::account::AccountBackup;
use koksha_proto::auth::{KdfParams, KeyBackup};
use koksha_proto::contacts::OneTimeInvite;
use koksha_proto::user::SignedProfile;
use rusqlite::{OptionalExtension, Row, params};

use super::{Storage, StorageError};

/// Data for creating a user.
pub struct NewUser<'a> {
    pub username: &'a str,
    pub salt: &'a str,
    pub kdf: &'a KdfParams,
    pub auth_hash: &'a str,
    pub profile: &'a SignedProfile,
    pub key_backup: &'a KeyBackup,
    pub device_id: &'a str,
    pub device_name: &'a str,
    pub now: i64,
    /// May create one-time invites.
    pub can_invite: bool,
    /// The one-time invite spent by this registration.
    pub one_time_invite: Option<&'a str>,
}

/// What came out of creating a user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Created {
    User(i64),
    NameTaken,
    /// Someone has just used the same one-time invite.
    InviteUsed,
}

/// Whose invite code it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteOwner {
    pub user_id: i64,
    pub username: String,
    pub can_invite: bool,
    /// A one-time code, not the personal invite.
    pub one_time: bool,
}

/// A user from the database.
#[derive(Debug, Clone)]
pub struct UserRow {
    pub id: i64,
    pub username: String,
    pub salt: String,
    pub kdf: KdfParams,
    pub auth_hash: String,
    pub identity_key: String,
    pub profile: SignedProfile,
    pub key_backup: KeyBackup,
}

/// A user in the administration panel.
#[derive(Debug, Clone)]
pub struct UserOverview {
    pub username: String,
    pub display_name: String,
    pub created_at: i64,
    pub last_seen: Option<i64>,
    pub files: u64,
    pub admin: bool,
    pub disabled: bool,
    pub can_invite: bool,
}

const USER_COLUMNS: &str = "id, username, salt, kdf, auth_hash, identity_key, profile, key_backup";

/// A `users` row before its JSON fields are parsed.
struct RawUser {
    id: i64,
    username: String,
    salt: String,
    kdf: String,
    auth_hash: String,
    identity_key: String,
    profile: String,
    key_backup: String,
}

fn user_from_row(r: &Row<'_>) -> rusqlite::Result<RawUser> {
    Ok(RawUser {
        id: r.get(0)?,
        username: r.get(1)?,
        salt: r.get(2)?,
        kdf: r.get(3)?,
        auth_hash: r.get(4)?,
        identity_key: r.get(5)?,
        profile: r.get(6)?,
        key_backup: r.get(7)?,
    })
}

fn parse_user(raw: RawUser) -> Result<UserRow, StorageError> {
    Ok(UserRow {
        id: raw.id,
        username: raw.username,
        salt: raw.salt,
        kdf: serde_json::from_str(&raw.kdf)?,
        auth_hash: raw.auth_hash,
        identity_key: raw.identity_key,
        profile: serde_json::from_str(&raw.profile)?,
        key_backup: serde_json::from_str(&raw.key_backup)?,
    })
}

impl Storage {
    /// Creates a user and their first device, spending the one-time invite.
    pub fn create_user(&self, u: &NewUser<'_>) -> Result<Created, StorageError> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let inserted = tx.execute(
            "INSERT INTO users (username, salt, kdf, auth_hash, identity_key, profile, key_backup, created_at, can_invite)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(username) DO NOTHING",
            params![
                u.username,
                u.salt,
                serde_json::to_string(u.kdf)?,
                u.auth_hash,
                u.profile.identity_key,
                serde_json::to_string(u.profile)?,
                serde_json::to_string(u.key_backup)?,
                u.now,
                u.can_invite
            ],
        )?;
        if inserted == 0 {
            return Ok(Created::NameTaken);
        }
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO devices (user_id, device_id, name, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, u.device_id, u.device_name, u.now],
        )?;
        if let Some(code) = u.one_time_invite
            && tx.execute(
                "DELETE FROM one_time_invites WHERE code = ?1",
                params![code],
            )? == 0
        {
            return Ok(Created::InviteUsed);
        }
        tx.commit()?;
        Ok(Created::User(id))
    }

    pub fn user_by_name(&self, username: &str) -> Result<Option<UserRow>, StorageError> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {USER_COLUMNS} FROM users WHERE username = ?1"),
                params![username],
                user_from_row,
            )
            .optional()?;
        row.map(parse_user).transpose()
    }

    pub fn user_by_id(&self, id: i64) -> Result<Option<UserRow>, StorageError> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"),
                params![id],
                user_from_row,
            )
            .optional()?;
        row.map(parse_user).transpose()
    }

    /// Adds a device or updates its name.
    pub fn upsert_device(
        &self,
        user_id: i64,
        device_id: &str,
        name: &str,
        now: i64,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO devices (user_id, device_id, name, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(user_id, device_id) DO UPDATE SET name = excluded.name",
            params![user_id, device_id, name, now],
        )?;
        Ok(())
    }

    pub fn device_name(
        &self,
        user_id: i64,
        device_id: &str,
    ) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT name FROM devices WHERE user_id = ?1 AND device_id = ?2",
                params![user_id, device_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// A new password: salt, parameters, hash and the re-encrypted key copy in one write.
    pub fn set_password(
        &self,
        user_id: i64,
        salt: &str,
        kdf: &KdfParams,
        auth_hash: &str,
        key_backup: &KeyBackup,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET salt = ?2, kdf = ?3, auth_hash = ?4, key_backup = ?5 WHERE id = ?1",
            params![
                user_id,
                salt,
                serde_json::to_string(kdf)?,
                auth_hash,
                serde_json::to_string(key_backup)?
            ],
        )?;
        Ok(())
    }

    pub fn set_profile(&self, user_id: i64, profile: &SignedProfile) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET profile = ?2 WHERE id = ?1",
            params![user_id, serde_json::to_string(profile)?],
        )?;
        Ok(())
    }

    pub fn prefs(&self, user_id: i64) -> Result<serde_json::Value, StorageError> {
        let s: String = self.conn().query_row(
            "SELECT prefs FROM users WHERE id = ?1",
            params![user_id],
            |r| r.get(0),
        )?;
        Ok(serde_json::from_str(&s)?)
    }

    pub fn set_prefs(&self, user_id: i64, prefs: &serde_json::Value) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET prefs = ?2 WHERE id = ?1",
            params![user_id, prefs.to_string()],
        )?;
        Ok(())
    }

    /// When the user was last online, ms.
    pub fn last_seen(&self, user_id: i64) -> Result<Option<i64>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT last_seen FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn set_last_seen(&self, user_id: i64, at: i64) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET last_seen = ?2 WHERE id = ?1",
            params![user_id, at],
        )?;
        Ok(())
    }

    /// `id`s of this server's users by name (unknown names are skipped).
    pub fn user_ids_by_names(&self, names: &[&str]) -> Result<Vec<i64>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare_cached("SELECT id FROM users WHERE username = ?1")?;
        let mut out = Vec::with_capacity(names.len());
        for name in names {
            if let Some(id) = st.query_row(params![name], |r| r.get(0)).optional()? {
                out.push(id);
            }
        }
        Ok(out)
    }

    /// Search by the beginning of the username and by a part of the display name, only among those
    /// who allowed it (`prefs.discoverable`).
    pub fn search_users(&self, query: &str, limit: u32) -> Result<Vec<UserRow>, StorageError> {
        // Compared here: SQLite without ICU ignores case only for ASCII letters.
        let query = query.to_lowercase();
        let rows: Vec<RawUser> = {
            let conn = self.conn();
            let ids: Vec<i64> = {
                let mut st = conn.prepare_cached(
                    "SELECT id, username, COALESCE(json_extract(profile, '$.display_name'), ''),
                            COALESCE(json_extract(prefs, '$.first_name'), ''),
                            COALESCE(json_extract(prefs, '$.last_name'), '')
                     FROM users WHERE json_extract(prefs, '$.discoverable') = 1 ORDER BY username",
                )?;
                let mut rows = st.query([])?;
                let mut ids = Vec::new();
                while let Some(r) = rows.next()? {
                    if ids.len() >= limit as usize {
                        break;
                    }
                    let username: String = r.get(1)?;
                    let shown = r.get::<_, String>(2)?.to_lowercase();
                    // First and last names are not shown, but people are found by them.
                    let first = r.get::<_, String>(3)?.to_lowercase();
                    let last = r.get::<_, String>(4)?.to_lowercase();
                    let real = [format!("{first} {last}"), format!("{last} {first}")];
                    if username.starts_with(&query)
                        || shown.contains(&query)
                        || real.iter().any(|n| n.trim().contains(&query))
                    {
                        ids.push(r.get(0)?);
                    }
                }
                ids
            };
            let mut st =
                conn.prepare_cached(&format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1"))?;
            ids.iter()
                .map(|id| st.query_row(params![id], user_from_row))
                .collect::<Result<_, _>>()?
        };
        rows.into_iter().map(parse_user).collect()
    }
}

// --- personal invite and information for administrators -------------------------

impl Storage {
    pub fn user_invite(&self, user_id: i64) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT code FROM user_invites WHERE user_id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()?)
    }

    pub fn set_user_invite(&self, user_id: i64, code: &str) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO user_invites (user_id, code) VALUES (?1, ?2)
             ON CONFLICT(user_id) DO UPDATE SET code = excluded.code",
            params![user_id, code],
        )?;
        Ok(())
    }

    /// Whose invite this is, personal or one-time. Codes of blocked users do not work.
    pub fn invite_owner(&self, code: &str) -> Result<Option<InviteOwner>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT u.id, u.username, u.can_invite, i.one_time
                 FROM (SELECT user_id, 0 AS one_time FROM user_invites WHERE code = ?1
                       UNION ALL
                       SELECT user_id, 1 FROM one_time_invites WHERE code = ?1) i
                 JOIN users u ON u.id = i.user_id
                 WHERE u.disabled = 0",
                params![code],
                |r| {
                    Ok(InviteOwner {
                        user_id: r.get(0)?,
                        username: r.get(1)?,
                        can_invite: r.get(2)?,
                        one_time: r.get(3)?,
                    })
                },
            )
            .optional()?)
    }

    /// Whether a contact request to `user_id` comes with their invite; a one-time one is spent.
    pub fn use_contact_invite(&self, user_id: i64, code: &str) -> Result<bool, StorageError> {
        Ok(match self.invite_owner(code)? {
            Some(o) if o.user_id == user_id => {
                !o.one_time || self.delete_one_time_invite(user_id, code)?
            }
            _ => false,
        })
    }

    /// Unused one-time invites of a user, new ones first.
    pub fn one_time_invites(&self, user_id: i64) -> Result<Vec<OneTimeInvite>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT code, created_at FROM one_time_invites WHERE user_id = ?1
             ORDER BY created_at DESC, rowid DESC",
        )?;
        let rows = st.query_map(params![user_id], |r| {
            Ok(OneTimeInvite {
                code: r.get(0)?,
                created_at: r.get(1)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn add_one_time_invite(
        &self,
        user_id: i64,
        invite: &OneTimeInvite,
    ) -> Result<(), StorageError> {
        self.conn().execute(
            "INSERT INTO one_time_invites (code, user_id, created_at) VALUES (?1, ?2, ?3)",
            params![invite.code, user_id, invite.created_at],
        )?;
        Ok(())
    }

    pub fn delete_one_time_invite(&self, user_id: i64, code: &str) -> Result<bool, StorageError> {
        let n = self.conn().execute(
            "DELETE FROM one_time_invites WHERE user_id = ?1 AND code = ?2",
            params![user_id, code],
        )?;
        Ok(n > 0)
    }

    pub fn has_users(&self) -> Result<bool, StorageError> {
        Ok(self
            .conn()
            .query_row("SELECT EXISTS (SELECT 1 FROM users)", [], |r| r.get(0))?)
    }

    pub fn user_can_invite(&self, user_id: i64) -> Result<bool, StorageError> {
        Ok(self.conn().query_row(
            "SELECT can_invite FROM users WHERE id = ?1",
            params![user_id],
            |r| r.get(0),
        )?)
    }

    /// Allows or forbids creating one-time invites.
    pub fn set_user_can_invite(&self, user_id: i64, on: bool) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET can_invite = ?2 WHERE id = ?1",
            params![user_id, on],
        )?;
        Ok(())
    }

    /// All users for the administration panel: username, display name, times of registration and
    /// last sign-in, bytes in files, flags.
    pub fn users_overview(&self) -> Result<Vec<UserOverview>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare(
            "SELECT u.username, COALESCE(json_extract(u.profile, '$.display_name'), ''),
                    u.created_at, u.last_seen, u.admin, u.disabled, u.can_invite,
                    (SELECT COALESCE(SUM(f.size), 0) FROM files f WHERE f.uploader = u.id)
             FROM users u ORDER BY u.id",
        )?;
        let rows = st.query_map([], |r| {
            Ok(UserOverview {
                username: r.get(0)?,
                display_name: r.get(1)?,
                created_at: r.get(2)?,
                last_seen: r.get(3)?,
                admin: r.get(4)?,
                disabled: r.get(5)?,
                can_invite: r.get(6)?,
                files: r.get::<_, i64>(7)?.unsigned_abs(),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn set_admin(&self, user_id: i64, admin: bool) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET admin = ?2 WHERE id = ?1",
            params![user_id, admin],
        )?;
        Ok(())
    }

    /// Administrators assigned from the app.
    pub fn admin_names(&self) -> Result<Vec<String>, StorageError> {
        let conn = self.conn();
        let mut st = conn.prepare("SELECT username FROM users WHERE admin = 1")?;
        let rows = st.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn is_disabled(&self, user_id: i64) -> Result<bool, StorageError> {
        Ok(self.conn().query_row(
            "SELECT disabled FROM users WHERE id = ?1",
            params![user_id],
            |r| r.get(0),
        )?)
    }

    /// Closes or opens signing in; closing ends all sessions.
    pub fn set_disabled(&self, user_id: i64, disabled: bool) -> Result<(), StorageError> {
        self.conn().execute(
            "UPDATE users SET disabled = ?2 WHERE id = ?1",
            params![user_id, disabled],
        )?;
        if disabled {
            self.delete_other_sessions(user_id, "")?;
        }
        Ok(())
    }

    /// Name of the first registered user.
    pub fn first_username(&self) -> Result<Option<String>, StorageError> {
        Ok(self
            .conn()
            .query_row("SELECT username FROM users ORDER BY id LIMIT 1", [], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Numbers of users, messages and bytes in files.
    pub fn totals(&self) -> Result<(u32, u64, u64), StorageError> {
        Ok(self.conn().query_row(
            "SELECT (SELECT COUNT(*) FROM users),
                    (SELECT COUNT(*) FROM room_events WHERE kind = 'message'),
                    (SELECT COALESCE(SUM(size), 0) FROM files)",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get::<_, i64>(1)?.unsigned_abs(),
                    r.get::<_, i64>(2)?.unsigned_abs(),
                ))
            },
        )?)
    }
}

// --- recovery phrase and copy of account data (spec 09 §9.1, §9.2) -------------

impl Storage {
    /// Hash of the phrase secret and the key copy under the phrase key, if the phrase is enabled.
    pub fn recovery(&self, user_id: i64) -> Result<Option<(String, KeyBackup)>, StorageError> {
        let row: Option<(Option<String>, Option<String>)> = self
            .conn()
            .query_row(
                "SELECT recovery_hash, recovery_backup FROM users WHERE id = ?1",
                params![user_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            Some((Some(hash), Some(backup))) => Ok(Some((hash, serde_json::from_str(&backup)?))),
            _ => Ok(None),
        }
    }

    /// Enables or replaces (`Some`) or disables (`None`) the phrase.
    pub fn set_recovery(
        &self,
        user_id: i64,
        recovery: Option<(&str, &KeyBackup)>,
    ) -> Result<(), StorageError> {
        let (hash, backup) = match recovery {
            Some((h, b)) => (Some(h.to_owned()), Some(serde_json::to_string(b)?)),
            None => (None, None),
        };
        self.conn().execute(
            "UPDATE users SET recovery_hash = ?2, recovery_backup = ?3 WHERE id = ?1",
            params![user_id, hash, backup],
        )?;
        Ok(())
    }

    pub fn account_backup(&self, user_id: i64) -> Result<Option<AccountBackup>, StorageError> {
        Ok(self
            .conn()
            .query_row(
                "SELECT version, data FROM account_backups WHERE user_id = ?1",
                params![user_id],
                |r| {
                    Ok(AccountBackup {
                        version: r.get(0)?,
                        data: r.get(1)?,
                    })
                },
            )
            .optional()?)
    }

    /// Writes the backup only if its version is above the stored one. `false`: the version is
    /// outdated.
    pub fn put_account_backup(
        &self,
        user_id: i64,
        backup: &AccountBackup,
    ) -> Result<bool, StorageError> {
        Ok(self.conn().execute(
            "INSERT INTO account_backups (user_id, version, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(user_id) DO UPDATE SET version = excluded.version, data = excluded.data
             WHERE excluded.version > account_backups.version",
            params![user_id, backup.version, backup.data],
        )? > 0)
    }
}
