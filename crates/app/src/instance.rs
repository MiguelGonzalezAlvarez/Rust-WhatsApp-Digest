use std::time::Duration;

use reqwest::StatusCode;

#[derive(Debug, PartialEq, Eq)]
pub enum ExistingInstanceProbe {
    /// An existing whatsapp-digest instance responded on /api/status.
    ExistingInstance,
    /// Another unrelated process holds the port, or the connection failed.
    OtherProcess(String),
}

/// Probes a specific status URL to determine whether an existing `whatsapp-digest`
/// instance is running.
pub async fn probe_instance_url(
    status_url: &str,
    auth_token: Option<&str>,
) -> ExistingInstanceProbe {
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .build()
    {
        Ok(c) => c,
        Err(e) => return ExistingInstanceProbe::OtherProcess(e.to_string()),
    };

    let mut request = client.get(status_url);
    if let Some(token) = auth_token {
        request = request.bearer_auth(token);
    }

    let resp = match request.send().await {
        Ok(r) => r,
        Err(err) => {
            return ExistingInstanceProbe::OtherProcess(format!("connection failed: {err}"));
        }
    };

    let status = resp.status();
    if status.is_success() {
        if let Ok(json) = resp.json::<serde_json::Value>().await
            && json.get("connection").is_some()
            && json.get("known_groups").is_some()
        {
            return ExistingInstanceProbe::ExistingInstance;
        }
        ExistingInstanceProbe::OtherProcess("unrecognized JSON or HTML response".to_string())
    } else if status == StatusCode::UNAUTHORIZED {
        if let Some(header_val) = resp.headers().get("www-authenticate")
            && let Ok(header_str) = header_val.to_str()
            && header_str.contains("Rust-WhatsApp-Digest")
        {
            return ExistingInstanceProbe::ExistingInstance;
        }
        if let Ok(json) = resp.json::<serde_json::Value>().await
            && let Some(err_msg) = json.get("error").and_then(|v| v.as_str())
            && err_msg.contains("access token")
        {
            return ExistingInstanceProbe::ExistingInstance;
        }
        ExistingInstanceProbe::OtherProcess(format!("HTTP 401 from non-digest service: {status}"))
    } else {
        ExistingInstanceProbe::OtherProcess(format!("unexpected HTTP status: {status}"))
    }
}

/// Probes `http://127.0.0.1:<port>/api/status` to determine whether an existing
/// `whatsapp-digest` instance is already running on the given port.
pub async fn probe_existing_instance(port: u16, auth_token: Option<&str>) -> ExistingInstanceProbe {
    let url = format!("http://127.0.0.1:{port}/api/status");
    probe_instance_url(&url, auth_token).await
}

/// Generates a clear actionable error message when a port conflict is caused by an
/// unrelated process, suggesting the `--port <other>` flag.
pub fn format_port_conflict_error(port: u16, detail: Option<&str>) -> String {
    if let Some(d) = detail {
        format!(
            "Port {port} is already in use by another process ({d}). Please stop the conflicting process or run whatsapp-digest with --port <other>."
        )
    } else {
        format!(
            "Port {port} is already in use by another process. Please stop the conflicting process or run whatsapp-digest with --port <other>."
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header;
    use axum::response::IntoResponse;
    use axum::routing::get;
    use axum::{Json, Router};

    #[tokio::test]
    async fn test_probe_existing_instance_success() {
        let app = Router::new().route(
            "/api/status",
            get(|| async {
                Json(serde_json::json!({
                    "connection": "Connected",
                    "known_groups": []
                }))
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let result = probe_existing_instance(port, None).await;
        assert_eq!(result, ExistingInstanceProbe::ExistingInstance);
    }

    #[tokio::test]
    async fn test_probe_existing_instance_unauthorized_with_realm() {
        let app = Router::new().route(
            "/api/status",
            get(|| async {
                let mut response = (
                    StatusCode::UNAUTHORIZED,
                    Json(serde_json::json!({
                        "error": "Unauthorized: missing or invalid access token"
                    })),
                )
                    .into_response();
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    header::HeaderValue::from_static("Bearer realm=\"Rust-WhatsApp-Digest\""),
                );
                response
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        // Even without token, realm header identifies it as whatsapp-digest
        let result = probe_existing_instance(port, None).await;
        assert_eq!(result, ExistingInstanceProbe::ExistingInstance);
    }

    #[tokio::test]
    async fn test_probe_existing_instance_with_bearer_token() {
        let app = Router::new().route(
            "/api/status",
            get(|headers: axum::http::HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok());
                if auth == Some("Bearer secret_tok") {
                    (
                        StatusCode::OK,
                        Json(serde_json::json!({
                            "connection": "Connected",
                            "known_groups": []
                        })),
                    )
                } else {
                    (
                        StatusCode::UNAUTHORIZED,
                        Json(serde_json::json!({ "error": "Unauthorized" })),
                    )
                }
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let result = probe_existing_instance(port, Some("secret_tok")).await;
        assert_eq!(result, ExistingInstanceProbe::ExistingInstance);
    }

    #[tokio::test]
    async fn test_probe_other_process_404() {
        let app = Router::new().route("/other-endpoint", get(|| async { "hello" }));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let result = probe_existing_instance(port, None).await;
        assert!(
            matches!(result, ExistingInstanceProbe::OtherProcess(ref msg) if msg.contains("404")),
            "Expected OtherProcess with 404, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn test_probe_other_process_unrelated_json() {
        let app = Router::new().route(
            "/api/status",
            get(|| async {
                Json(serde_json::json!({
                    "status": "running",
                    "app": "unrelated-service"
                }))
            }),
        );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let port = listener.local_addr().unwrap().port();

        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let result = probe_existing_instance(port, None).await;
        assert!(
            matches!(result, ExistingInstanceProbe::OtherProcess(ref msg) if msg.contains("unrecognized")),
            "Expected OtherProcess unrecognized, got: {:?}",
            result
        );
    }

    #[tokio::test]
    async fn test_probe_closed_port() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let result = probe_existing_instance(port, None).await;
        assert!(
            matches!(result, ExistingInstanceProbe::OtherProcess(ref msg) if msg.contains("connection failed")),
            "Expected OtherProcess with connection failed, got: {:?}",
            result
        );
    }

    #[test]
    fn test_format_port_conflict_error() {
        let err = format_port_conflict_error(3742, Some("connection refused"));
        assert!(err.contains("Port 3742 is already in use"));
        assert!(err.contains("--port <other>"));
        assert!(err.contains("connection refused"));

        let err_no_detail = format_port_conflict_error(8080, None);
        assert!(err_no_detail.contains("Port 8080 is already in use"));
        assert!(err_no_detail.contains("--port <other>"));
    }
}
