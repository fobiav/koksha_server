//! `GET /api/info`: public information about the server.

use axum::Json;
use axum::extract::State;
use koksha_proto::discovery::RegistrationMode;
use koksha_proto::{PROTOCOL_VERSION, SOFTWARE_NAME, ServerInfo};

use super::ApiResult;
use crate::AppState;
use crate::policy::Actor;

pub async fn get_info(State(state): State<AppState>) -> ApiResult<Json<ServerInfo>> {
    state.policy.can_view_server_info(&Actor::Anonymous)?;
    Ok(Json(ServerInfo {
        name: state.config.server_name.clone(),
        software: SOFTWARE_NAME.to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        protocol: PROTOCOL_VERSION,
        registration_open: state.config.registration == RegistrationMode::Open,
        calls: state.config.livekit.is_some(),
        relay: state
            .config
            .relay
            .as_ref()
            .map(|r| koksha_proto::relay::RelayInfo {
                domain: r.domain.clone(),
            }),
        file_max: state.config.file_max_bytes,
        stun: state.config.stun.clone(),
        telegram: state.config.telegram_token.is_some() || !state.peers.with_telegram().is_empty(),
        extensions: state.config.extensions,
    }))
}
