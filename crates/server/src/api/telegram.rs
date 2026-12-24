//! Telegram sticker packs (spec 03 §3.4.3). The server only fetches them with its bot and passes
//! files as they are; the client builds and encrypts the pack.

use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::Method;
use futures_util::StreamExt;
use koksha_proto::federation::PREFIX;
use koksha_proto::telegram::{TelegramSticker, TelegramStickerKind, TelegramStickerSet};
use koksha_proto::{ApiError, ErrorCode};
use serde::Deserialize;

use super::extract::{CurrentUser, Signed};
use super::{ApiResult, AppError};
use crate::AppState;
use crate::federation::FedError;
use crate::federation::transport::OutRequest;
use crate::ratelimit;

const API: &str = "https://api.telegram.org";
/// Telegram stickers are at most 512 KB.
const FILE_MAX: usize = 1024 * 1024;
/// How many other servers to ask for one set.
const HELPERS_MAX: usize = 3;
/// Wait this long at most when Telegram asks to slow down, s.
const WAIT_MAX: u64 = 8;

#[derive(Deserialize)]
struct Answer<T> {
    ok: bool,
    #[serde(default)]
    description: Option<String>,
    result: Option<T>,
    #[serde(default)]
    parameters: Option<Parameters>,
}

#[derive(Deserialize)]
struct Parameters {
    #[serde(default)]
    retry_after: Option<u64>,
}

impl<T> Answer<T> {
    fn wait(&self) -> Option<u64> {
        self.parameters.as_ref()?.retry_after
    }
}

#[derive(Deserialize)]
struct RawSet {
    name: String,
    title: String,
    stickers: Vec<RawSticker>,
}

#[derive(Deserialize)]
struct RawSticker {
    file_id: String,
    #[serde(default)]
    file_unique_id: String,
    #[serde(default)]
    emoji: Option<String>,
    #[serde(default)]
    is_animated: bool,
    #[serde(default)]
    is_video: bool,
}

#[derive(Deserialize)]
struct RawFile {
    file_path: Option<String>,
}

fn unavailable(message: impl Into<String>) -> AppError {
    AppError::Api(ApiError::new(ErrorCode::Unavailable, message.into()))
}

fn token(state: &AppState) -> ApiResult<&str> {
    state
        .config
        .telegram_token
        .as_deref()
        .ok_or_else(|| AppError::forbidden("no Telegram bot is set up on this server"))
}

async fn fetch(state: &AppState, url: String) -> ApiResult<Vec<u8>> {
    let req = OutRequest {
        method: Method::GET,
        url,
        headers: Vec::new(),
        body: Vec::new(),
        long: false,
    };
    // The URL contains the bot token: it must not get into an error or the log.
    match tokio::time::timeout(Duration::from_secs(20), state.outside.send(req)).await {
        Ok(Ok(res)) => Ok(res.body),
        _ => {
            tracing::warn!("Telegram does not answer");
            Err(unavailable("Telegram does not answer"))
        }
    }
}

async fn call<T: serde::de::DeserializeOwned>(
    state: &AppState,
    method: &str,
    query: &str,
) -> ApiResult<T> {
    let token = token(state)?;
    let url = format!("{API}/bot{token}/{method}?{query}");
    let ask = || async {
        let body = fetch(state, url.clone()).await?;
        serde_json::from_slice::<Answer<T>>(&body)
            .map_err(|_| unavailable("unexpected answer from Telegram"))
    };
    let mut answer = ask().await?;
    // Too many requests: Telegram says when to come again.
    if let Some(wait) = answer.wait() {
        tracing::warn!("Telegram asks to wait {wait} s");
        if wait <= WAIT_MAX {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            answer = ask().await?;
        }
        if answer.wait().is_some() {
            return Err(unavailable("too many requests to Telegram"));
        }
    }
    match answer.result {
        Some(r) if answer.ok => Ok(r),
        _ => Err(AppError::not_found(format!(
            "Telegram: {}",
            answer.description.unwrap_or_else(|| "refused".into())
        ))),
    }
}

