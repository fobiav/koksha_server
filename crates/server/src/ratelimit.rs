//! Rate limiting: one mechanism for the whole server.
//!
//! An in-memory counter with a fixed window: at most `limit` actions (or bytes) per `window` for a
//! key. A key is a string like `login:<name>`. [`RateLimiter::hold`] limits what goes on at the
//! same time. The state does not survive a restart, which is enough against brute force and floods.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often outdated counters are thrown away.
const CLEAN_EVERY: Duration = Duration::from_secs(60);

#[derive(Clone, Default)]
pub struct RateLimiter {
    buckets: Arc<Mutex<Buckets>>,
    held: Arc<Mutex<HashMap<String, u32>>>,
}

#[derive(Default)]
struct Buckets {
    map: HashMap<String, Bucket>,
    cleaned: Option<Instant>,
}

struct Bucket {
    ends: Instant,
    used: u32,
}

/// A rule: how many actions in what time.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    pub limit: u32,
    pub window: Duration,
}

/// All requests from one address. Generous: a whole mobile network can share one.
pub const REQUESTS: Limit = Limit {
    limit: 3000,
    window: Duration::from_secs(60),
};

/// Registration attempts from one address.
pub const REGISTER: Limit = Limit {
    limit: 20,
    window: Duration::from_secs(3600),
};

/// Password attempts for one name from one address.
pub const LOGIN: Limit = Limit {
    limit: 10,
    window: Duration::from_secs(60),
};

/// Password attempts from one address for all names.
pub const LOGIN_ADDRESS: Limit = Limit {
    limit: 30,
    window: Duration::from_secs(60),
};

/// Password attempts for one name from all addresses: high, so that one stranger cannot keep the
/// owner out.
pub const LOGIN_NAME: Limit = Limit {
    limit: 200,
    window: Duration::from_secs(60),
};

/// Streams (WebSocket) open at the same time from one address.
pub const STREAMS_AT_ONCE: u32 = 100;

/// Contact requests of one user.
pub const CONTACT_REQUEST: Limit = Limit {
    limit: 30,
    window: Duration::from_secs(3600),
};

/// Events sent by one user.
pub const SEND: Limit = Limit {
    limit: 60,
    window: Duration::from_secs(10),
};

/// Versions of extensions published by one user.
pub const PUBLISH_EXTENSION: Limit = Limit {
    limit: 30,
    window: Duration::from_secs(3600),
};

/// Files uploaded by one user.
pub const UPLOAD: Limit = Limit {
    limit: 120,
    window: Duration::from_secs(3600),
};

/// Up to this size (as declared by the request) a file counts as a small one, bytes.
pub const SMALL_FILE: u64 = 1024 * 1024;

/// Small files uploaded by one user, not counted in [`UPLOAD`]: a sticker pack alone is up to 120
/// pictures and the pack itself.
pub const UPLOAD_SMALL: Limit = Limit {
    limit: 1500,
    window: Duration::from_secs(3600),
};

/// One-time key claims and to-device messages of one user.
pub const KEYS: Limit = Limit {
    limit: 120,
    window: Duration::from_secs(60),
};

/// Telegram sticker import by one user, or by all users of a server that is helped: a pack has up
/// to 120 files.
pub const TELEGRAM: Limit = Limit {
    limit: 1500,
    window: Duration::from_secs(600),
};

/// Greeting the silent servers again before the next round.
pub const GREET_AGAIN: Limit = Limit {
    limit: 1,
    window: Duration::from_secs(15),
};

/// Federation requests of one server.
pub const FEDERATION: Limit = Limit {
    limit: 600,
    window: Duration::from_secs(60),
};

/// Bytes of messages and to-device messages one user makes the server store.
pub const STORED_BYTES: Limit = Limit {
    limit: 100 * 1024 * 1024,
    window: Duration::from_secs(3600),
};

