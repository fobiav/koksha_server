//! Hashing and checking password secrets: the only place where the server runs Argon2.
//!
//! One run takes 19 MiB of memory and tens of milliseconds of a core, so only [`AT_ONCE`] go at the
//! same time and the rest wait in a queue. Otherwise a crowd at the sign-in would use up the memory
//! of the whole server.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::api::{ApiResult, AppError};
use crate::crypto::{hash_auth_secret, verify_auth_secret};

const AT_ONCE: usize = 2;
/// Whoever waited longer is asked to try again.
const WAIT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct Passwords {
    slots: Arc<Semaphore>,
}

impl Default for Passwords {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(AT_ONCE)),
        }
    }
}

impl Passwords {
    async fn slot(&self) -> ApiResult<OwnedSemaphorePermit> {
        match tokio::time::timeout(WAIT, self.slots.clone().acquire_owned()).await {
            Ok(Ok(slot)) => Ok(slot),
            Ok(Err(e)) => Err(AppError::Internal(format!("password queue: {e}"))),
            Err(_) => Err(AppError::RateLimited(WAIT.as_secs())),
        }
    }

    pub async fn hash(&self, secret: [u8; 32]) -> ApiResult<String> {
        let slot = self.slot().await?;
        Ok(tokio::task::spawn_blocking(move || {
            // The slot is freed when the work ends, even if the client has gone away.
            let _slot = slot;
            hash_auth_secret(&secret)
        })
        .await?)
    }

    pub async fn verify(&self, secret: [u8; 32], stored: String) -> ApiResult<bool> {
        let slot = self.slot().await?;
        Ok(tokio::task::spawn_blocking(move || {
            let _slot = slot;
            verify_auth_secret(&secret, &stored)
        })
        .await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_full_queue_refuses() {
        let p = Passwords::default();
        let busy = (p.slot().await.expect("1"), p.slot().await.expect("2"));
        assert!(matches!(p.slot().await, Err(AppError::RateLimited(_))));
        drop(busy);
        assert!(p.slot().await.is_ok());
    }
}
