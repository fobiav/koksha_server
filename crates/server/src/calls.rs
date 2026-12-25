//! Call state (spec 07 §7.2). Kept in memory: a call lives while it has devices. A copy goes to
//! the database after every change (`save`), so a restarted server goes on with the same calls:
//! the participants stay connected to LiveKit meanwhile.
//!
//! This only tracks who is in a call. Rights are checked by the policy, events are sent by the
//! handler through the bus, stale participants are removed by a scheduled task (`expire`).

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

use koksha_proto::call::{CALL_STREAM_TIMEOUT_SECS, CallMember, CallState};
use koksha_proto::encoding::b64_encode;
use koksha_proto::room::CallLog;
use serde::{Deserialize, Serialize};

use crate::crypto::random_bytes;
use crate::storage::{Storage, StorageError};

/// Where the copy of the calls is.
const SAVED: &str = "calls";

#[derive(Clone, Serialize, Deserialize)]
struct Entry {
    state: CallState,
    /// The last `ping` of each device (in the order of `state.members`), ms.
    seen: Vec<i64>,
    /// Who was muted by an administrator (stays after joining again).
    muted: HashSet<String>,
    /// Everyone who was in the call, in the order of joining.
    users: Vec<String>,
    /// Since when two or more people have been talking; `None` — one person now.
    talking_since: Option<i64>,
    /// How long they have talked before that, ms.
    talked: i64,
}

impl Entry {
    /// Recounts the talk after someone joins or leaves.
    fn count_talk(&mut self, now: i64) {
        let first = self.state.members.first().map(|m| &m.user);
        let together = self.state.members.iter().any(|m| Some(&m.user) != first);
        match (together, self.talking_since) {
            (true, None) => self.talking_since = Some(now),
            (false, Some(since)) => {
                self.talked += (now - since).max(0);
                self.talking_since = None;
            }
            _ => {}
        }
    }

    fn log(&self) -> CallLog {
        CallLog {
            call_id: self.state.call_id.clone(),
            by: self.state.started_by.clone(),
            started_at: self.state.started_at,
            duration: self.talked,
            users: self.users.clone(),
        }
    }
}

/// What became of the call after a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallChange {
    /// The call goes on with these members.
    Updated(CallState),
    /// The last participant left: the call is over.
    Ended {
        room_id: String,
        /// Outcome for the history; `None` if the room no longer exists.
        log: Option<CallLog>,
    },
}

impl CallChange {
    pub fn room_id(&self) -> &str {
        match self {
            Self::Updated(c) => &c.room_id,
            Self::Ended { room_id, .. } => room_id,
        }
    }

    /// State for the `call` event (`None` — ended).
    pub fn into_state(self) -> Option<CallState> {
        match self {
            Self::Updated(c) => Some(c),
            Self::Ended { .. } => None,
        }
    }
}

/// What part of the channel streams may take: the rest is left for voices, cameras, files and
/// messages.
const STREAMS_PART: f64 = 0.85;

/// Room, user and device.
type DeviceInRoom = (String, String, String);

/// The stream of a device that goes through our LiveKit.
struct Stream {
    /// How much it needs for all its viewers, kbit/s.
    wants: u32,
    /// When the device last said so, ms.
    at: i64,
}

/// Divides `channel` fairly: whoever needs less than an equal part gets everything they need, and
/// the others share what is left.
fn fair_part(channel: f64, wants: &[u32], mine: u32) -> u32 {
    let mut all = wants.to_vec();
    all.sort_unstable();
    let mut left = channel;
    for (i, w) in all.iter().enumerate() {
        let part = left / (all.len() - i) as f64;
        if f64::from(*w) > part {
            return f64::from(mine).min(part) as u32;
        }
        left -= f64::from(*w);
    }
    mine
}

/// The copy in the database.
#[derive(Default, Serialize, Deserialize)]
struct Saved {
    calls: HashMap<String, Entry>,
    mirrors: HashMap<String, CallState>,
}

#[derive(Clone, Default)]
pub struct Calls {
    inner: Arc<Mutex<HashMap<String, Entry>>>,
    /// Calls run by another server (the one in `room_id`): the last state it sent. Only for `get`.
    mirrors: Arc<Mutex<HashMap<String, CallState>>>,
    /// Streams by room, user and device. Not saved: devices repeat them every few seconds.
    streams: Arc<Mutex<HashMap<DeviceInRoom, Stream>>>,
    /// Copies are written one by one, so an older one never replaces a newer one.
    saving: Arc<Mutex<()>>,
}

