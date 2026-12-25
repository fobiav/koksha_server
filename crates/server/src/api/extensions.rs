//! The catalogue of extensions (spec 03 §3.13). The server does not run or change them: it keeps
//! files and checks by signatures who may publish and update.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode};
use futures_util::StreamExt;
use koksha_proto::extension::{
    Catalogue, CatalogueEntry, EXTENSION_CARD_MAX, EXTENSION_SOURCE_MAX, EXTENSIONS_PER_USER,
    ExtensionError, ExtensionFile, PublishExtension, SetExtensionTeam, extension_card,
    extension_version, is_extension_name,
};
use koksha_proto::federation::PREFIX;
use koksha_proto::{ApiError, ErrorCode};

use super::extract::{ApiJson, CurrentUser, Signed};
use super::{ApiResult, AppError, admin};
use crate::AppState;
use crate::clock::now_ms;
use crate::crypto::sha256_hex;
use crate::federation::pct;
use crate::federation::remote::domain_of;
use crate::ratelimit;
use crate::storage::StoredExtension;

/// The longest list.
const LIST_MAX: u32 = 1000;
/// How many servers to ask for their catalogues at once.
const ASK_PARALLEL: usize = 4;

fn on(state: &AppState) -> ApiResult<()> {
    if state.config.extensions {
        return Ok(());
    }
    Err(AppError::forbidden("no extensions on this server"))
}

fn no_such() -> AppError {
    AppError::not_found("no such extension")
}

fn refused(e: ExtensionError) -> AppError {
    match e {
        ExtensionError::Stranger => AppError::forbidden(e.to_string()),
        _ => AppError::bad_request(e.to_string()),
    }
}

fn find(state: &AppState, owner: &str, name: &str) -> ApiResult<StoredExtension> {
    on(state)?;
    let found = state.storage.extension(owner, name)?.ok_or_else(no_such)?;
    if let Some(origin) = &found.origin {
        state.policy.can_federate(&state.config, origin)?;
    }
    Ok(found)
}

/// `GET /api/v0/extensions`.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(_): CurrentUser,
) -> ApiResult<Json<Catalogue>> {
    on(&state)?;
    let extensions = state
        .storage
        .extensions(false, LIST_MAX)?
        .into_iter()
        .filter(|e| !e.entry.withdrawn)
        .filter(|e| {
            e.origin
                .as_ref()
                .is_none_or(|o| state.policy.can_federate(&state.config, o).is_ok())
        })
        .map(|e| e.entry)
        .collect();
    Ok(Json(Catalogue { extensions }))
}

/// `GET /api/v0/extensions/{owner}/{name}`: is there a new version, was it withdrawn.
pub async fn get(
    State(state): State<AppState>,
    CurrentUser(_): CurrentUser,
    Path((owner, name)): Path<(String, String)>,
) -> ApiResult<Json<CatalogueEntry>> {
    Ok(Json(find(&state, &owner, &name)?.entry))
}

/// `GET /api/v0/extensions/{owner}/{name}/source`.
pub async fn source(
    State(state): State<AppState>,
    CurrentUser(_): CurrentUser,
    Path((owner, name)): Path<(String, String)>,
) -> ApiResult<Json<ExtensionFile>> {
    let found = find(&state, &owner, &name)?;
    if found.entry.withdrawn {
        return Err(no_such());
    }
    let Some(origin) = &found.origin else {
        return own_file(&state, found.entry).map(Json);
    };
    let path = format!("{PREFIX}/extensions/{}/{}/source", pct(&owner), pct(&name));
    let file: ExtensionFile = state
        .federation
        .call(origin, Method::GET, &path, None::<&()>)
        .await?;
    Ok(Json(file))
}

fn own_file(state: &AppState, entry: CatalogueEntry) -> ApiResult<ExtensionFile> {
    let r = &entry.record;
    let source = state.storage.extension_source(&r.owner, &r.name)?;
    Ok(ExtensionFile {
        source: source.ok_or_else(no_such)?,
        entry,
    })
}

