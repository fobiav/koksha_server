//! Federation: signing server-to-server requests and their bodies (spec 04, 02 §2.2–2.3).
//!
//! The same code signs outgoing requests and checks incoming ones, so the string to sign is built
//! only here.

use std::collections::BTreeMap;

use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::call::{CallState, LivekitGrant};
use crate::discovery::{Offers, RegistrationMode};
use crate::encoding::{b64_decode_exact, b64_encode};
use crate::error::ApiError;
use crate::room::{PatchRoomRequest, Role, RoomEvent, RoomState};
use crate::signing::SignatureError;

/// Prefix of federation paths.
pub const PREFIX: &str = "/federation/v0";

/// Headers of a signed request (lowercase, as HTTP/2 delivers them).
pub const HEADER_ORIGIN: &str = "koksha-origin";
pub const HEADER_DESTINATION: &str = "koksha-destination";
pub const HEADER_DATE: &str = "koksha-date";
pub const HEADER_KEY: &str = "koksha-key";
pub const HEADER_SIGNATURE: &str = "koksha-signature";

/// How far the time in `Koksha-Date` may be from the recipient's clock.
pub const MAX_CLOCK_SKEW_MS: i64 = 5 * 60 * 1000;
/// How long signatures are remembered to reject replays.
pub const REPLAY_WINDOW_MS: i64 = 10 * 60 * 1000;

/// What is signed in a federation request (spec 04 §4.1).
#[derive(Debug, Clone, Copy)]
pub struct RequestToSign<'a> {
    pub method: &'a str,
    /// Path with parameters, as in the request line: `/federation/v0/…?q=…`.
    pub path_and_query: &'a str,
    pub origin: &'a str,
    pub destination: &'a str,
    pub date: i64,
    pub body: &'a [u8],
}

impl RequestToSign<'_> {
    /// The string to sign: fields joined by `\n`, the body as base64url(SHA-256).
    pub fn payload(&self) -> Vec<u8> {
        let body_hash = b64_encode(&Sha256::digest(self.body));
        format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            self.method.to_ascii_uppercase(),
            self.path_and_query,
            self.origin.to_ascii_lowercase(),
            self.destination.to_ascii_lowercase(),
            self.date,
            body_hash
        )
        .into_bytes()
    }

    /// Signature (base64url) with the sending server's key.
    pub fn sign(&self, key: &SigningKey) -> String {
        b64_encode(&key.sign(&self.payload()).to_bytes())
    }

    pub fn verify(&self, signature: &str, key: &VerifyingKey) -> Result<(), SignatureError> {
        let sig = Signature::from_bytes(&b64_decode_exact::<64>(signature)?);
        key.verify(&self.payload(), &sig)
            .map_err(|_| SignatureError::Invalid)
    }
}

/// One server key in `GET /federation/v0/keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerKey {
    /// `ed25519:…`.
    pub key: String,
    pub valid_from: i64,
    /// `None`: the key is valid.
    pub valid_until: Option<i64>,
}

/// `GET /federation/v0/keys`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerKeys {
    pub domain: String,
    pub keys: Vec<ServerKey>,
}

impl ServerKeys {
    /// Whether `key` is valid at `now`.
    pub fn is_valid(&self, key: &str, now: i64) -> bool {
        self.keys.iter().any(|k| {
            k.key == key
                && k.valid_from <= now + MAX_CLOCK_SKEW_MS
                && k.valid_until.is_none_or(|u| now < u)
        })
    }
}

/// A server in the `GET /federation/v0/peers` list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub domain: String,
    pub registration: RegistrationMode,
    /// Number of users, if the server tells it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub users: Option<u64>,
    pub seen_at: i64,
}

/// `GET /federation/v0/peers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeersResponse {
    pub peers: Vec<Peer>,
    /// In the answer to a greeting: what the server does for the one that greeted it. A trusted
    /// server gets more than `.well-known` promises to everyone (spec 04 §4.8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offers: Option<Offers>,
}

/// Messages from one sender to devices of the receiving server's users.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FedToDevice {
    pub sender: String,
    pub sender_device: String,
    /// Address → device (or `*`) → content.
    pub messages: BTreeMap<String, BTreeMap<String, Value>>,
}

/// `PUT /federation/v0/send/{txn_id}` (spec 04 §4.2).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Transaction {
    /// Room and contact events.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Value>,
    /// Not repeated: typing, presence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ephemeral: Vec<Value>,
    /// To-device messages (Olm).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to_device: Vec<FedToDevice>,
}

impl Transaction {
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.ephemeral.is_empty() && self.to_device.is_empty()
    }
}

