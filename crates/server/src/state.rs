//! Shared state given to every handler.

use std::sync::Arc;

use tokio::sync::Notify;

use crate::calls::Calls;
use crate::config::Config;
use crate::events::EventBus;
use crate::federation::Federation;
use crate::federation::transport::{HttpsTransport, Transport};
use crate::files::FileStore;
use crate::identity::ServerIdentity;
use crate::policy::Policy;
use crate::ratelimit::RateLimiter;
use crate::storage::{Storage, StorageError};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub storage: Storage,
    pub identity: ServerIdentity,
    pub policy: Policy,
    pub events: EventBus,
    pub limits: RateLimiter,
    /// The queue of password checks.
    pub passwords: crate::passwords::Passwords,
    pub files: FileStore,
    pub calls: Calls,
    /// Who is online (spec 03 §3.8).
    pub online: crate::presence::Online,
    pub federation: Federation,
    /// Requests to services outside federation (Telegram).
    pub outside: Arc<dyn Transport>,
    /// Tunnels of PC servers, if this server is a relay (spec 10 §10.4).
    pub tunnels: crate::relay::Tunnels,
    /// Direct address of a PC server, if the router forwarded the port (spec 10 §10.3).
    pub direct: crate::direct::DirectApi,
    /// The signed server list, if this server publishes it (spec 02 §2.4).
    pub directory: crate::api::DirectoryCache,
    /// Servers that answered lately and what they offer.
    pub peers: crate::api::Peers,
    /// Fired when settings changed: whoever started the server starts it again.
    pub restart: Arc<Notify>,
}

impl AppState {
    /// State with the ordinary federation transport (HTTPS).
    pub fn new(config: Config, storage: Storage) -> Result<Self, StorageError> {
        let https = |proxy: Option<&str>| -> Result<Arc<dyn Transport>, StorageError> {
            Ok(Arc::new(
                HttpsTransport::new(proxy)
                    .map_err(|e| StorageError::Io(std::io::Error::other(e)))?,
            ))
        };
        let proxied = config
            .telegram_proxy
            .as_deref()
            .map(|p| https(Some(p)))
            .transpose()?;
        let mut state = Self::with_transport(config, storage, https(None)?)?;
        if let Some(outside) = proxied {
            state.outside = outside;
        }
        Ok(state)
    }

    /// State with a custom federation transport (servers in memory in tests).
    pub fn with_transport(
        config: Config,
        storage: Storage,
        transport: Arc<dyn Transport>,
    ) -> Result<Self, StorageError> {
        let identity = ServerIdentity::load_or_create(&storage)?;
        let files = FileStore::new(&config.data_dir, config.disk_reserve_bytes);
        let tunnels = crate::relay::Tunnels::default();
        // A relay contacts its PC servers through the tunnel, not over the internet.
        let transport: Arc<dyn Transport> = match &config.relay {
            Some(relay) => Arc::new(crate::relay::local::LocalRelayTransport::new(
                transport,
                tunnels.clone(),
                relay.domain.clone(),
            )),
            None => transport,
        };
        let config = Arc::new(config);
        let outside = transport.clone();
        let federation = Federation::new(
            config.clone(),
            storage.clone(),
            identity.clone(),
            Policy,
            transport,
        );
        Ok(Self {
            federation,
            outside,
            files,
            config,
            events: EventBus::new(storage.clone()),
            calls: Calls::restore(&storage, crate::clock::now_ms())?,
            storage,
            identity,
            policy: Policy,
            limits: RateLimiter::default(),
            passwords: crate::passwords::Passwords::default(),
            online: crate::presence::Online::default(),
            tunnels,
            direct: crate::direct::DirectApi::default(),
            directory: crate::api::DirectoryCache::default(),
            peers: crate::api::Peers::default(),
            restart: Arc::new(Notify::new()),
        })
    }

    /// API address for `.well-known`: the direct one if there is one, otherwise the ordinary one.
    pub fn api_url(&self) -> String {
        self.direct
            .get()
            .unwrap_or_else(|| self.config.public_url.clone())
    }

    /// Address of a user of this server.
    pub fn address_of(&self, username: &str) -> String {
        koksha_proto::user::address(username, &self.config.domain)
    }

    /// Whether an address belongs to a user of this server; returns the name.
    pub fn local_name<'a>(&self, address: &'a str) -> Option<&'a str> {
        koksha_proto::user::split_address(address)
            .filter(|(_, domain)| domain.eq_ignore_ascii_case(&self.config.domain))
            .map(|(name, _)| name)
    }

    /// `user_id` of this server's users among the addresses (foreign ones are skipped).
    pub fn local_ids(&self, addresses: &[String]) -> Result<Vec<i64>, StorageError> {
        let names: Vec<&str> = addresses
            .iter()
            .filter_map(|a| self.local_name(a))
            .collect();
        self.storage.user_ids_by_names(&names)
    }

    /// A new identifier like `<sign><random>@<domain>`: `!` for a room, `$` for an event (spec 01).
    pub fn new_id(&self, sigil: char) -> String {
        let id = koksha_proto::encoding::b64_encode(&crate::crypto::random_bytes::<15>());
        format!("{sigil}{id}@{}", self.config.domain)
    }
}
