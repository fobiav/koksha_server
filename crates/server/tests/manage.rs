//! Management (spec 03 §3.2, §3.3, §3.9): deleting chats, call records, who read a message, the
//! right to invite and proposals, channel access, personal invites, a participant's microphone,
//! server load.

mod common;

use axum::http::StatusCode;
use common::{Account, Net, Reply, TestServer};
use koksha_proto::account::{MeResponse, ServerStats};
use koksha_proto::call::CallResponse;
use koksha_proto::contacts::{
    ContactsResponse, InviteRight, OneTimeInvite, OneTimeInvites, PersonalInvite,
};
use koksha_proto::discovery::RegistrationMode;
use koksha_proto::room::{
    CallLog, EventsPage, ProposalsResponse, ReadersResponse, RoomKind, RoomSummary, RoomsResponse,
    SendEventResponse, SpaceInvite, event_type,
};
use koksha_proto::{ErrorCode, Event};
use koksha_server::config::LivekitConfig;
use serde_json::json;

const A: &str = "a.test";
const B: &str = "b.test";

fn ok(r: Reply) -> Reply {
    assert!(r.status.is_success(), "{} {:?}", r.status, r.body);
    r
}

fn livekit(c: &mut koksha_server::config::Config) {
    c.livekit = Some(LivekitConfig {
        url: "wss://lk.test".into(),
        key: "key".into(),
        secret: "secret".into(),
    });
}

struct World {
    a: TestServer,
    b: TestServer,
    alice: Account,
    bob: Account,
    alice_t: String,
    bob_t: String,
}

impl World {
    /// Alice and Bob are on different servers and know each other by a personal invite.
    async fn new() -> Self {
        let net = Net::default();
        let a = TestServer::federated(&net, A, livekit);
        let b = TestServer::federated(&net, B, livekit);
        let alice = Account::new("alice", 1).on(A);
        let bob = Account::new("bob", 2).on(B);
        let w = Self {
            alice_t: alice.register(&a).await,
            bob_t: bob.register(&b).await,
            a,
            b,
            alice,
            bob,
        };
        let code = ok(w.a.get("/api/v0/account/invite", Some(&w.alice_t)).await)
            .json::<PersonalInvite>()
            .code;
        ok(w.b
            .post(
                "/api/v0/contacts/requests",
                Some(&w.bob_t),
                json!({"to": w.alice.address(), "code": code}),
            )
            .await);
        w.deliver().await;
        w
    }

    async fn deliver(&self) {
        for _ in 0..3 {
            self.a.state.federation.deliver_due().await;
            self.b.state.federation.deliver_due().await;
        }
    }

    async fn dm(&self) -> String {
        let r = ok(self
            .a
            .post(
                "/api/v0/rooms",
                Some(&self.alice_t),
                json!({"kind": "dm", "members": [self.bob.address()]}),
            )
            .await);
        self.deliver().await;
        r.json::<RoomSummary>().room_id
    }
}

async fn rooms(s: &TestServer, token: &str) -> Vec<RoomSummary> {
    ok(s.get("/api/v0/rooms", Some(token)).await)
        .json::<RoomsResponse>()
        .rooms
}

async fn history(s: &TestServer, token: &str, room: &str) -> EventsPage {
    ok(s.get(&format!("/api/v0/rooms/{room}/events"), Some(token))
        .await)
    .json()
}

async fn send(s: &TestServer, token: &str, room: &str, txn: &str) -> String {
    ok(s.put(
        &format!("/api/v0/rooms/{room}/send/{txn}"),
        token,
        json!({"type": "message", "content": {"ciphertext": "x"}}),
    )
    .await)
    .json::<SendEventResponse>()
    .event_id
}

#[tokio::test]
async fn personal_invite_makes_contacts_across_servers() {
    let w = World::new().await;
    for (s, token, friend) in [
        (&w.a, &w.alice_t, w.bob.address()),
        (&w.b, &w.bob_t, w.alice.address()),
    ] {
        let c: ContactsResponse = s.get("/api/v0/contacts", Some(token)).await.json();
        assert_eq!(c.contacts.len(), 1);
        assert_eq!(c.contacts[0].user, friend);
        assert!(c.incoming.is_empty() && c.outgoing.is_empty());
    }
}

