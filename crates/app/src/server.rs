use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use whatsapp_digest_core::{
    AppSettings, ConnectionStatus, DigestPipeline, KnownGroup, LlmProviderKind, NewWatchRule,
    PublicSettings, Storage, WhatsAppBridge,
};

#[derive(Clone)]
pub struct AppState {
    pub storage: Storage,
    pub bridge: WhatsAppBridge,
    pub pipeline: DigestPipeline,
}

#[derive(Serialize)]
struct StatusResponse {
    connection: ConnectionStatus,
    known_groups: Vec<KnownGroup>,
}

#[derive(Deserialize)]
struct RunQuery {
    #[serde(default = "default_true")]
    dry_run: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct UpdateSettingsPayload {
    smtp_host: String,
    smtp_port: u16,
    smtp_username: String,
    #[serde(default)]
    smtp_password: Option<String>,
    smtp_from: String,
    llm_provider: LlmProviderKind,
    #[serde(default)]
    llm_api_key: Option<String>,
    llm_model: String,
    llm_base_url: String,
}

#[derive(Serialize)]
struct ApiError {
    error: String,
}

fn internal_error(err: anyhow::Error) -> (StatusCode, Json<ApiError>) {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(ApiError {
            error: err.to_string(),
        }),
    )
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index_page))
        .route("/api/status", get(get_status))
        .route("/api/rules", get(list_rules).post(create_rule))
        .route("/api/rules/{id}", delete(delete_rule))
        .route("/api/rules/{id}/run", post(run_rule))
        .route("/api/settings", get(get_settings).put(update_settings))
        .route("/api/logs", get(list_logs))
        .with_state(state)
}

async fn index_page() -> Html<&'static str> {
    Html(include_str!("ui.html"))
}

async fn get_status(State(state): State<AppState>) -> impl IntoResponse {
    let known_groups = state.storage.list_known_groups().unwrap_or_default();
    Json(StatusResponse {
        connection: state.bridge.status(),
        known_groups,
    })
}

async fn list_rules(
    State(state): State<AppState>,
) -> Result<Json<Vec<whatsapp_digest_core::WatchRule>>, (StatusCode, Json<ApiError>)> {
    state.storage.list_rules().map(Json).map_err(internal_error)
}

async fn create_rule(
    State(state): State<AppState>,
    Json(payload): Json<NewWatchRule>,
) -> Result<(StatusCode, Json<whatsapp_digest_core::WatchRule>), (StatusCode, Json<ApiError>)> {
    if payload.group_name.trim().is_empty()
        || payload.recipient_email.trim().is_empty()
        || payload.tracking_description.trim().is_empty()
    {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "Debes completar el grupo, el correo y la descripción.".to_string(),
            }),
        ));
    }
    let rule = state.storage.add_rule(payload).map_err(internal_error)?;
    Ok((StatusCode::CREATED, Json(rule)))
}

async fn delete_rule(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, (StatusCode, Json<ApiError>)> {
    let deleted = state.storage.delete_rule(&id).map_err(internal_error)?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err((
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "Regla no encontrada".to_string(),
            }),
        ))
    }
}

async fn run_rule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<RunQuery>,
) -> Result<Json<whatsapp_digest_core::DigestRunResult>, (StatusCode, Json<ApiError>)> {
    state
        .pipeline
        .run_rule(&id, query.dry_run)
        .await
        .map(Json)
        .map_err(internal_error)
}

async fn get_settings(
    State(state): State<AppState>,
) -> Result<Json<PublicSettings>, (StatusCode, Json<ApiError>)> {
    let settings = state.storage.get_settings().map_err(internal_error)?;
    Ok(Json(PublicSettings::from(&settings)))
}

async fn update_settings(
    State(state): State<AppState>,
    Json(payload): Json<UpdateSettingsPayload>,
) -> Result<Json<PublicSettings>, (StatusCode, Json<ApiError>)> {
    let existing = state.storage.get_settings().map_err(internal_error)?;
    let updated = AppSettings {
        smtp_host: payload.smtp_host.trim().to_string(),
        smtp_port: payload.smtp_port,
        smtp_username: payload.smtp_username.trim().to_string(),
        smtp_password: match payload.smtp_password {
            Some(p) if !p.is_empty() => p,
            _ => existing.smtp_password,
        },
        smtp_from: payload.smtp_from.trim().to_string(),
        llm_provider: payload.llm_provider,
        llm_api_key: match payload.llm_api_key {
            Some(k) if !k.is_empty() => k,
            _ => existing.llm_api_key,
        },
        llm_model: payload.llm_model.trim().to_string(),
        llm_base_url: payload.llm_base_url.trim().to_string(),
    };
    state
        .storage
        .save_settings(&updated)
        .map_err(internal_error)?;
    Ok(Json(PublicSettings::from(&updated)))
}

async fn list_logs(
    State(state): State<AppState>,
) -> Result<Json<Vec<whatsapp_digest_core::DigestLogEntry>>, (StatusCode, Json<ApiError>)> {
    state
        .storage
        .list_digest_logs(30)
        .map(Json)
        .map_err(internal_error)
}
