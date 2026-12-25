//! HTTP API.
//!
//! All handlers are built the same way:
//! 1. find out who is asking ([`extract::CurrentUser`] or nobody);
//! 2. parse and check the input ([`extract::ApiJson`]);
//! 3. ask [`Policy`](crate::policy::Policy) whether it is allowed;
//! 4. act through [`Storage`](crate::storage::Storage);
//! 5. publish an event to [`EventBus`](crate::events::EventBus) if something changed;
//! 6. return `ApiResult<Json<…>>` with a type from `koksha-proto`.
//!
//! One file per area. Routes are assembled only in [`router`].

mod account;
mod admin;
pub use admin::saved_settings;
mod auth;
mod calls;
mod contacts;
mod directory;
pub use directory::{DirectoryCache, rebuild as rebuild_directory};
mod deletion;
mod discovery;
mod error;
mod extensions;
pub use extensions::refresh as refresh_extensions;
pub mod extract;
mod federation;
mod files;
mod info;
mod keys;
mod manage;
mod migration;
mod mirror;
pub use mirror::sync_mirrors;
pub use scheduled::{expire_due as expire_messages, send_due as send_scheduled};
mod peers;
pub use peers::{Peers, assign_backups, refresh as refresh_peers};
mod presence;
mod rooms;
mod rooms_remote;
mod scheduled;
mod spaces;
mod stream;
mod telegram;
mod timeline;
mod users;

pub use calls::expire as expire_calls;
pub use error::{ApiResult, AppError};
pub use federation::FED_TXN_KEEP_MS;
pub use files::{FILE_CACHE_KEEP_MS, prune_cache as prune_file_cache};

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{delete, get, post, put};

use crate::AppState;

/// Largest body of an ordinary request (files have their own limit).
pub(crate) const BODY_LIMIT: usize = 1024 * 1024;

/// Request body with a room key backup: the backup and a little JSON around it.
const KEY_BACKUP_BODY_LIMIT: usize = koksha_proto::keys::KEY_BACKUP_MAX_BYTES + 64 * 1024;

/// Request body with a copy of account data.
const ACCOUNT_BACKUP_BODY_LIMIT: usize =
    koksha_proto::account::ACCOUNT_BACKUP_MAX_BYTES + 64 * 1024;

/// Body of an account mirror (spec 09 §9.3).
const MIRROR_BODY_LIMIT: usize = koksha_proto::migration::MIRROR_MAX_BYTES + 64 * 1024;

/// Body of a published extension: the file inside JSON, where some characters take two places.
const EXTENSION_BODY_LIMIT: usize = 2 * koksha_proto::extension::EXTENSION_SOURCE_MAX + 64 * 1024;

