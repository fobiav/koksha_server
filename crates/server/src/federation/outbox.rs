//! Delivery queue to other servers (spec 04 §4.2).
//!
//! Everything that must reach another server reliably goes to the queue ([`Federation::enqueue`])
//! and leaves in transactions `PUT /send/{txn_id}`. The first attempt is made right after queueing;
//! then the scheduled task retries ([`Federation::deliver_due`]) in 30 s, 1, 2, 4… minutes, but at
//! least once an hour. The queue is stored in the database and survives a restart.

use axum::http::Method;
use koksha_proto::ErrorCode;
use koksha_proto::federation::{FedToDevice, PREFIX, Transaction, TransactionResponse};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{FedError, Federation};
use crate::clock::now_ms;
use crate::storage::StorageError;

/// An item of the queue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum OutboxItem {
    /// A room or contact event.
    Event { event: Value },
    /// To-device messages.
    ToDevice(FedToDevice),
}

/// How many items and bytes (roughly) in one transaction.
const BATCH_ITEMS: u32 = 50;
const BATCH_BYTES: usize = 512 * 1024;

/// Pause before the next attempt after `failures` failures in a row.
pub fn backoff_ms(failures: i64) -> i64 {
    let step = failures.clamp(1, 20) - 1;
    (30_000i64 << step.min(7)).min(3600 * 1000)
}

struct InFlight<'a> {
    fed: &'a Federation,
    domain: String,
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.fed
            .inner
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.domain);
    }
}

impl Federation {
    /// Puts an item in the queue for server `destination` and tries to deliver at once.
    pub fn enqueue(&self, destination: &str, item: &OutboxItem) -> Result<(), StorageError> {
        let destination = destination.to_ascii_lowercase();
        self.storage()
            .outbox_push(&destination, &serde_json::to_string(item)?, now_ms())?;
        let fed = self.clone();
        // Without a tokio runtime (synchronous tests) the scheduled task delivers it.
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn(async move { fed.deliver(&destination).await });
        }
        Ok(())
    }

    /// Scheduled task: deliver to everyone whose time has come.
    pub async fn deliver_due(&self) {
        let due = match self.storage().outbox_due(now_ms()) {
            Ok(d) => d,
            Err(e) => {
                tracing::error!("federation queue: {e}");
                return;
            }
        };
        for domain in due {
            self.deliver(&domain).await;
        }
    }

    /// Delivers the queue of one server (while there is something and while it works).
    pub async fn deliver(&self, domain: &str) {
        let _guard = {
            let mut busy = self
                .inner
                .in_flight
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !busy.insert(domain.to_owned()) {
                return;
            }
            InFlight {
                fed: self,
                domain: domain.to_owned(),
            }
        };
        loop {
            match self.deliver_batch(domain).await {
                Ok(true) => continue,
                Ok(false) => break,
                Err(e) => {
                    let now = now_ms();
                    let failures = self
                        .storage()
                        .fed_server(domain)
                        .ok()
                        .flatten()
                        .map_or(0, |s| s.failures);
                    let next = now + backoff_ms(failures + 1);
                    if let Err(se) = self.storage().fed_failed(domain, now, next) {
                        tracing::error!("federation queue: {se}");
                    }
                    tracing::warn!(%domain, failures = failures + 1, "delivery failed: {e}");
                    break;
                }
            }
        }
    }

    /// One transaction. `Ok(true)`: sent, and the queue has more.
    async fn deliver_batch(&self, domain: &str) -> Result<bool, FedError> {
        let rows = self
            .storage()
            .outbox_batch(domain, BATCH_ITEMS)
            .map_err(|e| FedError::Unavailable(e.to_string()))?;
        let Some(first) = rows.first().map(|r| r.0) else {
            return Ok(false);
        };
        let mut txn = Transaction::default();
        let mut last = first;
        let mut bytes = 0;
        for (id, json) in &rows {
            if bytes > 0 && bytes + json.len() > BATCH_BYTES {
                break;
            }
            bytes += json.len();
            last = *id;
            match serde_json::from_str::<OutboxItem>(json) {
                Ok(OutboxItem::Event { event }) => txn.events.push(event),
                Ok(OutboxItem::ToDevice(t)) => txn.to_device.push(t),
                Err(e) => tracing::error!(%domain, id, "broken queue item skipped: {e}"),
            }
        }
        // The transaction number depends only on the queue content, so a retry has the same one.
        let txn_id = format!("o{first}-{last}");
        if !txn.is_empty() {
            let res: Result<TransactionResponse, FedError> = self
                .call(
                    domain,
                    Method::PUT,
                    &format!("{PREFIX}/send/{txn_id}"),
                    Some(&txn),
                )
                .await;
            match res {
                Ok(r) => {
                    for (id, result) in r.results {
                        if let koksha_proto::federation::EventResult::Err(e) = result {
                            tracing::info!(%domain, event = %id, "event rejected: {}", e.message);
                        }
                    }
                }
                // An invalid transaction will not pass on a retry either: drop it so the queue does
                // not get stuck.
                Err(FedError::Remote(e)) if e.code == ErrorCode::BadRequest => {
                    tracing::error!(%domain, %txn_id, "transaction rejected: {}", e.message);
                }
                Err(e) => return Err(e),
            }
        }
        self.storage()
            .outbox_done(domain, last)
            .map_err(|e| FedError::Unavailable(e.to_string()))?;
        let left = self
            .storage()
            .outbox_len(domain)
            .map_err(|e| FedError::Unavailable(e.to_string()))?;
        Ok(left > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_to_an_hour() {
        assert_eq!(backoff_ms(1), 30_000);
        assert_eq!(backoff_ms(2), 60_000);
        assert_eq!(backoff_ms(3), 120_000);
        assert_eq!(backoff_ms(8), 3_600_000);
        assert_eq!(backoff_ms(100), 3_600_000);
    }
}
