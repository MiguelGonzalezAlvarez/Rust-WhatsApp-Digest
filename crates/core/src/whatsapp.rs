use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use qrcode::QrCode;
use qrcode::render::svg;
use tokio::sync::watch;
use tracing::{error, info, warn};
use whatsapp_rust::prelude::*;

use crate::models::{ConnectionStatus, StoredMessage};
use crate::storage::Storage;

/// Manages the native `whatsapp-rust` multi-device connection, live QR pairing,
/// group directory sync, and filtered message ingestion into `Storage`.
#[derive(Clone)]
pub struct WhatsAppBridge {
    status_tx: Arc<watch::Sender<ConnectionStatus>>,
    status_rx: watch::Receiver<ConnectionStatus>,
    client: Arc<tokio::sync::Mutex<Option<Arc<Client>>>>,
    shutdown_tx: Arc<watch::Sender<bool>>,
    shutdown_rx: watch::Receiver<bool>,
    initial_backoff: Duration,
    max_backoff: Duration,
}

impl WhatsAppBridge {
    pub const DEFAULT_INITIAL_BACKOFF: Duration = Duration::from_secs(5);
    pub const DEFAULT_MAX_BACKOFF: Duration = Duration::from_secs(60);

    pub fn new() -> Self {
        Self::with_backoff(Self::DEFAULT_INITIAL_BACKOFF, Self::DEFAULT_MAX_BACKOFF)
    }

    pub fn with_backoff(initial_backoff: Duration, max_backoff: Duration) -> Self {
        let (status_tx, status_rx) = watch::channel(ConnectionStatus::Disconnected);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        Self {
            status_tx: Arc::new(status_tx),
            status_rx,
            client: Arc::new(tokio::sync::Mutex::new(None)),
            shutdown_tx: Arc::new(shutdown_tx),
            shutdown_rx,
            initial_backoff,
            max_backoff,
        }
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status_rx.borrow().clone()
    }

    pub fn subscribe_status(&self) -> watch::Receiver<ConnectionStatus> {
        self.status_rx.clone()
    }

    pub fn set_status(&self, status: ConnectionStatus) {
        let _ = self.status_tx.send(status);
    }

