//! Server discovery: `/.well-known/koksha` (spec 02 §2.1).

use serde::{Deserialize, Serialize};

/// Who can register.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistrationMode {
    Open,
    Invite,
    Closed,
}

/// What the server is ready to do for other servers (its owner decides).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offers {
    /// Keeps copies of accounts from other servers (spec 09 §9.3). A server on a home PC does not
    /// offer it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub mirrors: bool,
    /// Fetches Telegram sticker packs (spec 03 §3.4.3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub telegram: bool,
    /// Shares its catalogue of extensions (spec 03 §3.13).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extensions: bool,
}

/// Response of `GET /.well-known/koksha`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WellKnown {
    /// API address (client and federation).
    pub api: String,
    /// Domain in user addresses.
    pub domain: String,
    /// Server key, `ed25519:…`.
    pub server_key: String,
    pub software: String,
    pub version: String,
    pub protocol: u32,
    pub registration: RegistrationMode,
    /// What the server does for other servers.
    #[serde(default)]
    pub offers: Offers,
}