#[tokio::test]
async fn personal_invite_opens_registration() {
    let s = TestServer::with(|c| {
        c.registration = RegistrationMode::Invite;
        c.invite_code = Some("shared".into());
    });
    let mut first = Account::new("anna", 1).register_request();
    first.invite = Some("shared".into());
    let anna: koksha_proto::auth::AuthResponse =
        ok(s.post("/api/v0/auth/register", None, &first).await).json();
    let code = ok(s
        .post("/api/v0/account/invites", Some(&anna.token), json!({}))
        .await)
    .json::<OneTimeInvite>()
    .code;
    let mut second = Account::new("boris", 2).register_request();
    // The server's code was for the first account, the personal one only makes contacts.
    let personal = ok(s.get("/api/v0/account/invite", Some(&anna.token)).await)
        .json::<PersonalInvite>()
        .code;
    for wrong in ["foreign", "shared", &personal] {
        second.invite = Some(wrong.into());
        let r = s.post("/api/v0/auth/register", None, &second).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{wrong}");
    }
    second.invite = Some(code.clone());
    let boris: koksha_proto::auth::AuthResponse =
        ok(s.post("/api/v0/auth/register", None, &second).await).json();
    let c: ContactsResponse = s.get("/api/v0/contacts", Some(&boris.token)).await.json();
    assert_eq!(c.contacts[0].user, "anna@test.local");

    // The same code does not bring a second person.
    let mut third = Account::new("vera", 3).register_request();
    third.invite = Some(code);
    let r = s.post("/api/v0/auth/register", None, &third).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // The first user is the server administrator, the others do not see the load.
    let me: MeResponse = s.get("/api/v0/me", Some(&anna.token)).await.json();
    assert!(me.admin);
    let stats: ServerStats = ok(s.get("/api/v0/admin/stats", Some(&anna.token)).await).json();
    assert_eq!(stats.users, 2);
    assert!(stats.mem_total > 0 && stats.mem_app > 0);
    let r = s.get("/api/v0/admin/stats", Some(&boris.token)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn one_time_invites_only_for_guests_of_the_admin() {
    let s = TestServer::with(|c| {
        c.registration = RegistrationMode::Invite;
        c.invite_code = Some("shared".into());
    });
    let s = &s;
    let join = |name: &'static str, n: u8, code: &str| {
        let mut r = Account::new(name, n).register_request();
        r.invite = Some(code.to_owned());
        async move { s.post("/api/v0/auth/register", None, &r).await }
    };
    let admin = ok(join("admin", 1, "shared").await)
        .json::<koksha_proto::auth::AuthResponse>()
        .token;
    let personal = |token: String| async move {
        ok(s.get("/api/v0/account/invite", Some(&token)).await).json::<PersonalInvite>()
    };
    let once = |token: String| async move {
        s.post("/api/v0/account/invites", Some(&token), json!({}))
            .await
    };
    assert_eq!(personal(admin.clone()).await.right, InviteRight::Once);
    let code = ok(once(admin.clone()).await).json::<OneTimeInvite>().code;
    let anna = ok(join("anna", 2, &code).await)
        .json::<koksha_proto::auth::AuthResponse>()
        .token;
    let p = personal(anna.clone()).await;
    assert_eq!(p.right, InviteRight::Once);
    assert_eq!(
        join("eve", 3, &p.code).await.status,
        StatusCode::FORBIDDEN,
        "only a one-time code brings new people"
    );

    let code = ok(once(anna.clone()).await).json::<OneTimeInvite>().code;
    // A taken name does not spend the code.
    assert_eq!(join("admin", 4, &code).await.status, StatusCode::CONFLICT);
    let boris = ok(join("boris", 5, &code).await)
        .json::<koksha_proto::auth::AuthResponse>()
        .token;
    assert_eq!(join("eve", 6, &code).await.status, StatusCode::FORBIDDEN);
    let c: ContactsResponse = s.get("/api/v0/contacts", Some(&boris)).await.json();
    assert_eq!(c.contacts[0].user, "anna@test.local");

    // A guest of a guest does not invite until the administrator allows it.
    assert_eq!(personal(boris.clone()).await.right, InviteRight::None);
    assert_eq!(once(boris.clone()).await.status, StatusCode::FORBIDDEN);
    ok(s.put(
        "/api/v0/admin/users/boris",
        &admin,
        json!({"can_invite": true}),
    )
    .await);
    ok(once(boris.clone()).await);

    // A withdrawn code and codes of someone who lost the right do not work.
    let gone = ok(once(anna.clone()).await).json::<OneTimeInvite>().code;
    let left = ok(once(anna.clone()).await).json::<OneTimeInvite>().code;
    ok(s.delete(&format!("/api/v0/account/invites/{gone}"), &anna)
        .await);
    assert_eq!(join("eve", 7, &gone).await.status, StatusCode::FORBIDDEN);
    let list: OneTimeInvites = s.get("/api/v0/account/invites", Some(&anna)).await.json();
    assert_eq!(list.invites.len(), 1);
    // With an account already, a one-time code makes contacts and is spent.
    let r = ok(s
        .post(
            "/api/v0/contacts/requests",
            Some(&admin),
            json!({"to": "anna@test.local", "code": left}),
        )
        .await);
    assert_eq!(r.json::<serde_json::Value>()["outcome"], "accepted");
    let list: OneTimeInvites = s.get("/api/v0/account/invites", Some(&anna)).await.json();
    assert!(list.invites.is_empty());
}

#[tokio::test]
async fn dm_deleted_for_self_comes_back_and_for_both_disappears() {
    let w = World::new().await;
    let dm = w.dm().await;
    send(&w.a, &w.alice_t, &dm, "t1").await;
    w.deliver().await;
    let del = format!("/api/v0/rooms/{dm}/delete");

    ok(w.b.post(&del, Some(&w.bob_t), json!({"scope": "me"})).await);
    assert!(rooms(&w.b, &w.bob_t).await.is_empty());
    assert!(history(&w.b, &w.bob_t, &dm).await.events.is_empty());
    assert_eq!(rooms(&w.a, &w.alice_t).await.len(), 1);

    send(&w.a, &w.alice_t, &dm, "t2").await;
    w.deliver().await;
    let back = rooms(&w.b, &w.bob_t).await;
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].unread, 2, "the read mark was not moved: {back:?}");
    assert_eq!(history(&w.b, &w.bob_t, &dm).await.events.len(), 1);

    // For both sides only with the right password.
    let r =
        w.b.post(&del, Some(&w.bob_t), json!({"scope": "all"}))
            .await;
    assert_eq!(r.error(), ErrorCode::BadRequest);
    let r =
        w.b.post(
            &del,
            Some(&w.bob_t),
            json!({"scope": "all", "auth_secret": w.alice.secret}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);
    ok(w.b
        .post(
            &del,
            Some(&w.bob_t),
            json!({"scope": "all", "auth_secret": w.bob.secret}),
        )
        .await);
    w.deliver().await;
    assert!(rooms(&w.a, &w.alice_t).await.is_empty());
    assert!(w.a.state.storage.room(&dm).expect("db").is_none());
    let sync: koksha_proto::event::SyncResponse =
        w.a.get("/api/v0/sync?since=0", Some(&w.alice_t))
            .await
            .json();
    assert!(sync.items.iter().any(|i| matches!(
        &i.event,
        Event::RoomRemoved { by: Some(by), .. } if *by == w.bob.address()
    )));
    // It can be started again.
    assert_ne!(w.dm().await, dm);
}

