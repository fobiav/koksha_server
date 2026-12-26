//! Shared helpers of end-to-end tests: a server in memory and test accounts.
#![allow(dead_code)]

use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use ed25519_dalek::SigningKey;
use http_body_util::BodyExt;
use koksha_proto::auth::{
    AuthResponse, KdfParams, KeyBackup, LoginRequest, NewDevice, RegisterRequest,
};
use koksha_proto::encoding::{b64_encode, format_ed25519};
use koksha_proto::user::{ProfileDevice, SignedProfile};
use koksha_proto::{ApiError, ErrorCode};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use koksha_server::config::Config;
use koksha_server::federation::transport::{BoxFuture, InStream, OutRequest, Transport};
use koksha_server::storage::Storage;
use koksha_server::{AppState, api};
use tower::ServiceExt;

/// A network of servers in memory: the federation transport gives a request to the router by host
/// name.
#[derive(Clone, Default)]
pub struct Net {
    servers: Arc<Mutex<HashMap<String, Router>>>,
    offline: Arc<Mutex<HashSet<String>>>,
}

impl Net {
    pub fn add(&self, host: &str, app: Router) {
        self.servers.lock().expect("net").insert(host.into(), app);
    }

    /// A server stops answering (or answers again).
    pub fn set_online(&self, host: &str, online: bool) {
        let mut off = self.offline.lock().expect("net");
        if online {
            off.remove(host);
        } else {
            off.insert(host.into());
        }
    }
}

impl Transport for Net {
    fn stream(&self, req: OutRequest) -> BoxFuture<'_, Result<InStream, String>> {
        Box::pin(async move {
            let rest = req.url.strip_prefix("https://").ok_or("only https")?;
            let (host, path) = rest
                .split_once('/')
                .map_or((rest, "/".to_owned()), |(h, p)| (h, format!("/{p}")));
            if self.offline.lock().expect("net").contains(host) {
                return Err(format!("{host}: no connection"));
            }
            let app = self
                .servers
                .lock()
                .expect("net")
                .get(host)
                .cloned()
                .ok_or("no such host")?;
            let mut builder = Request::builder().method(req.method).uri(path);
            for (k, v) in req.headers {
                builder = builder.header(k, v);
            }
            let res = app
                .oneshot(builder.body(Body::from(req.body)).expect("request"))
                .await
                .unwrap_or_else(|never| match never {});
            let status = res.status().as_u16();
            let body = res
                .into_body()
                .into_data_stream()
                .map(|c| c.map_err(|e| e.to_string()));
            Ok(InStream {
                status,
                body: Box::pin(body),
            })
        })
    }
}

pub struct TestServer {
    pub app: Router,
    pub state: AppState,
}

pub struct Reply {
    pub status: StatusCode,
    pub body: bytes::Bytes,
}

impl Reply {
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_slice(&self.body).unwrap_or_else(|e| {
            panic!(
                "{e}: {} {}",
                self.status,
                String::from_utf8_lossy(&self.body)
            )
        })
    }

    pub fn error(&self) -> ErrorCode {
        self.json::<ApiError>().code
    }
}

impl TestServer {
    pub fn new() -> Self {
        Self::with(|_| {})
    }

    pub fn with(tweak: impl FnOnce(&mut Config)) -> Self {
        let mut config = Config::for_tests(std::env::temp_dir());
        tweak(&mut config);
        let storage = Storage::in_memory().expect("storage");
        // An empty network: tests of one server never use the real internet.
        let state =
            AppState::with_transport(config, storage, Arc::new(Net::default())).expect("state");
        Self {
            app: api::router(state.clone()),
            state,
        }
    }

    /// A server with domain `domain` in the shared network `net` (federation without real HTTP).
    pub fn federated(net: &Net, domain: &str, tweak: impl FnOnce(&mut Config)) -> Self {
        let mut config = Config::for_tests(std::env::temp_dir());
        config.domain = domain.into();
        config.public_url = format!("https://{domain}");
        tweak(&mut config);
        let storage = Storage::in_memory().expect("storage");
        let state =
            AppState::with_transport(config, storage, Arc::new(net.clone())).expect("state");
        let app = api::router(state.clone());
        net.add(domain, app.clone());
        Self { app, state }
    }

