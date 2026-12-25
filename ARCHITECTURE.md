# Server architecture

The main rule: **every cross-cutting concern has exactly one mechanism**. A new feature plugs into the existing mechanisms and does not bring its own.

## Crates

| Crate | What is inside | Depends on |
| --- | --- | --- |
| `koksha-proto` | API types, errors, events, the protocol version, encodings and signatures (canonical JSON, Ed25519), shared by the server and the client | serde, ed25519-dalek, base64 |
| `koksha-deploy` | Server installation: the settings schema `params` (the server reads its environment by it, the client builds the advanced mode), the `install.sh` script and parsing its progress (`install`), shared by the server and the client | serde |
| `koksha-server` | HTTP server, storage, policy, background tasks | `koksha-proto`, `koksha-deploy` |

The client uses `koksha-proto` as a git dependency, so the types of the server and the client are always the same.

## Server modules (`crates/server/src`)

| Module | The only place where… |
| --- | --- |
| `config.rs` | settings are read (the schema is `koksha_deploy::params`); choices made in the administration panel go on top |
| `storage/` | SQL is written. One submodule per area (`kv.rs`, `users.rs`…), the schema changes only by migrations (`migrations.rs`) |
| `policy.rs` | access is checked: registration, `can_chat` (contacts, blocks, shared groups), rights in rooms (`can_in_room` + `RoomAction`). Handlers only call `policy.can_…()` |
| `events.rs` | users are told about changes: `EventBus::send(recipients, Event)` stores the event in everyone's stream (`storage/stream.rs`) and passes it to subscribers, which deliver it |
| `scheduler.rs` | periodic tasks are created |
| `relay/` | the relay for servers on PCs lives: tunnels (yamux over WebSocket), the proxy to `pc-…`, the PC side |
| `direct/` | direct access to a server on a PC lives: port forwarding on the router, a Let's Encrypt certificate, the direct address in `.well-known` |
| `run.rs` | the whole server is started (database, tasks, HTTP, stopping), for `main.rs` and the server embedded in the client |
| `api/` | HTTP requests are handled. One file per area, routes only in `api/mod.rs` |
| `api/error.rs` | errors become HTTP responses (one format, `{code, message}`) |
| `files.rs` | file bytes are written to disk (`FileStore`: streamed upload, name = SHA-256). Information about files is in `storage/files.rs` |
| `crypto.rs` | server cryptography is used: random values, tokens, hashes of `auth_secret` (Argon2id), HMAC |
| `identity.rs` | the server's key and secret are kept (created on the first start, stored in `kv`) |
| `ratelimit.rs` | the rate and the number of simultaneous requests are limited (rules are constants) |
| `client_ip.rs` | the address of a client is found out, also behind a web server or a relay; the outermost layer of the router |
| `passwords.rs` | Argon2 runs, a couple at a time |
| `clock.rs` | the current time is taken (`now_ms`) |
| `calls.rs` | it is tracked who is in calls (in memory; a scheduled task removes silent devices). LiveKit tokens are in `crypto.rs`, handlers in `api/calls.rs` |
| `api/extract.rs` | request input is extracted: the body `ApiJson`, the signed-in user `CurrentUser`, a signed request of another server `Signed<T>` |
| `federation/` | the server contacts other servers and checks their requests: `resolver.rs` (`.well-known` + keys, cache), `Federation::call` (signature), `verify_incoming`, `outbox.rs` (delivery queue, retried by a scheduled task), `remote.rs` (profiles, search, keys of foreign users), `transport.rs` (HTTPS; servers in memory in tests). Whether a server may be contacted is `Policy::can_federate`. Handlers of `/federation/v0` are in `api/federation.rs` |
| `api/extensions.rs` | the catalogue of extensions is kept: signatures are checked by `koksha_proto::extension`, the same code as in the client |
| `state.rs` | the shared state for handlers is assembled; addresses of the own server (`local_name`, `local_ids`) and new ids of rooms and events (`new_id`) |

## Pattern of a handler

1. Who is asking: `CurrentUser` (or nobody) → `Actor` for the policy.
2. Parsing (`ApiJson`) and checking the input.
3. `state.policy.can_…(&actor, …)?`
4. The action through `state.storage`.
5. `state.events.send(recipients, Event::…)` if data changed (for room events, `api/rooms.rs::append`).
6. `Ok(Json(type_from_proto))`.

## Rooms and the stream

- Users in rooms and contacts are stored as `name@domain` addresses, as some of them live on other servers.
- A room event is added only by `api/rooms.rs::append`/`append_txn`: the next `seq`, the record, sending to members.
- A user's stream (`stream`) is one queue for WebSocket and `/sync`. Room events are stored there as references, so a deleted one arrives already erased.
- Old stream items (30 days) and `txn_id`s (a day) are cleaned by a scheduled task in `run.rs`.

## Federation

- An outgoing request is only `state.federation.call(domain, …)`; reliable delivery is only `state.federation.enqueue(domain, OutboxItem)`.
- An incoming request is a handler in `api/federation.rs` with `Signed<T>`; addresses from the body are compared with `origin` (`from_origin`).
- The access rules are the same as for own users (`policy.rs`), only the recipient or the sender is an address on another server. `can_chat` takes two `Party` values (an address + `user_id` if it is an own user) and checks only the half of own users.
- A room event of an own user goes to the members' servers by itself after `append_txn` (`rooms::federate`); a received one is added by `rooms::import_event` (without sending it again). Contacts: `contacts::import_contact_event`; direct chats and groups: `api/rooms_remote.rs` (`accept_remote_dm`, `accept_invite`, `import_event`). A transaction is parsed by `api/federation.rs::send`; our internal error rejects the whole transaction and the sender repeats it.
- A group of another server (`rooms_remote::remote_owner`): the handler does not change the copy itself but passes the action to the owner (`rooms_remote::forward`, `RoomOp`); the owner performs it with the same `op_*` functions (`op_send`, `op_invite_local_party`, `op_remove`, `op_set_role`, `op_patch`) as for its own users.
- A room's call is run by the server in `room_id` (`api/calls.rs::call_host`); there the action is performed by `run_call` (for foreign users too), otherwise `act` passes it to the call's server. Typing between servers is `Federation::send_ephemeral` (no queue), files of other servers are `Federation::fetch` + a cache in the same `FileStore` (`api/files.rs`).
- Federation tests: `tests/federation.rs`, servers in a shared `Net` (no real network).

## How to add a feature

1. Request and response types and the event go to `crates/proto`, the description to `docs/spec`.
2. A new migration (old ones never change) and methods in `storage/<area>.rs`.
3. An access rule in `policy.rs`.
4. A handler in `api/<area>.rs` by the pattern, a route in `api/mod.rs`.
5. Periodic work is `scheduler.every(…)` in `run.rs::schedule`.
6. A new setting is an entry in `koksha_deploy::params` and parsing in `config.rs`.
7. Tests: unit tests next to the code, end-to-end ones in `crates/server/tests/`.

## Conventions

- Code, comments, messages and docs are in English.
- Errors: `thiserror` in libraries, `ApiError` outside; details of internal errors go only to the log.
- No `unwrap()` in production code (clippy warns), `expect("…")` in tests.
- `cargo fmt`, `cargo clippy -D warnings` and `cargo test` pass before every commit (CI runs them too).
