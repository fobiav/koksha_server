//! Who is online (spec 03 §3.8). Kept in memory: each open stream (WebSocket) has an "inactive"
//! mark; a person is online while at least one stream is open and "asleep" when all their streams
//! are inactive.
//!
//! This only tracks. What to show to whom and sending is done by `api::presence`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use koksha_proto::presence::Activity;

#[derive(Clone, Default)]
pub struct Online {
    /// `user_id` → (stream number → whether it is inactive).
    inner: Arc<Mutex<HashMap<i64, HashMap<u64, bool>>>>,
    next: Arc<AtomicU64>,
}

fn activity_of(conns: Option<&HashMap<u64, bool>>) -> Activity {
    match conns {
        None => Activity::Offline,
        Some(c) if c.is_empty() => Activity::Offline,
        Some(c) if c.values().all(|idle| *idle) => Activity::Idle,
        Some(_) => Activity::Online,
    }
}

impl Online {
    fn lock(&self) -> MutexGuard<'_, HashMap<i64, HashMap<u64, bool>>> {
        // A poisoned lock: the data inside is intact (all changes are atomic).
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Changes a user's streams; `true` if their `Activity` changed.
    fn change(&self, user_id: i64, f: impl FnOnce(&mut HashMap<u64, bool>)) -> bool {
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
    pub fn connect(&self, user_id: i64) -> (u64, bool) {
        let conn = self.next.fetch_add(1, Ordering::Relaxed);
        let changed = self.change(user_id, |c| {
            c.insert(conn, false);
        });
        (conn, changed)
    }

    /// A stream reported whether its device is inactive.
    pub fn set_idle(&self, user_id: i64, conn: u64, idle: bool) -> bool {
        self.change(user_id, |c| {
            if let Some(v) = c.get_mut(&conn) {
                *v = idle;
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
        u32::try_from(self.lock().len()).unwrap_or(u32::MAX)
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
        let (a, changed) = o.connect(1);
        assert!(changed);
        assert_eq!(o.activity(1), Activity::Online);
        let (b, changed) = o.connect(1);
        assert!(!changed, "a second stream changes nothing");
        assert!(
            !o.set_idle(1, a, true),
            "the second stream is not inactive yet"
        );
        assert!(o.set_idle(1, b, true));
        assert_eq!(o.activity(1), Activity::Idle);
        assert!(!o.disconnect(1, a));
        assert!(o.disconnect(1, b));
        assert_eq!(o.activity(1), Activity::Offline);
        assert!(
            !o.set_idle(1, b, false),
            "a closed stream does not come back"
        );
        assert_eq!(o.activity(1), Activity::Offline);
    }
}
