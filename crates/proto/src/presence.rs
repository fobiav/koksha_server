//! Status and presence (spec 03 §3.8).
//!
//! The status is chosen by the person (`prefs.status`), being online is derived from open streams.
//! Whom to show it to is decided by the person's own server by `prefs.show_online` and
//! `prefs.show_online_allow`.

use serde::{Deserialize, Serialize};

/// How many addresses can be asked at once.
pub const PRESENCE_QUERY_MAX: usize = 200;

/// The status chosen by the person (`prefs.status`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Online,
    /// Busy.
    Busy,
    /// Do not disturb: notifications are not shown.
    Dnd,
    /// Invisible: offline for everyone, read receipts are hidden.
    Invisible,
}

impl Status {
    pub fn parse(s: &str) -> Option<Self> {
        [Self::Online, Self::Busy, Self::Dnd, Self::Invisible]
            .into_iter()
            .find(|v| v.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Busy => "busy",
            Self::Dnd => "dnd",
            Self::Invisible => "invisible",
        }
    }
}

/// Who sees online state and last seen time (`prefs.show_online`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShowOnline {
    /// Everyone who knows them (contacts and shared rooms).
    #[default]
    All,
    /// Only contacts (and those in `show_online_allow`).
    Contacts,
    /// Nobody except `show_online_allow`.
    None,
}

impl ShowOnline {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "all" => Some(Self::All),
            "contacts" => Some(Self::Contacts),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

/// Whether the person is here now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    /// There is an open stream and the person did something recently.
    Online,
    /// A stream is open, but all devices have been inactive for long ("asleep").
    Idle,
    /// No streams, or the person does not show themselves to this viewer.
    Offline,
}

/// How a viewer sees a person: the `presence` stream event and the response of `POST /presence`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Presence {
    pub user: String,
    pub activity: Activity,
    /// The chosen status; only when online (`online` or `idle`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// When last online, ms; only when offline and the time is not hidden.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<i64>,
    /// Online (`online`), and only from a phone.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub phone: bool,
}

impl Presence {
    /// Offline without a time: how those see it whom the person does not show themselves to.
    pub fn hidden(user: &str) -> Self {
        Self {
            user: user.to_owned(),
            activity: Activity::Offline,
            status: None,
            last_seen: None,
            phone: false,
        }
    }
}

/// `POST /api/v0/presence`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceQuery {
    pub users: Vec<String>,
}

/// Response of `POST /api/v0/presence` and `POST /federation/v0/presence`. Addresses that could not
/// be looked up (their server did not answer) are absent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresenceResponse {
    pub presence: Vec<Presence>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_has_no_time() {
        let v = serde_json::to_value(Presence::hidden("a@b")).expect("json");
        assert_eq!(v, serde_json::json!({"user": "a@b", "activity": "offline"}));
    }

    #[test]
    fn status_round_trip() {
        for s in ["online", "busy", "dnd", "invisible"] {
            assert_eq!(Status::parse(s).map(Status::as_str), Some(s));
        }
        assert_eq!(Status::parse("away"), None);
    }
}