/// All routes of the server.
pub fn router(state: AppState) -> Router {
    admin::mark_started();
    let v0 = Router::new()
        .route("/auth/prelogin", post(auth::prelogin))
        .route("/auth/register", post(auth::register))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/sessions", get(auth::sessions))
        .route("/auth/sessions/{id}", delete(auth::delete_session))
        .route("/auth/recover/begin", post(auth::recover_begin))
        .route("/auth/recover", post(auth::recover))
        .route("/account/password", put(auth::change_password))
        .route("/account/recovery", put(auth::set_recovery))
        .route("/account/backup_server", put(mirror::set_backup_server))
        .route("/auth/restore/prelogin", post(mirror::restore_prelogin))
        .route("/auth/restore/begin", post(mirror::restore_begin))
        .route("/account/delete", post(deletion::delete))
        .route("/account/moved_from", put(migration::moved_from))
        .route("/account/moved", put(migration::moved))
        .route("/account/announce_move", post(migration::announce))
        .route(
            "/account/backup",
            get(account::get_backup)
                .put(account::put_backup)
                .layer(DefaultBodyLimit::max(ACCOUNT_BACKUP_BODY_LIMIT)),
        )
        .route(
            "/account/invite",
            get(contacts::invite).post(contacts::renew_invite),
        )
        .route(
            "/account/invites",
            get(contacts::one_time_invites).post(contacts::add_one_time_invite),
        )
        .route(
            "/account/invites/{code}",
            delete(contacts::delete_one_time_invite),
        )
        .route("/admin/stats", get(admin::stats))
        .route(
            "/admin/settings",
            get(admin::settings).put(admin::set_settings),
        )
        .route("/admin/users", get(admin::users))
        .route("/admin/users/{username}", put(admin::set_user))
        .route(
            "/admin/servers",
            get(admin::servers).post(admin::add_server),
        )
        .route("/telegram/stickers/{name}", get(telegram::sticker_set))
        .route("/telegram/files/{file_id}", get(telegram::file))
        .route("/me", get(account::me))
        .route("/me/profile", put(account::put_profile))
        .route("/me/prefs", put(account::put_prefs))
        .route("/users/search", get(users::search))
        .route("/users/{address}", get(users::profile))
        .route("/contacts", get(contacts::list))
        .route("/contacts/requests", post(contacts::request))
        .route("/contacts/requests/{id}/accept", post(contacts::accept))
        .route("/contacts/requests/{id}/decline", post(contacts::decline))
        .route("/contacts/{address}", delete(contacts::remove))
        .route(
            "/blocks/{address}",
            put(contacts::block).delete(contacts::unblock),
        )
        .route("/rooms", get(rooms::list).post(rooms::create))
        .route("/rooms/{room_id}", get(rooms::get).patch(rooms::patch))
        .route(
            "/rooms/{room_id}/members/{address}",
            put(rooms::invite).delete(rooms::remove),
        )
        .route(
            "/rooms/{room_id}/members/{address}/role",
            put(rooms::set_role),
        )
        .route(
            "/rooms/{room_id}/members/{address}/invite_right",
            put(manage::invite_right),
        )
        .route(
            "/rooms/{room_id}/members/{address}/channels_right",
            put(manage::channels_right),
        )
        .route("/rooms/{room_id}/access", put(manage::access))
        .route("/rooms/{room_id}/delete", post(manage::delete))
        .route("/rooms/{room_id}/proposals", get(manage::proposals))
        .route(
            "/rooms/{room_id}/proposals/{address}",
            put(manage::propose).post(manage::answer_proposal),
        )
        .route(
            "/rooms/{room_id}/events/{event_id}/readers",
            get(manage::readers),
        )
        .route("/rooms/{room_id}/read", post(rooms::read))
        .route(
            "/spaces/{space_id}/invite",
            get(spaces::get_invite).post(spaces::renew_invite),
        )
        .route("/spaces/join", post(spaces::join))
        .route("/rooms/{room_id}/receipts", get(rooms::receipts))
        .route("/rooms/{room_id}/pins", get(timeline::pins))
        .route("/presence", post(presence::query))
        .route("/rooms/{room_id}/call", get(calls::get))
        .route("/rooms/{room_id}/call/join", post(calls::join))
        .route("/rooms/{room_id}/call/leave", post(calls::leave))
        .route("/rooms/{room_id}/call/decline", post(calls::decline))
        .route("/rooms/{room_id}/call/ping", post(calls::ping))
        .route("/rooms/{room_id}/call/mute", post(calls::mute))
        .route("/rooms/{room_id}/call/stream", post(calls::stream))
        .route("/rooms/{room_id}/send/{txn_id}", put(timeline::send))
        .route(
            "/rooms/{room_id}/schedule/{txn_id}",
            put(scheduled::schedule),
        )
        .route(
            "/rooms/{room_id}/events/{event_id}/viewed",
            post(scheduled::viewed),
        )
        .route("/scheduled", get(scheduled::list))
        .route("/scheduled/{id}", delete(scheduled::cancel))
        .route("/rooms/{room_id}/events", get(timeline::history))
        .route(
            "/files",
            get(files::mine)
                .post(files::upload)
                .layer(DefaultBodyLimit::max(
                    usize::try_from(state.config.file_max_bytes).unwrap_or(usize::MAX),
                )),
        )
        .route("/files/{id}", delete(files::delete))
        .route("/files/{domain}/{id}", get(files::download))
        .route("/extensions", get(extensions::list))
        .route(
            "/extensions/{owner}/{name}",
            get(extensions::get)
                .put(extensions::publish)
                .delete(extensions::delete)
                .layer(DefaultBodyLimit::max(EXTENSION_BODY_LIMIT)),
        )
        .route("/extensions/{owner}/{name}/source", get(extensions::source))
        .route("/extensions/{owner}/{name}/team", put(extensions::set_team))
        .route(
            "/extensions/{owner}/{name}/withdraw",
            post(extensions::withdraw),
        )
        .route("/keys/device", put(keys::put_device))
        .route("/keys/one-time", post(keys::upload_one_time))
        .route("/keys/query", post(keys::query))
        .route("/keys/claim", post(keys::claim))
        .route(
            "/keys/backup",
            get(keys::get_backup)
                .put(keys::put_backup)
                .layer(DefaultBodyLimit::max(KEY_BACKUP_BODY_LIMIT)),
        )
        .route("/to-device/{txn_id}", put(keys::to_device))
        .route("/sync", get(stream::sync))
        .route("/ws", get(stream::ws));

    let fed = Router::new()
        .route("/keys", get(federation::keys))
        .route(
            "/mirror/{username}",
            put(mirror::put_mirror)
                .delete(mirror::delete_mirror)
                .layer(DefaultBodyLimit::max(MIRROR_BODY_LIMIT)),
        )
        .route("/peers", get(federation::peers))
        .route("/hello", get(peers::hello))
        .route("/telegram/stickers/{name}", get(telegram::fed_sticker_set))
        .route("/telegram/files/{file_id}", get(telegram::fed_file))
        .route("/directory", get(directory::directory))
        .route("/extensions", get(extensions::fed_list))
        .route("/extensions/{owner}/{name}", put(extensions::fed_publish))
        .route(
            "/extensions/{owner}/{name}/source",
            get(extensions::fed_source),
        )
        .route("/users/search", get(federation::search))
        .route("/users/{address}/profile", get(federation::profile))
        .route("/keys/query", post(federation::keys_query))
        .route("/keys/claim", post(federation::keys_claim))
        .route("/presence", post(presence::fed_query))
        .route("/send/{txn_id}", put(federation::send))
        .route("/dm", put(federation::dm))
        .route("/rooms/{room_id}/invite", put(federation::room_invite))
        .route("/spaces/join", post(federation::space_join))
        .route("/rooms/{room_id}/op/{txn_id}", put(federation::room_op))
        .route(
            "/rooms/{room_id}/call/{action}",
            post(federation::room_call),
        )
        .route("/files/{id}", get(federation::file));

    Router::new()
        .route("/api/info", get(info::get_info))
        .route("/.well-known/koksha", get(discovery::well_known))
        .route("/join", get(discovery::join_page))
        .route(
            koksha_proto::relay::TUNNEL_PATH,
            get(crate::relay::server::tunnel),
        )
        .route(
            koksha_proto::relay::ALLOWED_PATH,
            get(crate::relay::server::allowed),
        )
        .nest("/api/v0", v0)
        .nest(koksha_proto::federation::PREFIX, fed)
        .fallback(error::not_found)
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        // Requests to servers behind the relay go to their tunnels before all routes.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::relay::proxy_layer,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::client_ip::layer,
        ))
        .with_state(state)
}