/// A federation event in `Transaction::events` (spec 04 §4.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FedEvent {
    /// A contact request from `from` (sending server) to `to` (recipient).
    ContactRequest {
        id: String,
        from: String,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
        /// Personal invite code of `to` (spec 03 §3.2).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// `from` accepted the request of `to` (or added them with a counter-request).
    ContactAccept { from: String, to: String },
    /// `from` declined the request of `to` or withdrew their own.
    ContactDecline { from: String, to: String },
    /// A room event accepted by the sending server (`seq` is that of its copy).
    Room { event: RoomEvent },
    /// `user` read the room up to `event_id`.
    Read {
        room_id: String,
        user: String,
        event_id: String,
    },
    /// New state of a call in the room (sent by the call's server, spec 07 §7.7). `call: null`
    /// means it ended.
    Call {
        room_id: String,
        call: Option<CallState>,
    },
    /// A member declined the call.
    CallDeclined {
        room_id: String,
        call_id: String,
        user: String,
    },
    /// The room is deleted completely: a group by its owner, a direct chat by either side.
    RoomDeleted { room_id: String, by: String },
    /// An account of the sending server is deleted (spec 09 §9.5); `erase`: with all its messages.
    Deleted {
        user: String,
        #[serde(default)]
        erase: bool,
    },
    /// A person has moved (spec 09 §9.4).
    Moved {
        record: crate::migration::MoveRecord,
    },
}

/// An ephemeral event of a transaction (`Transaction::ephemeral`): not repeated and not stored
/// (spec 04 §4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum FedEphemeral {
    /// `user` (of the sending server) is typing in the room.
    Typing {
        room_id: String,
        user: String,
        on: bool,
    },
    /// How users `to` (of the receiving server) now see `presence.user` (of the sending server).
    /// The sender has already computed the visibility.
    Presence {
        presence: crate::presence::Presence,
        to: Vec<String>,
    },
    /// `user` (of the sending server) changed their profile; `to` are people on the receiving
    /// server who know them.
    Profile { user: String, to: Vec<String> },
}

/// `POST /federation/v0/presence`: how `viewer` (of the sending server) sees `users` (of the
/// receiving server).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedPresenceQuery {
    pub viewer: String,
    pub users: Vec<String>,
}

/// A call action that a user of another server asks the call's server (the one in `room_id`) to
/// perform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallAction {
    Join,
    Leave,
    Ping,
    Decline,
    /// An administrator mutes or unmutes a participant.
    Mute,
    /// How much of the channel the stream of the device takes.
    Stream,
}

impl CallAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Join => "join",
            Self::Leave => "leave",
            Self::Ping => "ping",
            Self::Decline => "decline",
            Self::Mute => "mute",
            Self::Stream => "stream",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            Self::Join,
            Self::Leave,
            Self::Ping,
            Self::Decline,
            Self::Mute,
            Self::Stream,
        ]
        .into_iter()
        .find(|a| a.as_str() == s)
    }
}

/// `POST /federation/v0/rooms/{room_id}/call/{action}` (spec 07 §7.7).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedCallRequest {
    /// User of the sending server.
    pub actor: String,
    pub device_id: String,
    /// For `decline`: which call is declined.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// For `mute`: whom, and whether to mute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mute: Option<crate::call::MuteCallRequest>,
    /// For `stream`: how much of the channel it would take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<crate::call::StreamLoad>,
}

/// Answer of the call's server: the call state and, for `join`, access to LiveKit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedCallResponse {
    pub call: Option<CallState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub livekit: Option<LivekitGrant>,
    /// For `stream`: how much of the channel it may take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<crate::call::StreamLoad>,
}

impl FedEvent {
    /// Result key in `TransactionResponse::results`.
    pub fn result_key(&self, index: usize) -> String {
        match self {
            Self::Room { event } => event.event_id.clone(),
            _ => format!("#{index}"),
        }
    }
}

/// `PUT /federation/v0/dm`: create a copy of a direct chat at the recipient (spec 04 §4.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedDmRequest {
    pub room_id: String,
    /// Who creates it (sending server).
    pub creator: String,
    /// With whom (recipient).
    pub peer: String,
}

/// Answer: the room to talk in. If the chat already exists, its `room_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedDmResponse {
    pub room_id: String,
}

/// `PUT /federation/v0/rooms/{room_id}/invite`: the server owning a group adds a user of the
/// recipient (spec 04 §4.5). The recipient checks its own `can_chat` (inviter → invited) and
/// creates a copy of the room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedInvite {
    pub inviter: String,
    pub invitee: String,
    /// Room state before joining.
    pub state: RoomState,
}

/// `POST /federation/v0/spaces/join`: a user of the sending server joins a space by an invite. The
/// owner checks the code and invites them to the space and its open channels (`FedInvite`); the
/// user's server accepts these invites without `can_chat`, as it asked for them itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedSpaceJoin {
    pub user: String,
    pub space: String,
    pub code: String,
}

/// An action of a group member performed by the owning server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum RoomOp {
    /// Send an event (like `PUT /rooms/{id}/send`).
    Send {
        #[serde(rename = "type")]
        kind: String,
        content: Value,
    },
    /// Add a member.
    Invite { user: String },
    /// Remove a member or (own address) leave.
    Remove { user: String },
    /// Assign a role.
    SetRole { user: String, role: Role },
    /// Give or take away the right to invite.
    InviteRight { user: String, on: bool },
    /// Give or take away the right to create channels.
    ChannelsRight { user: String, on: bool },
    /// Propose adding a person.
    Propose { user: String },
    /// Answer a proposal (administrators).
    AnswerProposal { user: String, accept: bool },
    /// Who sees a channel.
    Access {
        private: bool,
        #[serde(default)]
        members: Vec<String>,
    },
    /// Delete the room completely.
    Delete,
    /// Name and avatar.
    Patch(PatchRoomRequest),
    /// Create a channel in a space (`room_id` is the space).
    CreateChannel {
        name: String,
        #[serde(default)]
        voice: bool,
        #[serde(default)]
        private: bool,
        #[serde(default)]
        members: Vec<String>,
    },
    /// Invite code of a space; `renew` issues a new one (the old one stops working).
    InviteCode {
        #[serde(default)]
        renew: bool,
    },
}

