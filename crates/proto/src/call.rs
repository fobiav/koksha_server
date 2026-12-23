//! Calls (spec 07): call state and responses.

use serde::{Deserialize, Serialize};

/// A device in a call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallMember {
    pub user: String,
    pub device_id: String,
    /// When it joined, Unix ms.
    pub joined_at: i64,
    /// An administrator muted it: its client is silent and the others do not play it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
}

/// An ongoing call in a room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallState {
    pub call_id: String,
    pub room_id: String,
    pub started_by: String,
    pub started_at: i64,
    pub members: Vec<CallMember>,
}

/// Response of `GET /rooms/{room_id}/call` and `…/call/leave`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallResponse {
    pub call: Option<CallState>,
}

/// Where and with what to connect to LiveKit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivekitGrant {
    /// External LiveKit address (`wss://…`).
    pub url: String,
    /// LiveKit room name.
    pub room: String,
    /// JWT to join with.
    pub token: String,
}

/// Response of `POST /rooms/{room_id}/call/join`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinCallResponse {
    pub call: CallState,
    pub livekit: LivekitGrant,
}

/// Body of `POST /rooms/{room_id}/call/decline`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclineCallRequest {
    pub call_id: String,
}

/// Body of `POST /rooms/{room_id}/call/mute` (administrators).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MuteCallRequest {
    pub user: String,
    pub on: bool,
}

/// Content of a to-device message (Olm) with the call key (spec 07 §7.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallKeyContent {
    pub room_id: String,
    pub call_id: String,
    /// 32 bytes, base64url.
    pub key: String,
    /// Key number, 0–15 in a circle.
    pub index: u8,
}

/// Type of the to-device message with the call key.
pub const CALL_KEY_TYPE: &str = "call_key";

/// How often a device in a call sends `ping`, s.
pub const CALL_PING_SECS: u64 = 30;
/// How long without `ping` until a device is removed from the call, s.
pub const CALL_TIMEOUT_SECS: u64 = 90;
