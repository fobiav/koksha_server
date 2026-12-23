//! Relay for servers on home PCs without a public IP (spec 10 §10.4).
//!
//! A PC server keeps one WebSocket to the relay with yamux on top. The relay sends every HTTP
//! request coming to `pc-….<relay domain>` into a new yamux stream, and the PC server answers with
//! its ordinary router.
//!
//! - [`io`]: WebSocket as a byte stream;
//! - [`mux`]: yamux, opening a stream from either side;
//! - [`server`]: the relay side: tunnels, the certificate check, the proxy;
//! - [`local`]: the relay's own requests to its PC servers go straight into the tunnel;
//! - [`client`]: the PC server's side: keep the tunnel and serve requests.

pub mod client;
pub mod io;
pub mod local;
pub mod mux;
pub mod server;

pub use server::{Tunnels, proxy_layer};

use std::path::Path;

use crate::identity::ServerIdentity;
use crate::storage::{Storage, StorageError};

/// Domain of a future server on a PC behind a relay: the server key is created (or read) in its
/// data directory, the domain is `pc-<key hash>.<relay domain>`.
pub fn host_domain(data_dir: &Path, relay_domain: &str) -> Result<String, StorageError> {
    let storage = Storage::open(data_dir)?;
    let identity = ServerIdentity::load_or_create(&storage)?;
    Ok(koksha_proto::relay::relay_domain_for(
        &identity.verifying_key(),
        relay_domain,
    ))
}
