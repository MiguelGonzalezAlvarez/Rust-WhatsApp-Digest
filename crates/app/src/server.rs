use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures_util::stream::Stream;
use serde::{Deserialize, Serialize};
use whatsapp_digest_core::{
    AppSettings, ConnectionStatus, DigestPipeline, KnownGroup, LlmProviderKind, NewWatchRule,
    NotificationChannel, PublicSettings, Storage, UpdateWatchRule, WhatsAppBridge,
    default_ntfy_server_url,
};

use crate::autostart::{AutostartManager, AutostartStatus};

#[derive(Clone)]
pub struct AppState {
    pub storage: Storage,
    pub bridge: WhatsAppBridge,
    pub pipeline: DigestPipeline,
    pub autostart: Arc<dyn AutostartManager>,
    pub auth_token: Option<String>,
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

#[derive(Deserialize)]
struct SimulateQuery {
    #[serde(default = "default_true")]
    send_email: bool,
}

#[derive(Deserialize)]
struct TestEmailPayload {
    recipient: String,
}

#[derive(Serialize)]
struct TestEmailResponse {
    ok: bool,
    recipient: String,
}

#[derive(Deserialize, Default)]
struct TestNotificationPayload {
    #[serde(default)]
    recipient: Option<String>,
}

#[derive(Serialize)]
struct TestNotificationResponse {
    ok: bool,
    message: String,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct LoginPayload {
    token: String,
}

#[derive(Deserialize)]
struct ResendSetupPayload {
    api_key: String,
    #[serde(default)]
    from_email: Option<String>,
}

#[derive(Deserialize)]
struct AutostartTogglePayload {
    enabled: bool,
}

#[derive(Deserialize)]
struct UpdateSettingsPayload {
    #[serde(default)]
    notification_channel: Option<NotificationChannel>,
    #[serde(default)]
    ntfy_server_url: Option<String>,
    #[serde(default)]
    ntfy_topic: Option<String>,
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
        .route("/healthz", get(healthz))
        .route("/api/login", post(login_route))
        .route("/api/logout", post(logout_route))
        .route("/", get(index_page))
        .route("/api/status", get(get_status))
        .route("/api/events", get(get_events))
        .route("/api/whatsapp/reconnect", post(whatsapp_reconnect))
        .route("/api/whatsapp/logout", post(whatsapp_logout))
        .route("/api/whatsapp/unlink", post(whatsapp_logout))
        .route("/api/rules", get(list_rules).post(create_rule))
        .route("/api/rules/{id}", put(update_rule).delete(delete_rule))
        .route("/api/rules/{id}/toggle", post(toggle_rule))
        .route("/api/rules/{id}/run", post(run_rule))
        .route("/api/rules/{id}/simulate", post(simulate_rule))
        .route("/api/settings", get(get_settings).put(update_settings))
        .route("/api/settings/resend-setup", post(setup_resend))
        .route(
            "/api/settings/autostart",
            get(get_autostart).put(update_autostart),
        )
        .route("/api/settings/test-email", post(send_test_email))
        .route(
            "/api/settings/test-notification",
            post(send_test_notification),
        )
        .route("/api/logs", get(list_logs))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_guard_middleware,
        ))
        .layer(axum::middleware::from_fn(csrf_guard_middleware))
        .with_state(state)
}

async fn healthz() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "app": "rust-whatsapp-digest"
        })),
    )
}

async fn login_route(
    State(state): State<AppState>,
    Json(payload): Json<LoginPayload>,
) -> Result<Response, (StatusCode, Json<ApiError>)> {
    if let Some(ref expected) = state.auth_token
        && !constant_time_eq(&payload.token, expected)
    {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(ApiError {
                error: "Invalid access token".to_string(),
            }),
        ));
    }

    let cookie_val = state.auth_token.as_deref().unwrap_or(&payload.token);
    let cookie_header =
        format!("rwd_session={cookie_val}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000");

    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) = header::HeaderValue::from_str(&cookie_header) {
        response.headers_mut().insert(header::SET_COOKIE, val);
    }
    Ok(response)
}

async fn logout_route() -> impl IntoResponse {
    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    if let Ok(val) =
        header::HeaderValue::from_str("rwd_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")
    {
        response.headers_mut().insert(header::SET_COOKIE, val);
    }
    response
}

async fn csrf_guard_middleware(request: Request, next: Next) -> Response {
    let method = request.method();
    let is_mutating = method == Method::POST
        || method == Method::PUT
        || method == Method::DELETE
        || method == Method::PATCH;

    if is_mutating && let Some(origin_header) = request.headers().get(header::ORIGIN) {
        let origin_str = match origin_header.to_str() {
            Ok(s) => s,
            Err(_) => {
                return (
                    StatusCode::FORBIDDEN,
                    Json(ApiError {
                        error: "Cross-origin request rejected: invalid Origin header".to_string(),
                    }),
                )
                    .into_response();
            }
        };

        let host_str = request
            .headers()
            .get("x-forwarded-host")
            .and_then(|h| h.to_str().ok())
            .and_then(|h| h.split(',').next())
            .map(str::trim)
            .or_else(|| {
                request
                    .headers()
                    .get(header::HOST)
                    .and_then(|h| h.to_str().ok())
            })
            .or_else(|| request.uri().authority().map(|a| a.as_str()));

        let matches = match host_str {
            Some(host) => origin_matches_host(origin_str, host),
            None => false,
        };

        if !matches {
            return (
                StatusCode::FORBIDDEN,
                Json(ApiError {
                    error: "Cross-origin request rejected: Origin does not match Host".to_string(),
                }),
            )
                .into_response();
        }
    }

    next.run(request).await
}

async fn auth_guard_middleware(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let expected = match state.auth_token.as_deref() {
        Some(token) if !token.trim().is_empty() => token.trim(),
        _ => return next.run(request).await, // Frictionless local mode when unset
    };

    let path = request.uri().path();
    if path == "/healthz" || path == "/api/login" || path == "/api/logout" {
        return next.run(request).await;
    }

    // 1. Check Bearer token
    if let Some(bearer) = extract_bearer_token(request.headers())
        && constant_time_eq(bearer, expected)
    {
        return next.run(request).await;
    }

    // 2. Check Cookie token
    if let Some(cookie) = extract_cookie_token(request.headers())
        && constant_time_eq(cookie, expected)
    {
        return next.run(request).await;
    }

    // 3. Check Query token (e.g. ?token=...)
    let query_token = extract_query_token(request.uri());
    if let Some(ref q_token) = query_token
        && constant_time_eq(q_token, expected)
    {
        let mut response = next.run(request).await;
        let cookie_header =
            format!("rwd_session={expected}; HttpOnly; SameSite=Lax; Path=/; Max-Age=2592000");
        if let Ok(val) = header::HeaderValue::from_str(&cookie_header) {
            response.headers_mut().insert(header::SET_COOKIE, val);
        }
        return response;
    }

    // Unauthorized
    let accepts_html = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|a| a.to_str().ok())
        .map(|a| a.contains("text/html"))
        .unwrap_or(false);

    if accepts_html && path == "/" {
        let mut response = (StatusCode::UNAUTHORIZED, Html(login_page_html())).into_response();
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer realm=\"Rust-WhatsApp-Digest\""),
        );
        response
    } else {
        let mut response = (
            StatusCode::UNAUTHORIZED,
            Json(ApiError {
                error: "Unauthorized: missing or invalid access token".to_string(),
            }),
        )
            .into_response();
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer realm=\"Rust-WhatsApp-Digest\""),
        );
        response
    }
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a_bytes.iter().zip(b_bytes.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let auth = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    if let Some(token) = auth.strip_prefix("Bearer ") {
        Some(token.trim())
    } else if let Some(token) = auth.strip_prefix("bearer ") {
        Some(token.trim())
    } else {
        None
    }
}

