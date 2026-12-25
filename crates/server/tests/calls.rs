//! Calls (spec 07): join, leave, decline, the LiveKit token, stream events.

mod common;

use axum::http::StatusCode;
use common::{Account, TestServer};
use koksha_proto::call::{CallResponse, JoinCallResponse, StreamLoad};
use koksha_proto::contacts::NewContactRequest;
use koksha_proto::event::SyncResponse;
use koksha_proto::room::{CreateRoomRequest, RoomKind, RoomSummary};
use koksha_proto::{ErrorCode, Event};
use koksha_server::config::{Config, LivekitConfig};
use serde_json::json;

const ANNA: &str = "anna@test.local";
const BORIS: &str = "boris@test.local";

struct World {
    s: TestServer,
    anna: String,
    boris: String,
    dm: String,
}

impl World {
    async fn new(calls: bool) -> Self {
        Self::with(|c| {
            if !calls {
                c.livekit = None;
            }
        })
        .await
    }

    async fn with(change: impl FnOnce(&mut Config)) -> Self {
        let s = TestServer::with(|c| {
            c.livekit = Some(LivekitConfig {
                url: "wss://lk.test".into(),
                key: "key".into(),
                secret: "secret".into(),
            });
            change(c);
        });
        let anna = Account::new("anna", 1).register(&s).await;
        let boris = Account::new("boris", 2).register(&s).await;
        for (from, to) in [(&anna, BORIS), (&boris, ANNA)] {
            let r = s
                .post(
                    "/api/v0/contacts/requests",
                    Some(from),
                    NewContactRequest {
                        to: to.into(),
                        note: None,
                        code: None,
                    },
                )
                .await;
            assert_eq!(r.status, StatusCode::OK);
        }
        let r = s
            .post(
                "/api/v0/rooms",
                Some(&anna),
                CreateRoomRequest {
                    kind: RoomKind::Dm,
                    members: vec![BORIS.into()],
                    name: None,
                    parent: None,
                    voice: false,
                    private: false,
                },
            )
            .await;
        let dm = r.json::<RoomSummary>().room_id;
        Self { s, anna, boris, dm }
    }

    fn path(&self, tail: &str) -> String {
        format!("/api/v0/rooms/{}/call{tail}", self.dm)
    }

    async fn calls_in_stream(&self, token: &str) -> Vec<Event> {
        let r: SyncResponse = self.s.get("/api/v0/sync?since=0", Some(token)).await.json();
        r.items
            .into_iter()
            .map(|i| i.event)
            .filter(|e| matches!(e, Event::Call { .. } | Event::CallDeclined { .. }))
            .collect()
    }
}

#[tokio::test]
async fn calls_are_off_without_livekit() {
    let w = World::new(false).await;
    let r = w.s.post(&w.path("/join"), Some(&w.anna), json!({})).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(r.error(), ErrorCode::Forbidden);
    let info: serde_json::Value = w.s.get("/api/info", None).await.json();
    assert_eq!(info["calls"], false);
}

#[tokio::test]
async fn join_ring_decline_and_leave() {
    let w = World::new(true).await;
    let info: serde_json::Value = w.s.get("/api/info", None).await.json();
    assert_eq!(info["calls"], true);

    let r = w.s.post(&w.path("/join"), Some(&w.anna), json!({})).await;
    assert_eq!(r.status, StatusCode::OK);
    let joined: JoinCallResponse = r.json();
    assert_eq!(joined.call.started_by, ANNA);
    assert_eq!(joined.livekit.url, "wss://lk.test");
    assert!(joined.livekit.room.starts_with("koksha_"));
    assert_eq!(joined.livekit.token.split('.').count(), 3);

    // Boris sees the incoming call both in the stream and by a request.
    let events = w.calls_in_stream(&w.boris).await;
    assert!(matches!(&events[..], [Event::Call { call: Some(c), .. }] if c.members.len() == 1));
    let now: CallResponse = w.s.get(&w.path(""), Some(&w.boris)).await.json();
    let call_id = now.call.expect("call").call_id;

    let r =
        w.s.post(
            &w.path("/decline"),
            Some(&w.boris),
            json!({ "call_id": call_id }),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let events = w.calls_in_stream(&w.anna).await;
    assert!(matches!(events.last(), Some(Event::CallDeclined { user, .. }) if user == BORIS));

    // Ping from a device in the call passes, from a foreign one does not.
    assert_eq!(
        w.s.post(&w.path("/ping"), Some(&w.anna), json!({}))
            .await
            .status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        w.s.post(&w.path("/ping"), Some(&w.boris), json!({}))
            .await
            .status,
        StatusCode::NOT_FOUND
    );

    let left: CallResponse =
        w.s.post(&w.path("/leave"), Some(&w.anna), json!({}))
            .await
            .json();
    assert_eq!(left.call, None);
    let events = w.calls_in_stream(&w.boris).await;
    assert!(matches!(
        events.last(),
        Some(Event::Call { call: None, .. })
    ));
}

#[tokio::test]
async fn streams_are_told_how_much_they_may_take() {
    let w = World::new(true).await;
    let ask = async |token: &str, kbps: u32| {
        w.s.post(&w.path("/stream"), Some(token), json!({ "kbps": kbps }))
            .await
    };
    assert_eq!(ask(&w.anna, 8_000).await.status, StatusCode::NOT_FOUND);
    for token in [&w.anna, &w.boris] {
        w.s.post(&w.path("/join"), Some(token), json!({})).await;
    }
    let one: StreamLoad = ask(&w.anna, 80_000).await.json();
    assert_eq!(one.kbps, Some(80_000));
    let two: StreamLoad = ask(&w.boris, 80_000).await.json();
    assert_eq!(two.kbps, Some(42_500));

    let free = World::with(|c| c.call_kbps = None).await;
    free.s
        .post(&free.path("/join"), Some(&free.anna), json!({}))
        .await;
    let r = free
        .s
        .post(
            &free.path("/stream"),
            Some(&free.anna),
            json!({ "kbps": 900_000 }),
        )
        .await;
    assert_eq!(r.json::<StreamLoad>().kbps, None, "no limit");
}

#[tokio::test]
async fn silent_device_is_dropped() {
    let w = World::new(true).await;
    w.s.post(&w.path("/join"), Some(&w.anna), json!({})).await;
    // Time cannot be turned back: remove everyone silent since "the future".
    let changes = w.s.state.calls.expire(i64::MAX, 0);
    assert_eq!(changes.len(), 1);
    assert!(w.s.state.calls.get(&w.dm).is_none());
}

#[tokio::test]
async fn strangers_cannot_join() {
    let w = World::new(true).await;
    let oleg = Account::new("oleg", 3).register(&w.s).await;
    let r = w.s.post(&w.path("/join"), Some(&oleg), json!({})).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}