/// `PUT /federation/v0/rooms/{room_id}/op/{txn_id}`: an action of `actor` (sending server). A
/// repeat with the same `txn_id` gets the same answer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FedRoomOp {
    pub actor: String,
    #[serde(flatten)]
    pub op: RoomOp,
}

/// Answer to an action: the event id, if one appeared.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedRoomOpResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// The new room (`CreateChannel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub room_id: Option<String>,
    /// Invite code (`InviteCode`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

/// Result for one event of a transaction: `"ok"` or an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EventResult {
    Ok(String),
    Err(ApiError),
}

impl EventResult {
    pub fn ok() -> Self {
        Self::Ok("ok".into())
    }
}

/// Answer to a transaction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransactionResponse {
    /// Event id → result.
    #[serde(default)]
    pub results: BTreeMap<String, EventResult>,
}

/// `POST /federation/v0/keys/claim`: like the client one, plus who asks (people who blocked them do
/// not give keys).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FedKeysClaimRequest {
    pub requester: String,
    pub devices: BTreeMap<String, Vec<String>>,
}

/// `GET /federation/v0/users/search?q=&requester=`: found profiles (only those who allowed search
/// from other servers).
pub use crate::contacts::UserSearchResponse as FedUserSearchResponse;

#[cfg(test)]
mod tests {
    use super::*;

    fn req(body: &[u8]) -> RequestToSign<'_> {
        RequestToSign {
            method: "put",
            path_and_query: "/federation/v0/send/1",
            origin: "A.ru",
            destination: "b.org",
            date: 1766116800000,
            body,
        }
    }

    #[test]
    fn payload_shape() {
        let p = String::from_utf8(req(b"").payload()).expect("utf8");
        let lines: Vec<&str> = p.split('\n').collect();
        assert_eq!(lines[0], "PUT");
        assert_eq!(lines[2], "a.ru");
        assert_eq!(lines[4], "1766116800000");
        // SHA-256 of an empty string.
        assert_eq!(lines[5], "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU");
    }

    #[test]
    fn sign_and_verify() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let sig = req(b"{}").sign(&key);
        assert!(req(b"{}").verify(&sig, &key.verifying_key()).is_ok());
        assert!(req(b"{ }").verify(&sig, &key.verifying_key()).is_err());
    }

    #[test]
    fn key_validity() {
        let keys = ServerKeys {
            domain: "a.ru".into(),
            keys: vec![
                ServerKey {
                    key: "new".into(),
                    valid_from: 100,
                    valid_until: None,
                },
                ServerKey {
                    key: "old".into(),
                    valid_from: 0,
                    valid_until: Some(100),
                },
            ],
        };
        assert!(keys.is_valid("new", 200));
        assert!(keys.is_valid("old", 50));
        assert!(!keys.is_valid("old", 150));
        assert!(!keys.is_valid("other", 150));
    }

    #[test]
    fn typing_and_call_action_json() {
        let t = FedEphemeral::Typing {
            room_id: "!r@a.ru".into(),
            user: "alice@a.ru".into(),
            on: true,
        };
        assert_eq!(
            serde_json::to_value(&t).expect("json"),
            serde_json::json!({"t": "typing", "room_id": "!r@a.ru", "user": "alice@a.ru", "on": true})
        );
        for a in [
            CallAction::Join,
            CallAction::Leave,
            CallAction::Ping,
            CallAction::Decline,
            CallAction::Mute,
            CallAction::Stream,
        ] {
            assert_eq!(CallAction::parse(a.as_str()), Some(a));
        }
        assert_eq!(CallAction::parse("hangup"), None);
    }

    #[test]
    fn room_op_json() {
        let op = FedRoomOp {
            actor: "bob@b.org".into(),
            op: RoomOp::Send {
                kind: "message".into(),
                content: serde_json::json!({"x": 1}),
            },
        };
        let v = serde_json::to_value(&op).expect("json");
        assert_eq!(v["op"], "send");
        assert_eq!(v["type"], "message");
        assert_eq!(serde_json::from_value::<FedRoomOp>(v).expect("back"), op);
    }

    #[test]
    fn event_result_json() {
        let r: TransactionResponse = serde_json::from_str(
            r#"{"results":{"$1":"ok","$2":{"code":"forbidden","message":"x"}}}"#,
        )
        .expect("json");
        assert_eq!(r.results["$1"], EventResult::ok());
        assert!(matches!(r.results["$2"], EventResult::Err(_)));
    }
}