fn extract_cookie_token(headers: &HeaderMap) -> Option<&str> {
    let cookie_header = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in cookie_header.split(';') {
        let mut parts = pair.trim().splitn(2, '=');
        if let (Some(name), Some(val)) = (parts.next(), parts.next()) {
            let name = name.trim();
            if name == "rwd_session" || name == "session" || name == "auth_token" {
                return Some(val.trim());
            }
        }
    }
    None
}

fn extract_query_token(uri: &axum::http::Uri) -> Option<String> {
    let query = uri.query()?;
    for pair in query.split('&') {
        let mut parts = pair.splitn(2, '=');
        if let (Some(name), Some(val)) = (parts.next(), parts.next()) {
            let name = name.trim();
            if name == "token" || name == "access_token" {
                return Some(urlencoding_decode(val));
            }
        }
    }
    None
}

fn urlencoding_decode(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '%' {
            let hex: String = chars.by_ref().take(2).collect();
            if hex.len() == 2
                && let Ok(byte) = u8::from_str_radix(&hex, 16)
            {
                result.push(byte as char);
                continue;
            }
            result.push('%');
            result.push_str(&hex);
        } else if c == '+' {
            result.push(' ');
        } else {
            result.push(c);
        }
    }
    result
}

fn origin_matches_host(origin_str: &str, host_str: &str) -> bool {
    let (origin_authority, default_port) =
        if let Some(stripped) = origin_str.strip_prefix("http://") {
            (stripped.trim_end_matches('/'), "80")
        } else if let Some(stripped) = origin_str.strip_prefix("https://") {
            (stripped.trim_end_matches('/'), "443")
        } else {
            return false;
        };

    if origin_authority.eq_ignore_ascii_case(host_str) {
        return true;
    }

    let host_norm = if let Some(stripped) = host_str.strip_suffix(&format!(":{default_port}")) {
        stripped
    } else {
        host_str
    };
    let origin_norm =
        if let Some(stripped) = origin_authority.strip_suffix(&format!(":{default_port}")) {
            stripped
        } else {
            origin_authority
        };

    origin_norm.eq_ignore_ascii_case(host_norm)
}

fn login_page_html() -> &'static str {
    r#"<!doctype html>
<html lang="es">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Acceso protegido — Rust-WhatsApp-Digest</title>
  <style>
    body {
      margin: 0; min-height: 100vh; display: flex; align-items: center; justify-content: center;
      background: #070d19; color: #f8fafc; font-family: system-ui, -apple-system, sans-serif;
    }
    .card {
      background: #0f172a; border: 1px solid #1e293b; border-radius: 14px; padding: 32px;
      max-width: 420px; width: 90%; box-shadow: 0 8px 30px rgba(0,0,0,0.5); text-align: center;
    }
    h1 { font-size: 1.25rem; margin-top: 0; margin-bottom: 8px; color: #f8fafc; }
    p { font-size: 0.88rem; color: #94a3b8; margin-bottom: 24px; }
    input {
      width: 100%; box-sizing: border-box; padding: 10px 14px; border-radius: 8px;
      border: 1px solid #334155; background: #080f1e; color: #fff; font-size: 0.95rem; margin-bottom: 16px;
    }
    button {
      width: 100%; padding: 10px 16px; border-radius: 8px; border: none;
      background: #10b981; color: #fff; font-weight: 600; font-size: 0.95rem; cursor: pointer;
    }
    button:hover { background: #059669; }
  </style>
</head>
<body>
  <div class="card">
    <h1>🦀 Rust-WhatsApp-Digest</h1>
    <p>Acceso protegido con token de autenticación (<code>RWD_ACCESS_TOKEN</code>).</p>
    <form method="GET" action="/">
      <input type="password" name="token" placeholder="Introduce tu token de acceso" required autofocus />
      <button type="submit">Acceder al panel</button>
    </form>
  </div>
</body>
</html>"#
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

#[derive(Serialize)]
struct WhatsAppActionResponse {
    ok: bool,
    message: String,
}

async fn whatsapp_reconnect(
    State(state): State<AppState>,
) -> Result<Json<WhatsAppActionResponse>, (StatusCode, Json<ApiError>)> {
    state.bridge.reconnect().await.map_err(internal_error)?;

    Ok(Json(WhatsAppActionResponse {
        ok: true,
        message: "Reconexión con WhatsApp iniciada".to_string(),
    }))
}

async fn whatsapp_logout(
    State(state): State<AppState>,
) -> Result<Json<WhatsAppActionResponse>, (StatusCode, Json<ApiError>)> {
    state
        .bridge
        .unlink_session()
        .await
        .map_err(internal_error)?;

    Ok(Json(WhatsAppActionResponse {
        ok: true,
        message: "Sesión de WhatsApp desvinculada. Se generará un nuevo código QR.".to_string(),
    }))
}

async fn get_events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = state.bridge.subscribe_status();
    let storage = state.storage.clone();

    let stream = futures_util::stream::unfold(
        (rx, storage, true),
        |(mut rx, storage, initial)| async move {
            if initial {
                let conn = rx.borrow().clone();
                let known_groups = storage.list_known_groups().unwrap_or_default();
                let payload = StatusResponse {
                    connection: conn,
                    known_groups,
                };
                match Event::default().json_data(&payload) {
                    Ok(event) => Some((Ok(event), (rx, storage, false))),
                    Err(err) => {
                        tracing::warn!("Failed to serialize initial SSE status event: {err}");
                        None
                    }
                }
            } else {
                if rx.changed().await.is_err() {
                    return None;
                }
                let conn = rx.borrow_and_update().clone();
                let known_groups = storage.list_known_groups().unwrap_or_default();
                let payload = StatusResponse {
                    connection: conn,
                    known_groups,
                };
                match Event::default().json_data(&payload) {
                    Ok(event) => Some((Ok(event), (rx, storage, false))),
                    Err(err) => {
                        tracing::warn!("Failed to serialize SSE status event: {err}");
                        None
                    }
                }
            }
        },
    );

    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn list_rules(
    State(state): State<AppState>,
) -> Result<Json<Vec<whatsapp_digest_core::WatchRule>>, (StatusCode, Json<ApiError>)> {
    state.storage.list_rules().map(Json).map_err(internal_error)
}

fn validate_rule_input(
    group_name: &str,
    tracking_description: &str,
    recipient_email: &str,
    digest_hour: u8,
    digest_minute: u8,
    storage: &Storage,
) -> Result<(), (StatusCode, Json<ApiError>)> {
    if group_name.trim().is_empty() || tracking_description.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "Debes completar el nombre del grupo y qué quieres detectar.".to_string(),
            }),
        ));
    }

    if digest_hour > 23 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "La hora del resumen debe estar entre 0 y 23.".to_string(),
            }),
        ));
    }

    if digest_minute > 59 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "El minuto del resumen debe estar entre 0 y 59.".to_string(),
            }),
        ));
    }

    let settings = storage.get_settings().map_err(internal_error)?;
    let requires_email = matches!(
        settings.notification_channel,
        NotificationChannel::Email | NotificationChannel::Both
    );
    if requires_email && recipient_email.trim().is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "Debes indicar un correo destino cuando el canal incluye Email.".to_string(),
            }),
        ));
    }
    Ok(())
}

