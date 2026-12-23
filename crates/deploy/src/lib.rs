//! Koksha server installation (spec 08).
//!
//! Shared by the server and the client:
//! [`params`] — schema of server settings: the server reads its environment by it, the client
//! builds the advanced installation mode;
//! [`install`] — the install script, how the client runs it and reads its progress.

pub mod install;
pub mod params;