/// `PUT /api/v0/extensions/{owner}/{name}`: a version signed by the user themselves. A helper of an
/// owner from another server publishes there through the own server.
pub async fn publish(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((owner, name)): Path<(String, String)>,
    ApiJson(req): ApiJson<PublishExtension>,
) -> ApiResult<Json<CatalogueEntry>> {
    on(&state)?;
    state
        .limits
        .hit(
            &format!("extension:{}", me.user_id),
            ratelimit::PUBLISH_EXTENSION,
        )
        .map_err(AppError::RateLimited)?;
    if req.record.signer != me.address {
        return Err(AppError::forbidden("signed by someone else"));
    }
    same(&req, &owner, &name)?;
    if state.local_name(&owner).is_some() {
        return accept(&state, &req).map(Json);
    }
    let domain = domain_of(&owner).ok_or_else(no_such)?;
    let path = format!("{PREFIX}/extensions/{}/{}", pct(&owner), pct(&name));
    let entry: CatalogueEntry = state
        .federation
        .call(&domain, Method::PUT, &path, Some(&req))
        .await?;
    import(&state, &domain).await;
    Ok(Json(entry))
}

fn same(req: &PublishExtension, owner: &str, name: &str) -> ApiResult<()> {
    if req.record.owner == owner && req.record.name == name {
        return Ok(());
    }
    Err(AppError::bad_request("the record is about another one"))
}

/// A version of an extension of an own user. The signer has been checked to be who they are.
fn accept(state: &AppState, req: &PublishExtension) -> ApiResult<CatalogueEntry> {
    let r = &req.record;
    let owner = state
        .local_name(&r.owner)
        .map(|n| state.storage.user_by_name(n))
        .transpose()?
        .flatten()
        .ok_or_else(no_such)?;
    let old = state.storage.extension(&r.owner, &r.name)?;
    let team = old.as_ref().and_then(|o| o.entry.team.clone());
    r.verify(&owner.profile.identity_key, team.as_ref())
        .map_err(refused)?;
    if req.source.len() > EXTENSION_SOURCE_MAX {
        return Err(AppError::bad_request("the file is larger than 1 MB"));
    }
    r.verify_file(&sha256_hex(req.source.as_bytes()), req.source.len())
        .map_err(refused)?;
    let card = extension_card(&req.source, r).map_err(refused)?;
    match &old {
        Some(o) if o.entry.withdrawn => {
            return Err(AppError::forbidden(
                "this extension was withdrawn by the server administrator",
            ));
        }
        Some(o) => {
            if extension_version(&r.version) <= extension_version(&o.entry.record.version) {
                return Err(AppError::conflict(
                    "this or a newer version is there already",
                ));
            }
        }
        // Helpers appear only after the first version, so it is always of the owner.
        None => {
            if state.storage.extensions_count(&r.owner)? >= EXTENSIONS_PER_USER {
                return Err(AppError::forbidden("too many extensions, delete old ones"));
            }
        }
    }
    let entry = CatalogueEntry {
        record: r.clone(),
        team,
        card,
        withdrawn: false,
    };
    state.storage.put_extension(&entry, &req.source, now_ms())?;
    tracing::info!(owner = %r.owner, name = %r.name, version = %r.version, by = %r.signer, "extension published");
    Ok(entry)
}

/// `PUT /api/v0/extensions/{owner}/{name}/team`: who else may publish versions; only the owner.
pub async fn set_team(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((owner, name)): Path<(String, String)>,
    ApiJson(req): ApiJson<SetExtensionTeam>,
) -> ApiResult<Json<CatalogueEntry>> {
    let mut found = own(&state, &me.address, &owner, &name)?;
    let team = req.team;
    if team.owner != owner || team.name != name {
        return Err(AppError::bad_request("the list is about another one"));
    }
    let key = state
        .storage
        .user_by_id(me.user_id)?
        .ok_or_else(no_such)?
        .profile
        .identity_key;
    team.verify(&key).map_err(refused)?;
    if found.entry.team.as_ref().is_some_and(|t| t.at >= team.at) {
        return Err(AppError::conflict("there is a newer list"));
    }
    state.storage.set_extension_team(&team)?;
    found.entry.team = Some(team);
    Ok(Json(found.entry))
}

