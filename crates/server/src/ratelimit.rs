//! Rate limiting: one mechanism for the whole server.
//!
//! An in-memory counter with a fixed window: at most `limit` actions per `window` for a key. A key
//! is a string like `login:<name>`. The state does not survive a restart, which is enough against
//! brute force.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Clone, Default)]
pub struct RateLimiter {
    buckets: Arc<Mutex<HashMap<String, (Instant, u32)>>>,
}

/// A rule: how many actions in what time.
#[derive(Debug, Clone, Copy)]
pub struct Limit {
    pub limit: u32,
    pub window: Duration,
}

/// Sign-in and registration attempts for one name.
pub const LOGIN: Limit = Limit {
    limit: 10,
    window: Duration::from_secs(60),
};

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

/// Files uploaded by one user.
pub const UPLOAD: Limit = Limit {
    limit: 120,
    window: Duration::from_secs(3600),
};

/// One-time key claims and to-device messages of one user.
pub const KEYS: Limit = Limit {
    limit: 120,
    window: Duration::from_secs(60),
};

/// Telegram sticker import: a pack has up to 120 files.
pub const TELEGRAM: Limit = Limit {
    limit: 400,
    window: Duration::from_secs(600),
};

/// Federation requests of one server.
pub const FEDERATION: Limit = Limit {
    limit: 600,
    window: Duration::from_secs(60),
};

impl RateLimiter {
    /// Counts an action. `Err(seconds)`: the limit is used up, try again in that many seconds.
    pub fn hit(&self, key: &str, rule: Limit) -> Result<(), u64> {
        let now = Instant::now();
        let mut map = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 100_000 {
            map.retain(|_, (start, _)| now.duration_since(*start) < rule.window);
        }
        let entry = map.entry(key.to_owned()).or_insert((now, 0));
        if now.duration_since(entry.0) >= rule.window {
            *entry = (now, 0);
        }
        if entry.1 >= rule.limit {
            let wait = rule.window.saturating_sub(now.duration_since(entry.0));
            return Err(wait.as_secs().max(1));
        }
        entry.1 += 1;
        Ok(())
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
}