async fn create_rule(
    State(state): State<AppState>,
    Json(payload): Json<NewWatchRule>,
) -> Result<(StatusCode, Json<whatsapp_digest_core::WatchRule>), (StatusCode, Json<ApiError>)> {
    validate_rule_input(
        &payload.group_name,
        &payload.tracking_description,
        &payload.recipient_email,
        payload.digest_hour,
        payload.digest_minute,
        &state.storage,
    )?;

    let rule = state.storage.add_rule(payload).map_err(internal_error)?;
    Ok((StatusCode::CREATED, Json(rule)))
}

async fn update_rule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<UpdateWatchRule>,
) -> Result<Json<whatsapp_digest_core::WatchRule>, (StatusCode, Json<ApiError>)> {
    validate_rule_input(
        &payload.group_name,
        &payload.tracking_description,
        &payload.recipient_email,
        payload.digest_hour,
        payload.digest_minute,
        &state.storage,
    )?;

    match state.storage.update_rule(&id, payload) {
        Ok(Some(rule)) => Ok(Json(rule)),
        Ok(None) => Err((
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "Regla no encontrada".to_string(),
            }),
        )),
        Err(err) => Err(internal_error(err)),
    }
}

async fn toggle_rule(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<whatsapp_digest_core::WatchRule>, (StatusCode, Json<ApiError>)> {
    let rule = state.storage.get_rule(&id).map_err(internal_error)?;
    let Some(rule) = rule else {
        return Err((
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "Regla no encontrada".to_string(),
            }),
        ));
    };

    let new_enabled = !rule.enabled;
    state
        .storage
        .set_rule_enabled(&id, new_enabled)
        .map_err(internal_error)?;

    let updated = state.storage.get_rule(&id).map_err(internal_error)?;
    match updated {
        Some(r) => Ok(Json(r)),
        None => Err((
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "Regla no encontrada".to_string(),
            }),
        )),
    }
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
    if state
        .storage
        .get_rule(&id)
        .map_err(internal_error)?
        .is_none()
    {
        return Err((
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "Regla no encontrada".to_string(),
            }),
        ));
    }

    state
        .pipeline
        .run_rule(&id, query.dry_run)
        .await
        .map(Json)
        .map_err(|err| {
            if err.to_string().contains("watch rule not found") {
                (
                    StatusCode::NOT_FOUND,
                    Json(ApiError {
                        error: "Regla no encontrada".to_string(),
                    }),
                )
            } else {
                internal_error(err)
            }
        })
}

async fn simulate_rule(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<SimulateQuery>,
) -> Result<Json<whatsapp_digest_core::DigestRunResult>, (StatusCode, Json<ApiError>)> {
    if state
        .storage
        .get_rule(&id)
        .map_err(internal_error)?
        .is_none()
    {
        return Err((
            StatusCode::NOT_FOUND,
            Json(ApiError {
                error: "Regla no encontrada".to_string(),
            }),
        ));
    }

    state
        .pipeline
        .simulate_poll_and_run(&id, query.send_email)
        .await
        .map(Json)
        .map_err(|err| {
            if err.to_string().contains("watch rule not found") {
                (
                    StatusCode::NOT_FOUND,
                    Json(ApiError {
                        error: "Regla no encontrada".to_string(),
                    }),
                )
            } else {
                internal_error(err)
            }
        })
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
    if payload.smtp_port == 0 {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "El puerto SMTP debe ser mayor que 0.".to_string(),
            }),
        ));
    }

    if let Some(ref url) = payload.ntfy_server_url {
        let trimmed = url.trim();
        if !trimmed.is_empty()
            && !trimmed.starts_with("http://")
            && !trimmed.starts_with("https://")
        {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(ApiError {
                    error: "La URL del servidor ntfy debe comenzar con http:// o https://."
                        .to_string(),
                }),
            ));
        }
    }

    let existing = state.storage.get_settings().map_err(internal_error)?;
    let ntfy_server_url = match payload.ntfy_server_url {
        Some(url) if !url.trim().is_empty() => url.trim().trim_end_matches('/').to_string(),
        _ if !existing.ntfy_server_url.trim().is_empty() => existing.ntfy_server_url,
        _ => default_ntfy_server_url(),
    };
    let ntfy_topic = match payload.ntfy_topic {
        Some(topic) if !topic.trim().is_empty() => topic.trim().to_string(),
        _ => existing.ntfy_topic,
    };
    let updated = AppSettings {
        notification_channel: payload
            .notification_channel
            .unwrap_or(existing.notification_channel),
        ntfy_server_url,
        ntfy_topic,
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

async fn setup_resend(
    State(state): State<AppState>,
    Json(payload): Json<ResendSetupPayload>,
) -> Result<Json<PublicSettings>, (StatusCode, Json<ApiError>)> {
    let api_key = payload.api_key.trim();
    if api_key.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "Debes pegar tu API Key de Resend (empieza por re_...).".to_string(),
            }),
        ));
    }

    let from_email = payload
        .from_email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("onboarding@resend.dev")
        .to_string();

    let mut updated = state.storage.get_settings().map_err(internal_error)?;
    updated.notification_channel = NotificationChannel::Email;
    updated.smtp_host = "smtp.resend.com".to_string();
    updated.smtp_port = 587;
    updated.smtp_username = "resend".to_string();
    updated.smtp_password = api_key.to_string();
    updated.smtp_from = from_email;

    state
        .storage
        .save_settings(&updated)
        .map_err(internal_error)?;
    Ok(Json(PublicSettings::from(&updated)))
}

async fn send_test_email(
    State(state): State<AppState>,
    Json(payload): Json<TestEmailPayload>,
) -> Result<Json<TestEmailResponse>, (StatusCode, Json<ApiError>)> {
    let recipient = payload.recipient.trim();
    if recipient.is_empty() {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: "Debes indicar un correo destinatario para la prueba.".to_string(),
            }),
        ));
    }
    state
        .pipeline
        .send_test_email(recipient)
        .await
        .map_err(internal_error)?;
    Ok(Json(TestEmailResponse {
        ok: true,
        recipient: recipient.to_string(),
    }))
}

