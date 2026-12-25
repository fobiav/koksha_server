//! The Koksha protocol.
//!
//! The single source of truth for everything sent over the network: API responses, errors, events.
//! The server, the client core and federation use only these types. A new type appears here first
//! and only then in handlers and the interface.
//!
//! The protocol in words: `docs/spec/`.

pub mod account;
pub mod admin;
pub mod auth;
pub mod call;
pub mod contacts;
pub mod directory;
pub mod discovery;
pub mod encoding;
pub mod error;
pub mod event;
pub mod extension;
pub mod federation;
pub mod files;
pub mod info;
pub mod keys;
pub mod migration;
pub mod presence;
pub mod relay;
pub mod room;
pub mod signing;
pub mod telegram;
pub mod user;

pub use error::{ApiError, ErrorCode};
pub use event::{Event, StreamItem};
pub use info::ServerInfo;

/// Protocol version, raised by incompatible changes. A client compares it with
/// `ServerInfo::protocol` and warns about incompatibility.
pub const PROTOCOL_VERSION: u32 = 0;

/// Software name in `/api/info`.
pub const SOFTWARE_NAME: &str = "koksha";