/// An extension of the person themselves.
fn own(state: &AppState, me: &str, owner: &str, name: &str) -> ApiResult<StoredExtension> {
    let found = find(state, owner, name)?;
    if owner != me || found.origin.is_some() {
        return Err(AppError::forbidden("this extension is not yours"));
    }
    Ok(found)
}

/// `DELETE /api/v0/extensions/{owner}/{name}`: the owner takes it out of the catalogue. It stays
/// where it is installed.
pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((owner, name)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    if own(&state, &me.address, &owner, &name)?.entry.withdrawn {
        return Err(AppError::forbidden(
            "this extension was withdrawn by the server administrator",
        ));
    }
    state.storage.delete_extension(&owner, &name)?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v0/extensions/{owner}/{name}/withdraw`: a server administrator takes a harmful one
/// away for good.
pub async fn withdraw(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    Path((owner, name)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    admin::need_admin(&state, &me)?;
    find(&state, &owner, &name)?;
    state.storage.withdraw_extension(&owner, &name)?;
    tracing::info!(%owner, %name, by = %me.address, "extension withdrawn");
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /federation/v0/extensions`: published on this server.
pub async fn fed_list(State(state): State<AppState>, _: Signed<()>) -> ApiResult<Json<Catalogue>> {
    on(&state)?;
    let extensions = state
        .storage
        .extensions(true, LIST_MAX)?
        .into_iter()
        .map(|e| e.entry)
        .collect();
    Ok(Json(Catalogue { extensions }))
}

/// `GET /federation/v0/extensions/{owner}/{name}/source`.
pub async fn fed_source(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    _: Signed<()>,
) -> ApiResult<Json<ExtensionFile>> {
    let found = find(&state, &owner, &name)?;
    if found.origin.is_some() || found.entry.withdrawn {
        return Err(no_such());
    }
    own_file(&state, found.entry).map(Json)
}

/// `PUT /federation/v0/extensions/{owner}/{name}`: a version from a helper who lives on the server
/// that asks.
pub async fn fed_publish(
    State(state): State<AppState>,
    Path((owner, name)): Path<(String, String)>,
    req: Signed<PublishExtension>,
) -> ApiResult<Json<CatalogueEntry>> {
    on(&state)?;
    if domain_of(&req.body.record.signer).as_deref() != Some(&req.origin) {
        return Err(AppError::Api(ApiError::new(
            ErrorCode::Forbidden,
            "the signer is not from this server",
        )));
    }
    same(&req.body, &owner, &name)?;
    accept(&state, &req.body).map(Json)
}

/// The catalogues of known servers (scheduled task).
pub async fn refresh(state: &AppState) {
    if !state.config.extensions || !state.config.federation.enabled {
        return;
    }
    futures_util::stream::iter(state.peers.with_extensions())
        .for_each_concurrent(ASK_PARALLEL, |d| async move { import(state, &d).await })
        .await;
}

async fn import(state: &AppState, domain: &str) {
    let path = format!("{PREFIX}/extensions");
    let got: Result<Catalogue, _> = state
        .federation
        .call(domain, Method::GET, &path, None::<&()>)
        .await;
    let mut all = match got {
        Ok(c) => c.extensions,
        Err(e) => return tracing::debug!(%domain, "extensions: {e}"),
    };
    // A server speaks only for its own users. Signatures are checked by those who install: only
    // they know the owner's key for sure.
    all.retain(|e| {
        domain_of(&e.record.owner).as_deref() == Some(domain)
            && is_extension_name(&e.record.name)
            && e.card.to_string().len() <= EXTENSION_CARD_MAX
    });
    all.truncate(LIST_MAX as usize);
    if let Err(e) = state.storage.import_extensions(domain, &all, now_ms()) {
        tracing::error!(%domain, "extensions: {e}");
    }
}
