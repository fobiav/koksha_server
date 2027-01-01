//! The event bus is the only way to tell users that something changed.
//!
//! A handler that changed data calls [`EventBus::send`] with recipients and an [`Event`]. The bus
//! stores the message in each recipient's stream (except instant ones like `typing`) and passes it
//! to subscribers. Delivery is done by subscribers (client WebSockets). A new way of delivery is a
//! new subscriber, handlers do not change.

use std::sync::{Arc, Mutex, MutexGuard};

use koksha_proto::{Event, StreamItem};
use tokio::sync::broadcast;

use crate::clock::now_ms;
use crate::storage::{Storage, StorageError};

/// How many broadcasts a slow subscriber can have waiting. One that fell behind reads the missed
/// ones from the stream in the database.
const CAPACITY: usize = 1024;

/// One broadcast: to whom (and at which position of their stream) and what.
#[derive(Debug, Clone)]
pub struct Delivery {
    /// `(user_id, pos)`; instant messages have no `pos`.
    pub recipients: Vec<(i64, Option<i64>)>,
    pub event: Arc<Event>,
}

impl Delivery {
    /// The stream message for a user, if they are among the recipients.
    pub fn item_for(&self, user_id: i64) -> Option<StreamItem> {
        self.recipients
            .iter()
            .find(|(id, _)| *id == user_id)
            .map(|(_, pos)| StreamItem {
                pos: *pos,
                event: (*self.event).clone(),
            })
    }
}

/// Whether the message is instant (not stored and not repeated).
fn is_ephemeral(event: &Event) -> bool {
    matches!(event, Event::Typing { .. } | Event::Presence { .. })
}

#[derive(Clone)]
pub struct EventBus {
    /// `None`: the server has stopped. Locked from getting the positions to the broadcast:
    /// subscribers skip positions lower than the last one sent, so two broadcasts must not overtake
    /// each other.
    tx: Arc<Mutex<Option<broadcast::Sender<Delivery>>>>,
    storage: Storage,
}

impl EventBus {
    pub fn new(storage: Storage) -> Self {
        let (tx, _) = broadcast::channel(CAPACITY);
        Self {
            tx: Arc::new(Mutex::new(Some(tx))),
            storage,
        }
    }

    fn tx(&self) -> MutexGuard<'_, Option<broadcast::Sender<Delivery>>> {
        self.tx.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Sends a message to users of this server (`user_id`).
    pub fn send(&self, users: &[i64], event: Event) -> Result<(), StorageError> {
        if users.is_empty() {
            return Ok(());
        }
        let tx = self.tx();
        let recipients = if is_ephemeral(&event) {
            users.iter().map(|&id| (id, None)).collect()
        } else {
            self.storage
                .push_stream(users, &event, now_ms())?
                .into_iter()
                .map(|(id, pos)| (id, Some(pos)))
                .collect()
        };
        // No subscribers is fine: everything stored comes on connection.
        if let Some(tx) = tx.as_ref() {
            let _ = tx.send(Delivery {
                recipients,
                event: Arc::new(event),
            });
        }
        Ok(())
    }

    /// Subscription to all further broadcasts.
    pub fn subscribe(&self) -> broadcast::Receiver<Delivery> {
        match self.tx().as_ref() {
            Some(tx) => tx.subscribe(),
            None => broadcast::channel(1).1,
        }
    }

    /// The server stops: every subscriber ends after what was already sent, and a client connects
    /// again, to the server started instead of this one.
    pub fn close(&self) {
        self.tx().take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ephemeral_is_delivered_without_pos() {
        let bus = EventBus::new(Storage::in_memory().expect("storage"));
        let mut rx = bus.subscribe();
        bus.send(
            &[7],
            Event::Typing {
                room_id: "!r@a".into(),
                user: "u@a".into(),
                on: true,
            },
        )
        .expect("send");
        let d = rx.recv().await.expect("recv");
        let item = d.item_for(7).expect("for 7");
        assert_eq!(item.pos, None);
        assert!(d.item_for(8).is_none());
    }

    #[tokio::test]
    async fn closing_ends_every_stream() {
        let bus = EventBus::new(Storage::in_memory().expect("storage"));
        let mut before = bus.subscribe();
        bus.clone().close();
        let closed = broadcast::error::RecvError::Closed;
        assert_eq!(before.recv().await.expect_err("closed"), closed);
        let mut after = bus.subscribe();
        assert_eq!(after.recv().await.expect_err("closed"), closed);
    }

    #[test]
    fn simultaneous_broadcasts_keep_the_order_of_positions() {
        const EACH: usize = 100;
        let bus = EventBus::new(Storage::in_memory().expect("storage"));
        let user = 7;
        // The person is not registered here.
        let off = bus
            .storage
            .conn()
            .execute_batch("PRAGMA foreign_keys = OFF");
        off.expect("pragma");
        let mut rx = bus.subscribe();
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..EACH {
                        bus.send(&[user], Event::Prefs).expect("send");
                    }
                });
            }
        });
        let mut last = 0;
        for _ in 0..8 * EACH {
            let item = rx.try_recv().expect("recv").item_for(user).expect("mine");
            let pos = item.pos.expect("stored");
            assert!(pos > last, "{pos} after {last}");
            last = pos;
        }
    }
}
