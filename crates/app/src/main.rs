mod autostart;
mod server;
mod tray;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use tokio::sync::watch;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;
use whatsapp_digest_core::{DigestPipeline, MultiNotifier, SmartAnalyzer, Storage, WhatsAppBridge};

use crate::autostart::OsAutostartManager;

#[derive(Debug, Parser)]
#[command(
    name = "whatsapp-digest",
    about = "Lightweight Rust background app that tracks WhatsApp groups at minimal token cost and sends daily email alerts."
)]
struct Cli {
    /// Local HTTP port for the configuration & QR pairing dashboard.
    #[arg(long, default_value_t = 3742)]
    port: u16,

    /// Bind to 0.0.0.0 instead of 127.0.0.1 (for 24/7 VPS / Docker server mode).
    #[arg(long, default_value_t = false)]
    server: bool,

    /// Optional access token for web UI and API authentication (can also be set via RWD_ACCESS_TOKEN env var).
    #[arg(long, env = "RWD_ACCESS_TOKEN")]
    auth_token: Option<String>,

    /// Allow running --server without an access token (WARNING: unauthenticated access to WhatsApp pairing and settings).
    #[arg(long, default_value_t = false)]
    allow_unauthenticated: bool,

    /// Do not open the browser automatically on startup (ideal for background daemon mode).
    #[arg(long, default_value_t = false)]
    no_browser: bool,

    /// Disable the desktop system tray icon even when running locally.
    #[arg(long, default_value_t = false)]
    no_tray: bool,

    /// Directory where SQLite databases (rules, messages, WhatsApp session) are stored.
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,whatsapp_rust=warn")),
        )
        .init();

    let cli = Cli::parse();
    let explicit_data_dir = cli.data_dir.clone();
    let data_dir = cli.data_dir.unwrap_or_else(|| {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rust-whatsapp-digest")
    });
    std::fs::create_dir_all(&data_dir)?;

    let app_db = data_dir.join("digest.db");
    let wa_session_db = data_dir.join("whatsapp_session.db");

    let storage = Storage::open(&app_db)?;
    let autostart = Arc::new(OsAutostartManager::new(
        cli.server,
        cli.port,
        explicit_data_dir,
    ));

    let auth_token = cli
        .auth_token
        .as_ref()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    if cli.server && auth_token.is_none() {
        if !cli.allow_unauthenticated {
            anyhow::bail!(
                "Running in --server mode binds to 0.0.0.0 without authentication. \
                Set RWD_ACCESS_TOKEN=<token> (or pass --auth-token <token>), \
                or explicitly pass --allow-unauthenticated if running behind an authenticated reverse proxy."
            );
        } else {
            tracing::warn!(
                "⚠️  WARNING: Running --server with --allow-unauthenticated! \
                WhatsApp pairing, group digests, and settings are exposed without authentication."
            );
        }
    } else if auth_token.is_some() {
        tracing::info!("Access token authentication enabled for web UI and API.");
    }

    let bind_ip = if cli.server {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    };
    let addr = SocketAddr::new(bind_ip, cli.port);
    let base_url = format!("http://127.0.0.1:{}", cli.port);
    let browser_url = if let Some(ref token) = auth_token {
        format!("{base_url}?token={token}")
    } else {
        base_url.clone()
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let (status_rx, server_handle) = rt.block_on(async {
        let bridge = WhatsAppBridge::new();
        bridge.spawn(wa_session_db, storage.clone());
        let status_rx = bridge.subscribe_status();

        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            Arc::new(MultiNotifier::new()),
        );
        pipeline.spawn_scheduler();

        let router = server::build_router(server::AppState {
            storage,
            bridge,
            pipeline,
            autostart,
            auth_token,
        });

        let listener = tokio::net::TcpListener::bind(addr).await?;
        let mut server_shutdown_rx = shutdown_rx.clone();
        let server_exit_tx = shutdown_tx.clone();

        let ctrl_c_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                info!("Shutdown signal received");
                let _ = ctrl_c_tx.send(true);
            }
        });

        let server_handle = tokio::spawn(async move {
            let res = axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    while !*server_shutdown_rx.borrow() {
                        if server_shutdown_rx.changed().await.is_err() {
                            break;
                        }
                    }
                })
                .await;
            if let Err(ref err) = res {
                error!("HTTP server exited with error: {err:#}");
            }
            let _ = server_exit_tx.send(true);
            res
        });

        Ok::<_, anyhow::Error>((status_rx, server_handle))
    })?;

    info!("Rust-WhatsApp-Digest listening on http://{addr}");
    info!("Data directory: {}", data_dir.display());

    if !cli.no_browser && !cli.server {
        let _ = open::that(&browser_url);
    }

    if !cli.server && !cli.no_tray {
        tray::run_tray_loop(browser_url, status_rx, shutdown_rx, shutdown_tx);
    }

    rt.block_on(async {
        if let Err(err) = server_handle.await {
            error!("Server task join error: {err}");
        }
    });

    Ok(())
}
