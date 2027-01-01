//! One's own account: profile and preferences (spec 03 §3.2).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::user::SignedProfile;

/// Largest `prefs`, bytes of JSON.
pub const PREFS_MAX_BYTES: usize = 256 * 1024;

/// Response of `GET /api/v0/me`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeResponse {
    pub user: String,
    pub profile: SignedProfile,
    /// Preferences synchronized between devices. The server does not interpret them.
    pub prefs: Value,
    /// Whether a recovery phrase is set (spec 09 §9.1).
    #[serde(default)]
    pub recovery: bool,
    /// Backup server (spec 09 §9.3), if there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_server: Option<BackupServerInfo>,
    /// The home server picks the backup one (spec 09 §9.3.1).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub backup_auto: bool,
    /// Administrator of this server: may use `/admin/…`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub admin: bool,
    /// Who gets reports about errors and suggestions from the app (spec 03 §3.2.1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reports_to: Option<String>,
}

/// `GET /admin/stats`: how the server is doing. Sizes are in bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerStats {
    /// Seconds since the last start.
    pub uptime: u64,
    /// CPU load, 0–100 %.
    pub cpu: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    /// Memory used by the server itself.
    pub mem_app: u64,
    pub disk_free: u64,
    pub disk_total: u64,
    /// Files of users.
    pub uploads: u64,
    pub online: u32,
    pub in_calls: u32,
    pub users: u32,
    pub messages: u64,
}

/// Backup server and when the mirror last reached it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupServerInfo {
    pub server: String,
    pub synced_at: Option<i64>,
}

/// `PUT /account/backup_server`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetBackupServerRequest {
    pub server: Option<String>,
    /// Let the server pick one (`server` is `null` then).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
}

/// Largest account data copy (`data`, base64url) in bytes.
pub const ACCOUNT_BACKUP_MAX_BYTES: usize = 1024 * 1024;

/// Copy of account data encrypted on the device (spec 09 §9.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountBackup {
    /// Grows with every write; a write with a version not above the current one is rejected.
    pub version: i64,
    /// base64url of the ciphertext.
    pub data: String,
}

/// `POST /account/delete` (spec 09 §9.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteAccountRequest {
    pub auth_secret: String,
    /// Erase all messages and files of the person for everyone too.
    #[serde(default)]
    pub erase_messages: bool,
}
