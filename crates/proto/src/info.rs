//! Public information about the server: `GET /api/info`.

use serde::{Deserialize, Serialize};

/// Response of `GET /api/info`, available without authorization. By it a client knows that a Koksha
/// server works at the address and whether it is compatible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Server name set by its owner.
    pub name: String,
    /// Name of the server software, always [`crate::SOFTWARE_NAME`].
    pub software: String,
    /// Version of the server software (semver).
    pub version: String,
    /// Protocol version, see [`crate::PROTOCOL_VERSION`].
    pub protocol: u32,
    /// Whether new users can register.
    pub registration_open: bool,
    /// Whether calls work (LiveKit is configured, spec 07).
    #[serde(default)]
    pub calls: bool,
    /// This server is a relay for servers on PCs (spec 10 §10.4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<crate::relay::RelayInfo>,
    /// Largest uploaded file, bytes (0: an old server that does not tell).
    #[serde(default)]
    pub file_max: u64,
    /// STUN servers `host:port` for P2P file transfer (spec 03 §3.11).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stun: Vec<String>,
    /// Can fetch Telegram sticker packs.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub telegram: bool,
    /// Has a catalogue of extensions (spec 03 §3.13).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub extensions: bool,
}