    pub async fn call(
        &self,
        method: Method,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> Reply {
        let mut req = Request::builder().method(method).uri(path);
        if let Some(t) = token {
            req = req.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let req = match body {
            Some(b) => req
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(b.to_string())),
            None => req.body(Body::empty()),
        }
        .expect("request");
        let res = self.app.clone().oneshot(req).await.expect("response");
        Reply {
            status: res.status(),
            body: res.into_body().collect().await.expect("body").to_bytes(),
        }
    }

    pub async fn upload(&self, token: &str, bytes: Vec<u8>) -> Reply {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/api/v0/files")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, bytes.len())
            .body(Body::from(bytes))
            .expect("request");
        let res = self.app.clone().oneshot(req).await.expect("response");
        Reply {
            status: res.status(),
            body: res.into_body().collect().await.expect("body").to_bytes(),
        }
    }

    pub async fn post(&self, path: &str, token: Option<&str>, body: impl Serialize) -> Reply {
        let body = serde_json::to_value(body).expect("json");
        self.call(Method::POST, path, token, Some(body)).await
    }

    pub async fn put(&self, path: &str, token: &str, body: impl Serialize) -> Reply {
        let body = serde_json::to_value(body).expect("json");
        self.call(Method::PUT, path, Some(token), Some(body)).await
    }

    pub async fn get(&self, path: &str, token: Option<&str>) -> Reply {
        self.call(Method::GET, path, token, None).await
    }

    pub async fn delete(&self, path: &str, token: &str) -> Reply {
        self.call(Method::DELETE, path, Some(token), None).await
    }
}

/// Everything the client derives from the password and keys. The `seed` byte makes the set unique.
pub struct Account {
    pub name: String,
    pub domain: String,
    pub identity: SigningKey,
    pub salt: String,
    pub secret: String,
}

impl Account {
    pub fn new(name: &str, seed: u8) -> Self {
        Self {
            name: name.into(),
            domain: "test.local".into(),
            identity: SigningKey::from_bytes(&[seed; 32]),
            salt: b64_encode(&[seed; 16]),
            secret: b64_encode(&[seed.wrapping_add(100); 32]),
        }
    }

    /// The same account on a server with another domain.
    pub fn on(mut self, domain: &str) -> Self {
        self.domain = domain.into();
        self
    }

    pub fn address(&self) -> String {
        format!("{}@{}", self.name, self.domain)
    }

    pub fn device(id: &str) -> NewDevice {
        NewDevice {
            device_id: id.into(),
            name: "Test".into(),
        }
    }

    pub fn backup(tag: u8) -> KeyBackup {
        KeyBackup {
            nonce: b64_encode(&[tag; 24]),
            ciphertext: b64_encode(&[tag; 48]),
        }
    }

    pub fn profile(&self, display_name: &str, updated_at: i64) -> SignedProfile {
        SignedProfile {
            user: self.address(),
            identity_key: format_ed25519(&self.identity.verifying_key()),
            display_name: display_name.into(),
            avatar: None,
            birthday: None,
            color: None,
            hide_common: false,
            devices: vec![ProfileDevice {
                device_id: "DEV_A".into(),
                signing_key: format_ed25519(&SigningKey::from_bytes(&[9; 32]).verifying_key()),
                name: "Test".into(),
            }],
            updated_at,
            signature: String::new(),
        }
        .sign(&self.identity)
        .expect("sign")
    }

    pub fn register_request(&self) -> RegisterRequest {
        RegisterRequest {
            username: self.name.clone(),
            invite: None,
            salt: self.salt.clone(),
            kdf: KdfParams::default(),
            auth_secret: self.secret.clone(),
            key_backup: Self::backup(1),
            profile: self.profile("Tester", 1),
            device: Self::device("DEV_A"),
            restore: None,
        }
    }

    pub fn login_request(&self, device: &str) -> LoginRequest {
        LoginRequest {
            username: self.name.clone(),
            auth_secret: self.secret.clone(),
            device: Self::device(device),
        }
    }

    pub async fn register(&self, s: &TestServer) -> String {
        let r = s
            .post("/api/v0/auth/register", None, self.register_request())
            .await;
        assert_eq!(r.status, StatusCode::OK, "{:?}", r.body);
        let auth: AuthResponse = r.json();
        assert_eq!(auth.user, self.address());
        auth.token
    }

    pub async fn login(&self, s: &TestServer) -> Reply {
        s.post("/api/v0/auth/login", None, self.login_request("DEV_A"))
            .await
    }
}
