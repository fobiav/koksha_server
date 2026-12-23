//! Spaces with channels (spec 03 §3.9): creation, channels, joining by an invite, private channels,
//! roles, leaving, on one server and between servers.

mod common;

use axum::http::StatusCode;
use common::{Account, Net, TestServer};
use koksha_proto::ErrorCode;
use koksha_proto::room::SendEventResponse;
use koksha_proto::room::{
    EventsPage, Membership, Role, RoomKind, RoomState, RoomSummary, RoomsResponse, SpaceInvite,
};
use serde_json::json;

async fn rooms(s: &TestServer, token: &str) -> Vec<RoomSummary> {
    s.get("/api/v0/rooms", Some(token))
        .await
        .json::<RoomsResponse>()
        .rooms
}

/// Channels of a space as this user sees them, in order.
async fn channels(s: &TestServer, token: &str, space: &str) -> Vec<RoomSummary> {
    let mut list: Vec<RoomSummary> = rooms(s, token)
        .await
        .into_iter()
        .filter(|r| r.channel.as_ref().is_some_and(|c| c.parent == space))
        .collect();
    list.sort_by_key(|r| r.channel.as_ref().map_or(0, |c| c.position));
    list
}

async fn create_space(s: &TestServer, token: &str, name: &str) -> RoomSummary {
    let r = s
        .post(
            "/api/v0/rooms",
            Some(token),
            json!({"kind": "space", "name": name}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    r.json()
}

async fn invite_code(s: &TestServer, token: &str, space: &str) -> String {
    let r = s
        .get(&format!("/api/v0/spaces/{space}/invite"), Some(token))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    r.json::<SpaceInvite>().code
}

async fn send(s: &TestServer, token: &str, room: &str, txn: &str) -> StatusCode {
    s.put(
        &format!("/api/v0/rooms/{room}/send/{txn}"),
        token,
        json!({"type": "message", "content": {"ciphertext": "x"}}),
    )
    .await
    .status
}

#[tokio::test]
async fn space_with_channels_on_one_server() {
    let s = TestServer::new();
    let alice = Account::new("alice", 1).register(&s).await;
    let bob = Account::new("bob", 2).register(&s).await;

    let space = create_space(&s, &alice, "Friends").await;
    assert_eq!(space.kind, RoomKind::Space);
    assert_eq!(space.my_role, Role::Owner);
    let id = space.room_id.clone();
    let list = channels(&s, &alice, &id).await;
    assert_eq!(list.len(), 2, "general and voice: {list:?}");
    assert_eq!(list[0].name.as_deref(), Some("general"));
    assert!(list[1].channel.as_ref().expect("channel").voice);
    assert_eq!(list[0].my_role, Role::Owner);

    // Nobody writes in the space itself.
    assert_eq!(send(&s, &alice, &id, "t0").await, StatusCode::FORBIDDEN);

    // Joining by a code: a wrong one is refused, the right one lets into the space and all open
    // channels.
    let code = invite_code(&s, &alice, &id).await;
    let bad = s
        .post(
            "/api/v0/spaces/join",
            Some(&bob),
            json!({"space": id, "code": "wrong"}),
        )
        .await;
    assert_eq!(bad.error(), ErrorCode::Forbidden);
    let r = s
        .post(
            "/api/v0/spaces/join",
            Some(&bob),
            json!({"space": id, "code": code}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.json::<RoomSummary>().my_role, Role::Member);
    let bob_channels = channels(&s, &bob, &id).await;
    assert_eq!(bob_channels.len(), 2);
    let general = bob_channels[0].room_id.clone();
    assert_eq!(send(&s, &bob, &general, "t1").await, StatusCode::OK);

    // A member does not create channels; a new open channel is given to everyone.
    let denied = s
        .post(
            "/api/v0/rooms",
            Some(&bob),
            json!({"kind": "channel", "parent": id, "name": "mine"}),
        )
        .await;
    assert_eq!(denied.error(), ErrorCode::Forbidden);
    let news: RoomSummary = s
        .post(
            "/api/v0/rooms",
            Some(&alice),
            json!({"kind": "channel", "parent": id, "name": "news"}),
        )
        .await
        .json();
    assert_eq!(news.channel.as_ref().expect("channel").position, 2);
    assert_eq!(channels(&s, &bob, &id).await.len(), 3);

    // A private channel is seen only by the listed members and administrators.
    let secret: RoomSummary = s
        .post(
            "/api/v0/rooms",
            Some(&alice),
            json!({"kind": "channel", "parent": id, "name": "staff", "private": true}),
        )
        .await
        .json();
    assert_eq!(channels(&s, &bob, &id).await.len(), 3);
    // Nobody is removed from an open channel, and a channel is not left separately.
    let kick = s
        .delete(
            &format!("/api/v0/rooms/{general}/members/bob@test.local"),
            &alice,
        )
        .await;
    assert_eq!(kick.error(), ErrorCode::Forbidden);
    let leave = s
        .delete(
            &format!("/api/v0/rooms/{general}/members/bob@test.local"),
            &bob,
        )
        .await;
    assert_eq!(leave.error(), ErrorCode::Forbidden);

    // A role in the space passes to channels, an administrator sees private ones.
    let r = s
        .put(
            &format!("/api/v0/rooms/{id}/members/bob@test.local/role"),
            &alice,
            json!({"role": "admin"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    let st: RoomState = s
        .get(&format!("/api/v0/rooms/{general}"), Some(&bob))
        .await
        .json();
    let bob_m = st
        .members
        .iter()
        .find(|m| m.user == "bob@test.local")
        .expect("bob");
    assert_eq!(bob_m.role, Role::Admin);
    // An administrator is added to a private channel explicitly (joining by a code gives it only at
    // the moment of joining).
    let r = s
        .put(
            &format!("/api/v0/rooms/{}/members/bob@test.local", secret.room_id),
            &alice,
            json!({}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    assert_eq!(channels(&s, &bob, &id).await.len(), 4);

    // The order of a channel changes.
    let r = s
        .call(
            axum::http::Method::PATCH,
            &format!("/api/v0/rooms/{}", news.room_id),
            Some(&alice),
            Some(json!({"position": -1})),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(
        channels(&s, &alice, &id).await[0].name.as_deref(),
        Some("news")
    );

    // Leaving the space means leaving all its channels.
    let r = s
        .delete(&format!("/api/v0/rooms/{id}/members/bob@test.local"), &bob)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    assert!(channels(&s, &bob, &id).await.is_empty());
    assert!(rooms(&s, &bob).await.is_empty());
    let st: RoomState = s
        .get(&format!("/api/v0/rooms/{general}"), Some(&alice))
        .await
        .json();
    assert!(
        st.members
            .iter()
            .any(|m| m.user == "bob@test.local" && m.membership == Membership::Leave)
    );

    // A new code: the old one no longer works.
    let renewed: SpaceInvite = s
        .post(
            &format!("/api/v0/spaces/{id}/invite"),
            Some(&alice),
            json!({}),
        )
        .await
        .json();
    assert_ne!(renewed.code, code);
    let old = s
        .post(
            "/api/v0/spaces/join",
            Some(&bob),
            json!({"space": id, "code": code}),
        )
        .await;
    assert_eq!(old.error(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn space_across_servers() {
    let net = Net::default();
    let a = TestServer::federated(&net, "a.test", |_| {});
    let b = TestServer::federated(&net, "b.test", |_| {});
    let alice = Account::new("alice", 1).on("a.test").register(&a).await;
    let bob = Account::new("bob", 2).on("b.test").register(&b).await;
    let pump = || async {
        for _ in 0..3 {
            a.state.federation.deliver("b.test").await;
            b.state.federation.deliver("a.test").await;
        }
    };

    let space = create_space(&a, &alice, "Club").await;
    let id = space.room_id.clone();
    let code = invite_code(&a, &alice, &id).await;

    // Bob from another server joins by a code, without being Alice's contact.
    let r = b
        .post(
            "/api/v0/spaces/join",
            Some(&bob),
            json!({"space": id, "code": code}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.json::<RoomSummary>().kind, RoomKind::Space);
    let list = channels(&b, &bob, &id).await;
    assert_eq!(list.len(), 2, "{list:?}");
    let general = list[0].room_id.clone();

    // Bob's message goes to the owner and Alice sees it.
    let ev: SendEventResponse = b
        .put(
            &format!("/api/v0/rooms/{general}/send/x1"),
            &bob,
            json!({"type": "message", "content": {"ciphertext": "hello"}}),
        )
        .await
        .json();
    assert!(ev.event_id.ends_with("@a.test"));
    pump().await;
    let page: EventsPage = a
        .get(&format!("/api/v0/rooms/{general}/events"), Some(&alice))
        .await
        .json();
    assert!(page.events.iter().any(|e| e.event_id == ev.event_id));

    // A new channel reaches Bob as a copy with its properties.
    let r = a
        .post(
            "/api/v0/rooms",
            Some(&alice),
            json!({"kind": "channel", "parent": id, "name": "music", "voice": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    pump().await;
    let list = channels(&b, &bob, &id).await;
    assert_eq!(list.len(), 3);
    assert!(list[2].channel.as_ref().expect("channel").voice);

    // Bob is an administrator: he creates a channel through the owner and gets the code.
    let r = a
        .put(
            &format!("/api/v0/rooms/{id}/members/bob@b.test/role"),
            &alice,
            json!({"role": "admin"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump().await;
    let r = b
        .post(
            "/api/v0/rooms",
            Some(&bob),
            json!({"kind": "channel", "parent": id, "name": "from bob"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
    assert_eq!(r.json::<RoomSummary>().name.as_deref(), Some("from bob"));
    assert_eq!(invite_code(&b, &bob, &id).await, code);

    // Bob's leaving removes him from the channels both on his server and at the owner.
    let r = b
        .delete(&format!("/api/v0/rooms/{id}/members/bob@b.test"), &bob)
        .await;
    assert_eq!(r.status, StatusCode::NO_CONTENT, "{:?}", r.body);
    pump().await;
    assert!(channels(&b, &bob, &id).await.is_empty());
    let st: RoomState = a
        .get(&format!("/api/v0/rooms/{general}"), Some(&alice))
        .await
        .json();
    assert!(
        st.members
            .iter()
            .any(|m| m.user == "bob@b.test" && m.membership == Membership::Leave)
    );
}
