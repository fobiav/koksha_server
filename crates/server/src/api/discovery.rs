//! `GET /.well-known/koksha`: how to find this server (spec 02 §2.1).

use axum::Json;
use axum::extract::State;
use koksha_proto::discovery::WellKnown;
use koksha_proto::{PROTOCOL_VERSION, SOFTWARE_NAME};

use crate::AppState;

pub async fn well_known(State(state): State<AppState>) -> Json<WellKnown> {
    Json(WellKnown {
        api: state.api_url(),
        domain: state.config.domain.clone(),
        server_key: state.identity.public_key_string(),
        software: SOFTWARE_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol: PROTOCOL_VERSION,
        registration: state.config.registration,
        offers: state.policy.offers(&state.config, None),
    })
}

/// Where the released app is downloaded from; the links always lead to the latest version.
const APP_FILES: &str = "https://github.com/fobiav/koksha/releases/latest/download";

/// `GET /join`: the page of an invite link (spec 10 §10.5): download the app, then open the invite
/// in it. The invite code goes after `#` and does not reach the server: the page builds a
/// `koksha://join` link from it (for an invite to a space, `space` and `code`, spec 03 §3.9). The
/// texts are in `join/texts.json`, the browser picks the language.
pub async fn join_page(State(state): State<AppState>) -> axum::response::Html<String> {
    // Our own values go first: the server's name may contain anything, also a placeholder.
    let page = include_str!("join/page.html")
        .replace("{{texts}}", include_str!("join/texts.json"))
        .replace("{{files}}", APP_FILES)
        .replace("{{api}}", &query_escape(&state.config.public_url))
        .replace("{{domain}}", &html_escape(&state.config.domain))
        .replace("{{name}}", &html_escape(&state.config.server_name));
    axum::response::Html(page)
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A value for a query string: everything except safe characters becomes `%XX`.
fn query_escape(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}
