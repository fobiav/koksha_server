//! Who is online (spec 03 §3.8). Kept in memory: each open stream (WebSocket) knows its
//! device; a person is online while at least one device is active and "asleep" when all of them are
//! inactive. A stream of a closed app (`Device::Away`) does not count.
//!
//! This only tracks. What to show to whom and sending is done by `api::presence`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use koksha_proto::presence::Activity;

/// What a stream reported about its device.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Device {
    Active,
    /// Without actions for long.
    Idle,
    /// The app is closed, the stream only receives.
    Away,
}

impl Device {
    pub fn of(idle: bool, away: bool) -> Self {
        match (idle, away) {
            (_, true) => Self::Away,
            (true, false) => Self::Idle,
            (false, false) => Self::Active,
        }
    }
}

#[derive(Clone, Default)]
pub struct Online {
    /// `user_id` → (stream number → its device).
    inner: Arc<Mutex<HashMap<i64, HashMap<u64, Device>>>>,
    next: Arc<AtomicU64>,
}

fn activity_of(conns: Option<&HashMap<u64, Device>>) -> Activity {
    match conns {
        None => Activity::Offline,
        Some(c) if c.values().all(|d| *d == Device::Away) => Activity::Offline,
        Some(c) if c.values().all(|d| *d != Device::Active) => Activity::Idle,
        Some(_) => Activity::Online,
    }
}

impl Online {
    fn lock(&self) -> MutexGuard<'_, HashMap<i64, HashMap<u64, Device>>> {
        // A poisoned lock: the data inside is intact (all changes are atomic).
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes a user's streams; `true` if their `Activity` changed.
    fn change(&self, user_id: i64, f: impl FnOnce(&mut HashMap<u64, Device>)) -> bool {
        let mut map = self.lock();
        let before = activity_of(map.get(&user_id));
        let conns = map.entry(user_id).or_default();
        f(conns);
        let after = activity_of(Some(conns));
        if conns.is_empty() {
            map.remove(&user_id);
        }
        before != after
    }

    /// A stream opened. Returns its number and whether `Activity` changed.
    pub fn connect(&self, user_id: i64, device: Device) -> (u64, bool) {
        let conn = self.next.fetch_add(1, Ordering::Relaxed);
        let changed = self.change(user_id, |c| {
            c.insert(conn, device);
        });
        (conn, changed)
    }

    /// A stream reported about its device.
    pub fn set_device(&self, user_id: i64, conn: u64, device: Device) -> bool {
        self.change(user_id, |c| {
            if let Some(v) = c.get_mut(&conn) {
                *v = device;
            }
        })
    }

    /// A stream closed.
    pub fn disconnect(&self, user_id: i64, conn: u64) -> bool {
        self.change(user_id, |c| {
            c.remove(&conn);
        })
    }

    /// How many people are online now.
    pub fn count(&self) -> u32 {
        let map = self.lock();
        let on = map
            .values()
            .filter(|c| activity_of(Some(c)) != Activity::Offline);
        u32::try_from(on.count()).unwrap_or(u32::MAX)
    }

    pub fn activity(&self, user_id: i64) -> Activity {
        activity_of(self.lock().get(&user_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_idle_offline() {
        let o = Online::default();
        assert_eq!(o.activity(1), Activity::Offline);
        let (a, changed) = o.connect(1, Device::Active);
        assert!(changed);
        assert_eq!(o.activity(1), Activity::Online);
        let (b, changed) = o.connect(1, Device::Active);
        assert!(!changed, "a second stream changes nothing");
        assert!(
            !o.set_device(1, a, Device::Idle),
            "the second stream is not inactive yet"
        );
        assert!(o.set_device(1, b, Device::Idle));
        assert_eq!(o.activity(1), Activity::Idle);
        assert!(!o.disconnect(1, a));
        assert!(o.disconnect(1, b));
        assert_eq!(o.activity(1), Activity::Offline);
        assert!(
            !o.set_device(1, b, Device::Active),
            "a closed stream does not come back"
        );
        assert_eq!(o.activity(1), Activity::Offline);
    }
    #[test]
    fn a_closed_app_is_not_online() {
        let o = Online::default();
        let (a, changed) = o.connect(1, Device::Away);
        assert!(!changed);
        assert_eq!(o.activity(1), Activity::Offline);
        assert_eq!(o.count(), 0);
        assert!(o.set_device(1, a, Device::Active));
        assert_eq!(o.count(), 1);
        // A sleeping computer next to a closed phone: "asleep".
        let (b, _) = o.connect(1, Device::Idle);
        assert!(o.set_device(1, a, Device::Away));
        assert_eq!(o.activity(1), Activity::Idle);
        assert!(o.disconnect(1, b));
        assert_eq!(o.activity(1), Activity::Offline);
        assert!(!o.disconnect(1, a));
    }
}
