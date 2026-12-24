//! Server administration panel (spec 03 §3.12): settings, users, known servers. All requests are
//! for administrators only.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::discovery::RegistrationMode;

/// How a setting is shown and edited.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    Text,
    Number,
    /// `on` or `off`.
    Switch,
    /// One of `choices`.
    Choice,
    /// The value is not returned, only whether it is set.
    Secret,
    /// Comma-separated values.
    List,
}

/// A server setting that can be changed from the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSetting {
    /// Name of the environment variable, `KOKSHA_…`.
    pub key: String,
    /// Explanation in English; the app translates the settings it knows.
    pub help: String,
    pub kind: SettingKind,
    /// Current value; empty for a secret.
    pub value: String,
    /// Whether a non-empty value is set (for a secret).
    pub set: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

/// `GET /admin/settings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSettings {
    pub settings: Vec<ServerSetting>,
}

/// `PUT /admin/settings`: new values; `null` restores the one from the installation. The server
/// restarts to apply them (connections drop for a second or two).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetServerSettings {
    pub values: BTreeMap<String, Option<String>>,
}

/// A user of the server as its administrator sees them. Administrators do not see conversations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerUser {
    pub username: String,
    pub display_name: String,
    /// When registered, ms.
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
    /// Bytes uploaded.
    pub files: u64,
    pub admin: bool,
    /// Sign-in is closed.
    pub disabled: bool,
    /// May create one-time invites.
    #[serde(default)]
    pub can_invite: bool,
}

/// `GET /admin/users`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerUsers {
    pub users: Vec<ServerUser>,
}

/// `PUT /admin/users/{name}`; an empty field changes nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetServerUser {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub can_invite: Option<bool>,
}

/// A known server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownServer {
    pub domain: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<RegistrationMode>,
    /// Last successful exchange, ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<i64>,
    /// Not answering since, ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down_since: Option<i64>,
    /// Keeps copies of accounts from other servers.
    pub mirrors: bool,
    /// Fetches Telegram stickers for other servers.
    pub telegram: bool,
    /// Listed in `KOKSHA_TRUSTED`.
    #[serde(default)]
    pub trusted: bool,
}

/// `GET /admin/servers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownServers {
    pub servers: Vec<KnownServer>,
    /// How many accounts from other servers keep a copy here.
    pub mirrors_here: u32,
    /// How many own users have a backup server.
    pub backed_up: u32,
}

/// `POST /admin/servers`: get to know a server by its domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddServerRequest {
    pub domain: String,
}
