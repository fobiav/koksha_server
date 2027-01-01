//! Status, online state and visibility of read receipts (spec 03 §3.8).
//!
//! The settings are in the open part of `prefs` (`status`, `show_online`, `show_online_allow`,
//! `receipts`). How a viewer sees a person is computed only by the person's server ([`view`]); the
//! others get a ready [`Presence`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::Method;
use koksha_proto::Event;
use koksha_proto::federation::{FedEphemeral, FedPresenceQuery, PREFIX};
use koksha_proto::presence::{
    Activity, PRESENCE_QUERY_MAX, Presence, PresenceQuery, PresenceResponse, ShowOnline, Status,
};
use serde_json::Value;

use super::extract::{ApiJson, CurrentUser, Signed};
use super::{ApiResult, AppError};
use crate::AppState;
use crate::clock::now_ms;
use crate::federation::remote::{domain_of, group_by_domain};
use crate::policy::UserCtx;
use crate::presence::Seen;

/// How long to wait for another server's answer about presence.
const QUERY_TIMEOUT: Duration = Duration::from_secs(4);

/// Open visibility settings from `prefs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Visibility {
    pub status: Status,
    pub show: ShowOnline,
    pub allow: BTreeSet<String>,
    pub receipts: bool,
}

impl Visibility {
    pub fn from_prefs(prefs: &Value) -> Self {
        let text = |k: &str| prefs.get(k).and_then(Value::as_str);
        Self {
            status: text("status").and_then(Status::parse).unwrap_or_default(),
            show: text("show_online")
                .and_then(ShowOnline::parse)
                .unwrap_or_default(),
            allow: prefs
                .get("show_online_allow")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_ascii_lowercase)
                        .collect()
                })
                .unwrap_or_default(),
            receipts: prefs
                .get("receipts")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        }
    }

    /// Whether others see this person's read receipts.
    pub fn public_receipts(&self) -> bool {
        self.receipts && self.status != Status::Invisible
    }
}

pub(super) fn visibility(state: &AppState, user_id: i64) -> ApiResult<Visibility> {
    Ok(Visibility::from_prefs(&state.storage.prefs(user_id)?))
}

/// Whether they know each other: a contact of the owner or a shared room.
fn related(state: &AppState, owner_id: i64, owner: &str, viewer: &str) -> ApiResult<bool> {
    Ok(state.storage.has_contact(owner_id, viewer)? || state.storage.share_room(owner, viewer)?)
}

/// How `viewer` sees a user of this server, `owner` (`owner_id`).
fn view(
    state: &AppState,
    owner_id: i64,
    owner: &str,
    vis: &Visibility,
    viewer: &str,
) -> ApiResult<Presence> {
    let viewer = viewer.to_ascii_lowercase();
    if viewer != owner {
        let allowed = vis.allow.contains(&viewer)
            || match vis.show {
                ShowOnline::All => true,
                ShowOnline::Contacts => state.storage.has_contact(owner_id, &viewer)?,
                ShowOnline::None => false,
            };
        if vis.status == Status::Invisible
            || !allowed
            || state.storage.is_blocked(owner_id, &viewer)?
            || !related(state, owner_id, owner, &viewer)?
        {
            return Ok(Presence::hidden(owner));
        }
    }
    let Seen { activity, phone } = state.online.seen(owner_id);
    Ok(Presence {
        user: owner.to_owned(),
        activity,
        status: (activity != Activity::Offline).then_some(vis.status),
        last_seen: if activity == Activity::Offline {
            state.storage.last_seen(owner_id)?
        } else {
            None
        },
        phone,
    })
}

/// How `viewer` sees a user of this server by address. `None` if there is none.
fn view_address(state: &AppState, address: &str, viewer: &str) -> ApiResult<Option<Presence>> {
    let Some(name) = state.local_name(address) else {
        return Ok(None);
    };
    let Some(user) = state.storage.user_by_name(&name.to_ascii_lowercase())? else {
        return Ok(None);
    };
    let owner = state.address_of(&user.username);
    let vis = visibility(state, user.id)?;
    view(state, user.id, &owner, &vis, viewer).map(Some)
}

