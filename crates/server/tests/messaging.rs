//! A whole conversation over HTTP and WebSocket: contacts, rooms, events, the stream.

mod common;

use std::time::Duration;

use axum::http::{Method, StatusCode};
use common::{Account, TestServer};
use futures_util::{SinkExt, StreamExt};
use koksha_proto::account::MeResponse;
use koksha_proto::contacts::{
    ContactRequestOutcome, ContactsResponse, NewContactRequest, NewContactResponse,
    UserSearchResponse,
};
use koksha_proto::event::{ServerControl, SyncResponse};
use koksha_proto::room::{
    CreateRoomRequest, EventsPage, Membership, Role, RoomKind, RoomState, RoomSummary,
    RoomsResponse, SendEventRequest, SendEventResponse,
};
use koksha_proto::{Event, StreamItem};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

/// A server with three users: sergey, anna, oleg.
struct World {
    s: TestServer,
    sergey: String,
    anna: String,
    oleg: String,
}

const SERGEY: &str = "sergey@test.local";
const ANNA: &str = "anna@test.local";
const OLEG: &str = "oleg@test.local";

impl World {
    async fn new() -> Self {
        Self::with(|_| {}).await
    }

    async fn with(tweak: impl FnOnce(&mut koksha_server::config::Config)) -> Self {
        let s = TestServer::with(tweak);
        let sergey = Account::new("sergey", 1).register(&s).await;
        let anna = Account::new("anna", 2).register(&s).await;
        let oleg = Account::new("oleg", 3).register(&s).await;
        Self {
            s,
            sergey,
            anna,
            oleg,
        }
    }

