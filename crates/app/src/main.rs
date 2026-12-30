mod autostart;
mod instance;
mod server;
mod tray;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use tokio::sync::watch;
use tracing::{error, info, warn};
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
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(&data_dir)
            && meta.is_dir()
        {
            let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
        }
    }

    let app_db = data_dir.join("digest.db");
    let wa_session_db = data_dir.join("whatsapp_session.db");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if app_db.exists() {
            let _ = std::fs::set_permissions(&app_db, std::fs::Permissions::from_mode(0o600));
        }
        if wa_session_db.exists() {
            let _ =
                std::fs::set_permissions(&wa_session_db, std::fs::Permissions::from_mode(0o600));
        }
    }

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

    let running = rt.block_on(async {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(err) if err.kind() == std::io::ErrorKind::AddrInUse && !cli.server => {
                match instance::probe_existing_instance(cli.port, auth_token.as_deref()).await {
                    instance::ExistingInstanceProbe::ExistingInstance => {
                        info!(
                            "An existing whatsapp-digest instance is already running on port {}.",
                            cli.port
                        );
                        if !cli.no_browser {
                            info!("Opening browser to {browser_url}");
                            let _ = open::that(&browser_url);
                        }
                        return Ok(None);
                    }
                    instance::ExistingInstanceProbe::OtherProcess(detail) => {
                        let err_msg = instance::format_port_conflict_error(cli.port, Some(&detail));
                        error!("{err_msg}");
                        anyhow::bail!("{err_msg}");
                    }
                }
            }
            Err(err) => {
                if cli.server {
                    error!("Failed to bind server address {}: {}", addr, err);
                }
                return Err(err.into());
            }
        };

        let storage = Storage::open(&app_db)?;
        let autostart = Arc::new(OsAutostartManager::new(
            cli.server,
            cli.port,
            explicit_data_dir,
        ));

        let bridge = WhatsAppBridge::new();
        let bridge_handle = bridge.spawn(wa_session_db, storage.clone(), shutdown_rx.clone());
        let status_rx = bridge.subscribe_status();

        let pipeline = DigestPipeline::new(
            storage.clone(),
            Arc::new(SmartAnalyzer::new()),
            Arc::new(MultiNotifier::new()),
        );
        let scheduler_handle = pipeline.spawn_scheduler(shutdown_rx.clone());

        let router = server::build_router(server::AppState {
            storage,
            bridge,
            pipeline,
            autostart,
            auth_token,
        });

        let mut server_shutdown_rx = shutdown_rx.clone();
        let server_exit_tx = shutdown_tx.clone();

        let signal_tx = shutdown_tx.clone();
        tokio::spawn(async move {
            wait_for_shutdown_signal().await;
            let _ = signal_tx.send(true);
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

        Ok::<_, anyhow::Error>(Some((
            status_rx,
            server_handle,
            scheduler_handle,
            bridge_handle,
        )))
    })?;

    let Some((status_rx, mut server_handle, scheduler_handle, bridge_handle)) = running else {
        return Ok(());
    };

    info!("Rust-WhatsApp-Digest listening on http://{addr}");
    info!("Data directory: {}", data_dir.display());

    if !cli.no_browser && !cli.server {
        let _ = open::that(&browser_url);
    }

    if !cli.server && !cli.no_tray {
        let _guard = rt.enter();
        tray::run_tray_loop(
            browser_url,
            status_rx,
            shutdown_rx.clone(),
            shutdown_tx.clone(),
        );
    }

    if !*shutdown_rx.borrow() {
        let mut exit_rx = shutdown_rx.clone();
        rt.block_on(async {
            tokio::select! {
                _ = async {
                    while !*exit_rx.borrow() {
                        if exit_rx.changed().await.is_err() {
                            break;
                        }
                    }
                } => {}
                res = &mut server_handle => {
                    match res {
                        Ok(Ok(())) => info!("HTTP server shut down cleanly"),
                        Ok(Err(err)) => error!("HTTP server exited with error: {err:#}"),
                        Err(join_err) => error!("HTTP server task join error: {join_err:#}"),
                    }
                    let _ = shutdown_tx.send(true);
                }
            }
        });
    }

    rt.block_on(async {
        info!("Waiting for background tasks to shut down gracefully...");
        let shutdown_future = async {
            if !server_handle.is_finished() {
                match server_handle.await {
                    Ok(Ok(())) => info!("HTTP server shut down cleanly"),
                    Ok(Err(err)) => error!("HTTP server exited with error: {err:#}"),
                    Err(join_err) => error!("HTTP server task join error: {join_err:#}"),
                }
            }

            match scheduler_handle.await {
                Ok(()) => info!("Scheduler task shut down cleanly"),
                Err(join_err) => error!("Scheduler task join error: {join_err:#}"),
            }

            match bridge_handle.await {
                Ok(()) => info!("WhatsApp bridge task shut down cleanly"),
                Err(join_err) => error!("WhatsApp bridge task join error: {join_err:#}"),
            }
        };

        const SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, shutdown_future)
            .await
            .is_err()
        {
            warn!("Shutdown timed out after {SHUTDOWN_TIMEOUT:?}; forcing exit");
        } else {
            info!("All background tasks shut down cleanly");
        }
    });

    Ok(())
}

/// Waits for a process termination signal (SIGINT or Unix SIGTERM) to initiate graceful shutdown.
pub async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut sigterm = match signal(SignalKind::terminate()) {
            Ok(s) => Some(s),
            Err(err) => {
                warn!("Failed to install SIGTERM signal handler: {err:#}");
                None
            }
        };

        tokio::select! {
            res = tokio::signal::ctrl_c() => {
                match res {
                    Ok(()) => info!("SIGINT received; initiating graceful shutdown"),
                    Err(err) => error!("Error waiting for SIGINT: {err:#}"),
                }
            }
            _ = async {
                if let Some(ref mut sigterm) = sigterm {
                    sigterm.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                info!("SIGTERM received; initiating graceful shutdown");
            }
        }
    }

    #[cfg(not(unix))]
    {
        if let Err(err) = tokio::signal::ctrl_c().await {
            error!("Error waiting for ctrl_c signal: {err:#}");
        } else {
            info!("Ctrl+C received; initiating graceful shutdown");
        }
    }
}