    /// Explicitly triggers graceful shutdown of the underlying WhatsApp client (if connected)
    /// and signals the background reconnect loop to terminate.
    pub async fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        let client = self.client.lock().await.take();
        if let Some(client) = client {
            info!("Explicit WhatsAppBridge shutdown requested");
            let _ = client.shutdown().await;
        }
        let _ = self.status_tx.send(ConnectionStatus::Disconnected);
    }

    /// Starts the background `whatsapp-rust` bot loop using a persistent SQLite session file.
    /// Reconnects with bounded exponential backoff on transient failures.
    /// Exits cleanly when `shutdown_rx` receives `true`, when `shutdown()` is called,
    /// or when explicit logout/unpairing occurs.
    pub fn spawn(
        &self,
        session_db_path: PathBuf,
        storage: Storage,
        mut shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let status_tx = Arc::clone(&self.status_tx);
        let client_slot = Arc::clone(&self.client);
        let mut internal_shutdown_rx = self.shutdown_rx.clone();
        let initial_backoff = self.initial_backoff;
        let max_backoff = self.max_backoff;

        tokio::spawn(async move {
            let logged_out = Arc::new(AtomicBool::new(false));
            let backoff_reset = Arc::new(AtomicBool::new(false));
            let mut current_backoff = initial_backoff;

            loop {
                if *shutdown_rx.borrow() || *internal_shutdown_rx.borrow() {
                    let _ = status_tx.send(ConnectionStatus::Disconnected);
                    break;
                }
                if logged_out.load(Ordering::SeqCst) {
                    let _ = status_tx.send(ConnectionStatus::Disconnected);
                    break;
                }

                let _ = status_tx.send(ConnectionStatus::Connecting);
                let db_str = session_db_path.to_string_lossy().to_string();

                let backend = match SqliteStore::open(&db_str).await {
                    Ok(b) => {
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            if tokio::fs::try_exists(&session_db_path)
                                .await
                                .unwrap_or(false)
                            {
                                let _ = tokio::fs::set_permissions(
                                    &session_db_path,
                                    std::fs::Permissions::from_mode(0o600),
                                )
                                .await;
                            }
                        }
                        b
                    }
                    Err(err) => {
                        error!("failed to open WhatsApp session store: {err:#}");
                        let _ = status_tx.send(ConnectionStatus::Error {
                            message: format!("Error abriendo sesión WhatsApp: {err}"),
                        });
                        if wait_for_backoff_or_shutdown(
                            current_backoff,
                            &mut shutdown_rx,
                            &mut internal_shutdown_rx,
                        )
                        .await
                        {
                            let _ = status_tx.send(ConnectionStatus::Disconnected);
                            break;
                        }
                        current_backoff = (current_backoff * 2).min(max_backoff);
                        continue;
                    }
                };

                if *shutdown_rx.borrow() || *internal_shutdown_rx.borrow() {
                    let _ = status_tx.send(ConnectionStatus::Disconnected);
                    break;
                }

                let qr_tx = Arc::clone(&status_tx);
                let conn_tx = Arc::clone(&status_tx);
                let conn_storage = storage.clone();
                let logout_tx = Arc::clone(&status_tx);
                let logout_flag = Arc::clone(&logged_out);
                let msg_storage = storage.clone();
                let conn_backoff_reset = Arc::clone(&backoff_reset);

                let bot_res = Bot::builder()
                    .with_backend(backend)
                    .on_qr_code(move |code, _timeout| {
                        let tx = Arc::clone(&qr_tx);
                        async move {
                            match render_qr_svg(&code) {
                                Ok(qr_svg) => {
                                    info!("WhatsApp QR generated; waiting for scan");
                                    let _ = tx.send(ConnectionStatus::AwaitingQr { qr_svg });
                                }
                                Err(err) => {
                                    error!("failed to render QR SVG: {err:#}");
                                }
                            }
                        }
                    })
                    .on_connected(move |client| {
                        let tx = Arc::clone(&conn_tx);
                        let store = conn_storage.clone();
                        let reset = Arc::clone(&conn_backoff_reset);
                        async move {
                            info!("WhatsApp connected; syncing participating groups");
                            reset.store(true, Ordering::SeqCst);
                            let mut count = 0usize;
                            match client.groups().list_participating().await {
                                Ok(groups) => {
                                    for group in groups {
                                        let jid = group.id.to_string();
                                        if let Some(subject) = group.subject.as_deref()
                                            && !subject.is_empty()
                                            && let Err(e) = store.upsert_known_group(&jid, subject)
                                        {
                                            warn!("failed to upsert group {jid}: {e:#}");
                                        }
                                        count += 1;
                                    }
                                }
                                Err(err) => {
                                    warn!("could not list WhatsApp groups on connect: {err:#}");
                                }
                            }
                            let _ = tx.send(ConnectionStatus::Connected {
                                groups_count: count,
                            });
                        }
                    })
                    .on_logged_out(move |_info| {
                        let tx = Arc::clone(&logout_tx);
                        let flag = Arc::clone(&logout_flag);
                        async move {
                            warn!("WhatsApp session logged out");
                            flag.store(true, Ordering::SeqCst);
                            let _ = tx.send(ConnectionStatus::Disconnected);
                        }
                    })
                    .on_message(move |ctx| {
                        let store = msg_storage.clone();
                        async move {
                            let chat_jid = ctx.info.source.chat.to_string();
                            if !chat_jid.ends_with("@g.us") {
                                // Ignore direct 1-to-1 chats; we only track groups
                                return;
                            }

                            let mut group_name = store
                                .resolve_group_name(&chat_jid)
                                .ok()
                                .flatten();

                            // Prevent silent message drops on startup or unknown group JID:
                            if group_name.is_none() {
                                info!("Resolving unknown group JID on demand: {chat_jid}");
                                match ctx.client.groups().fetch_metadata(&ctx.info.source.chat).await {
                                    Ok(meta) => {
                                        if let Some(subj) = meta.subject.as_deref()
                                            && !subj.trim().is_empty()
                                        {
                                            if let Err(e) = store.upsert_known_group(&chat_jid, subj) {
                                                warn!("failed to upsert on-demand resolved group {chat_jid}: {e:#}");
                                            }
                                            group_name = Some(subj.to_string());
                                        }
                                    }
                                    Err(err) => {
                                        warn!("could not fetch metadata for group {chat_jid}: {err:#}");
                                        if let Ok(groups) = ctx.client.groups().list_participating().await {
                                            for g in groups {
                                                let jid = g.id.to_string();
                                                if let Some(subj) = g.subject.as_deref()
                                                    && !subj.trim().is_empty()
                                                {
                                                    let _ = store.upsert_known_group(&jid, subj);
                                                    if jid == chat_jid {
                                                        group_name = Some(subj.to_string());
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            let group_name = group_name.unwrap_or_else(|| chat_jid.clone());

                            // Privacy & efficiency: only store messages for watched groups
                            match store.is_group_watched(&group_name) {
                                Ok(true) => {}
                                _ => return,
                            }

                            let sender = if !ctx.info.push_name.is_empty() {
                                ctx.info.push_name.to_string()
                            } else {
                                ctx.info.source.sender.to_string()
                            };

                            let (text, is_poll, poll_options) = extract_message_payload(&ctx.message);
                            if text.trim().is_empty() && !is_poll {
                                return;
                            }

                            let timestamp = resolve_message_timestamp(ctx.info.timestamp.as_millis());

                            let record = StoredMessage {
                                id: ctx.info.id.to_string(),
                                group_jid: chat_jid,
                                group_name,
                                sender,
                                text,
                                is_poll,
                                poll_options,
                                timestamp,
                            };

                            if let Err(err) = store.store_message(&record) {
                                warn!("failed to persist incoming group message: {err:#}");
                            }
                        }
                    })
                    .build()
                    .await;

                if *shutdown_rx.borrow() || *internal_shutdown_rx.borrow() {
                    let _ = status_tx.send(ConnectionStatus::Disconnected);
                    break;
                }

                match bot_res {
                    Ok(bot) => {
                        let client = bot.client();
                        *client_slot.lock().await = Some(client.clone());

                        let mut wait_ext_shutdown = shutdown_rx.clone();
                        let mut wait_int_shutdown = internal_shutdown_rx.clone();
                        let shutdown_client = client.clone();
                        let shutdown_monitor = tokio::spawn(async move {
                            tokio::select! {
                                _ = wait_for_shutdown_flag(&mut wait_ext_shutdown) => {}
                                _ = wait_for_shutdown_flag(&mut wait_int_shutdown) => {}
                            }
                            info!("WhatsApp bridge received shutdown signal; stopping client");
                            let _ = shutdown_client.shutdown().await;
                        });

                        let reason = bot.run().await;
                        shutdown_monitor.abort();
                        *client_slot.lock().await = None;
                        info!("WhatsApp bot exited: {reason:?}");

                        if backoff_reset.swap(false, Ordering::SeqCst) {
                            current_backoff = initial_backoff;
                        }

                        if *shutdown_rx.borrow()
                            || *internal_shutdown_rx.borrow()
                            || matches!(reason, RunCompletionReason::ShutdownRequested)
                        {
                            let _ = status_tx.send(ConnectionStatus::Disconnected);
                            break;
                        }

                        if logged_out.load(Ordering::SeqCst) || is_terminal_logout(&reason) {
                            warn!(
                                "WhatsApp session explicitly logged out or unlinked; stopping reconnect loop"
                            );
                            let _ = status_tx.send(ConnectionStatus::Disconnected);
                            break;
                        }

                        let _ = status_tx.send(ConnectionStatus::Disconnected);
                        warn!(
                            "WhatsApp connection lost; waiting {}s before reconnect attempt",
                            current_backoff.as_secs()
                        );

                        if wait_for_backoff_or_shutdown(
                            current_backoff,
                            &mut shutdown_rx,
                            &mut internal_shutdown_rx,
                        )
                        .await
                        {
                            let _ = status_tx.send(ConnectionStatus::Disconnected);
                            break;
                        }

                        current_backoff = (current_backoff * 2).min(max_backoff);
                    }
                    Err(err) => {
                        error!("failed to build WhatsApp bot: {err:#}");
                        let _ = status_tx.send(ConnectionStatus::Error {
                            message: format!("No se pudo iniciar cliente WhatsApp: {err}"),
                        });

                        if wait_for_backoff_or_shutdown(
                            current_backoff,
                            &mut shutdown_rx,
                            &mut internal_shutdown_rx,
                        )
                        .await
                        {
                            let _ = status_tx.send(ConnectionStatus::Disconnected);
                            break;
                        }

                        current_backoff = (current_backoff * 2).min(max_backoff);
                    }
                }
            }
        })
    }
}

async fn wait_for_shutdown_flag(rx: &mut watch::Receiver<bool>) {
    while !*rx.borrow() {
        if rx.changed().await.is_err() {
            break;
        }
    }
}

async fn wait_for_backoff_or_shutdown(
    backoff: Duration,
    ext_rx: &mut watch::Receiver<bool>,
    int_rx: &mut watch::Receiver<bool>,
) -> bool {
    if *ext_rx.borrow() || *int_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = tokio::time::sleep(backoff) => false,
        _ = ext_rx.changed() => *ext_rx.borrow(),
        _ = int_rx.changed() => *int_rx.borrow(),
    }
}

/// Identifies whether a bot completion reason indicates an explicit unpairing/logout.
pub fn is_terminal_logout(reason: &RunCompletionReason) -> bool {
    matches!(
        reason,
        RunCompletionReason::AutoReconnectDisabled {
            protocol_error: Some(
                ProtocolTerminalReason::Conflict(ConflictKind::DeviceRemoved)
                    | ProtocolTerminalReason::InvalidPrimaryIdentity,
            ),
            ..
        }
    )
}

/// Resolves the actual message timestamp from raw Unix milliseconds reported by WhatsApp.
/// Falls back to `Utc::now()` when the timestamp is missing, zero, or non-positive.
pub fn resolve_message_timestamp(raw_millis: i64) -> chrono::DateTime<Utc> {
    if raw_millis > 0 {
        chrono::DateTime::from_timestamp_millis(raw_millis).unwrap_or_else(Utc::now)
    } else {
        Utc::now()
    }
}

impl Default for WhatsAppBridge {
    fn default() -> Self {
        Self::new()
    }
}

pub fn render_qr_svg(code: &str) -> Result<String> {
    let qr = QrCode::new(code.as_bytes())?;
    let image = qr
        .render::<svg::Color>()
        .min_dimensions(240, 240)
        .dark_color(svg::Color("#0f172a"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(image)
}

/// Recursively unwraps WhatsApp container messages (`ephemeral_message`,
/// `view_once_message`, `view_once_message_v2`, `device_sent_message`) up to a
/// safe nesting limit so polls and text inside disappearing-message groups are
/// always captured.
fn unwrap_message(
    mut msg: &whatsapp_rust::waproto::whatsapp::Message,
) -> &whatsapp_rust::waproto::whatsapp::Message {
    const MAX_UNWRAP_DEPTH: usize = 16;

    for _ in 0..MAX_UNWRAP_DEPTH {
        let next = msg
            .ephemeral_message
            .as_option()
            .and_then(|m| m.message.as_option())
            .or_else(|| {
                msg.view_once_message
                    .as_option()
                    .and_then(|m| m.message.as_option())
            })
            .or_else(|| {
                msg.view_once_message_v2
                    .as_option()
                    .and_then(|m| m.message.as_option())
            })
            .or_else(|| {
                msg.device_sent_message
                    .as_option()
                    .and_then(|m| m.message.as_option())
            });

        match next {
            Some(inner) => msg = inner,
            None => break,
        }
    }

    msg
}

fn extract_message_payload(
    msg: &whatsapp_rust::waproto::whatsapp::Message,
) -> (String, bool, Vec<String>) {
    let msg = unwrap_message(msg);

    let poll = msg
        .poll_creation_message
        .as_option()
        .or(msg.poll_creation_message_v2.as_option())
        .or(msg.poll_creation_message_v3.as_option());

    if let Some(p) = poll {
        let question = p.name.clone().unwrap_or_else(|| "Encuesta".to_string());
        let options = p
            .options
            .iter()
            .filter_map(|o| o.option_name.clone())
            .collect();
        return (question, true, options);
    }

    let text = msg.text_content().unwrap_or_default().to_string();
    (text, false, vec![])
}

#[cfg(test)]
mod tests {
    use super::*;
    use whatsapp_rust::waproto::whatsapp as wa;

    #[test]
    fn renders_valid_svg_qr_code() -> Result<()> {
        let svg = render_qr_svg("2@sample-whatsapp-qr-payload")?;
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
        Ok(())
    }

    #[test]
    fn extracts_poll_wrapped_in_ephemeral_and_device_sent_messages() {
        let mut opt_yes = wa::message::poll_creation_message::Option::default();
        opt_yes.option_name = Some("Voy".to_string());
        let mut opt_no = wa::message::poll_creation_message::Option::default();
        opt_no.option_name = Some("No puedo".to_string());

        let mut poll = wa::message::PollCreationMessage::default();
        poll.name = Some("¿Cena este viernes?".to_string());
        poll.options = vec![opt_yes, opt_no];

        let mut inner = wa::Message::default();
        inner.poll_creation_message_v3 = poll.into();

        // Wrap in view_once_message_v2 -> ephemeral_message -> device_sent_message
        let mut view_once = wa::message::FutureProofMessage::default();
        view_once.message = inner.into();
        let mut view_once_wrapper = wa::Message::default();
        view_once_wrapper.view_once_message_v2 = view_once.into();

        let mut ephemeral = wa::message::FutureProofMessage::default();
        ephemeral.message = view_once_wrapper.into();
        let mut ephemeral_wrapper = wa::Message::default();
        ephemeral_wrapper.ephemeral_message = ephemeral.into();

        let mut device_sent = wa::message::DeviceSentMessage::default();
        device_sent.message = ephemeral_wrapper.into();
        let mut outer = wa::Message::default();
        outer.device_sent_message = device_sent.into();

        let (question, is_poll, options) = extract_message_payload(&outer);
        assert!(is_poll);
        assert_eq!(question, "¿Cena este viernes?");
        assert_eq!(options, vec!["Voy".to_string(), "No puedo".to_string()]);
    }

    #[test]
    fn extracts_poll_wrapped_in_view_once_message() {
        let mut opt = wa::message::poll_creation_message::Option::default();
        opt.option_name = Some("Sábado".to_string());

        let mut poll = wa::message::PollCreationMessage::default();
        poll.name = Some("¿Qué día?".to_string());
        poll.options = vec![opt];

        let mut inner = wa::Message::default();
        inner.poll_creation_message = poll.into();

        let mut view_once = wa::message::FutureProofMessage::default();
        view_once.message = inner.into();
        let mut outer = wa::Message::default();
        outer.view_once_message = view_once.into();

        let (question, is_poll, options) = extract_message_payload(&outer);
        assert!(is_poll);
        assert_eq!(question, "¿Qué día?");
        assert_eq!(options, vec!["Sábado".to_string()]);
    }

    #[tokio::test]
    async fn bridge_exits_immediately_if_already_shutdown() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let bridge = WhatsAppBridge::new();
        let (_shutdown_tx, shutdown_rx) = watch::channel(true);
        let temp_dir = tempfile::tempdir()?;
        let db_path = temp_dir.path().join("wa_session.db");

        let handle = bridge.spawn(db_path, storage, shutdown_rx);
        let res = tokio::time::timeout(std::time::Duration::from_millis(500), handle).await;
        assert!(res.is_ok(), "bridge spawn did not terminate immediately");
        assert!(res.unwrap().is_ok(), "bridge spawn task joined with error");
        assert_eq!(bridge.status(), ConnectionStatus::Disconnected);
        Ok(())
    }

    #[tokio::test]
    async fn bridge_shutdown_hook_when_no_active_client() {
        let bridge = WhatsAppBridge::new();
        bridge.shutdown().await;
        assert_eq!(bridge.status(), ConnectionStatus::Disconnected);
    }

    #[test]
    fn terminal_logout_detection_identifies_unlinking() {
        let reason_removed = RunCompletionReason::AutoReconnectDisabled {
            connection: None,
            connect_error: None,
            protocol_error: Some(ProtocolTerminalReason::Conflict(
                ConflictKind::DeviceRemoved,
            )),
        };
        assert!(is_terminal_logout(&reason_removed));

        let reason_identity = RunCompletionReason::AutoReconnectDisabled {
            connection: None,
            connect_error: None,
            protocol_error: Some(ProtocolTerminalReason::InvalidPrimaryIdentity),
        };
        assert!(is_terminal_logout(&reason_identity));

        let reason_replaced = RunCompletionReason::AutoReconnectDisabled {
            connection: None,
            connect_error: None,
            protocol_error: Some(ProtocolTerminalReason::Conflict(ConflictKind::Replaced)),
        };
        assert!(!is_terminal_logout(&reason_replaced));

        let reason_stream_err = RunCompletionReason::AutoReconnectDisabled {
            connection: None,
            connect_error: None,
            protocol_error: Some(ProtocolTerminalReason::StreamErrorCode(515)),
        };
        assert!(!is_terminal_logout(&reason_stream_err));

        let reason_stopped = RunCompletionReason::Stopped;
        assert!(!is_terminal_logout(&reason_stopped));

        let reason_shutdown = RunCompletionReason::ShutdownRequested;
        assert!(!is_terminal_logout(&reason_shutdown));
    }

    #[tokio::test]
    async fn bridge_reconnect_loop_terminates_on_bridge_shutdown() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let bridge =
            WhatsAppBridge::with_backoff(Duration::from_millis(10), Duration::from_millis(50));
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let temp_dir = tempfile::tempdir()?;
        let db_path = temp_dir.path().join("wa_session.db");

        let handle = bridge.spawn(db_path, storage, shutdown_rx);

        // Allow loop to start and attempt connection/backoff
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Explicit bridge shutdown should terminate loop immediately
        bridge.shutdown().await;

        let res = tokio::time::timeout(Duration::from_millis(500), handle).await;
        assert!(
            res.is_ok(),
            "bridge spawn did not terminate promptly on bridge.shutdown()"
        );
        assert!(res.unwrap().is_ok(), "bridge spawn task joined with error");
        assert_eq!(bridge.status(), ConnectionStatus::Disconnected);
        Ok(())
    }

    #[tokio::test]
    async fn bridge_reconnect_loop_terminates_on_external_shutdown_signal() -> Result<()> {
        let storage = Storage::open_in_memory()?;
        let bridge =
            WhatsAppBridge::with_backoff(Duration::from_millis(10), Duration::from_millis(50));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let temp_dir = tempfile::tempdir()?;
        let db_path = temp_dir.path().join("wa_session.db");

        let handle = bridge.spawn(db_path, storage, shutdown_rx);

        // Allow loop to start
        tokio::time::sleep(Duration::from_millis(30)).await;

        // Signal external shutdown
        let _ = shutdown_tx.send(true);

        let res = tokio::time::timeout(Duration::from_millis(500), handle).await;
        assert!(
            res.is_ok(),
            "bridge spawn did not terminate promptly on shutdown signal"
        );
        assert!(res.unwrap().is_ok(), "bridge spawn task joined with error");
        assert_eq!(bridge.status(), ConnectionStatus::Disconnected);
        Ok(())
    }

    #[test]
    fn test_resolve_message_timestamp() {
        // Valid positive timestamp in milliseconds
        let ts_millis = 1_700_000_000_000i64;
        let resolved = resolve_message_timestamp(ts_millis);
        assert_eq!(resolved.timestamp_millis(), ts_millis);

        // Zero timestamp falls back to Utc::now() (recent within 5 seconds)
        let before_zero = Utc::now();
        let fallback_zero = resolve_message_timestamp(0);
        let after_zero = Utc::now();
        assert!(fallback_zero >= before_zero && fallback_zero <= after_zero);

        // Negative timestamp falls back to Utc::now()
        let before_neg = Utc::now();
        let fallback_neg = resolve_message_timestamp(-1000);
        let after_neg = Utc::now();
        assert!(fallback_neg >= before_neg && fallback_neg <= after_neg);
    }
}