impl Calls {
    /// The calls from before the restart. Every device has the usual time to show up again,
    /// however long the server was down.
    pub fn restore(storage: &Storage, now: i64) -> Result<Self, StorageError> {
        let saved: Saved = storage
            .kv_get(SAVED)?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        let mut calls = saved.calls;
        for e in calls.values_mut() {
            e.seen = vec![now; e.state.members.len()];
        }
        Ok(Self {
            inner: Arc::new(Mutex::new(calls)),
            mirrors: Arc::new(Mutex::new(saved.mirrors)),
            streams: Arc::default(),
            saving: Arc::default(),
        })
    }

    /// Writes a copy to the database; called after every change except `ping`.
    pub fn save(&self, storage: &Storage) -> Result<(), StorageError> {
        let _one_by_one = self.saving.lock().unwrap_or_else(|e| e.into_inner());
        let saved = Saved {
            calls: self.lock().clone(),
            mirrors: self
                .mirrors
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone(),
        };
        // These types always turn into JSON.
        let json = serde_json::to_string(&saved).unwrap_or_default();
        storage.kv_set(SAVED, &json)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        // A poisoned lock: the data inside is intact (all changes are atomic).
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The current call in a room.
    pub fn get(&self, room_id: &str) -> Option<CallState> {
        if let Some(e) = self.lock().get(room_id) {
            return Some(e.state.clone());
        }
        self.mirrors
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(room_id)
            .cloned()
    }

    /// Remembers the state of a call run by another server.
    pub fn set_mirror(&self, room_id: &str, call: Option<CallState>) {
        let mut m = self.mirrors.lock().unwrap_or_else(|e| e.into_inner());
        match call {
            Some(c) => m.insert(room_id.to_owned(), c),
            None => m.remove(room_id),
        };
    }

    /// A device joins a call (or starts it). Joining again only refreshes the liveness mark.
    pub fn join(&self, room_id: &str, user: &str, device_id: &str, now: i64) -> (CallState, bool) {
        let mut calls = self.lock();
        let entry = calls.entry(room_id.to_owned()).or_insert_with(|| Entry {
            state: CallState {
                call_id: format!("c_{}", b64_encode(&random_bytes::<12>())),
                room_id: room_id.to_owned(),
                started_by: user.to_owned(),
                started_at: now,
                members: Vec::new(),
            },
            seen: Vec::new(),
            muted: HashSet::new(),
            users: Vec::new(),
            talking_since: None,
            talked: 0,
        });
        if !entry.users.iter().any(|u| u == user) {
            entry.users.push(user.to_owned());
        }
        let pos = entry
            .state
            .members
            .iter()
            .position(|m| m.user == user && m.device_id == device_id);
        let changed = match pos {
            Some(i) => {
                entry.seen[i] = now;
                false
            }
            None => {
                entry.state.members.push(CallMember {
                    user: user.to_owned(),
                    device_id: device_id.to_owned(),
                    joined_at: now,
                    muted: entry.muted.contains(user),
                });
                entry.seen.push(now);
                entry.count_talk(now);
                true
            }
        };
        (entry.state.clone(), changed)
    }

    /// A device leaves. `None`: it was not in the call.
    pub fn leave(
        &self,
        room_id: &str,
        user: &str,
        device_id: &str,
        now: i64,
    ) -> Option<CallChange> {
        let mut calls = self.lock();
        let entry = calls.get_mut(room_id)?;
        let i = entry
            .state
            .members
            .iter()
            .position(|m| m.user == user && m.device_id == device_id)?;
        entry.state.members.remove(i);
        entry.seen.remove(i);
        entry.count_talk(now);
        Some(Self::settle(&mut calls, room_id))
    }

    /// An administrator mutes or unmutes a participant. `None`: they are not in the call.
    pub fn set_muted(&self, room_id: &str, user: &str, on: bool) -> Option<CallState> {
        let mut calls = self.lock();
        let entry = calls.get_mut(room_id)?;
        if !entry.state.members.iter().any(|m| m.user == user) {
            return None;
        }
        if on {
            entry.muted.insert(user.to_owned());
        } else {
            entry.muted.remove(user);
        }
        for m in entry.state.members.iter_mut().filter(|m| m.user == user) {
            m.muted = on;
        }
        Some(entry.state.clone())
    }

    /// Ends the call (the room is being deleted). `true`: there was one.
    pub fn end(&self, room_id: &str) -> bool {
        self.set_mirror(room_id, None);
        self.lock().remove(room_id).is_some()
    }

    /// How many people are in calls of this server now.
    pub fn people(&self) -> u32 {
        let calls = self.lock();
        let users: HashSet<&str> = calls
            .values()
            .flat_map(|e| e.state.members.iter().map(|m| m.user.as_str()))
            .collect();
        u32::try_from(users.len()).unwrap_or(u32::MAX)
    }

    /// The "still in the call" mark. `false`: the device is not in the call.
    pub fn ping(&self, room_id: &str, user: &str, device_id: &str, now: i64) -> bool {
        let mut calls = self.lock();
        let Some(entry) = calls.get_mut(room_id) else {
            return false;
        };
        match entry
            .state
            .members
            .iter()
            .position(|m| m.user == user && m.device_id == device_id)
        {
            Some(i) => {
                entry.seen[i] = now;
                true
            }
            None => false,
        }
    }

    /// A device tells how much its stream would take of our channel of `channel_kbps`; returns how
    /// much it may take. `None`: the device is not in the call.
    pub fn stream(
        &self,
        room_id: &str,
        user: &str,
        device_id: &str,
        wants: u32,
        channel_kbps: u32,
        now: i64,
    ) -> Option<u32> {
        let present = |room: &str, user: &str, device: &str| {
            self.lock().get(room).is_some_and(|e| {
                e.state
                    .members
                    .iter()
                    .any(|m| m.user == user && m.device_id == device)
            })
        };
        if !present(room_id, user, device_id) {
            return None;
        }
        let key = (room_id.to_owned(), user.to_owned(), device_id.to_owned());
        let timeout = i64::try_from(CALL_STREAM_TIMEOUT_SECS * 1000).unwrap_or(i64::MAX);
        let mut streams = self.streams.lock().unwrap_or_else(|e| e.into_inner());
        if wants == 0 {
            streams.remove(&key);
        } else {
            streams.insert(key, Stream { wants, at: now });
        }
        streams
            .retain(|(room, user, device), s| now - s.at < timeout && present(room, user, device));
        let all: Vec<u32> = streams.values().map(|s| s.wants).collect();
        Some(fair_part(
            f64::from(channel_kbps) * STREAMS_PART,
            &all,
            wants,
        ))
    }

    /// Removes devices without a `ping` since `before`; returns what changed.
    pub fn expire(&self, before: i64, now: i64) -> Vec<CallChange> {
        let mut calls = self.lock();
        let rooms: Vec<String> = calls
            .iter()
            .filter(|(_, e)| e.seen.iter().any(|&t| t <= before))
            .map(|(id, _)| id.clone())
            .collect();
        rooms
            .into_iter()
            .map(|room_id| {
                if let Some(e) = calls.get_mut(&room_id) {
                    let keep: Vec<bool> = e.seen.iter().map(|&t| t > before).collect();
                    let mut k = keep.iter();
                    e.state.members.retain(|_| *k.next().unwrap_or(&false));
                    e.seen.retain(|&t| t > before);
                    // A silent device counts as gone at the moment of the check.
                    e.count_talk(now);
                }
                Self::settle(&mut calls, &room_id)
            })
            .collect()
    }

    /// An empty call is removed.
    fn settle(calls: &mut HashMap<String, Entry>, room_id: &str) -> CallChange {
        match calls.get(room_id) {
            Some(e) if !e.state.members.is_empty() => CallChange::Updated(e.state.clone()),
            _ => {
                let log = calls.remove(room_id).map(|e| e.log());
                CallChange::Ended {
                    room_id: room_id.to_owned(),
                    log,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_starts_with_first_device_and_ends_with_last() {
        let calls = Calls::default();
        let (c, changed) = calls.join("!r", "a@x", "D1", 100);
        assert!(changed);
        assert_eq!(c.started_by, "a@x");
        let (again, changed) = calls.join("!r", "a@x", "D1", 150);
        assert!(!changed);
        assert_eq!(again.call_id, c.call_id);
        let (c2, _) = calls.join("!r", "b@x", "D2", 200);
        assert_eq!(c2.members.len(), 2);

        assert!(
            matches!(calls.leave("!r", "a@x", "D1", 500), Some(CallChange::Updated(s)) if s.members.len() == 1)
        );
        assert_eq!(calls.leave("!r", "a@x", "D1", 500), None);
        let Some(CallChange::Ended { log: Some(log), .. }) = calls.leave("!r", "b@x", "D2", 900)
        else {
            panic!("the call ended");
        };
        assert_eq!((log.duration, log.missed()), (300, false));
        assert_eq!(log.users, ["a@x", "b@x"]);
        assert_eq!(calls.get("!r"), None);
    }

    #[test]
    fn unanswered_call_is_missed_and_mute_survives_rejoin() {
        let calls = Calls::default();
        calls.join("!r", "a@x", "D1", 100);
        assert_eq!(calls.set_muted("!r", "b@x", true), None);
        calls.join("!r", "b@x", "D2", 200);
        let c = calls.set_muted("!r", "b@x", true).expect("in the call");
        assert!(c.members[1].muted);
        calls.leave("!r", "b@x", "D2", 300);
        let (c, _) = calls.join("!r", "b@x", "D3", 400);
        assert!(c.members[1].muted, "joining again does not unmute");
        assert_eq!(calls.people(), 2);

        calls.join("!s", "a@x", "D1", 100);
        let Some(CallChange::Ended { log: Some(log), .. }) = calls.leave("!s", "a@x", "D1", 900)
        else {
            panic!("the call ended");
        };
        assert!(log.missed());
        assert_eq!(log.duration, 0);
    }

    #[test]
    fn calls_survive_a_restart() {
        let storage = Storage::in_memory().expect("storage");
        let calls = Calls::restore(&storage, 0).expect("nothing saved yet");
        let (before, _) = calls.join("!r", "a@x", "D1", 100);
        calls.set_mirror("!far@y", Some(before.clone()));
        calls.save(&storage).expect("save");

        // The server was down for long: the device still has time to show up.
        let calls = Calls::restore(&storage, 900_000).expect("restore");
        assert_eq!(calls.get("!r"), Some(before.clone()));
        assert_eq!(calls.get("!far@y"), Some(before));
        assert!(calls.expire(810_000, 900_000).is_empty());
        assert!(calls.ping("!r", "a@x", "D1", 930_000));
        assert_eq!(calls.expire(940_000, 940_000).len(), 1);
        calls.save(&storage).expect("save");
        assert_eq!(
            Calls::restore(&storage, 950_000)
                .expect("restore")
                .get("!r"),
            None
        );
    }

    #[test]
    fn streams_share_the_channel() {
        let calls = Calls::default();
        for (room, user) in [("!r", "a@x"), ("!r", "b@x"), ("!s", "c@x")] {
            calls.join(room, user, "D", 0);
        }
        let ask = |room, user, wants, now| calls.stream(room, user, "D", wants, 100_000, now);
        assert_eq!(ask("!r", "nobody@x", 8_000, 0), None);
        // One stream to five viewers fits, with a second one to ten the channel is full.
        assert_eq!(ask("!r", "a@x", 40_000, 0), Some(40_000));
        assert_eq!(ask("!s", "c@x", 80_000, 1_000), Some(45_000));
        assert_eq!(ask("!r", "a@x", 40_000, 2_000), Some(40_000));
        assert_eq!(ask("!r", "b@x", 80_000, 3_000), Some(28_333));
        assert_eq!(ask("!r", "a@x", 40_000, 3_000), Some(28_333));
        // Stopped, left the call or went silent: the place is free again.
        assert_eq!(ask("!r", "b@x", 0, 4_000), Some(0));
        assert_eq!(ask("!s", "c@x", 80_000, 5_000), Some(45_000));
        calls.leave("!r", "a@x", "D", 6_000);
        assert_eq!(ask("!s", "c@x", 80_000, 7_000), Some(80_000));
        assert_eq!(ask("!r", "b@x", 80_000, 8_000), Some(42_500));
        assert_eq!(ask("!r", "b@x", 80_000, 60_000), Some(80_000));
    }

    #[test]
    fn silent_devices_expire() {
        let calls = Calls::default();
        calls.join("!r", "a@x", "D1", 100);
        calls.join("!r", "b@x", "D2", 100);
        assert!(calls.ping("!r", "b@x", "D2", 500));
        assert!(!calls.ping("!r", "c@x", "D3", 500));

        let changes = calls.expire(200, 600);
        assert!(
            matches!(&changes[..], [CallChange::Updated(s)] if s.members.len() == 1 && s.members[0].user == "b@x")
        );
        assert!(calls.expire(200, 600).is_empty());
        assert!(matches!(
            &calls.expire(600, 700)[..],
            [CallChange::Ended { room_id, .. }] if room_id == "!r"
        ));
    }
}
