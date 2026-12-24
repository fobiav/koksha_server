//! Rooms and their events (spec 03 §3.3, §3.4).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Largest event in bytes of JSON (`content` together with the type).
pub const EVENT_MAX_BYTES: usize = 64 * 1024;
/// Longest room name (characters).
pub const ROOM_NAME_MAX_CHARS: usize = 64;
/// Largest number of members that can be given when creating a group.
pub const CREATE_MEMBERS_MAX: usize = 200;

/// Kind of a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomKind {
    /// Direct chat of two people.
    Dm,
    /// Group.
    Group,
    /// Saved messages: a room with oneself.
    Saved,
    /// Space with channels (like a Discord server, spec 03 §3.9): members and roles, no messages.
    Space,
    /// Channel of a space: members and roles come from the space, a private one has its own list.
    Channel,
}

impl RoomKind {
    /// A room with an owner (the server in `room_id`): a group, a space, a channel.
    pub fn is_shared(self) -> bool {
        matches!(self, Self::Group | Self::Space | Self::Channel)
    }
}

/// How many channels a space can have.
pub const CHANNELS_MAX: usize = 100;

/// Channel of a space (spec 03 §3.9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelInfo {
    /// `room_id` of the space the channel belongs to.
    pub parent: String,
    /// Voice channel: the interface goes straight to the call, the text is its chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub voice: bool,
    /// Private: only the listed members (and administrators of the space).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    /// Order in the channel list.
    #[serde(default)]
    pub position: i32,
}

/// Invite to a space: `GET|POST /spaces/{space}/invite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpaceInvite {
    pub space: String,
    pub code: String,
}

/// `POST /spaces/join`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinSpaceRequest {
    pub space: String,
    pub code: String,
}

/// Role of a member.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Member,
    Admin,
    Owner,
}

/// Membership in a room.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Membership {
    Invite,
    Join,
    Leave,
    Kick,
}

/// Event types of version 0.
pub mod event_type {
    pub const MESSAGE: &str = "message";
    pub const EDIT: &str = "edit";
    pub const REDACT: &str = "redact";
    pub const REACTION: &str = "reaction";
    /// Pin or unpin a message: `{target, on}` (spec 03 §3.4.4).
    pub const PIN: &str = "pin";
    pub const MEMBER: &str = "member";
    pub const ROOM_NAME: &str = "room.name";
    pub const ROOM_AVATAR: &str = "room.avatar";
    pub const ENCRYPTION: &str = "encryption";
    /// Channel properties: `{parent, voice, private, position}` (spec 03 §3.9).
    pub const CHANNEL: &str = "channel";
    /// Outcome of a call (spec 07 §7.9), see [`super::CallLog`]. Added by the call's server.
    pub const CALL_LOG: &str = "call.log";
    /// Proposal to add a person (spec 03 §3.9), see [`super::ProposalContent`].
    pub const PROPOSAL: &str = "proposal";
}

/// Content of `call.log`: a call in a direct chat or a group has ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallLog {
    pub call_id: String,
    /// Who called.
    pub by: String,
    pub started_at: i64,
    /// How long two or more people talked, ms; 0 — nobody answered.
    pub duration: i64,
    /// Who was in the call.
    pub users: Vec<String>,
}

impl CallLog {
    /// Nobody except the caller joined.
    pub fn missed(&self) -> bool {
        self.users.iter().all(|u| *u == self.by)
    }
}

/// Content of `proposal`: `sender` proposes adding `user`; `open: false` — an administrator
/// answered (`accepted`) or the proposer changed their mind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalContent {
    pub user: String,
    pub open: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accepted: bool,
}

/// A proposal to add a person that waits for an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proposal {
    pub user: String,
    /// Who proposed.
    pub by: String,
    pub at: i64,
}

/// `GET /rooms/{room_id}/proposals`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalsResponse {
    pub proposals: Vec<Proposal>,
}

/// `POST /rooms/{room_id}/proposals/{address}`: an administrator's answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnswerProposalRequest {
    pub accept: bool,
}

/// `PUT /rooms/{room_id}/access`: who sees a channel. `members` are those in a private channel
/// (administrators of the space are in it anyway).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelAccessRequest {
    pub private: bool,
    #[serde(default)]
    pub members: Vec<String>,
}

/// `PUT /rooms/{room_id}/members/{address}/invite_right` and `/channels_right`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRightRequest {
    pub on: bool,
}

/// Whose conversation is deleted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeleteScope {
    /// Only for me (direct chat): the other side still sees everything.
    #[default]
    Me,
    /// The room is deleted completely.
    All,
}

/// `POST /rooms/{room_id}/delete`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeleteRoomRequest {
    #[serde(default)]
    pub scope: DeleteScope,
    /// Confirmation by password, needed to delete for everyone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_secret: Option<String>,
}

/// Who read a message and when: `GET /rooms/{room_id}/events/{event_id}/readers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reader {
    pub user: String,
    /// `None`: read long ago, the time is not kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadersResponse {
    pub readers: Vec<Reader>,
}

/// Longest lifetime of a disappearing message, s: 23:59:59.
pub const DISAPPEAR_MAX_SECS: u32 = 86_399;

