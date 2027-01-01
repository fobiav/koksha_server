# Koksha server

Server of the Koksha messenger. The client is `fobiav/koksha` (Flutter UI and a Rust core).

- Read `ARCHITECTURE.md` first. The main rule: every cross-cutting concern has exactly one mechanism (policy, storage, events, settings, scheduler, error format). Do not add parallel ones.
- To change a feature, rewrite it so that it does the new thing cleanly; do not add a layer on top of the old code. No workarounds stacked on workarounds. A workaround found in existing code is reported first (what it is and whether it can be rewritten cleanly) and rewritten only when the owner agrees.
- Code, comments, messages and docs are in English. Translations live only in separate files (`docs/README.*.md`).
- Before a commit: `cargo fmt --all`, `cargo clippy --all-targets -- -D warnings`, `cargo test`, `shellcheck crates/deploy/install.sh`.
- The protocol changes first in `crates/proto` and `docs/spec`, then in the code. An incompatible change raises `PROTOCOL_VERSION`.
- The server must run on a VPS with 1 core and 1 GB of RAM.
- The repository is public: no secrets, addresses of private servers or personal data.