    async fn request(&self, token: &str, to: &str) -> ContactRequestOutcome {
        let r = self
            .s
            .post(
                "/api/v0/contacts/requests",
                Some(token),
                NewContactRequest {
                    to: to.into(),
                    note: Some("hello".into()),
                    code: None,
                },
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
        r.json::<NewContactResponse>().outcome
    }

    async fn contacts(&self, token: &str) -> ContactsResponse {
        self.s.get("/api/v0/contacts", Some(token)).await.json()
    }

    /// Makes two people mutual contacts (a request and a counter-request).
    async fn befriend(&self, a: &str, b: &str, b_addr: &str, a_addr: &str) {
        assert_eq!(
            self.request(a, b_addr).await,
            ContactRequestOutcome::Pending
        );
        assert_eq!(
            self.request(b, a_addr).await,
            ContactRequestOutcome::Accepted
        );
    }

    async fn create(
        &self,
        token: &str,
        kind: RoomKind,
        members: &[&str],
        name: Option<&str>,
    ) -> common::Reply {
        self.s
            .post(
                "/api/v0/rooms",
                Some(token),
                CreateRoomRequest {
                    kind,
                    members: members.iter().map(|m| (*m).to_owned()).collect(),
                    name: name.map(str::to_owned),
                    parent: None,
                    voice: false,
                    private: false,
                },
            )
            .await
    }

    async fn room(
        &self,
        token: &str,
        kind: RoomKind,
        members: &[&str],
        name: Option<&str>,
    ) -> String {
        let r = self.create(token, kind, members, name).await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
        r.json::<RoomSummary>().room_id
    }

    async fn send_raw(
        &self,
        token: &str,
        room: &str,
        txn: &str,
        kind: &str,
        content: Value,
    ) -> common::Reply {
        self.s
            .put(
                &format!("/api/v0/rooms/{room}/send/{txn}"),
                token,
                SendEventRequest {
                    kind: kind.into(),
                    content,
                },
            )
            .await
    }

    async fn send(&self, token: &str, room: &str, txn: &str, body: &str) -> String {
        let r = self
            .send_raw(token, room, txn, "message", json!({ "body": body }))
            .await;
        assert_eq!(
            r.status,
            StatusCode::OK,
            "{}",
            String::from_utf8_lossy(&r.body)
        );
        r.json::<SendEventResponse>().event_id
    }

    async fn history(&self, token: &str, room: &str) -> EventsPage {
        self.s
            .get(&format!("/api/v0/rooms/{room}/events"), Some(token))
            .await
            .json()
    }

    async fn rooms(&self, token: &str) -> Vec<RoomSummary> {
        self.s
            .get("/api/v0/rooms", Some(token))
            .await
            .json::<RoomsResponse>()
            .rooms
    }
}

fn messages(page: &EventsPage) -> Vec<String> {
    page.events
        .iter()
        .filter(|e| e.kind == "message")
        .map(|e| e.content["body"].as_str().unwrap_or("—").to_owned())
        .collect()
}

#[tokio::test]
async fn contact_request_accept_decline_and_remove() {
    let w = World::new().await;
    assert_eq!(
        w.request(&w.sergey, ANNA).await,
        ContactRequestOutcome::Pending
    );

    let anna = w.contacts(&w.anna).await;
    assert_eq!(anna.incoming.len(), 1);
    assert_eq!(anna.incoming[0].from, SERGEY);
    assert_eq!(anna.incoming[0].note.as_deref(), Some("hello"));
    assert_eq!(w.contacts(&w.sergey).await.outgoing.len(), 1);

    let r =
        w.s.call(
            Method::POST,
            &format!("/api/v0/contacts/requests/{}/accept", anna.incoming[0].id),
            Some(&w.anna),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let sergey = w.contacts(&w.sergey).await;
    assert_eq!(sergey.contacts.len(), 1);
    assert_eq!(sergey.contacts[0].user, ANNA);
    assert!(sergey.outgoing.is_empty());

    // Oleg sends and withdraws a request.
    w.request(&w.oleg, ANNA).await;
    let id = w.contacts(&w.oleg).await.outgoing[0].id.clone();
    let r =
        w.s.call(
            Method::POST,
            &format!("/api/v0/contacts/requests/{id}/decline"),
            Some(&w.oleg),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(w.contacts(&w.anna).await.incoming.is_empty());

    let r =
        w.s.delete(&format!("/api/v0/contacts/{ANNA}"), &w.sergey)
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert!(w.contacts(&w.sergey).await.contacts.is_empty());
    // Anna still has Sergey in contacts: a new request is accepted at once.
    assert_eq!(
        w.request(&w.sergey, ANNA).await,
        ContactRequestOutcome::Accepted
    );
}

#[tokio::test]
async fn dm_needs_contact_and_is_not_duplicated() {
    let w = World::new().await;
    let r = w.create(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let a = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let b = w.room(&w.anna, RoomKind::Dm, &[SERGEY], None).await;
    assert_eq!(a, b);

    let saved1 = w.room(&w.sergey, RoomKind::Saved, &[], None).await;
    let saved2 = w.room(&w.sergey, RoomKind::Saved, &[], None).await;
    assert_eq!(saved1, saved2);

    let rooms = w.rooms(&w.anna).await;
    assert_eq!(rooms.len(), 1);
    assert_eq!(rooms[0].peer.as_deref(), Some(SERGEY));

    // Someone else's room is not visible.
    let r = w.s.get(&format!("/api/v0/rooms/{a}"), Some(&w.oleg)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn send_history_txn_unread_and_read() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;

    let first = w.send(&w.sergey, &room, "t1", "first").await;
    let again = w.send(&w.sergey, &room, "t1", "first").await;
    assert_eq!(
        first, again,
        "a repeated txn_id does not create a second event"
    );
    let second = w.send(&w.sergey, &room, "t2", "second").await;

    assert_eq!(
        messages(&w.history(&w.anna, &room).await),
        ["second", "first"]
    );

    let anna_room = &w.rooms(&w.anna).await[0];
    assert_eq!(anna_room.unread, 2);
    assert_eq!(
        anna_room.last_event.as_ref().map(|e| &e.event_id),
        Some(&second)
    );

    let r =
        w.s.post(
            &format!("/api/v0/rooms/{room}/read"),
            Some(&w.anna),
            json!({ "event_id": first }),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(w.rooms(&w.anna).await[0].unread, 1);
    assert_eq!(w.rooms(&w.sergey).await[0].unread, 0);

    // A state type cannot be sent through send.
    let r = w
        .send_raw(&w.sergey, &room, "t3", "member", json!({}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn history_pages() {
    let w = World::new().await;
    let room = w.room(&w.sergey, RoomKind::Saved, &[], None).await;
    for i in 0..5 {
        w.send(&w.sergey, &room, &format!("p{i}"), &format!("№{i}"))
            .await;
    }
    let page: EventsPage =
        w.s.get(
            &format!("/api/v0/rooms/{room}/events?limit=3"),
            Some(&w.sergey),
        )
        .await
        .json();
    assert_eq!(messages(&page), ["№4", "№3", "№2"]);
    let before = page.next_before.expect("there is more");
    let rest: EventsPage =
        w.s.get(
            &format!("/api/v0/rooms/{room}/events?limit=3&before={before}"),
            Some(&w.sergey),
        )
        .await
        .json();
    assert_eq!(messages(&rest), ["№1", "№0"]);
}

#[tokio::test]
async fn block_stops_dm_and_hides_from_search() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    w.send(&w.sergey, &room, "a", "before the block").await;

    let r =
        w.s.put(&format!("/api/v0/blocks/{SERGEY}"), &w.anna, json!({}))
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = w
        .send_raw(&w.sergey, &room, "b", "message", json!({"body": "after"}))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(w.contacts(&w.anna).await.blocked, [SERGEY]);

    let found: UserSearchResponse =
        w.s.get(&format!("/api/v0/users/search?q={ANNA}"), Some(&w.sergey))
            .await
            .json();
    assert!(found.users.is_empty());

    let r =
        w.s.delete(&format!("/api/v0/blocks/{SERGEY}"), &w.anna)
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    w.send(&w.sergey, &room, "c", "again").await;
}

#[tokio::test]
async fn search_respects_discoverable() {
    let w = World::new().await;
    let search = |q: &'static str| {
        let w = &w;
        async move {
            w.s.get(&format!("/api/v0/users/search?q={q}"), Some(&w.sergey))
                .await
                .json::<UserSearchResponse>()
                .users
                .into_iter()
                .map(|p| p.user)
                .collect::<Vec<_>>()
        }
    };
    assert!(search("an").await.is_empty());
    assert_eq!(search("anna@test.local").await, [ANNA]);
    w.s.put("/api/v0/me/prefs", &w.anna, json!({"discoverable": true}))
        .await;
    assert_eq!(search("an").await, [ANNA]);
    assert_eq!(search("Test").await, [ANNA], "by display name");
}

#[tokio::test]
async fn group_roles_invite_kick_leave() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;

    // Oleg is not a contact: he cannot be added at once.
    let r = w
        .create(&w.sergey, RoomKind::Group, &[ANNA, OLEG], Some("Friends"))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let room = w
        .room(&w.sergey, RoomKind::Group, &[ANNA], Some("Friends"))
        .await;

    // Anna (a member) cannot rename.
    let r =
        w.s.call(
            Method::PATCH,
            &format!("/api/v0/rooms/{room}"),
            Some(&w.anna),
            Some(json!({"name": "New"})),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Anna and Oleg are contacts; Anna adds Oleg.
    w.befriend(&w.anna, &w.oleg, OLEG, ANNA).await;
    let r =
        w.s.put(
            &format!("/api/v0/rooms/{room}/members/{OLEG}"),
            &w.anna,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    w.send(&w.oleg, &room, "o1", "I am here").await;

    // Now Sergey and Oleg share a group: he can create a direct chat.
    w.room(&w.sergey, RoomKind::Dm, &[OLEG], None).await;

    // Anna cannot remove Oleg (equal roles), Sergey can.
    let kick = |by: &str| {
        let path = format!("/api/v0/rooms/{room}/members/{OLEG}");
        let by = by.to_owned();
        let w = &w;
        async move { w.s.delete(&path, &by).await.status }
    };
    assert_eq!(kick(&w.anna).await, StatusCode::FORBIDDEN);
    assert_eq!(kick(&w.sergey).await, StatusCode::NO_CONTENT);
    let r =
        w.s.get(&format!("/api/v0/rooms/{room}"), Some(&w.oleg))
            .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // The owner leaves: the role passes to Anna.
    let r =
        w.s.delete(&format!("/api/v0/rooms/{room}/members/{SERGEY}"), &w.sergey)
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let state: RoomState =
        w.s.get(&format!("/api/v0/rooms/{room}"), Some(&w.anna))
            .await
            .json();
    let role_of = |u: &str| {
        state
            .members
            .iter()
            .find(|m| m.user == u)
            .map(|m| (m.role, m.membership))
    };
    assert_eq!(role_of(ANNA), Some((Role::Owner, Membership::Join)));
    assert_eq!(role_of(SERGEY).map(|x| x.1), Some(Membership::Leave));
    assert_eq!(role_of(OLEG).map(|x| x.1), Some(Membership::Kick));
    assert_eq!(
        w.rooms(&w.sergey).await.len(),
        1,
        "only the direct chat with Oleg is left"
    );
}

#[tokio::test]
async fn edit_redact_reaction_rules() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let msg = w.send(&w.sergey, &room, "m", "secret").await;

    let r = w
        .send_raw(
            &w.anna,
            &room,
            "e",
            "edit",
            json!({"target": msg, "new_content": {}}),
        )
        .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "others' messages cannot be edited"
    );
    let r = w
        .send_raw(&w.anna, &room, "x", "redact", json!({"target": msg}))
        .await;
    assert_eq!(
        r.status,
        StatusCode::FORBIDDEN,
        "others' messages in a direct chat cannot be deleted"
    );
    let r = w
        .send_raw(
            &w.anna,
            &room,
            "r",
            "reaction",
            json!({"target": msg, "key": "👍"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let r = w
        .send_raw(&w.sergey, &room, "d", "redact", json!({"target": msg}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // A repeat with the same txn_id: the same answer although the target is deleted already.
    let again = w
        .send_raw(&w.sergey, &room, "d", "redact", json!({"target": msg}))
        .await;
    assert_eq!(again.status, StatusCode::OK);

    let page = w.history(&w.anna, &room).await;
    let original = page.events.iter().find(|e| e.event_id == msg).expect("msg");
    assert!(original.redacted);
    assert_eq!(original.content, json!({}));
}

#[tokio::test]
async fn sync_returns_stream_in_order() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let start: SyncResponse = w.s.get("/api/v0/sync", Some(&w.anna)).await.json();
    assert!(
        start
            .items
            .iter()
            .any(|i| matches!(i.event, Event::Contacts)),
        "contact changes in the stream"
    );
    let ev = w.send(&w.sergey, &room, "s", "hello").await;

    let next: SyncResponse =
        w.s.get(&format!("/api/v0/sync?since={}", start.pos), Some(&w.anna))
            .await
            .json();
    assert_eq!(next.items.len(), 1);
    match &next.items[0].event {
        Event::Event { event } => assert_eq!(event.event_id, ev),
        other => panic!("an event expected, got {other:?}"),
    }
    assert!(next.pos > start.pos);
    assert!(!next.more);
}

async fn ws_next(
    ws: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Value {
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
            .await
            .expect("a message in time")
            .expect("the stream is open")
            .expect("no errors");
        if let Message::Text(t) = msg {
            return serde_json::from_str(&t).expect("json");
        }
    }
}

#[tokio::test]
async fn websocket_backlog_live_and_typing() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let early = w.send(&w.sergey, &room, "w1", "before connecting").await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = w.s.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await });

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/v0/ws"))
        .await
        .expect("connect");
    ws.send(Message::Text(
        json!({"t": "auth", "token": w.anna, "since": 0})
            .to_string()
            .into(),
    ))
    .await
    .expect("auth");

    // First the missed items, then ready.
    let mut saw_early = false;
    loop {
        let v = ws_next(&mut ws).await;
        if v["t"] == "ready" {
            break;
        }
        let item: StreamItem = serde_json::from_value(v).expect("item");
        if let Event::Event { event } = item.event {
            saw_early |= event.event_id == early;
        }
    }
    assert!(saw_early);

    let live = w.send(&w.sergey, &room, "w2", "live").await;
    let v = ws_next(&mut ws).await;
    assert_eq!(v["t"], "event");
    assert_eq!(v["event"]["event_id"], live);
    assert!(v["pos"].is_i64());

    // Ping, and typing from Anna goes to Sergey, not to herself.
    ws.send(Message::Text(json!({"t": "ping"}).to_string().into()))
        .await
        .expect("ping");
    let pong: ServerControl = serde_json::from_value(ws_next(&mut ws).await).expect("pong");
    assert_eq!(pong, ServerControl::Pong);

    let (mut ws2, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/v0/ws"))
        .await
        .expect("connect");
    let head: SyncResponse =
        w.s.get("/api/v0/sync?limit=1000", Some(&w.sergey))
            .await
            .json();
    ws2.send(Message::Text(
        json!({"t": "auth", "token": w.sergey, "since": head.pos})
            .to_string()
            .into(),
    ))
    .await
    .expect("auth");
    assert_eq!(ws_next(&mut ws2).await["t"], "ready");
    ws.send(Message::Text(
        json!({"t": "typing", "room_id": room, "on": true})
            .to_string()
            .into(),
    ))
    .await
    .expect("typing");
    let v = ws_next(&mut ws2).await;
    assert_eq!(v["t"], "typing");
    assert_eq!(v["user"], ANNA);
    assert!(v.get("pos").is_none());
}

#[tokio::test]
async fn websocket_rejects_bad_token() {
    let w = World::new().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = w.s.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/v0/ws"))
        .await
        .expect("connect");
    ws.send(Message::Text(
        json!({"t": "auth", "token": "nope"}).to_string().into(),
    ))
    .await
    .expect("send");
    let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("in time");
    assert!(matches!(msg, Some(Ok(Message::Close(Some(_))))), "{msg:?}");
    let _ = w.oleg;
}

async fn summary(w: &World, token: &str, room: &str) -> RoomSummary {
    let rooms: RoomsResponse = w.s.get("/api/v0/rooms", Some(token)).await.json();
    rooms
        .rooms
        .into_iter()
        .find(|r| r.room_id == room)
        .expect("room")
}

#[tokio::test]
async fn hidden_read_receipts() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let first = w.send(&w.sergey, &room, "r1", "one").await;

    // Anna hid her marks: only she sees her "read".
    let r =
        w.s.put("/api/v0/me/prefs", &w.anna, json!({"receipts": false}))
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let head: SyncResponse =
        w.s.get("/api/v0/sync?limit=1000", Some(&w.sergey))
            .await
            .json();
    let r =
        w.s.post(
            &format!("/api/v0/rooms/{room}/read"),
            Some(&w.anna),
            json!({"event_id": first}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    assert_eq!(summary(&w, &w.anna, &room).await.unread, 0);
    assert_eq!(summary(&w, &w.sergey, &room).await.others_read_seq, 0);
    let after: SyncResponse =
        w.s.get(&format!("/api/v0/sync?since={}", head.pos), Some(&w.sergey))
            .await
            .json();
    assert!(
        !after
            .items
            .iter()
            .any(|i| matches!(i.event, Event::Read { .. })),
        "{after:?}"
    );
    let mine: SyncResponse =
        w.s.get("/api/v0/sync?limit=1000", Some(&w.anna))
            .await
            .json();
    assert!(
        mine.items
            .iter()
            .any(|i| matches!(&i.event, Event::Read { user, .. } if user == ANNA))
    );
    let receipts: Value =
        w.s.get(&format!("/api/v0/rooms/{room}/receipts"), Some(&w.sergey))
            .await
            .json();
    assert_eq!(receipts, json!({"receipts": []}));

    // Turned them on again: the next mark is visible.
    w.s.put("/api/v0/me/prefs", &w.anna, json!({"receipts": true}))
        .await;
    let second = w.send(&w.sergey, &room, "r2", "two").await;
    w.s.post(
        &format!("/api/v0/rooms/{room}/read"),
        Some(&w.anna),
        json!({"event_id": second}),
    )
    .await;
    let s = summary(&w, &w.sergey, &room).await;
    assert_eq!(s.others_read_seq, s.last_event.expect("last").seq);
    let receipts: Value =
        w.s.get(&format!("/api/v0/rooms/{room}/receipts"), Some(&w.sergey))
            .await
            .json();
    assert_eq!(receipts["receipts"][0]["user"], ANNA);
    // Invisible users do not show reading either.
    w.s.put("/api/v0/me/prefs", &w.anna, json!({"status": "invisible"}))
        .await;
    let third = w.send(&w.sergey, &room, "r3", "three").await;
    w.s.post(
        &format!("/api/v0/rooms/{room}/read"),
        Some(&w.anna),
        json!({"event_id": third}),
    )
    .await;
    assert!(
        summary(&w, &w.sergey, &room).await.others_read_seq
            < summary(&w, &w.anna, &room).await.read_seq
    );
}

/// The next stream message of kind `presence`, skipping the others.
async fn next_presence(
    ws: &mut (impl StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin),
) -> Value {
    loop {
        let v = ws_next(ws).await;
        if v["t"] == "presence" {
            assert!(v.get("pos").is_none(), "presence is not stored");
            return v["presence"].clone();
        }
    }
}

#[tokio::test]
async fn presence_online_idle_offline_and_visibility() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let app = w.s.app.clone();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let connect = |mut auth: Value| async move {
        let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/api/v0/ws"))
            .await
            .expect("connect");
        auth["t"] = "auth".into();
        auth["since"] = i64::MAX.into();
        ws.send(Message::Text(auth.to_string().into()))
            .await
            .expect("auth");
        assert_eq!(ws_next(&mut ws).await["t"], "ready");
        ws
    };
    let query = |token: String, users: Vec<&'static str>| {
        let s = &w.s;
        async move {
            let r: Value = s
                .post("/api/v0/presence", Some(&token), json!({ "users": users }))
                .await
                .json();
            r["presence"].as_array().expect("list").clone()
        }
    };

    let mut sergey = connect(json!({"token": w.sergey})).await;
    let mut anna = connect(json!({"token": w.anna})).await;
    let p = next_presence(&mut sergey).await;
    assert_eq!(
        p,
        json!({"user": ANNA, "activity": "online", "status": "online"})
    );

    anna.send(Message::Text(
        json!({"t": "presence", "idle": true}).to_string().into(),
    ))
    .await
    .expect("idle");
    let p = next_presence(&mut sergey).await;
    assert_eq!(p["activity"], "idle");

    // The app is closed, the stream only receives: offline, with the time.
    for (away, activity) in [(true, "offline"), (false, "idle")] {
        let msg = json!({"t": "presence", "idle": true, "away": away});
        anna.send(Message::Text(msg.to_string().into()))
            .await
            .expect("away");
        let p = next_presence(&mut sergey).await;
        assert_eq!(p["activity"], activity);
        assert_eq!(p["last_seen"].is_i64(), away);
    }

    // The status "busy" is visible to those who know the person; Oleg, a stranger, sees only
    // "offline".
    w.s.put("/api/v0/me/prefs", &w.anna, json!({"status": "busy"}))
        .await;
    let p = next_presence(&mut sergey).await;
    assert_eq!(p["status"], "busy");
    let list = query(w.sergey.clone(), vec![ANNA]).await;
    assert_eq!(list[0]["status"], "busy");
    let list = query(w.oleg.clone(), vec![ANNA]).await;
    assert_eq!(list[0], json!({"user": ANNA, "activity": "offline"}));

    // "Nobody": Sergey also sees "offline" without a time.
    w.s.put("/api/v0/me/prefs", &w.anna, json!({"show_online": "none"}))
        .await;
    let p = next_presence(&mut sergey).await;
    assert_eq!(p, json!({"user": ANNA, "activity": "offline"}));
    // …except those Anna allowed.
    w.s.put(
        "/api/v0/me/prefs",
        &w.anna,
        json!({"show_online": "none", "show_online_allow": [SERGEY]}),
    )
    .await;
    let p = next_presence(&mut sergey).await;
    assert_eq!(p["activity"], "idle");

    // She left: "offline" with the last seen time.
    anna.close(None).await.expect("close");
    let p = next_presence(&mut sergey).await;
    assert_eq!(p["activity"], "offline");
    assert!(p["last_seen"].is_i64(), "{p}");

    // Back, now from a phone.
    w.s.put("/api/v0/me/prefs", &w.anna, json!({})).await;
    next_presence(&mut sergey).await;
    let _phone = connect(json!({"token": w.anna, "phone": true})).await;
    let p = next_presence(&mut sergey).await;
    assert_eq!(
        p,
        json!({"user": ANNA, "activity": "online", "status": "online", "phone": true})
    );
    // Its network is gone without a word; Sergey's closed app may be silent.
    let away = json!({"t": "presence", "idle": true, "away": true});
    sergey
        .send(Message::Text(away.to_string().into()))
        .await
        .expect("away");
    while w.s.state.online.count() > 1 {
        tokio::task::yield_now().await;
    }
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(101)).await;
    tokio::time::resume();
    let p = next_presence(&mut sergey).await;
    assert_eq!(p["activity"], "offline");
}

#[tokio::test]
async fn scheduled_messages() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let now = koksha_server::clock::now_ms();
    let body = |at: i64| json!({"type": "message", "content": {"body": "later"}, "send_at": at});

    let r =
        w.s.put(
            &format!("/api/v0/rooms/{room}/schedule/s1"),
            &w.sergey,
            body(now + 1000),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "too soon");
    let r =
        w.s.put(
            &format!("/api/v0/rooms/{room}/schedule/s1"),
            &w.sergey,
            body(now + 60_000),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    let id = r.json::<Value>()["id"].as_str().expect("id").to_owned();
    // A repeat of the same txn is the same scheduled message.
    let again: Value =
        w.s.put(
            &format!("/api/v0/rooms/{room}/schedule/s1"),
            &w.sergey,
            body(now + 60_000),
        )
        .await
        .json();
    assert_eq!(again["id"], id.as_str());
    let other: Value =
        w.s.put(
            &format!("/api/v0/rooms/{room}/schedule/s2"),
            &w.sergey,
            body(now + 120_000),
        )
        .await
        .json();

    let list: Value = w.s.get("/api/v0/scheduled", Some(&w.sergey)).await.json();
    assert_eq!(list["scheduled"].as_array().expect("list").len(), 2);
    let none: Value = w.s.get("/api/v0/scheduled", Some(&w.anna)).await.json();
    assert_eq!(none["scheduled"], json!([]));
    // Someone else's cannot be cancelled, one's own can.
    let other_id = other["id"].as_str().expect("id");
    let r =
        w.s.delete(&format!("/api/v0/scheduled/{other_id}"), &w.anna)
            .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r =
        w.s.delete(&format!("/api/v0/scheduled/{other_id}"), &w.sergey)
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);

    let before = w.history(&w.anna, &room).await.events.len();
    koksha_server::api::send_scheduled(&w.s.state, now + 61_000).await;
    let events = w.history(&w.anna, &room).await.events;
    assert_eq!(events.len(), before + 1);
    assert_eq!(events[0].content["body"], "later");
    assert_eq!(events[0].sender, SERGEY);
    let list: Value = w.s.get("/api/v0/scheduled", Some(&w.sergey)).await.json();
    assert_eq!(list["scheduled"], json!([]));
}

#[tokio::test]
async fn disappearing_messages() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let r = w
        .send_raw(
            &w.sergey,
            &room,
            "d1",
            "message",
            json!({"body": "secret", "ttl": 10}),
        )
        .await;
    let id = r.json::<SendEventResponse>().event_id;
    let viewed = |token: String| {
        let path = format!("/api/v0/rooms/{room}/events/{id}/viewed");
        let s = &w.s;
        async move { s.post(&path, Some(&token), json!({})).await }
    };
    assert_eq!(
        viewed(w.sergey.clone()).await.status,
        StatusCode::BAD_REQUEST,
        "the term is started by the other side"
    );
    let now = koksha_server::clock::now_ms();
    let first: Value = viewed(w.anna.clone()).await.json();
    let at = first["expires_at"].as_i64().expect("expires_at");
    assert!((now + 9_000..=now + 11_000).contains(&at), "{at} vs {now}");
    let second: Value = viewed(w.anna.clone()).await.json();
    assert_eq!(
        second["expires_at"], at,
        "opening again does not move the term"
    );

    koksha_server::api::expire_messages(&w.s.state, at - 1);
    assert!(
        !w.history(&w.anna, &room)
            .await
            .events
            .iter()
            .any(|e| e.event_id == id && e.redacted)
    );
    koksha_server::api::expire_messages(&w.s.state, at + 1);
    let events = w.history(&w.sergey, &room).await.events;
    let erased = events.iter().find(|e| e.event_id == id).expect("msg");
    assert!(erased.redacted, "{erased:?}");
    assert!(
        events
            .iter()
            .any(|e| e.kind == "redact" && e.sender == ANNA)
    );
}

#[tokio::test]
async fn pinned_messages() {
    let w = World::new().await;
    w.befriend(&w.sergey, &w.anna, ANNA, SERGEY).await;
    let room = w.room(&w.sergey, RoomKind::Dm, &[ANNA], None).await;
    let first = w.send(&w.sergey, &room, "m1", "address").await;
    let second = w.send(&w.anna, &room, "m2", "time").await;
    let pins = || async {
        let r: serde_json::Value =
            w.s.get(&format!("/api/v0/rooms/{room}/pins"), Some(&w.anna))
                .await
                .json();
        r["events"]
            .as_array()
            .expect("events")
            .iter()
            .map(|e| e["event_id"].as_str().unwrap_or_default().to_owned())
            .collect::<Vec<_>>()
    };
    let pin = |token: &str, txn: &str, target: &str, on: bool| {
        let (token, txn) = (token.to_owned(), txn.to_owned());
        let content = json!({"target": target, "on": on});
        let (w, room) = (&w, &room);
        async move { w.send_raw(&token, room, &txn, "pin", content).await.status }
    };
    assert_eq!(pin(&w.anna, "p1", &first, true).await, StatusCode::OK);
    assert_eq!(pin(&w.sergey, "p2", &second, true).await, StatusCode::OK);
    assert_eq!(pins().await, [second.clone(), first.clone()]);
    assert_eq!(pin(&w.sergey, "p3", &second, false).await, StatusCode::OK);
    assert_eq!(pins().await, std::slice::from_ref(&first));
    let r = w
        .send_raw(&w.anna, &room, "p4", "pin", json!({"target": first}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "on is required");
    // A deleted message is unpinned by itself.
    let r = w
        .send_raw(&w.sergey, &room, "d", "redact", json!({"target": first}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(pins().await.is_empty());
}

#[tokio::test]
async fn everyone_may_write_to_the_one_who_gets_reports() {
    let w = World::with(|c| c.reports_to = Some(ANNA.into())).await;
    let me: MeResponse = w.s.get("/api/v0/me", Some(&w.oleg)).await.json();
    assert_eq!(me.reports_to.as_deref(), Some(ANNA));

    let r = w.create(&w.anna, RoomKind::Dm, &[OLEG], None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "only towards them");
    let r = w
        .create(&w.oleg, RoomKind::Group, &[ANNA], Some("Group"))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "no right to add them");

    let room = w.room(&w.oleg, RoomKind::Dm, &[ANNA], None).await;
    w.send(&w.oleg, &room, "1", "a report").await;
    w.send(&w.anna, &room, "2", "an answer").await;

    let r =
        w.s.put(&format!("/api/v0/blocks/{OLEG}"), &w.anna, json!({}))
            .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT);
    let r = w
        .send_raw(&w.oleg, &room, "3", "message", json!({"body": "more"}))
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "a block is stronger");
}