/// Lifetime of a disappearing message (spec 03 §3.4.2): the open field `ttl` (seconds) next to the
/// ciphertext. The message disappears `ttl` after the other side opened it; any member may erase
/// it.
pub fn disappearing_ttl(content: &Value) -> Option<u32> {
    content
        .get("ttl")
        .and_then(Value::as_u64)
        .and_then(|t| u32::try_from(t).ok())
        .filter(|t| (1..=DISAPPEAR_MAX_SECS).contains(t))
}

/// A message can be scheduled at most a year ahead.
pub const SCHEDULE_MAX_MS: i64 = 366 * 24 * 3600 * 1000;
/// How many scheduled messages one person can have waiting.
pub const SCHEDULED_MAX: usize = 100;

/// `PUT /rooms/{room_id}/schedule/{txn_id}`: the event goes to the room at `send_at` (ms).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduleRequest {
    #[serde(rename = "type")]
    pub kind: String,
    pub content: Value,
    pub send_at: i64,
}

/// A scheduled message (visible only to its author).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledMessage {
    pub id: String,
    pub room_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub content: Value,
    pub send_at: i64,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScheduledList {
    pub scheduled: Vec<ScheduledMessage>,
}

/// Response of `POST /rooms/{room_id}/events/{event_id}/viewed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewedResponse {
    /// When the message disappears, ms.
    pub expires_at: i64,
}

/// A room event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomEvent {
    pub event_id: String,
    pub room_id: String,
    pub sender: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub content: Value,
    pub origin_ts: i64,
    pub seq: i64,
    /// The event is redacted (`redact`): its content is erased.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub redacted: bool,
}

/// A room member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomMember {
    pub user: String,
    pub role: Role,
    pub membership: Membership,
    /// May invite to the space without being an administrator.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_invite: bool,
    /// May create channels in the space without being an administrator.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_create_channels: bool,
}

/// Room state (`GET /rooms/{room_id}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomState {
    pub room_id: String,
    pub kind: RoomKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    pub members: Vec<RoomMember>,
    pub created_at: i64,
    /// For a channel: the space it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<ChannelInfo>,
}

/// A room in the list (`GET /rooms`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomSummary {
    pub room_id: String,
    pub kind: RoomKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// The other side of a direct chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    pub my_role: Role,
    pub member_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<RoomEvent>,
    /// `seq` read up to.
    pub read_seq: i64,
    /// Unread messages from others.
    pub unread: u32,
    /// The largest public read mark of other members: messages up to it were read by someone (check
    /// marks). Hidden marks (spec 03 §3.8) are not counted.
    #[serde(default)]
    pub others_read_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<ChannelInfo>,
    /// I may invite (administrator or a separate right).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_invite: bool,
    /// I may create channels in the space (administrator or a separate right).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_create_channels: bool,
    /// How many proposals to add a person wait for an answer (visible to administrators).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub proposals: u32,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// Public read mark of a member: response of `GET /rooms/{room_id}/receipts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub user: String,
    pub seq: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptsResponse {
    pub receipts: Vec<Receipt>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomsResponse {
    pub rooms: Vec<RoomSummary>,
}

/// `POST /rooms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateRoomRequest {
    pub kind: RoomKind,
    /// For a direct chat, exactly one address; for a group, whom to add at once.
    #[serde(default)]
    pub members: Vec<String>,
    /// Name of a group, space or channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// For a channel: the space, whether it is voice, whether it is private (then `members` are
    /// those in it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub voice: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
}

/// `PATCH /rooms/{room_id}`: an absent field is not changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PatchRoomRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    /// Position of a channel in the list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<i32>,
}

/// `PUT /rooms/{room_id}/members/{address}/role`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetRoleRequest {
    pub role: Role,
}

/// `POST /rooms/{room_id}/read`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadRequest {
    pub event_id: String,
}

/// `PUT /rooms/{room_id}/send/{txn_id}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SendEventRequest {
    #[serde(rename = "type")]
    pub kind: String,
    pub content: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendEventResponse {
    pub event_id: String,
}

/// A page of history (`GET /rooms/{room_id}/events`), by descending `seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventsPage {
    pub events: Vec<RoomEvent>,
    /// The `before` cursor for the next (older) page; `null` — nothing further.
    pub next_before: Option<i64>,
}

/// How many messages can be pinned in one room.
pub const PINS_MAX: usize = 50;

/// `GET /rooms/{room_id}/pins`: pinned messages, recently pinned first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PinsResponse {
    pub events: Vec<RoomEvent>,
}

#[cfg(test)]
mod disappearing_tests {
    use super::*;

    #[test]
    fn ttl_bounds() {
        assert_eq!(disappearing_ttl(&serde_json::json!({"ttl": 10})), Some(10));
        assert_eq!(disappearing_ttl(&serde_json::json!({"ttl": 0})), None);
        assert_eq!(disappearing_ttl(&serde_json::json!({"ttl": 86_400})), None);
        assert_eq!(disappearing_ttl(&serde_json::json!({"ttl": "10"})), None);
        assert_eq!(disappearing_ttl(&serde_json::json!({})), None);
    }
}