/// Whom to tell about a user: contacts and members of their rooms.
fn watchers(state: &AppState, user_id: i64, address: &str) -> ApiResult<BTreeSet<String>> {
    let mut out: BTreeSet<String> = state
        .storage
        .contacts_of(user_id)?
        .into_iter()
        .map(|c| c.user)
        .collect();
    for room in state.storage.rooms_of(address)? {
        out.extend(state.storage.joined_members(&room)?);
    }
    out.remove(address);
    Ok(out)
}

/// Tells people who know a user of this server how they look now. Errors only go to the log:
/// presence is not worth breaking a request.
pub(crate) fn publish(state: &AppState, user_id: i64) {
    if let Err(e) = try_publish(state, user_id) {
        tracing::warn!(user_id, "sending presence: {e:?}");
    }
}

fn try_publish(state: &AppState, user_id: i64) -> ApiResult<()> {
    let Some(user) = state.storage.user_by_id(user_id)? else {
        return Ok(());
    };
    let address = state.address_of(&user.username);
    let vis = visibility(state, user_id)?;
    let mut local: HashMap<Presence, Vec<String>> = HashMap::new();
    let mut remote: BTreeMap<String, HashMap<Presence, Vec<String>>> = BTreeMap::new();
    for watcher in watchers(state, user_id, &address)? {
        let p = view(state, user_id, &address, &vis, &watcher)?;
        if state.local_name(&watcher).is_some() {
            local.entry(p).or_default().push(watcher);
        } else if let Some(domain) = domain_of(&watcher) {
            remote
                .entry(domain)
                .or_default()
                .entry(p)
                .or_default()
                .push(watcher);
        }
    }
    for (presence, users) in local {
        let ids = state.local_ids(&users)?;
        state.events.send(&ids, Event::Presence { presence })?;
    }
    for (domain, groups) in remote {
        let items: Vec<Value> = groups
            .into_iter()
            .filter_map(|(presence, to)| {
                serde_json::to_value(FedEphemeral::Presence { presence, to }).ok()
            })
            .collect();
        let fed = state.federation.clone();
        tokio::spawn(async move { fed.send_ephemeral(&domain, items).await });
    }
    Ok(())
}

/// A stream opened or closed, or a device became inactive: tell others if the person now looks
/// different. Going offline stores the time.
pub(super) fn activity_changed(state: &AppState, user_id: i64, changed: bool) {
    if !changed {
        return;
    }
    if state.online.activity(user_id) == Activity::Offline
        && let Err(e) = state.storage.set_last_seen(user_id, now_ms())
    {
        tracing::warn!(user_id, "last seen time: {e}");
    }
    publish(state, user_id);
}

/// Ephemeral `presence` from another server: show its user to ours.
pub(super) fn import(state: &AppState, origin: &str, presence: Presence, to: &[String]) {
    if domain_of(&presence.user).as_deref() != Some(origin) {
        return;
    }
    let users = acquainted(state, &presence.user, to);
    let _ = state.events.send(&users, Event::Presence { presence });
}

/// Who of `to` is our user and knows `user` of another server: a foreign server cannot show just
/// anyone to our users.
fn acquainted(state: &AppState, user: &str, to: &[String]) -> Vec<i64> {
    let mut users = Vec::new();
    for viewer in to {
        let Some(name) = state.local_name(viewer) else {
            continue;
        };
        let Ok(Some(row)) = state.storage.user_by_name(&name.to_ascii_lowercase()) else {
            continue;
        };
        let address = state.address_of(&row.username);
        if related(state, row.id, &address, user).unwrap_or(false) {
            users.push(row.id);
        }
    }
    users
}

/// Tells people who know the user, and the user's own devices, that the profile changed.
pub(super) fn publish_profile(state: &AppState, me: &UserCtx) {
    if let Err(e) = try_publish_profile(state, me) {
        tracing::warn!(user_id = me.user_id, "sending a profile: {e:?}");
    }
}

