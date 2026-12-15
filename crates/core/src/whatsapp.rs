use std::path::PathBuf;
use std::sync::Arc;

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
}

impl WhatsAppBridge {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(ConnectionStatus::Disconnected);
        Self {
            status_tx: Arc::new(tx),
            status_rx: rx,
            client: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status_rx.borrow().clone()
    }

    pub fn subscribe_status(&self) -> watch::Receiver<ConnectionStatus> {
        self.status_rx.clone()
    }

    /// Explicitly triggers graceful shutdown of the underlying WhatsApp client (if connected).
    pub async fn shutdown(&self) {
        let client = self.client.lock().await.take();
        if let Some(client) = client {
            info!("Explicit WhatsAppBridge shutdown requested");
            let _ = client.shutdown().await;
        }
        let _ = self.status_tx.send(ConnectionStatus::Disconnected);
    }

    /// Starts the background `whatsapp-rust` bot loop using a persistent SQLite session file.
    /// Exits cleanly when `shutdown_rx` receives `true`.
    pub fn spawn(
        &self,
        session_db_path: PathBuf,
        storage: Storage,
        shutdown_rx: watch::Receiver<bool>,
    ) -> tokio::task::JoinHandle<()> {
        let status_tx = Arc::clone(&self.status_tx);
        let client_slot = Arc::clone(&self.client);

        tokio::spawn(async move {
            if *shutdown_rx.borrow() {
                let _ = status_tx.send(ConnectionStatus::Disconnected);
                return;
            }

            let _ = status_tx.send(ConnectionStatus::Connecting);
            let db_str = session_db_path.to_string_lossy().to_string();

            let backend = match SqliteStore::open(&db_str).await {
                Ok(b) => b,
                Err(err) => {
                    error!("failed to open WhatsApp session store: {err:#}");
                    let _ = status_tx.send(ConnectionStatus::Error {
                        message: format!("Error abriendo sesión WhatsApp: {err}"),
                    });
                    return;
                }
            };

            if *shutdown_rx.borrow() {
                let _ = status_tx.send(ConnectionStatus::Disconnected);
                return;
            }

            let qr_tx = Arc::clone(&status_tx);
            let conn_tx = Arc::clone(&status_tx);
            let conn_storage = storage.clone();
            let logout_tx = Arc::clone(&status_tx);
            let msg_storage = storage.clone();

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
                    async move {
                        info!("WhatsApp connected; syncing participating groups");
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
                    async move {
                        warn!("WhatsApp session logged out");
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

                        let group_name = store
                            .resolve_group_name(&chat_jid)
                            .ok()
                            .flatten()
                            .unwrap_or_else(|| chat_jid.clone());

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

                        let record = StoredMessage {
                            id: ctx.info.id.to_string(),
                            group_jid: chat_jid,
                            group_name,
                            sender,
                            text,
                            is_poll,
                            poll_options,
                            timestamp: Utc::now(),
                        };

                        if let Err(err) = store.store_message(&record) {
                            warn!("failed to persist incoming group message: {err:#}");
                        }
                    }
                })
                .build()
                .await;

            if *shutdown_rx.borrow() {
                let _ = status_tx.send(ConnectionStatus::Disconnected);
                return;
            }

            match bot_res {
                Ok(bot) => {
                    let client = bot.client();
                    *client_slot.lock().await = Some(client.clone());

                    let mut wait_shutdown = shutdown_rx.clone();
                    let shutdown_client = client.clone();
                    let shutdown_monitor = tokio::spawn(async move {
                        while !*wait_shutdown.borrow() {
                            if wait_shutdown.changed().await.is_err() {
                                break;
                            }
                        }
                        info!("WhatsApp bridge received shutdown signal; stopping client");
                        let _ = shutdown_client.shutdown().await;
                    });

                    let reason = bot.run().await;
                    shutdown_monitor.abort();
                    *client_slot.lock().await = None;
                    info!("WhatsApp bot exited: {reason:?}");
                    let _ = status_tx.send(ConnectionStatus::Disconnected);
                }
                Err(err) => {
                    error!("failed to build WhatsApp bot: {err:#}");
                    let _ = status_tx.send(ConnectionStatus::Error {
                        message: format!("No se pudo iniciar cliente WhatsApp: {err}"),
                    });
                }
            }
        })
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
}