async fn send_test_notification(
    State(state): State<AppState>,
    Json(payload): Json<TestNotificationPayload>,
) -> Result<Json<TestNotificationResponse>, (StatusCode, Json<ApiError>)> {
    let recipient_opt = payload
        .recipient
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let message = state
        .pipeline
        .send_test_notification(recipient_opt)
        .await
        .map_err(internal_error)?;
    Ok(Json(TestNotificationResponse { ok: true, message }))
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

async fn get_autostart(
    State(state): State<AppState>,
) -> Result<Json<AutostartStatus>, (StatusCode, Json<ApiError>)> {
    state.autostart.status().map(Json).map_err(internal_error)
}

async fn update_autostart(
    State(state): State<AppState>,
    Json(payload): Json<AutostartTogglePayload>,
) -> Result<Json<AutostartStatus>, (StatusCode, Json<ApiError>)> {
    let status = state.autostart.status().map_err(internal_error)?;
    if !status.supported {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(ApiError {
                error: status.detail.unwrap_or_else(|| {
                    "El inicio automático no está disponible en este modo.".to_string()
                }),
            }),
        ));
    }

    state
        .autostart
        .set_enabled(payload.enabled)
        .map(Json)
        .map_err(internal_error)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use anyhow::Result;
    use async_trait::async_trait;
    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use tower::ServiceExt;
    use whatsapp_digest_core::{DigestDecision, EmailNotifier, SmartAnalyzer, WatchRule};

    use super::*;

    struct MockAutostart {
        supported: bool,
        enabled: AtomicBool,
    }

    impl MockAutostart {
        fn supported(initial: bool) -> Arc<Self> {
            Arc::new(Self {
                supported: true,
                enabled: AtomicBool::new(initial),
            })
        }

        fn unsupported() -> Arc<Self> {
            Arc::new(Self {
                supported: false,
                enabled: AtomicBool::new(false),
            })
        }
    }

    impl AutostartManager for MockAutostart {
        fn status(&self) -> Result<AutostartStatus> {
            Ok(AutostartStatus {
                supported: self.supported,
                enabled: self.enabled.load(Ordering::SeqCst),
                detail: if self.supported {
                    None
                } else {
                    Some("No disponible en modo servidor.".to_string())
                },
            })
        }

        fn set_enabled(&self, enabled: bool) -> Result<AutostartStatus> {
            self.enabled.store(enabled, Ordering::SeqCst);
            self.status()
        }
    }

    struct MockNotifier {
        digest_calls: AtomicUsize,
        test_calls: AtomicUsize,
        test_notif_calls: AtomicUsize,
    }

    #[async_trait]
    impl EmailNotifier for MockNotifier {
        async fn send_digest(
            &self,
            _rule: &WatchRule,
            _decision: &DigestDecision,
            _settings: &AppSettings,
        ) -> Result<Option<String>> {
            self.digest_calls.fetch_add(1, Ordering::SeqCst);
            Ok(None)
        }

        async fn send_test_email(&self, _recipient: &str, _settings: &AppSettings) -> Result<()> {
            self.test_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn send_test_notification(
            &self,
            recipient_email: Option<&str>,
            settings: &AppSettings,
        ) -> Result<String> {
            self.test_notif_calls.fetch_add(1, Ordering::SeqCst);
            match settings.notification_channel {
                NotificationChannel::Ntfy => Ok(format!(
                    "Notificación push enviada a {}/{}",
                    settings.ntfy_server_url, settings.ntfy_topic
                )),
                NotificationChannel::Email => Ok(format!(
                    "Email de prueba enviado a {}",
                    recipient_email.unwrap_or("desconocido")
                )),
                NotificationChannel::Both => Ok(format!(
                    "Push enviado a {}/{} y email enviado a {}",
                    settings.ntfy_server_url,
                    settings.ntfy_topic,
                    recipient_email.unwrap_or("desconocido")
                )),
            }
        }
    }

    fn test_app_with_autostart_and_token(
        autostart: Arc<dyn AutostartManager>,
        auth_token: Option<String>,
    ) -> (Router, Arc<MockNotifier>) {
        let storage = Storage::open_in_memory().expect("in-memory sqlite");
        let bridge = WhatsAppBridge::new();
        let notifier = Arc::new(MockNotifier {
            digest_calls: AtomicUsize::new(0),
            test_calls: AtomicUsize::new(0),
            test_notif_calls: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );
        let router = build_router(AppState {
            storage,
            bridge,
            pipeline,
            autostart,
            auth_token,
        });
        (router, notifier)
    }

    fn test_app_with_autostart(
        autostart: Arc<dyn AutostartManager>,
    ) -> (Router, Arc<MockNotifier>) {
        test_app_with_autostart_and_token(autostart, None)
    }

    fn test_app() -> (Router, Arc<MockNotifier>) {
        test_app_with_autostart(MockAutostart::supported(false))
    }

    fn test_app_with_token(token: &str) -> (Router, Arc<MockNotifier>) {
        test_app_with_autostart_and_token(MockAutostart::supported(false), Some(token.to_string()))
    }

    async fn read_body_string(res: axum::response::Response) -> String {
        let bytes = res
            .into_body()
            .collect()
            .await
            .expect("collect body")
            .to_bytes();
        String::from_utf8(bytes.to_vec()).expect("utf8 body")
    }

    fn test_app_with_bridge(
        bridge: WhatsAppBridge,
        storage: Storage,
    ) -> (Router, Arc<MockNotifier>) {
        let notifier = Arc::new(MockNotifier {
            digest_calls: AtomicUsize::new(0),
            test_calls: AtomicUsize::new(0),
            test_notif_calls: AtomicUsize::new(0),
        });
        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            notifier.clone(),
        );
        let router = build_router(AppState {
            storage,
            bridge,
            pipeline,
            autostart: MockAutostart::supported(false),
            auth_token: None,
        });
        (router, notifier)
    }

    #[tokio::test]
    async fn status_endpoint_returns_connection_and_known_groups() {
        let (app, _) = test_app();
        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&read_body_string(res).await).unwrap();
        assert_eq!(body["connection"]["state"], "disconnected");
        assert!(body["known_groups"].is_array());
    }

    #[tokio::test]
    async fn events_endpoint_streams_initial_status_and_updates() {
        let storage = Storage::open_in_memory().expect("in-memory sqlite");
        storage
            .upsert_known_group("123@g.us", "Padel Club")
            .unwrap();
        let bridge = WhatsAppBridge::new();
        let (app, _) = test_app_with_bridge(bridge.clone(), storage);

        let res = app
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(
            res.headers()
                .get("content-type")
                .and_then(|h| h.to_str().ok()),
            Some("text/event-stream")
        );

        let mut body = res.into_body();

        // 1. Initial event is dispatched immediately with current status and known groups
        let frame = body.frame().await.expect("frame").expect("ok frame");
        let data = frame.into_data().expect("data chunk");
        let text = String::from_utf8(data.to_vec()).expect("utf-8");
        assert!(text.starts_with("data:"));
        let json_str = text.strip_prefix("data:").unwrap().trim();
        let val: Value = serde_json::from_str(json_str).expect("json parsed");
        assert_eq!(val["connection"]["state"], "disconnected");
        assert_eq!(val["known_groups"][0]["name"], "Padel Club");

        // 2. Transition status on bridge
        bridge.set_status(ConnectionStatus::AwaitingQr {
            qr_svg: "<svg>qr-code</svg>".to_string(),
        });

        // 3. Receive transition event
        let frame2 = body.frame().await.expect("frame2").expect("ok frame2");
        let data2 = frame2.into_data().expect("data chunk2");
        let text2 = String::from_utf8(data2.to_vec()).expect("utf-8");
        assert!(text2.starts_with("data:"));
        let json_str2 = text2.strip_prefix("data:").unwrap().trim();
        let val2: Value = serde_json::from_str(json_str2).expect("json2 parsed");
        assert_eq!(val2["connection"]["state"], "awaiting_qr");
        assert_eq!(val2["connection"]["qr_svg"], "<svg>qr-code</svg>");
    }

    #[tokio::test]
    async fn events_endpoint_requires_auth_when_token_configured() {
        let (app, _) = test_app_with_token("secret123");

        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/events")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);

        let res_auth = app
            .oneshot(
                Request::builder()
                    .uri("/api/events?token=secret123")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_auth.status(), StatusCode::OK);
        assert_eq!(
            res_auth
                .headers()
                .get("content-type")
                .and_then(|h| h.to_str().ok()),
            Some("text/event-stream")
        );
    }

    #[tokio::test]
    async fn index_page_contains_rule_controls() {
        let (app, _notifier) = test_app();
        let res = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let html = read_body_string(res).await;
        assert!(html.contains("data-action=\"toggle\""));
        assert!(html.contains("data-action=\"edit\""));
        assert!(html.contains("data-action=\"dry-run\""));
        assert!(html.contains("data-action=\"delete\""));
        assert!(html.contains("rule-edit-form"));
        assert!(html.contains("rules-toast"));
    }

    #[tokio::test]
    async fn index_page_contains_resend_fallback_guard_and_error_handling() {
        let (app, _notifier) = test_app();
        let res = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let html = read_body_string(res).await;
        // Resend recipient fallback guards
        assert!(html.contains("smtpUser.includes('@')"));
        assert!(html.contains("Escribe un correo destino válido para enviar la prueba."));
        // Double-submit prevention
        assert!(html.contains("Guardando grupo..."));
        assert!(html.contains("Guardando ajustes..."));
        // Status polling error recovery
        assert!(html.contains("Sin conexión con el servidor"));
        // Logs/rules/settings error handling
        assert!(html.contains("Error al cargar las reglas de seguimiento."));
        assert!(html.contains("Error al cargar el historial de repasos."));
        assert!(html.contains("Error al cargar los ajustes."));
        // SSE event stream and QR deduplication
        assert!(html.contains("new EventSource('/api/events')"));
        assert!(html.contains("lastQrSvg"));
        assert!(html.contains("initEventStream()"));
        assert!(!html.contains("setInterval(refreshStatus, 2500)"));
    }

    #[tokio::test]
    async fn index_page_contains_whatsapp_reconnect_and_unlink_controls() {
        let (app, _notifier) = test_app();
        let res = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let html = read_body_string(res).await;
        assert!(html.contains("id=\"wa-reconnect-btn\""));
        assert!(html.contains("id=\"wa-unlink-btn\""));
        assert!(html.contains("id=\"wa-action-toast\""));
        assert!(html.contains("/api/whatsapp/reconnect"));
        assert!(html.contains("/api/whatsapp/logout"));
        assert!(html.contains("Reintentar conexión"));
        assert!(html.contains("¿Estás seguro de que deseas desvincular WhatsApp?"));
        assert!(html.contains("confirm(confirmMessage)"));
    }

    #[tokio::test]
    async fn index_page_contains_accessible_stepper_and_sanitized_quick_fills() {
        let (app, _notifier) = test_app();
        let res = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let html = read_body_string(res).await;

        // Accessible landmark and skip link
        assert!(html.contains("class=\"skip-link\""));
        assert!(html.contains("<main id=\"main-content\" class=\"container\">"));
        assert!(html.contains("class=\"sr-only\""));

        // Accessible dynamic stepper
        assert!(html.contains("id=\"stepper-nav\""));
        assert!(html.contains("id=\"stepper-list\""));
        assert!(html.contains("id=\"step-pill-1\""));
        assert!(html.contains("id=\"step-pill-2\""));
        assert!(html.contains("id=\"step-pill-3\""));
        assert!(html.contains("id=\"step-pill-4\""));
        assert!(html.contains("updateStepper()"));
        assert!(html.contains("aria-label=\"Flujo de configuración\""));

        // Sanitized quick fills (no personal names)
        assert!(!html.contains("Amigos de Muros"));
        assert!(!html.contains("Iturraldes House Festival"));
        assert!(html.contains("id=\"quick-fill-bar\""));
        assert!(html.contains("role=\"group\""));
        assert!(html.contains("aria-label=\"Accesos rápidos para añadir grupos\""));
        assert!(html.contains("data-group=\"Amigos / Quedadas\""));
        assert!(html.contains("data-group=\"Eventos / Viajes\""));
        assert!(html.contains("placeholder=\"Ej: Amigos / Quedadas\""));

        // Accessible labeling on edit inputs and buttons
        assert!(html.contains("for=\"rule-edit-group-"));
        assert!(html.contains("id=\"rule-edit-group-"));
        assert!(html.contains("aria-label=\"${r.enabled ? 'Pausar' : 'Reanudar'} regla para "));
        assert!(html.contains("id=\"smtp-presets\""));
        assert!(html.contains("aria-labelledby=\"smtp-presets-label\""));
    }

    #[tokio::test]
    async fn whatsapp_reconnect_and_logout_endpoints_work() {
        let (app, _) = test_app();

        // 1. POST /api/whatsapp/reconnect
        let res_reconnect = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/whatsapp/reconnect")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_reconnect.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&read_body_string(res_reconnect).await).unwrap();
        assert_eq!(body["ok"], true);
        assert!(body["message"].as_str().unwrap().contains("Reconexión"));

        // 2. POST /api/whatsapp/logout
        let res_logout = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/whatsapp/logout")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_logout.status(), StatusCode::OK);
        let body_logout: Value = serde_json::from_str(&read_body_string(res_logout).await).unwrap();
        assert_eq!(body_logout["ok"], true);
        assert!(
            body_logout["message"]
                .as_str()
                .unwrap()
                .contains("desvinculada")
        );

        // 3. POST /api/whatsapp/unlink alias
        let res_unlink = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/whatsapp/unlink")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_unlink.status(), StatusCode::OK);
        let body_unlink: Value = serde_json::from_str(&read_body_string(res_unlink).await).unwrap();
        assert_eq!(body_unlink["ok"], true);
    }

    #[tokio::test]
    async fn whatsapp_endpoints_enforce_auth_and_csrf() {
        let (app_auth, _) = test_app_with_token("test-secret-token");

        // 1. Unauthenticated requests are rejected
        let res_unauth = app_auth
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/whatsapp/reconnect")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_unauth.status(), StatusCode::UNAUTHORIZED);

        // 2. Authenticated requests with Bearer token succeed
        let res_auth = app_auth
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/whatsapp/reconnect")
                    .header("authorization", "Bearer test-secret-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_auth.status(), StatusCode::OK);

        // 3. Cross-origin request rejected with 403 Forbidden
        let res_csrf = app_auth
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/whatsapp/logout")
                    .header("authorization", "Bearer test-secret-token")
                    .header("origin", "http://evil.com")
                    .header("host", "127.0.0.1:3742")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res_csrf.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn rules_crud_and_simulate_without_email() {
        let (app, notifier) = test_app();

        // Reject empty fields
        let bad_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "  ",
                            "recipient_email": "tu@gmail.com",
                            "tracking_description": "Cenas"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_res.status(), StatusCode::BAD_REQUEST);

        // Create rule
        let create_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Amigos de Muros",
                            "recipient_email": "tu@gmail.com",
                            "tracking_description": "Cenas o encuestas",
                            "digest_hour": 21,
                            "digest_minute": 30
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_res.status(), StatusCode::CREATED);
        let created: Value = serde_json::from_str(&read_body_string(create_res).await).unwrap();
        let rule_id = created["id"].as_str().unwrap().to_string();

        // List rules
        let list_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/rules")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(list_res.status(), StatusCode::OK);
        let listed: Value = serde_json::from_str(&read_body_string(list_res).await).unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 1);
        assert_eq!(listed[0]["group_name"], "Amigos de Muros");

        // Simulate poll with send_email=false
        let sim_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/rules/{rule_id}/simulate?send_email=false"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sim_res.status(), StatusCode::OK);
        let sim_body: Value = serde_json::from_str(&read_body_string(sim_res).await).unwrap();
        assert_eq!(sim_body["decision"]["should_notify"], true);
        assert_eq!(sim_body["decision"]["polls_detected"], 1);
        assert_eq!(sim_body["decision"]["estimated_tokens"], 0);
        assert_eq!(sim_body["email_sent"], false);
        assert_eq!(sim_body["dry_run"], true);
        assert_eq!(notifier.digest_calls.load(Ordering::SeqCst), 0);

        // Delete rule
        let del_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/rules/{rule_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_res.status(), StatusCode::NO_CONTENT);

        // Deleting again returns 404
        let del_missing = app
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri(format!("/api/rules/{rule_id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(del_missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn rules_update_and_toggle() {
        let (app, _notifier) = test_app();

        // Create initial rule
        let create_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Grupo Inicial",
                            "recipient_email": "init@example.com",
                            "tracking_description": "Cenas",
                            "digest_hour": 21,
                            "digest_minute": 30
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_res.status(), StatusCode::CREATED);
        let created: Value = serde_json::from_str(&read_body_string(create_res).await).unwrap();
        let rule_id = created["id"].as_str().unwrap().to_string();
        assert_eq!(created["enabled"], true);

        // Toggle rule enabled status
        let toggle_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/rules/{rule_id}/toggle"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(toggle_res.status(), StatusCode::OK);
        let toggled: Value = serde_json::from_str(&read_body_string(toggle_res).await).unwrap();
        assert_eq!(toggled["enabled"], false);

        // Toggle back to enabled
        let toggle_back = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/rules/{rule_id}/toggle"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(toggle_back.status(), StatusCode::OK);
        let toggled_back: Value =
            serde_json::from_str(&read_body_string(toggle_back).await).unwrap();
        assert_eq!(toggled_back["enabled"], true);

        // PUT update rule
        let update_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri(format!("/api/rules/{rule_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Grupo Modificado",
                            "recipient_email": "updated@example.com",
                            "tracking_description": "Quedadas y viajes",
                            "digest_hour": 22,
                            "digest_minute": 15,
                            "enabled": false
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(update_res.status(), StatusCode::OK);
        let updated: Value = serde_json::from_str(&read_body_string(update_res).await).unwrap();
        assert_eq!(updated["group_name"], "Grupo Modificado");
        assert_eq!(updated["recipient_email"], "updated@example.com");
        assert_eq!(updated["tracking_description"], "Quedadas y viajes");
        assert_eq!(updated["digest_hour"], 22);
        assert_eq!(updated["digest_minute"], 15);
        assert_eq!(updated["enabled"], false);

        let put_rule_status = |target_id: &str, body: Value| {
            let app = app.clone();
            let uri = format!("/api/rules/{target_id}");
            async move {
                app.oneshot(
                    Request::builder()
                        .method(Method::PUT)
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap()
                .status()
            }
        };

        // PUT reject empty group_name
        assert_eq!(
            put_rule_status(
                &rule_id,
                json!({ "group_name": "   ", "tracking_description": "Quedadas" })
            )
            .await,
            StatusCode::BAD_REQUEST
        );

        // PUT reject empty tracking_description
        assert_eq!(
            put_rule_status(
                &rule_id,
                json!({ "group_name": "Grupo", "tracking_description": "  \n " })
            )
            .await,
            StatusCode::BAD_REQUEST
        );

        // PUT reject empty recipient_email when channel is Email
        assert_eq!(
            put_rule_status(
                &rule_id,
                json!({
                    "group_name": "Grupo",
                    "recipient_email": "   ",
                    "tracking_description": "Desc"
                })
            )
            .await,
            StatusCode::BAD_REQUEST
        );

        // PUT reject digest_hour > 23
        assert_eq!(
            put_rule_status(
                &rule_id,
                json!({
                    "group_name": "Grupo",
                    "recipient_email": "test@example.com",
                    "tracking_description": "Desc",
                    "digest_hour": 24,
                    "digest_minute": 0
                })
            )
            .await,
            StatusCode::BAD_REQUEST
        );

        // PUT reject digest_minute > 59
        assert_eq!(
            put_rule_status(
                &rule_id,
                json!({
                    "group_name": "Grupo",
                    "recipient_email": "test@example.com",
                    "tracking_description": "Desc",
                    "digest_hour": 20,
                    "digest_minute": 60
                })
            )
            .await,
            StatusCode::BAD_REQUEST
        );

        // POST reject digest_hour > 23
        let post_bad_hour = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Grupo",
                            "recipient_email": "test@example.com",
                            "tracking_description": "Desc",
                            "digest_hour": 24,
                            "digest_minute": 30
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(post_bad_hour.status(), StatusCode::BAD_REQUEST);
        let bad_hour_json: Value =
            serde_json::from_str(&read_body_string(post_bad_hour).await).unwrap();
        assert_eq!(
            bad_hour_json["error"],
            "La hora del resumen debe estar entre 0 y 23."
        );

        // POST reject digest_minute > 59
        let post_bad_minute = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Grupo",
                            "recipient_email": "test@example.com",
                            "tracking_description": "Desc",
                            "digest_hour": 21,
                            "digest_minute": 60
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(post_bad_minute.status(), StatusCode::BAD_REQUEST);
        let bad_minute_json: Value =
            serde_json::from_str(&read_body_string(post_bad_minute).await).unwrap();
        assert_eq!(
            bad_minute_json["error"],
            "El minuto del resumen debe estar entre 0 y 59."
        );

        // PUT on non-existent rule returns 404
        assert_eq!(
            put_rule_status(
                "non-existent-rule-id",
                json!({
                    "group_name": "Grupo",
                    "recipient_email": "updated@example.com",
                    "tracking_description": "Desc"
                })
            )
            .await,
            StatusCode::NOT_FOUND
        );

        // Dry-run 24h preview returns 200 with dry_run: true
        let run_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri(format!("/api/rules/{rule_id}/run?dry_run=true"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(run_res.status(), StatusCode::OK);
        let run_body: Value = serde_json::from_str(&read_body_string(run_res).await).unwrap();
        assert_eq!(run_body["dry_run"], true);

        // Run on non-existent rule returns 404
        let run_not_found = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules/non-existent-rule-id/run?dry_run=true")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(run_not_found.status(), StatusCode::NOT_FOUND);
        let run_nf_json: Value =
            serde_json::from_str(&read_body_string(run_not_found).await).unwrap();
        assert_eq!(run_nf_json["error"], "Regla no encontrada");

        // Simulate on non-existent rule returns 404
        let sim_not_found = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules/non-existent-rule-id/simulate")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sim_not_found.status(), StatusCode::NOT_FOUND);
        let sim_nf_json: Value =
            serde_json::from_str(&read_body_string(sim_not_found).await).unwrap();
        assert_eq!(sim_nf_json["error"], "Regla no encontrada");

        // Toggle on non-existent rule returns 404
        let toggle_not_found = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules/non-existent-rule-id/toggle")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(toggle_not_found.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn settings_mask_secrets_and_never_return_plaintext() {
        let (app, notifier) = test_app();
        let secret_smtp_pass = "super-secret-app-password-999";
        let secret_llm_key = "AIza-super-secret-key-123";

        // PUT settings with real secrets
        let put_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "smtp_host": "smtp.gmail.com",
                            "smtp_port": 587,
                            "smtp_username": "tu@gmail.com",
                            "smtp_password": secret_smtp_pass,
                            "smtp_from": "tu@gmail.com",
                            "llm_provider": "gemini_flash",
                            "llm_api_key": secret_llm_key,
                            "llm_model": "gemini-2.5-flash",
                            "llm_base_url": "http://127.0.0.1:11434/v1"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_res.status(), StatusCode::OK);
        let put_raw = read_body_string(put_res).await;
        assert!(!put_raw.contains(secret_smtp_pass));
        assert!(!put_raw.contains(secret_llm_key));
        let put_json: Value = serde_json::from_str(&put_raw).unwrap();
        assert_eq!(put_json["has_smtp_password"], true);
        assert_eq!(put_json["has_llm_api_key"], true);
        assert!(put_json.get("smtp_password").is_none());
        assert!(put_json.get("llm_api_key").is_none());

        // GET settings also masks secrets
        let get_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_res.status(), StatusCode::OK);
        let get_raw = read_body_string(get_res).await;
        assert!(!get_raw.contains(secret_smtp_pass));
        assert!(!get_raw.contains(secret_llm_key));
        let get_json: Value = serde_json::from_str(&get_raw).unwrap();
        assert_eq!(get_json["has_smtp_password"], true);
        assert_eq!(get_json["has_llm_api_key"], true);

        // PUT settings with null secrets preserves existing secrets
        let preserve_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "smtp_host": "smtp.gmail.com",
                            "smtp_port": 587,
                            "smtp_username": "tu@gmail.com",
                            "smtp_password": null,
                            "smtp_from": "tu@gmail.com",
                            "llm_provider": "polls_only",
                            "llm_api_key": null,
                            "llm_model": "gemini-2.5-flash",
                            "llm_base_url": "http://127.0.0.1:11434/v1"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preserve_res.status(), StatusCode::OK);
        let preserve_json: Value =
            serde_json::from_str(&read_body_string(preserve_res).await).unwrap();
        assert_eq!(preserve_json["has_smtp_password"], true);
        assert_eq!(preserve_json["has_llm_api_key"], true);

        // PUT settings reject smtp_port == 0
        let bad_port_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "smtp_host": "smtp.gmail.com",
                            "smtp_port": 0,
                            "smtp_username": "tu@gmail.com",
                            "smtp_password": null,
                            "smtp_from": "tu@gmail.com",
                            "llm_provider": "gemini_flash",
                            "llm_api_key": null,
                            "llm_model": "gemini-2.5-flash",
                            "llm_base_url": "http://127.0.0.1:11434/v1"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_port_res.status(), StatusCode::BAD_REQUEST);
        let bad_port_json: Value =
            serde_json::from_str(&read_body_string(bad_port_res).await).unwrap();
        assert_eq!(
            bad_port_json["error"],
            "El puerto SMTP debe ser mayor que 0."
        );

        // PUT settings reject invalid ntfy_server_url scheme
        let bad_scheme_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "notification_channel": "ntfy",
                            "ntfy_server_url": "ftp://ntfy.sh",
                            "smtp_host": "smtp.resend.com",
                            "smtp_port": 587,
                            "smtp_username": "resend",
                            "smtp_password": null,
                            "smtp_from": "onboarding@resend.dev",
                            "llm_provider": "polls_only",
                            "llm_api_key": null,
                            "llm_model": "gemini-2.5-flash",
                            "llm_base_url": ""
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_scheme_res.status(), StatusCode::BAD_REQUEST);
        let bad_scheme_json: Value =
            serde_json::from_str(&read_body_string(bad_scheme_res).await).unwrap();
        assert_eq!(
            bad_scheme_json["error"],
            "La URL del servidor ntfy debe comenzar con http:// o https://."
        );

        // POST /api/settings/test-email rejects empty recipient and sends for valid one
        let empty_test_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/settings/test-email")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "recipient": "   " }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_test_res.status(), StatusCode::BAD_REQUEST);

        let ok_test_res = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/settings/test-email")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "recipient": "tu@gmail.com" }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_test_res.status(), StatusCode::OK);
        let ok_test_json: Value =
            serde_json::from_str(&read_body_string(ok_test_res).await).unwrap();
        assert_eq!(ok_test_json["ok"], true);
        assert_eq!(ok_test_json["recipient"], "tu@gmail.com");
        assert_eq!(notifier.test_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn default_resend_settings_setup_endpoint_and_ntfy_fallback() {
        let (app, notifier) = test_app();

        // Default GET /api/settings returns Resend email defaults + stable auto-generated rwd-* ntfy topic
        let get1 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get1.status(), StatusCode::OK);
        let s1: Value = serde_json::from_str(&read_body_string(get1).await).unwrap();
        assert_eq!(s1["notification_channel"], "email");
        assert_eq!(s1["smtp_host"], "smtp.resend.com");
        assert_eq!(s1["smtp_port"], 587);
        assert_eq!(s1["smtp_username"], "resend");
        assert_eq!(s1["smtp_from"], "onboarding@resend.dev");
        assert_eq!(s1["has_smtp_password"], false);
        assert_eq!(s1["ntfy_server_url"], "https://ntfy.sh");
        let topic1 = s1["ntfy_topic"].as_str().unwrap().to_string();
        assert!(topic1.starts_with("rwd-"), "topic was {topic1}");
        assert!(s1.get("smtp_password").is_none());
        assert!(s1.get("llm_api_key").is_none());

        // Second GET returns the exact same persisted topic
        let get2 = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let s2: Value = serde_json::from_str(&read_body_string(get2).await).unwrap();
        assert_eq!(s2["ntfy_topic"], topic1);

        // In default email mode, creating a rule without recipient_email is rejected
        let rejected_email = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Familia",
                            "recipient_email": "  ",
                            "tracking_description": "Comidas"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rejected_email.status(), StatusCode::BAD_REQUEST);

        // POST /api/settings/resend-setup rejects empty API key with 400
        let empty_key = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/settings/resend-setup")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "api_key": "   " }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_key.status(), StatusCode::BAD_REQUEST);

        // POST /api/settings/resend-setup saves Resend config, defaults from_email, and masks the key
        let resend_key = "re_test_super_secret_key_987654";
        let setup_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/settings/resend-setup")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "api_key": resend_key }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(setup_res.status(), StatusCode::OK);
        let setup_raw = read_body_string(setup_res).await;
        assert!(!setup_raw.contains(resend_key));
        let setup_json: Value = serde_json::from_str(&setup_raw).unwrap();
        assert_eq!(setup_json["notification_channel"], "email");
        assert_eq!(setup_json["smtp_host"], "smtp.resend.com");
        assert_eq!(setup_json["smtp_port"], 587);
        assert_eq!(setup_json["smtp_username"], "resend");
        assert_eq!(setup_json["smtp_from"], "onboarding@resend.dev");
        assert_eq!(setup_json["has_smtp_password"], true);
        assert!(setup_json.get("smtp_password").is_none());

        // Switching to ntfy via PUT /api/settings preserves the topic and allows rules without recipient_email
        let put_ntfy = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "notification_channel": "ntfy",
                            "ntfy_server_url": "https://ntfy.sh",
                            "ntfy_topic": "   ",
                            "smtp_host": "smtp.resend.com",
                            "smtp_port": 587,
                            "smtp_username": "resend",
                            "smtp_password": null,
                            "smtp_from": "onboarding@resend.dev",
                            "llm_provider": "polls_only",
                            "llm_api_key": null,
                            "llm_model": "gemini-2.5-flash",
                            "llm_base_url": "http://127.0.0.1:11434/v1"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(put_ntfy.status(), StatusCode::OK);
        let put_json: Value = serde_json::from_str(&read_body_string(put_ntfy).await).unwrap();
        assert_eq!(put_json["notification_channel"], "ntfy");
        assert_eq!(put_json["ntfy_topic"], topic1);
        assert_eq!(put_json["has_smtp_password"], true);

        // Creating a rule WITHOUT recipient_email succeeds in ntfy mode
        let create_no_email = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Amigos de Muros",
                            "tracking_description": "Cenas o encuestas"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(create_no_email.status(), StatusCode::CREATED);
        let created: Value =
            serde_json::from_str(&read_body_string(create_no_email).await).unwrap();
        assert_eq!(created["recipient_email"], "");

        // POST /api/settings/test-notification works without a recipient in ntfy mode
        let notif_res = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/settings/test-notification")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(notif_res.status(), StatusCode::OK);
        let notif_json: Value = serde_json::from_str(&read_body_string(notif_res).await).unwrap();
        assert_eq!(notif_json["ok"], true);
        assert!(notif_json["message"].as_str().unwrap().contains(&topic1));
        assert_eq!(notifier.test_notif_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn autostart_endpoints_toggle_and_reject_unsupported_mode() {
        let (app, _) = test_app();

        // Initial GET returns supported=true, enabled=false
        let get_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/settings/autostart")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_res.status(), StatusCode::OK);
        let initial: Value = serde_json::from_str(&read_body_string(get_res).await).unwrap();
        assert_eq!(initial["supported"], true);
        assert_eq!(initial["enabled"], false);

        // PUT enabled=true turns autostart on
        let enable_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings/autostart")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "enabled": true }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(enable_res.status(), StatusCode::OK);
        let enabled_json: Value =
            serde_json::from_str(&read_body_string(enable_res).await).unwrap();
        assert_eq!(enabled_json["supported"], true);
        assert_eq!(enabled_json["enabled"], true);

        // PUT enabled=false turns autostart back off
        let disable_res = app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings/autostart")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "enabled": false }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(disable_res.status(), StatusCode::OK);
        let disabled_json: Value =
            serde_json::from_str(&read_body_string(disable_res).await).unwrap();
        assert_eq!(disabled_json["enabled"], false);

        // Unsupported (--server) mode reports supported=false and rejects PUT with 400
        let (server_app, _) = test_app_with_autostart(MockAutostart::unsupported());
        let srv_get = server_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/settings/autostart")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(srv_get.status(), StatusCode::OK);
        let srv_status: Value = serde_json::from_str(&read_body_string(srv_get).await).unwrap();
        assert_eq!(srv_status["supported"], false);
        assert_eq!(srv_status["enabled"], false);

        let srv_put = server_app
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings/autostart")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "enabled": true }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(srv_put.status(), StatusCode::BAD_REQUEST);

        // Probing failure in desktop mode (e.g. headless/restricted build_launcher failure)
        // returns HTTP 200 with supported=false and detail instead of HTTP 500
        let headless_mgr = Arc::new(crate::autostart::OsAutostartManager::with_exe_resolver(
            false,
            3742,
            None,
            || Err(anyhow::anyhow!("Sin soporte XDG")),
        ));
        let (headless_app, _) = test_app_with_autostart(headless_mgr);
        let hd_res = headless_app
            .oneshot(
                Request::builder()
                    .uri("/api/settings/autostart")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(hd_res.status(), StatusCode::OK);
        let hd_json: Value = serde_json::from_str(&read_body_string(hd_res).await).unwrap();
        assert_eq!(hd_json["supported"], false);
        assert_eq!(hd_json["enabled"], false);
        assert!(
            hd_json["detail"]
                .as_str()
                .unwrap()
                .contains("Sin soporte XDG")
        );
    }

    #[tokio::test]
    async fn token_auth_enforces_auth_allows_healthz_and_accepts_bearer_or_cookie() {
        let token = "test-secret-token-xyz-123";
        let (app, _) = test_app_with_token(token);

        // 1. /healthz check is exempt from auth
        let health_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/healthz")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(health_res.status(), StatusCode::OK);
        let health_body: Value = serde_json::from_str(&read_body_string(health_res).await).unwrap();
        assert_eq!(health_body["status"], "ok");

        // 2. Unauthenticated GET /api/status returns 401 Unauthorized
        let unauth_api = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(unauth_api.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauth_api.headers().get("www-authenticate").unwrap(),
            "Bearer realm=\"Rust-WhatsApp-Digest\""
        );

        // 3. Unauthenticated GET / returns 401 Unauthorized
        let unauth_ui = app
            .clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(unauth_ui.status(), StatusCode::UNAUTHORIZED);

        // 4. Invalid Bearer token returns 401
        let invalid_bearer = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header("authorization", "Bearer invalid-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid_bearer.status(), StatusCode::UNAUTHORIZED);

        // 5. Valid Bearer token succeeds with 200 OK
        let valid_bearer = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header("authorization", format!("Bearer {token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(valid_bearer.status(), StatusCode::OK);

        // 6. Valid HttpOnly session cookie succeeds with 200 OK
        let valid_cookie = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/status")
                    .header("cookie", format!("rwd_session={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(valid_cookie.status(), StatusCode::OK);

        // 7. GET /?token=<token> succeeds with 200 OK and sets HttpOnly cookie
        let query_auth = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/?token={token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(query_auth.status(), StatusCode::OK);
        let set_cookie = query_auth
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(set_cookie.contains(&format!("rwd_session={token}")));
        assert!(set_cookie.contains("HttpOnly"));

        // 8. POST /api/login with valid token returns 200 and sets cookie
        let login_res = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/login")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "token": token }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_res.status(), StatusCode::OK);
        let login_cookie = login_res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(login_cookie.contains(&format!("rwd_session={token}")));

        // 9. POST /api/login with invalid token returns 401 Unauthorized
        let login_bad = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/login")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "token": "wrong" }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(login_bad.status(), StatusCode::UNAUTHORIZED);

        // 10. POST /api/logout clears session cookie
        let logout_res = app
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/logout")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(logout_res.status(), StatusCode::OK);
        let logout_cookie = logout_res
            .headers()
            .get("set-cookie")
            .unwrap()
            .to_str()
            .unwrap();
        assert!(logout_cookie.contains("Max-Age=0"));
    }

    #[tokio::test]
    async fn csrf_guard_rejects_cross_origin_mutating_requests() {
        let (app, _) = test_app();

        // 1. Cross-origin POST /api/rules returns 403 Forbidden
        let csrf_post = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("host", "127.0.0.1:3742")
                    .header("origin", "http://evil-attacker.com")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Hack Group",
                            "tracking_description": "Pwn"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_post.status(), StatusCode::FORBIDDEN);
        let err_body: Value = serde_json::from_str(&read_body_string(csrf_post).await).unwrap();
        assert!(err_body["error"].as_str().unwrap().contains("Cross-origin"));

        // 2. Cross-origin PUT /api/settings returns 403 Forbidden
        let csrf_put = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::PUT)
                    .uri("/api/settings/autostart")
                    .header("host", "127.0.0.1:3742")
                    .header("origin", "http://evil-attacker.com")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({ "enabled": true }).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_put.status(), StatusCode::FORBIDDEN);

        // 3. Cross-origin DELETE /api/rules/1 returns 403 Forbidden
        let csrf_delete = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::DELETE)
                    .uri("/api/rules/1")
                    .header("host", "127.0.0.1:3742")
                    .header("origin", "http://evil-attacker.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(csrf_delete.status(), StatusCode::FORBIDDEN);

        // 4. Origin: null (e.g. opaque sandboxed iframe) returns 403 Forbidden
        let null_origin = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("host", "127.0.0.1:3742")
                    .header("origin", "null")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(null_origin.status(), StatusCode::FORBIDDEN);

        // 5. Same-origin matching POST request passes CSRF guard (creates rule or validates payload)
        let same_origin_post = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("host", "127.0.0.1:3742")
                    .header("origin", "http://127.0.0.1:3742")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "Valid Group",
                            "recipient_email": "test@example.com",
                            "tracking_description": "Valid events"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(same_origin_post.status(), StatusCode::CREATED);

        // 6. Mutating request with NO Origin header passes CSRF guard (e.g. curl/backend calls)
        let no_origin_post = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::POST)
                    .uri("/api/rules")
                    .header("host", "127.0.0.1:3742")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "group_name": "CLI Group",
                            "recipient_email": "test@example.com",
                            "tracking_description": "CLI events"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(no_origin_post.status(), StatusCode::CREATED);

        // 7. Non-mutating GET requests with foreign Origin are NOT blocked by CSRF guard
        let get_with_origin = app
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/api/status")
                    .header("host", "127.0.0.1:3742")
                    .header("origin", "http://evil-attacker.com")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(get_with_origin.status(), StatusCode::OK);
    }
}
