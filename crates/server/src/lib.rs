//! Koksha server.
//!
//! Map of modules (details in `ARCHITECTURE.md`):
//! - [`config`]: settings schema and reading the environment;
//! - [`storage`]: the only access to the database, migrations;
//! - [`policy`]: all access checks;
//! - [`events`]: the event bus;
//! - [`federation`]: exchange with other servers (signatures, delivery queue, foreign users);
//! - [`scheduler`]: all background tasks;
//! - [`api`]: HTTP handlers, all built the same way;
//! - [`state`]: shared state given to handlers;
//! - [`crypto`]: tokens, password hashes, random values;
//! - [`identity`]: keys of the server itself;
//! - [`ratelimit`]: limiting how often actions are made;
//! - [`calls`]: who is in calls now (in memory);
//! - [`clock`]: current time.

pub mod api;
pub mod calls;
pub mod client_ip;
pub mod clock;
pub mod config;
pub mod crypto;
pub mod direct;
pub mod events;
pub mod federation;
pub mod files;
pub mod identity;
pub mod passwords;
pub mod policy;
pub mod presence;
pub mod ratelimit;
pub mod relay;
pub mod run;
pub mod scheduler;
pub mod state;
pub mod storage;

pub use state::AppState;
