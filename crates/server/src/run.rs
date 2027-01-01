//! Running the whole server: database, background tasks, HTTP. Used by `main.rs` and by the client
//! that embeds the server (spec 10 §10.1).

use std::net::SocketAddr;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::scheduler::Scheduler;
use crate::storage::{Storage, StorageError};
use crate::{AppState, api, clock};

/// How long a user's stream is kept: whoever was away longer rereads everything.
const STREAM_KEEP_MS: i64 = 30 * 24 * 3600 * 1000;
/// How long `txn_id` is remembered to repeat sending safely.
const TXN_KEEP_MS: i64 = 24 * 3600 * 1000;
/// How long the times of reading messages are remembered.
const READ_LOG_KEEP_MS: i64 = 30 * 24 * 3600 * 1000;

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("database: {0}")]
    Storage(#[from] StorageError),
    #[error("port {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        source: std::io::Error,
    },
}

/// A running server. Stop it with [`Running::stop`]; one dropped without `stop` ends together with
/// the runtime.
pub struct Running {
    /// Where it actually listens (for port 0, the one picked by the system).
    pub addr: SocketAddr,
    pub state: AppState,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
    /// The tunnel to a relay and direct access (a server on a PC).
    relay: Option<JoinHandle<()>>,
    direct: Option<JoinHandle<()>>,
    _scheduler: Scheduler,
}

impl Running {
    /// Stops it: new connections are not accepted, started requests are finished, streams are
    /// closed.
    pub async fn stop(self) {
        for t in [&self.relay, &self.direct].into_iter().flatten() {
            t.abort();
        }
        let _ = self.stop.send(());
        self.state.events.close();
        let _ = self.task.await;
        tracing::info!("server stopped");
    }
}

/// Opens the database in `config.data_dir`, registers background tasks and starts listening.
pub async fn start(config: Config) -> Result<Running, RunError> {
    let storage = Storage::open(&config.data_dir)?;
    tracing::info!(schema = storage.schema_version()?, data = %config.data_dir.display(), "database opened");
    let bind = config.bind;
    // The choice made in the admin panel lies over the environment.
    let config = match api::saved_settings(&storage)? {
        over if over.is_empty() => config,
        over => config.with_overrides(&over).unwrap_or_else(|e| {
            tracing::error!("admin panel settings ignored: {e}");
            config
        }),
    };
    let state = AppState::new(config, storage)?;
    let scheduler = schedule(&state);
    tracing::info!(domain = %state.config.domain, key = %state.identity.public_key_string(), "server key");

    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|source| RunError::Bind { addr: bind, source })?;
    let addr = listener
        .local_addr()
        .map_err(|source| RunError::Bind { addr: bind, source })?;
    let (stop, stopped) = oneshot::channel::<()>();
    let app = api::router(state.clone());
    let relay = state
        .config
        .relay_via
        .clone()
        .map(|via| tokio::spawn(crate::relay::client::run(state.clone(), app.clone(), via)));
    let direct = state
        .config
        .direct
        .map(|port| tokio::spawn(crate::direct::run(state.clone(), app.clone(), port)));
    let task = tokio::spawn(async move {
        let served = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = stopped.await;
        })
        .await;
        if let Err(e) = served {
            tracing::error!("server: {e}");
        }
    });
    tracing::info!(%addr, "server started");
    Ok(Running {
        addr,
        state,
        stop,
        task,
        relay,
        direct,
        _scheduler: scheduler,
    })
}

/// All background tasks of the server are here and only here.
fn schedule(state: &AppState) -> Scheduler {
    let mut scheduler = Scheduler::new();
    let cleanup = state.storage.clone();
    scheduler.every(
        "cleaning streams and txn_id",
        Duration::from_secs(3600),
        move || {
            let storage = cleanup.clone();
            async move {
                let now = clock::now_ms();
                let stream = storage.prune_stream(now - STREAM_KEEP_MS);
                let txns = storage.prune_txns(now - TXN_KEEP_MS);
                if let Err(e) = storage.prune_read_log(now - READ_LOG_KEEP_MS) {
                    tracing::error!("cleaning: {e}");
                }
                let fed = storage.prune_fed_txns(now - api::FED_TXN_KEEP_MS);
                match (stream, txns, fed) {
                    (Ok(s), Ok(t), Ok(f)) => {
                        tracing::debug!(stream = s, txns = t, fed = f, "cleaning")
                    }
                    (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
                        tracing::error!("cleaning: {e}")
                    }
                }
            }
        },
    );

    let files = state.files.clone();
    let files_storage = state.storage.clone();
    scheduler.every(
        "files: abandoned uploads and the cache of other servers",
        Duration::from_secs(3600),
        move || {
            let files = files.clone();
            let storage = files_storage.clone();
            async move {
                match files.clean_tmp().await {
                    Ok(n) => tracing::debug!(removed = n, "temporary files"),
                    Err(e) => tracing::error!("temporary files: {e}"),
                }
                api::prune_file_cache(&storage, &files, clock::now_ms() - api::FILE_CACHE_KEEP_MS)
                    .await;
            }
        },
    );

    let calls_state = state.clone();
    scheduler.every(
        "calls: silent devices",
        Duration::from_secs(15),
        move || {
            let state = calls_state.clone();
            async move { api::expire_calls(&state) }
        },
    );
    let sched_state = state.clone();
    scheduler.every("scheduled messages", Duration::from_secs(10), move || {
        let state = sched_state.clone();
        async move { api::send_scheduled(&state, clock::now_ms()).await }
    });
    let expire_state = state.clone();
    scheduler.every("disappearing messages", Duration::from_secs(2), move || {
        let state = expire_state.clone();
        async move { api::expire_messages(&state, clock::now_ms()) }
    });
    let fed_state = state.clone();
    scheduler.every(
        "federation: delivery retries",
        Duration::from_secs(10),
        move || {
            let fed = fed_state.federation.clone();
            async move { fed.deliver_due().await }
        },
    );
    let mirror_state = state.clone();
    scheduler.every(
        "account mirrors on backup servers",
        Duration::from_secs(60),
        move || {
            let state = mirror_state.clone();
            async move { api::sync_mirrors(&state).await }
        },
    );
    let peers_state = state.clone();
    scheduler.every_after(
        "known servers and backup servers",
        Duration::from_secs(15),
        Duration::from_secs(3600),
        move || {
            let state = peers_state.clone();
            async move { api::refresh_peers(&state).await }
        },
    );
    let extensions_state = state.clone();
    scheduler.every_after(
        "extensions of known servers",
        Duration::from_secs(45),
        Duration::from_secs(1800),
        move || {
            let state = extensions_state.clone();
            async move { api::refresh_extensions(&state).await }
        },
    );
    if state.config.directory {
        let dir_state = state.clone();
        scheduler.every_after(
            "signed server list",
            Duration::from_secs(30),
            Duration::from_secs(3600),
            move || {
                let state = dir_state.clone();
                async move { api::rebuild_directory(&state).await }
            },
        );
    }
    scheduler
}