#[tokio::test]
async fn call_leaves_a_record_on_both_servers() {
    let w = World::new().await;
    let dm = w.dm().await;
    let call = |t: &str| format!("/api/v0/rooms/{dm}/call/{t}");

    // Bob calls (not from the call's server), Alice does not answer.
    ok(w.b.post(&call("join"), Some(&w.bob_t), json!({})).await);
    ok(w.b.post(&call("leave"), Some(&w.bob_t), json!({})).await);
    w.deliver().await;
    for (s, token, unread) in [(&w.a, &w.alice_t, 1), (&w.b, &w.bob_t, 0)] {
        let page = history(s, token, &dm).await;
        assert_eq!(page.events[0].kind, event_type::CALL_LOG);
        let log: CallLog =
            serde_json::from_value(page.events[0].content.clone()).expect("call.log");
        assert_eq!(log.by, w.bob.address());
        assert!(log.missed());
        assert_eq!(rooms(s, token).await[0].unread, unread);
    }

    // The record cannot be forged.
    let r =
        w.a.put(
            &format!("/api/v0/rooms/{dm}/send/x1"),
            &w.alice_t,
            json!({"type": "call.log", "content": {}}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::BadRequest);
}

#[tokio::test]
async fn readers_know_when() {
    let w = World::new().await;
    let dm = w.dm().await;
    let first = send(&w.a, &w.alice_t, &dm, "t1").await;
    let second = send(&w.a, &w.alice_t, &dm, "t2").await;
    w.deliver().await;
    let readers = |id: String| {
        let path = format!("/api/v0/rooms/{dm}/events/{id}/readers");
        let (a, token) = (&w.a, &w.alice_t);
        async move {
            ok(a.get(&path, Some(token)).await)
                .json::<ReadersResponse>()
                .readers
        }
    };
    assert!(readers(first.clone()).await.is_empty());
    ok(w.b
        .post(
            &format!("/api/v0/rooms/{dm}/read"),
            Some(&w.bob_t),
            json!({"event_id": first}),
        )
        .await);
    w.deliver().await;
    let got = readers(first).await;
    assert_eq!(got[0].user, w.bob.address());
    assert!(got[0].at.is_some());
    assert!(readers(second).await.is_empty());
}

/// Alice has a space, Bob is in it from another server, Vera is the third.
async fn space(w: &World) -> String {
    let id = ok(w
        .a
        .post(
            "/api/v0/rooms",
            Some(&w.alice_t),
            json!({"kind": "space", "name": "Friends"}),
        )
        .await)
    .json::<RoomSummary>()
    .room_id;
    let code = ok(w
        .a
        .get(&format!("/api/v0/spaces/{id}/invite"), Some(&w.alice_t))
        .await)
    .json::<SpaceInvite>()
    .code;
    ok(w.b
        .post(
            "/api/v0/spaces/join",
            Some(&w.bob_t),
            json!({"space": id, "code": code}),
        )
        .await);
    w.deliver().await;
    id
}

#[tokio::test]
async fn proposals_and_invite_right() {
    let w = World::new().await;
    let id = space(&w).await;
    let vera = Account::new("vera", 3).on(B).register(&w.b).await;
    for (from, to) in [(&w.bob_t, "vera@b.test"), (&vera, "bob@b.test")] {
        ok(w.b
            .post("/api/v0/contacts/requests", Some(from), json!({ "to": to }))
            .await);
    }
    let member = |tail: &str| format!("/api/v0/rooms/{id}/{tail}");

    // Bob is not an administrator: he cannot add, but can propose.
    let r =
        w.b.put(&member("members/vera@b.test"), &w.bob_t, json!({}))
            .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);
    ok(w.b
        .put(&member("proposals/vera@b.test"), &w.bob_t, json!({}))
        .await);
    w.deliver().await;
    assert_eq!(
        rooms(&w.a, &w.alice_t)
            .await
            .iter()
            .find(|r| r.room_id == id)
            .expect("space")
            .proposals,
        1
    );
    let list: ProposalsResponse = ok(w.a.get(&member("proposals"), Some(&w.alice_t)).await).json();
    assert_eq!(list.proposals[0].by, w.bob.address());
    let r = w.b.get(&member("proposals"), Some(&w.bob_t)).await;
    assert_eq!(r.error(), ErrorCode::Forbidden);

    // Alice does not know Vera but accepts Bob's proposal.
    ok(w.a
        .post(
            &member("proposals/vera@b.test"),
            Some(&w.alice_t),
            json!({"accept": true}),
        )
        .await);
    w.deliver().await;
    assert!(rooms(&w.b, &vera).await.is_empty(), "only invited");
    // Even Alice cannot add a person without their consent.
    let r =
        w.a.put(&member("members/vera@b.test"), &w.alice_t, json!({}))
            .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);
    let code = ok(w
        .a
        .get(&format!("/api/v0/spaces/{id}/invite"), Some(&w.alice_t))
        .await)
    .json::<SpaceInvite>()
    .code;
    ok(w.b
        .post(
            "/api/v0/spaces/join",
            Some(&vera),
            json!({"space": id, "code": code}),
        )
        .await);
    w.deliver().await;
    assert_eq!(
        rooms(&w.b, &vera).await.len(),
        3,
        "the space and two channels"
    );
    let list: ProposalsResponse = ok(w.a.get(&member("proposals"), Some(&w.alice_t)).await).json();
    assert!(list.proposals.is_empty());

    // With the right to invite Bob adds people himself.
    ok(w.a
        .put(
            &member("members/bob@b.test/invite_right"),
            &w.alice_t,
            json!({"on": true}),
        )
        .await);
    w.deliver().await;
    let mine = rooms(&w.b, &w.bob_t).await;
    assert!(mine.iter().any(|r| r.room_id == id && r.can_invite));
    let code =
        w.b.get(&format!("/api/v0/spaces/{id}/invite"), Some(&w.bob_t))
            .await;
    assert_eq!(code.status, StatusCode::OK);
    let renew =
        w.b.post(
            &format!("/api/v0/spaces/{id}/invite"),
            Some(&w.bob_t),
            json!({}),
        )
        .await;
    assert_eq!(renew.error(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn only_those_allowed_create_channels() {
    let w = World::new().await;
    let id = space(&w).await;
    let create = async |name: &str, private: bool| {
        w.b.post(
            "/api/v0/rooms",
            Some(&w.bob_t),
            json!({"kind": "channel", "parent": id, "name": name, "voice": private, "private": private}),
        )
        .await
    };
    let allowed = async || {
        rooms(&w.b, &w.bob_t)
            .await
            .iter()
            .any(|r| r.room_id == id && r.can_create_channels)
    };
    let right = format!("/api/v0/rooms/{id}/members/bob@b.test/channels_right");

    // An ordinary member neither creates channels nor allows it to himself.
    assert!(!allowed().await);
    assert_eq!(create("mine", false).await.error(), ErrorCode::Forbidden);
    let r = w.b.put(&right, &w.bob_t, json!({"on": true})).await;
    assert_eq!(r.error(), ErrorCode::Forbidden);

    // An administrator allows it: the server of the space and the copy agree.
    ok(w.a.put(&right, &w.alice_t, json!({"on": true})).await);
    w.deliver().await;
    assert!(allowed().await);
    let open: RoomSummary = ok(create("mine", false).await).json();
    let private: RoomSummary = ok(create("den", true).await).json();
    w.deliver().await;
    let alice = rooms(&w.a, &w.alice_t).await;
    for ch in [&open.room_id, &private.room_id] {
        assert!(alice.iter().any(|r| r.room_id == *ch));
    }
    // Managing channels stays with administrators.
    let r =
        w.b.post(
            &format!("/api/v0/rooms/{}/delete", open.room_id),
            Some(&w.bob_t),
            json!({"scope": "all"}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);

    ok(w.a.put(&right, &w.alice_t, json!({"on": false})).await);
    w.deliver().await;
    assert!(!allowed().await);
    assert_eq!(create("more", false).await.error(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn channel_access_and_deleting() {
    let w = World::new().await;
    let id = space(&w).await;
    let general = rooms(&w.a, &w.alice_t)
        .await
        .into_iter()
        .find(|r| r.name.as_deref() == Some("general"))
        .expect("channel")
        .room_id;
    let access = format!("/api/v0/rooms/{general}/access");
    let visible = async || {
        rooms(&w.b, &w.bob_t)
            .await
            .iter()
            .any(|r| r.room_id == general)
    };
    assert!(visible().await);
    let r = w.b.put(&access, &w.bob_t, json!({"private": true})).await;
    assert_eq!(r.error(), ErrorCode::Forbidden);

    ok(w.a.put(&access, &w.alice_t, json!({"private": true})).await);
    w.deliver().await;
    assert!(!visible().await, "the private channel is gone");
    ok(w.a
        .put(
            &access,
            &w.alice_t,
            json!({"private": true, "members": ["bob@b.test"]}),
        )
        .await);
    w.deliver().await;
    assert!(visible().await, "Bob was added to the private one");

    // A channel is deleted by an administrator, a space by its owner with the password.
    let r =
        w.b.post(
            &format!("/api/v0/rooms/{general}/delete"),
            Some(&w.bob_t),
            json!({"scope": "all"}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);
    ok(w.a
        .post(
            &format!("/api/v0/rooms/{general}/delete"),
            Some(&w.alice_t),
            json!({"scope": "all"}),
        )
        .await);
    w.deliver().await;
    assert!(!visible().await);
    ok(w.a
        .post(
            &format!("/api/v0/rooms/{id}/delete"),
            Some(&w.alice_t),
            json!({"scope": "all", "auth_secret": w.alice.secret}),
        )
        .await);
    w.deliver().await;
    for (s, t) in [(&w.a, &w.alice_t), (&w.b, &w.bob_t)] {
        let left = rooms(s, t).await;
        assert!(
            left.iter()
                .all(|r| !matches!(r.kind, RoomKind::Space | RoomKind::Channel)),
            "{left:?}"
        );
    }
}

#[tokio::test]
async fn admin_mutes_in_voice_channel() {
    let w = World::new().await;
    space(&w).await;
    let voice = rooms(&w.a, &w.alice_t)
        .await
        .into_iter()
        .find(|r| r.channel.as_ref().is_some_and(|c| c.voice))
        .expect("voice")
        .room_id;
    let call = format!("/api/v0/rooms/{voice}/call");
    ok(w.a
        .post(&format!("{call}/join"), Some(&w.alice_t), json!({}))
        .await);
    ok(w.b
        .post(&format!("{call}/join"), Some(&w.bob_t), json!({}))
        .await);
    let mute = |user: String| json!({"user": user, "on": true});
    let r =
        w.b.post(
            &format!("{call}/mute"),
            Some(&w.bob_t),
            mute(w.alice.address()),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Forbidden);
    ok(w.a
        .post(
            &format!("{call}/mute"),
            Some(&w.alice_t),
            mute(w.bob.address()),
        )
        .await);
    w.deliver().await;
    let seen: CallResponse = ok(w.b.get(&call, Some(&w.bob_t)).await).json();
    let members = seen.call.expect("in progress").members;
    assert!(
        members
            .iter()
            .all(|m| m.muted == (m.user == w.bob.address()))
    );
}

#[tokio::test]
async fn hidden_real_name_is_searchable() {
    let s = TestServer::new();
    let anna = Account::new("anna", 1).register(&s).await;
    let boris = Account::new("boris", 2).register(&s).await;
    ok(s.put(
        "/api/v0/me/prefs",
        &boris,
        json!({"discoverable": true, "first_name": "Élodie", "last_name": "Müller"}),
    )
    .await);
    for q in ["müller", "Élodie%20Mü", "müller%20élodie", "BOR"] {
        let r = ok(s
            .get(
                &format!("/api/v0/users/search?q={}", encode(q)),
                Some(&anna),
            )
            .await);
        let found: koksha_proto::contacts::UserSearchResponse = r.json();
        assert_eq!(found.users.len(), 1, "{q}");
    }
}

fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'%' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Alice leaves for good; Carol is on her server, Bob is on another one.
async fn delete_alice(erase: bool) {
    let w = World::new().await;
    let carol = Account::new("carol", 3).on(A);
    let carol_t = carol.register(&w.a).await;
    let code = ok(w.a.get("/api/v0/account/invite", Some(&w.alice_t)).await)
        .json::<PersonalInvite>()
        .code;
    ok(w.a
        .post(
            "/api/v0/contacts/requests",
            Some(&carol_t),
            json!({"to": w.alice.address(), "code": code}),
        )
        .await);
    let dm = w.dm().await;
    send(&w.a, &w.alice_t, &dm, "t1").await;
    send(&w.b, &w.bob_t, &dm, "t1").await;
    let group = ok(w
        .a
        .post(
            "/api/v0/rooms",
            Some(&w.alice_t),
            json!({"kind": "group", "name": "G", "members": [w.bob.address(), carol.address()]}),
        )
        .await)
    .json::<RoomSummary>()
    .room_id;
    let alone = ok(w
        .a
        .post(
            "/api/v0/rooms",
            Some(&w.alice_t),
            json!({"kind": "group", "name": "Alone", "members": []}),
        )
        .await)
    .json::<RoomSummary>()
    .room_id;
    let written = send(&w.a, &w.alice_t, &group, "t2").await;
    let file =
        ok(w.a.upload(&w.alice_t, b"picture".to_vec()).await).json::<serde_json::Value>()["uri"]
            .as_str()
            .and_then(|u| u.rsplit('/').next())
            .expect("id")
            .to_owned();
    w.deliver().await;

    let secret = w.alice.login_request("DEV_X").auth_secret;
    let wrong = Account::new("bob", 9).login_request("DEV_X").auth_secret;
    let bad =
        w.a.post(
            "/api/v0/account/delete",
            Some(&w.alice_t),
            json!({"auth_secret": wrong}),
        )
        .await;
    assert_eq!(bad.error(), ErrorCode::Forbidden);
    ok(w.a
        .post(
            "/api/v0/account/delete",
            Some(&w.alice_t),
            json!({"auth_secret": secret, "erase_messages": erase}),
        )
        .await);
    w.deliver().await;

    // Nothing can be done as Alice, and nobody else can take the name.
    let me = w.a.get("/api/v0/me", Some(&w.alice_t)).await;
    assert_eq!(me.status, StatusCode::UNAUTHORIZED);
    let again =
        w.a.post(
            "/api/v0/auth/register",
            None,
            Account::new("alice", 7).on(A).register_request(),
        )
        .await;
    assert_eq!(again.error(), ErrorCode::Conflict);

    for (s, token) in [(&w.a, &carol_t), (&w.b, &w.bob_t)] {
        let c: ContactsResponse = s.get("/api/v0/contacts", Some(token)).await.json();
        assert!(c.contacts.iter().all(|c| c.user != w.alice.address()));
        let events = s
            .get("/api/v0/sync?limit=1000", Some(token))
            .await
            .json::<koksha_proto::event::SyncResponse>()
            .items;
        assert!(events.iter().any(|i| matches!(
            &i.event,
            Event::Deleted { user, erased } if *user == w.alice.address() && *erased == erase
        )));
        let profile = s
            .get(&format!("/api/v0/users/{}", w.alice.address()), Some(token))
            .await;
        assert_eq!(profile.error(), ErrorCode::Gone);
        // The group goes on without her; what she wrote stays or is erased.
        let e = history(s, token, &group)
            .await
            .events
            .into_iter()
            .find(|e| e.event_id == written)
            .expect("event");
        assert_eq!(e.redacted, erase);
        assert_eq!(e.content.get("ciphertext").is_none(), erase);
        let g = rooms(s, token)
            .await
            .into_iter()
            .find(|r| r.room_id == group)
            .expect("group");
        assert_eq!(g.member_count, 2);
    }
    let owner = rooms(&w.a, &carol_t)
        .await
        .into_iter()
        .chain(rooms(&w.b, &w.bob_t).await)
        .filter(|r| r.room_id == group && r.my_role == koksha_proto::room::Role::Owner)
        .count();
    assert_eq!(owner, 1, "the group has a new owner");
    assert!(w.a.state.storage.room(&alone).expect("db").is_none());
    assert!(w.a.state.storage.room(&dm).expect("db").is_none());

    // Bob keeps the chat but cannot write there.
    let kept = history(&w.b, &w.bob_t, &dm).await.events;
    let theirs = kept
        .iter()
        .find(|e| e.sender == w.alice.address() && e.kind == event_type::MESSAGE)
        .expect("message");
    assert_eq!(theirs.redacted, erase);
    assert!(
        kept.iter()
            .any(|e| e.sender == w.bob.address() && !e.redacted && e.kind == event_type::MESSAGE)
    );
    let r =
        w.b.put(
            &format!("/api/v0/rooms/{dm}/send/t9"),
            &w.bob_t,
            json!({"type": "message", "content": {"ciphertext": "x"}}),
        )
        .await;
    assert_eq!(r.error(), ErrorCode::Gone);
    let left = w.a.state.storage.file_size(&file).expect("db");
    assert_eq!(left.is_none(), erase);
}

#[tokio::test]
async fn deleted_account_leaves_messages() {
    delete_alice(false).await;
}

#[tokio::test]
async fn deleted_account_takes_messages_along() {
    delete_alice(true).await;
}