fn word(s: &str, max: usize) -> bool {
    (1..=max).contains(&s.len())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn limit(state: &AppState, key: String) -> ApiResult<()> {
    state
        .limits
        .hit(&key, ratelimit::TELEGRAM)
        .map_err(AppError::RateLimited)
}

/// Separates the file id from the server whose bot issued it: ids of one bot mean
/// nothing to another.
const AT: char = '@';

async fn own_set(state: &AppState, name: &str) -> ApiResult<TelegramStickerSet> {
    let set: RawSet = call(state, "getStickerSet", &format!("name={name}")).await?;
    Ok(TelegramStickerSet {
        name: set.name,
        title: set.title,
        stickers: set
            .stickers
            .into_iter()
            .map(|s| TelegramSticker {
                file_id: s.file_id,
                unique_id: s.file_unique_id,
                emoji: s.emoji.unwrap_or_default(),
                kind: if s.is_animated {
                    TelegramStickerKind::Animated
                } else if s.is_video {
                    TelegramStickerKind::Video
                } else {
                    TelegramStickerKind::Image
                },
            })
            .collect(),
    })
}

async fn own_file(state: &AppState, file_id: &str) -> ApiResult<Vec<u8>> {
    let file: RawFile = call(state, "getFile", &format!("file_id={file_id}")).await?;
    let path = file
        .file_path
        .filter(|p| !p.contains("..") && !p.contains(['?', '#']))
        .ok_or_else(|| AppError::not_found("no such file"))?;
    let bytes = fetch(state, format!("{API}/file/bot{}/{path}", token(state)?)).await?;
    if bytes.len() > FILE_MAX {
        return Err(AppError::bad_request("the file is too big"));
    }
    Ok(bytes)
}

/// Asks other servers for the set. They learn its name but not who asked. `None`: nobody
/// offers help.
async fn helped_set(state: &AppState, name: &str) -> Option<ApiResult<TelegramStickerSet>> {
    let path = format!("{PREFIX}/telegram/stickers/{name}");
    let mut failed = None;
    for again in [false, true] {
        if again {
            super::peers::greet_missing(state).await;
        }
        for domain in state.peers.with_telegram().into_iter().take(HELPERS_MAX) {
            let got: Result<TelegramStickerSet, _> = state
                .federation
                .call(&domain, Method::GET, &path, None::<&()>)
                .await;
            match got {
                Ok(mut set) => {
                    for s in &mut set.stickers {
                        s.file_id = format!("{}{AT}{domain}", s.file_id);
                    }
                    return Some(Ok(set));
                }
                Err(e) => {
                    tracing::warn!(%domain, "Telegram through another server: {e}");
                    // It answered: there is no such set.
                    if let FedError::Remote(e) = &e
                        && e.code == ErrorCode::NotFound
                    {
                        return Some(Err(AppError::Api(e.clone())));
                    }
                    failed = Some(Err(AppError::Api(e.into_api())));
                }
            }
        }
    }
    failed
}

async fn helped_file(state: &AppState, domain: &str, file_id: &str) -> ApiResult<Vec<u8>> {
    let path = format!("{PREFIX}/telegram/files/{file_id}");
    let mut got = state.federation.fetch(domain, &path).await;
    if let Err(FedError::Unavailable(e)) = &got {
        tracing::warn!(%domain, "a sticker through another server: {e}");
        got = state.federation.fetch(domain, &path).await;
    }
    let mut body = got.map_err(|e| AppError::Api(e.into_api()))?;
    let mut out = Vec::new();
    while let Some(chunk) = body.next().await {
        out.extend_from_slice(&chunk.map_err(unavailable)?);
        if out.len() > FILE_MAX {
            return Err(AppError::bad_request("the file is too big"));
        }
    }
    Ok(out)
}

/// `GET /api/v0/telegram/stickers/{name}`. Without a bot, or when Telegram is out of
/// reach from here, other servers that offered help are asked.
pub async fn sticker_set(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(name): Path<String>,
) -> ApiResult<Json<TelegramStickerSet>> {
    limit(&state, format!("telegram:{}", me.user_id))?;
    if !word(&name, 64) {
        return Err(AppError::bad_request("bad sticker set name"));
    }
    let own = own_set(&state, &name).await;
    let retry = match &own {
        Ok(_) => false,
        Err(AppError::Api(e)) => matches!(e.code, ErrorCode::Unavailable | ErrorCode::Forbidden),
        Err(_) => true,
    };
    if retry && let Some(set) = helped_set(&state, &name).await {
        return set.map(Json);
    }
    own.map(Json)
}

/// `GET /api/v0/telegram/files/{file_id}` — the bytes of a sticker.
pub async fn file(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path(file_id): Path<String>,
) -> ApiResult<Vec<u8>> {
    limit(&state, format!("telegram:{}", me.user_id))?;
    let (id, from) = match file_id.split_once(AT) {
        Some((id, domain)) => (id, Some(domain)),
        None => (file_id.as_str(), None),
    };
    if !word(id, 200) {
        return Err(AppError::bad_request("bad file_id"));
    }
    match from {
        // Only servers that offered help, not any domain from the request.
        Some(d) => {
            if !state.peers.offers(d).telegram {
                super::peers::greet_missing(&state).await;
            }
            if !state.peers.offers(d).telegram {
                return Err(AppError::bad_request("bad file_id"));
            }
            helped_file(&state, d, id).await
        }
        None => own_file(&state, id).await,
    }
}

fn shared(state: &AppState, origin: &str) -> ApiResult<()> {
    if !state.config.telegram_share && !state.policy.trusts(&state.config, origin) {
        return Err(AppError::forbidden(
            "this server does not fetch Telegram for others",
        ));
    }
    limit(state, format!("telegram@{origin}"))
}

/// `GET /federation/v0/telegram/stickers/{name}` — for another server.
pub async fn fed_sticker_set(
    State(state): State<AppState>,
    Path(name): Path<String>,
    req: Signed<()>,
) -> ApiResult<Json<TelegramStickerSet>> {
    shared(&state, &req.origin)?;
    if !word(&name, 64) {
        return Err(AppError::bad_request("bad sticker set name"));
    }
    own_set(&state, &name).await.map(Json)
}

/// `GET /federation/v0/telegram/files/{file_id}` — for another server.
pub async fn fed_file(
    State(state): State<AppState>,
    Path(file_id): Path<String>,
    req: Signed<()>,
) -> ApiResult<Vec<u8>> {
    shared(&state, &req.origin)?;
    if !word(&file_id, 200) {
        return Err(AppError::bad_request("bad file_id"));
    }
    own_file(&state, &file_id).await
}