/// Bytes one server sends over federation (files are separate).
pub const FEDERATION_BYTES: Limit = Limit {
    limit: 300 * 1024 * 1024,
    window: Duration::from_secs(3600),
};

/// Requests of servers from one address, counted before the signature is checked.
pub const FEDERATION_ADDRESS: Limit = Limit {
    limit: 1200,
    window: Duration::from_secs(60),
};

/// The same requests being received at the same time.
pub const FEDERATION_AT_ONCE: u32 = 32;

/// Servers unknown until now that call from one address.
pub const NEW_SERVER: Limit = Limit {
    limit: 30,
    window: Duration::from_secs(3600),
};

/// Contact requests one server brings to one user.
pub const FOREIGN_CONTACT: Limit = Limit {
    limit: 20,
    window: Duration::from_secs(3600),
};

/// Contact requests all other servers bring to one user.
pub const FOREIGN_CONTACTS: Limit = Limit {
    limit: 100,
    window: Duration::from_secs(3600),
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl RateLimiter {
    /// Counts an action. `Err(seconds)`: the limit is used up, try again in that many seconds.
    pub fn hit(&self, key: &str, rule: Limit) -> Result<(), u64> {
        self.spend(key, 1, rule)
    }

    /// Counts `amount` at once (bytes).
    pub fn spend(&self, key: &str, amount: usize, rule: Limit) -> Result<(), u64> {
        let now = Instant::now();
        let mut buckets = lock(&self.buckets);
        if buckets
            .cleaned
            .is_none_or(|at| now.duration_since(at) >= CLEAN_EVERY)
        {
            buckets.map.retain(|_, b| b.ends > now);
            buckets.cleaned = Some(now);
        }
        let fresh = || Bucket {
            ends: now + rule.window,
            used: 0,
        };
        let bucket = buckets.map.entry(key.to_owned()).or_insert_with(fresh);
        if bucket.ends <= now {
            *bucket = fresh();
        }
        let used = bucket
            .used
            .saturating_add(u32::try_from(amount).unwrap_or(u32::MAX));
        if used > rule.limit {
            return Err(bucket.ends.duration_since(now).as_secs().max(1));
        }
        bucket.used = used;
        Ok(())
    }

    /// Takes one of `max` places for a key until the answer is dropped. `None`: all are taken.
    pub fn hold(&self, key: &str, max: u32) -> Option<Held> {
        let mut held = lock(&self.held);
        let n = held.entry(key.to_owned()).or_insert(0);
        if *n >= max {
            return None;
        }
        *n += 1;
        Some(Held {
            held: self.held.clone(),
            key: key.to_owned(),
        })
    }
}

/// A place taken by [`RateLimiter::hold`].
pub struct Held {
    held: Arc<Mutex<HashMap<String, u32>>>,
    key: String,
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut held = lock(&self.held);
        if let Some(n) = held.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                held.remove(&self.key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_after_limit() {
        let r = RateLimiter::default();
        let rule = Limit {
            limit: 2,
            window: Duration::from_secs(60),
        };
        assert!(r.hit("a", rule).is_ok());
        assert!(r.hit("a", rule).is_ok());
        assert!(r.hit("a", rule).is_err());
        assert!(r.hit("b", rule).is_ok());
    }

    #[test]
    fn counts_bytes() {
        let r = RateLimiter::default();
        let rule = Limit {
            limit: 100,
            window: Duration::from_secs(60),
        };
        assert!(r.spend("a", 90, rule).is_ok());
        assert!(r.spend("a", 20, rule).is_err());
        assert!(r.spend("a", 10, rule).is_ok());
    }

    #[test]
    fn places_are_freed() {
        let r = RateLimiter::default();
        let first = r.hold("a", 1);
        assert!(first.is_some());
        assert!(r.hold("a", 1).is_none());
        drop(first);
        assert!(r.hold("a", 1).is_some());
        assert!(lock(&r.held).is_empty());
    }
}
