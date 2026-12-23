//! `GET /.well-known/koksha`: how to find this server (spec 02 §2.1).

use axum::Json;
use axum::extract::State;
use koksha_proto::discovery::{Offers, WellKnown};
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
        offers: Offers {
            // A home PC is switched off too often to keep other people's copies.
            mirrors: state.config.mirrors
                && state.config.federation.enabled
                && state.config.relay_via.is_none(),
            telegram: state.config.telegram_share && state.config.telegram_token.is_some(),
        },
    })
}

/// `GET /join`: the page of an invite link (spec 10 §10.5). The invite code goes after `#` and does
/// not reach the server: the page builds a `koksha://join` link from it (for an invite to a space,
/// `space` and `code`, spec 03 §3.9).
pub async fn join_page(State(state): State<AppState>) -> axum::response::Html<String> {
    let api = query_escape(&state.config.public_url);
    let name = html_escape(&state.config.server_name);
    let domain = html_escape(&state.config.domain);
    axum::response::Html(format!(
        r#"<!doctype html>
<html lang="ru"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width">
<title>{name}</title></head>
<body style="font-family:sans-serif;max-width:32em;margin:3em auto;padding:0 1em">
<h1>{name}</h1>
<p>You are invited to a Koksha server.</p>
<p><a id="open" href="koksha://join?server={api}">Open in Koksha</a></p>
<p>If the app did not open: choose "Another server" on the registration screen and paste
this whole link, or the server address and then the code.</p>
<p>Server address: <b>{domain}</b></p>
<p id="code" hidden>Invite code: <b id="invite"></b></p>
<p>No app yet? Install it and open the link again.</p>
<script>
var h=new URLSearchParams(location.hash.slice(1)),o=document.getElementById("open"),c=h.get("invite");
if(c){{o.href+="&invite="+encodeURIComponent(c);
var f=h.get("from");if(f)o.href+="&from="+encodeURIComponent(f);
document.getElementById("invite").textContent=c;document.getElementById("code").hidden=false;}}
var sp=h.get("space"),sc=h.get("code");
if(sp&&sc){{o.href+="&space="+encodeURIComponent(sp)+"&code="+encodeURIComponent(sc);}}
</script>
</body></html>"#
    ))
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
