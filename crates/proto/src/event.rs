//! Event stream of a user (spec 03 §3.7).
//!
//! Everything the server sends to a client over WebSocket and in `/sync` is a variant of the single
//! enum [`Event`]. A new kind of message is added only here.

use serde::{Deserialize, Serialize};

use crate::call::CallState;
use crate::room::{RoomEvent, RoomSummary};

/// A stream message. Told apart by the JSON field `t`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum Event {
    /// A new room event (or one changed by redaction).
    Event { event: RoomEvent },
    /// A room appeared or changed (name, members, role).
    Room { room: RoomSummary },
    /// The user is no longer a member of the room: remove it from the list.
    RoomRemoved {
        room_id: String,
        /// Who deleted the room completely; absent if left or removed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    /// The "read up to" mark.
    Read {
        room_id: String,
        user: String,
        seq: i64,
    },
    /// Typing. Not stored and not repeated.
    Typing {
        room_id: String,
        user: String,
        on: bool,
    },
    /// How a person looks now: online, status, last seen (spec 03 §3.8). Not stored and not
    /// repeated: a client asks `POST /presence` when it connects.
    Presence { presence: crate::presence::Presence },
    /// A person changed their profile (name, avatar…): reload `GET /users/{address}`.
    Profile { user: String },
    /// Contacts or requests changed: reload `GET /contacts`.
    Contacts,
    /// Preferences changed (on another device): reload `GET /me`.
    Prefs,
    /// A to-device message (Olm). `device_id` is the recipient or `*`; other devices skip it.
    ToDevice {
        sender: String,
        sender_device: String,
        device_id: String,
        content: serde_json::Value,
    },
    /// The device is running out of one-time keys: upload more.
    KeysLow { device_id: String, count: u32 },
    /// A call in the room started or changed; `call: null` means it ended (spec 07).
    Call {
        room_id: String,
        call: Option<CallState>,
    },
    /// A room member declined the call.
    CallDeclined {
        room_id: String,
        call_id: String,
        user: String,
    },
    /// A person moved to a new address (spec 09 §9.4): contacts are already updated.
    Moved { from: String, to: String },
    /// An account is deleted (spec 09 §9.5), possibly one's own; `erased`: with all its messages.
    Deleted {
        user: String,
        #[serde(default)]
        erased: bool,
    },
    /// A service announcement of the server (for example, "restarting soon").
    ServerNotice { text: String },
}

/// A stream message with a position. Stored messages have `pos`, instant ones (`typing`) do not.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<i64>,
    #[serde(flatten)]
    pub event: Event,
}

/// Response of `GET /sync?since=`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncResponse {
    pub items: Vec<StreamItem>,
    /// Position to continue from.
    pub pos: i64,
    /// There is more: ask again with `pos`.
    pub more: bool,
}

/// Messages of a client over WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ClientMessage {
    /// The first message: the token and the position to resend missed items from.
    Auth {
        token: String,
        #[serde(default)]
        since: i64,
        /// Connected only to receive, see [`ClientMessage::Presence`].
        #[serde(default)]
        away: bool,
        /// The device is a phone, see [`crate::presence::Presence::phone`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        phone: bool,
    },
    Typing {
        room_id: String,
        on: bool,
    },
    Ping,
    /// Whether this device has been inactive for long (`idle: true` — "asleep").
    /// `away`: the app is closed and the stream only receives, the person is not online.
    Presence {
        idle: bool,
        #[serde(default)]
        away: bool,
    },
}

/// The server's answer to `ping`, outside of the stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ServerControl {
    Pong,
    /// Signed in over WebSocket; stream messages follow.
    Ready {
        pos: i64,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_item_is_flat_and_tagged() {
        let item = StreamItem {
            pos: Some(5),
            event: Event::Read {
                room_id: "!r@a".into(),
                user: "u@a".into(),
                seq: 3,
            },
        };
        let json = serde_json::to_value(&item).expect("serialize");
        assert_eq!(json["t"], "read");
        assert_eq!(json["pos"], 5);
        assert_eq!(json["seq"], 3);
        let back: StreamItem = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, item);

        let typing = StreamItem {
            pos: None,
            event: Event::Contacts,
        };
        assert_eq!(
            serde_json::to_string(&typing).expect("json"),
            r#"{"t":"contacts"}"#
        );
    }
}
