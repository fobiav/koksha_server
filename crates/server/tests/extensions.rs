//! The catalogue of extensions (spec 03 §3.13): publishing, helpers, other servers, withdrawing.

mod common;

use axum::http::StatusCode;
use common::{Account, Net, Reply, TestServer};
use koksha_proto::encoding::format_ed25519;
use koksha_proto::extension::{
    Catalogue, CatalogueEntry, ExtensionFile, ExtensionHelper, ExtensionRecord, ExtensionTeam,
    NewVersion, PublishExtension, SetExtensionTeam,
};
use koksha_server::api::{refresh_extensions, refresh_peers};
use serde_json::json;
use sha2::{Digest, Sha256};

const A: &str = "a.test";
const B: &str = "b.test";
const ANNA: &str = "anna@a.test";
const PATH: &str = "/api/v0/extensions/anna@a.test/clown";

fn ok(r: Reply) -> Reply {
    assert!(r.status.is_success(), "{} {:?}", r.status, r.body);
    r
}

fn version(by: &Account, version: &str) -> PublishExtension {
    let source = format!(
        "/* koksha-extension\n{}\n*/\nkoksha.app(() => {{}});",
        json!({ "api": 1, "id": "clown", "version": version, "name": "Clown", "description": "x" })
    );
    let sha: String = Sha256::digest(source.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let v = NewVersion {
        owner: ANNA,
        name: "clown",
        version,
        sha256: &sha,
        size: source.len() as u64,
        at: 1,
    };
    PublishExtension {
        record: ExtensionRecord::signed(&v, &by.address(), &by.identity).expect("signs"),
        source,
    }
}

fn team(helpers: &[&Account], at: i64, by: &Account) -> SetExtensionTeam {
    let helpers = helpers
        .iter()
        .map(|a| ExtensionHelper {
            user: a.address(),
            identity_key: format_ed25519(&a.identity.verifying_key()),
        })
        .collect();
    SetExtensionTeam {
        team: ExtensionTeam::signed(ANNA, "clown", helpers, at, &by.identity).expect("signs"),
    }
}

struct World {
    a: TestServer,
    b: TestServer,
    /// The first one, so the administrator of A.
    root: String,
    anna: (Account, String),
    bob: (Account, String),
}

impl World {
    async fn new() -> Self {
        let net = Net::default();
        let a = TestServer::federated(&net, A, |_| {});
        let b = TestServer::federated(&net, B, |c| c.seeds = vec![A.into()]);
        let root = Account::new("root", 9).on(A).register(&a).await;
        let anna = Account::new("anna", 1).on(A);
        let bob = Account::new("bob", 2).on(B);
        let (at, bt) = (anna.register(&a).await, bob.register(&b).await);
        refresh_peers(&b.state).await;
        Self {
            a,
            b,
            root,
            anna: (anna, at),
            bob: (bob, bt),
        }
    }

    async fn listed(&self, s: &TestServer, token: &str) -> Vec<CatalogueEntry> {
        ok(s.get("/api/v0/extensions", Some(token)).await)
            .json::<Catalogue>()
            .extensions
    }
}

#[tokio::test]
async fn published_once_seen_on_every_server() {
    let w = World::new().await;
    let (anna, at) = &w.anna;
    ok(w.a.put(PATH, at, version(anna, "1.0.0")).await);
    refresh_extensions(&w.b.state).await;
    let there = w.listed(&w.b, &w.bob.1).await;
    assert_eq!(there.len(), 1);
    assert_eq!(there[0].card["name"], "Clown");
    let file: ExtensionFile = ok(w.b.get(&format!("{PATH}/source"), Some(&w.bob.1)).await).json();
    assert!(file.source.contains("koksha.app"));

    // The same or an older version is not an update.
    let r = w.a.put(PATH, at, version(anna, "1.0.0")).await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    // A file that is not the signed one.
    let mut other = version(anna, "1.0.1");
    other.source.push_str("evil()");
    assert_eq!(
        w.a.put(PATH, at, other).await.status,
        StatusCode::BAD_REQUEST
    );

    ok(w.a.delete(PATH, at).await);
    refresh_extensions(&w.b.state).await;
    assert!(w.listed(&w.b, &w.bob.1).await.is_empty());
}

#[tokio::test]
async fn only_the_owner_and_helpers_update() {
    let w = World::new().await;
    let (anna, at) = &w.anna;
    let (bob, bt) = &w.bob;
    // Nobody publishes under someone else's name.
    let r = w.b.put(PATH, bt, version(bob, "1.0.0")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    ok(w.a.put(PATH, at, version(anna, "1.0.0")).await);
    let r = w.b.put(PATH, bt, version(bob, "1.0.1")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    // Not even with the owner's record from their own session.
    let r = w.b.put(PATH, bt, version(anna, "1.0.1")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // The list of helpers is signed by the owner and sent by the owner.
    let path = format!("{PATH}/team");
    assert_eq!(
        w.a.put(&path, at, team(&[bob], 1, bob)).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        w.a.put(&path, &w.root, team(&[bob], 1, anna)).await.status,
        StatusCode::FORBIDDEN
    );
    ok(w.a.put(&path, at, team(&[bob], 1, anna)).await);

    // Bob lives on another server and publishes through it.
    let entry: CatalogueEntry = ok(w.b.put(PATH, bt, version(bob, "1.0.1")).await).json();
    assert_eq!(entry.record.signer, bob.address());
    let key = format_ed25519(&anna.identity.verifying_key());
    assert_eq!(entry.record.verify(&key, entry.team.as_ref()), Ok(()));
    assert_eq!(w.listed(&w.b, bt).await[0].record.version, "1.0.1");
    // A helper only publishes versions.
    assert_eq!(w.b.delete(PATH, bt).await.status, StatusCode::FORBIDDEN);

    // An older list does not come back, a dismissed helper publishes no more.
    assert_eq!(
        w.a.put(&path, at, team(&[bob], 1, anna)).await.status,
        StatusCode::CONFLICT
    );
    ok(w.a.put(&path, at, team(&[], 2, anna)).await);
    let r = w.b.put(PATH, bt, version(bob, "1.0.2")).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn an_administrator_withdraws_for_good() {
    let w = World::new().await;
    let (anna, at) = &w.anna;
    ok(w.a.put(PATH, at, version(anna, "1.0.0")).await);
    refresh_extensions(&w.b.state).await;
    let path = format!("{PATH}/withdraw");
    assert_eq!(
        w.a.post(&path, Some(at), ()).await.status,
        StatusCode::FORBIDDEN
    );
    ok(w.a.post(&path, Some(&w.root), ()).await);
    assert!(w.listed(&w.a, at).await.is_empty());
    let entry: CatalogueEntry = ok(w.a.get(PATH, Some(at)).await).json();
    assert!(entry.withdrawn);
    let r = w.a.get(&format!("{PATH}/source"), Some(at)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    for r in [
        w.a.put(PATH, at, version(anna, "1.0.1")).await,
        w.a.delete(PATH, at).await,
    ] {
        assert_eq!(r.status, StatusCode::FORBIDDEN);
    }
    // Other servers hear about it.
    refresh_extensions(&w.b.state).await;
    let entry: CatalogueEntry = ok(w.b.get(PATH, Some(&w.bob.1)).await).json();
    assert!(entry.withdrawn);
}

#[tokio::test]
async fn it_can_be_switched_off() {
    let s = TestServer::with(|c| c.extensions = false);
    let t = Account::new("anna", 1).register(&s).await;
    let r = s.get("/api/v0/extensions", Some(&t)).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}