fn try_publish_profile(state: &AppState, me: &UserCtx) -> ApiResult<()> {
    let user = me.address.clone();
    let (local, remote): (Vec<String>, Vec<String>) = watchers(state, me.user_id, &user)?
        .into_iter()
        .partition(|w| state.local_name(w).is_some());
    let mut ids = state.local_ids(&local)?;
    ids.push(me.user_id);
    state
        .events
        .send(&ids, Event::Profile { user: user.clone() })?;
    for (domain, to) in group_by_domain(remote.into_iter()) {
        let user = user.clone();
        let Ok(item) = serde_json::to_value(FedEphemeral::Profile { user, to }) else {
            continue;
        };
        let fed = state.federation.clone();
        tokio::spawn(async move { fed.send_ephemeral(&domain, vec![item]).await });
    }
    Ok(())
}

/// Ephemeral `profile` from another server.
pub(super) fn import_profile(state: &AppState, origin: &str, user: String, to: &[String]) {
    if domain_of(&user).as_deref() != Some(origin) {
        return;
    }
    let users = acquainted(state, &user, to);
    let _ = state.events.send(&users, Event::Profile { user });
}

/// `POST /api/v0/presence`: how I see these people now.
pub async fn query(
    State(state): State<AppState>,
    CurrentUser(me): CurrentUser,
    ApiJson(req): ApiJson<PresenceQuery>,
) -> ApiResult<Json<PresenceResponse>> {
    if req.users.len() > PRESENCE_QUERY_MAX {
        return Err(AppError::bad_request("too many addresses"));
    }
    let mut presence = Vec::new();
    let mut remote = Vec::new();
    for address in req.users {
        let address = address.trim().to_ascii_lowercase();
        if state.local_name(&address).is_some() {
            presence.extend(view_address(&state, &address, &me.address)?);
        } else {
            remote.push(address);
        }
    }
    let asks = group_by_domain(remote.into_iter())
        .into_iter()
        .filter(|(domain, _)| state.federation.allowed(domain).is_ok())
        .map(|(domain, users)| {
            let req = FedPresenceQuery {
                viewer: me.address.clone(),
                users,
            };
            let fed = state.federation.clone();
            async move {
                let path = format!("{PREFIX}/presence");
                let call =
                    fed.call::<_, PresenceResponse>(&domain, Method::POST, &path, Some(&req));
                match tokio::time::timeout(QUERY_TIMEOUT, call).await {
                    Ok(Ok(r)) => r
                        .presence
                        .into_iter()
                        .filter(|p| req.users.contains(&p.user))
                        .collect(),
                    Ok(Err(e)) => {
                        tracing::info!(%domain, "presence: {e}");
                        Vec::new()
                    }
                    Err(_) => Vec::new(),
                }
            }
        });
    for list in futures_util::future::join_all(asks).await {
        presence.extend(list);
    }
    Ok(Json(PresenceResponse { presence }))
}

/// `POST /federation/v0/presence`: how a user of the sending server sees ours.
pub async fn fed_query(
    State(state): State<AppState>,
    req: Signed<FedPresenceQuery>,
) -> ApiResult<Json<PresenceResponse>> {
    if domain_of(&req.body.viewer).as_deref() != Some(req.origin.as_str()) {
        return Err(AppError::forbidden(
            "the address does not belong to the sending server",
        ));
    }
    if req.body.users.len() > PRESENCE_QUERY_MAX {
        return Err(AppError::bad_request("too many addresses"));
    }
    let mut presence = Vec::new();
    for address in &req.body.users {
        presence.extend(view_address(&state, address, &req.body.viewer)?);
    }
    Ok(Json(PresenceResponse { presence }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visibility_defaults_and_parsing() {
        let v = Visibility::from_prefs(&serde_json::json!({}));
        assert_eq!(v.status, Status::Online);
        assert_eq!(v.show, ShowOnline::All);
        assert!(v.public_receipts());
        let v = Visibility::from_prefs(&serde_json::json!({
            "status": "invisible", "show_online": "none",
            "show_online_allow": ["A@b"], "receipts": true
        }));
        assert_eq!(v.show, ShowOnline::None);
        assert!(v.allow.contains("a@b"));
        assert!(!v.public_receipts(), "invisible users do not show receipts");
        let v = Visibility::from_prefs(&serde_json::json!({"receipts": false}));
        assert!(!v.public_receipts());
    }
}
