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
}

impl WhatsAppBridge {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(ConnectionStatus::Disconnected);
        Self {
            status_tx: Arc::new(tx),
            status_rx: rx,
        }
    }

    pub fn status(&self) -> ConnectionStatus {
        self.status_rx.borrow().clone()
    }

    pub fn subscribe_status(&self) -> watch::Receiver<ConnectionStatus> {
        self.status_rx.clone()
    }

    /// Starts the background `whatsapp-rust` bot loop using a persistent SQLite session file.
    pub fn spawn(&self, session_db_path: PathBuf, storage: Storage) {
        let status_tx = Arc::clone(&self.status_tx);

        tokio::spawn(async move {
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

            match bot_res {
                Ok(bot) => {
                    let reason = bot.run().await;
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
        });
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

fn extract_message_payload(
    msg: &whatsapp_rust::waproto::whatsapp::Message,
) -> (String, bool, Vec<String>) {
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

    #[test]
    fn renders_valid_svg_qr_code() -> Result<()> {
        let svg = render_qr_svg("2@sample-whatsapp-qr-payload")?;
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
        Ok(())
    }
}
