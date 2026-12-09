mod server;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use tracing::info;
use tracing_subscriber::EnvFilter;
use whatsapp_digest_core::{DigestPipeline, MultiNotifier, SmartAnalyzer, Storage, WhatsAppBridge};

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

    /// Do not open the browser automatically on startup (ideal for background daemon mode).
    #[arg(long, default_value_t = false)]
    no_browser: bool,

    /// Directory where SQLite databases (rules, messages, WhatsApp session) are stored.
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,whatsapp_rust=warn")),
        )
        .init();

    let cli = Cli::parse();
    let data_dir = cli.data_dir.unwrap_or_else(|| {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("rust-whatsapp-digest")
    });
    std::fs::create_dir_all(&data_dir)?;

    let app_db = data_dir.join("digest.db");
    let wa_session_db = data_dir.join("whatsapp_session.db");

    let storage = Storage::open(&app_db)?;
    let bridge = WhatsAppBridge::new();
    bridge.spawn(wa_session_db, storage.clone());

    let pipeline = DigestPipeline::new(
        storage.clone(),
        Arc::new(SmartAnalyzer::new()),
        Arc::new(MultiNotifier::new()),
    );
    pipeline.spawn_scheduler();

    let bind_ip = if cli.server {
        IpAddr::V4(Ipv4Addr::UNSPECIFIED)
    } else {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    };
    let addr = SocketAddr::new(bind_ip, cli.port);
    let url = format!("http://127.0.0.1:{}", cli.port);

    info!("Rust-WhatsApp-Digest listening on http://{addr}");
    info!("Data directory: {}", data_dir.display());

    if !cli.no_browser && !cli.server {
        let _ = open::that(&url);
    }

    let router = server::build_router(server::AppState {
        storage,
        bridge,
        pipeline,
    });

    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, router).await?;
    Ok(())
}
