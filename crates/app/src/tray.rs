use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::watch;
use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, TrayIcon, TrayIconBuilder, TrayIconEvent};
use whatsapp_digest_core::ConnectionStatus;

const TRAY_ICON_SIZE: u32 = 32;
const TRAY_POLL_INTERVAL: Duration = Duration::from_millis(75);

/// Formats the WhatsApp `ConnectionStatus` for the system tray status menu item.
pub fn format_connection_status_label(status: &ConnectionStatus) -> String {
    match status {
        ConnectionStatus::Disconnected => "Estado: Desconectado".to_string(),
        ConnectionStatus::Connecting => "Estado: Conectando con WhatsApp...".to_string(),
        ConnectionStatus::AwaitingQr { .. } => "Estado: Esperando escaneo QR".to_string(),
        ConnectionStatus::Connected { groups_count } => {
            format!("Estado: Conectado ({groups_count} grupos)")
        }
        ConnectionStatus::Error { .. } => "Estado: Error de conexión".to_string(),
    }
}

/// Generates a deterministic 32x32 RGBA badge icon (emerald background with white digest glyph).
pub fn generate_tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    let size = TRAY_ICON_SIZE;
    let mut rgba = vec![0u8; (size * size * 4) as usize];

    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            let dx = (x as f32) - 15.5;
            let dy = (y as f32) - 15.5;
            let dist_sq = dx * dx + dy * dy;

            // Outer circular emerald badge (radius ~14px)
            if dist_sq <= 14.0 * 14.0 {
                // Inner white "D"/digest bars glyph for crisp visibility on light & dark panels
                let in_inner_bar = (9..=22).contains(&x)
                    && ((9..=11).contains(&y)
                        || (15..=17).contains(&y)
                        || ((21..=23).contains(&y) && (9..=18).contains(&x)));

                if in_inner_bar {
                    rgba[idx..idx + 4].copy_from_slice(&[248, 250, 252, 255]);
                } else {
                    rgba[idx..idx + 4].copy_from_slice(&[16, 185, 129, 255]);
                }
            }
        }
    }

    (rgba, size, size)
}

struct TrayController {
    _tray_icon: TrayIcon,
    status_item: MenuItem,
    open_item_id: tray_icon::menu::MenuId,
    quit_item_id: tray_icon::menu::MenuId,
}

impl TrayController {
    fn try_new(initial_status: &ConnectionStatus) -> Result<Self> {
        let (rgba, width, height) = generate_tray_icon_rgba();
        let icon = Icon::from_rgba(rgba, width, height)
            .context("failed to build system tray RGBA icon")?;

        let status_item =
            MenuItem::new(format_connection_status_label(initial_status), false, None);
        let open_item = MenuItem::new("Abrir panel (Dashboard)", true, None);
        let quit_item = MenuItem::new("Salir", true, None);

        let open_item_id = open_item.id().clone();
        let quit_item_id = quit_item.id().clone();

        let menu = Menu::new();
        menu.append(&status_item)
            .context("failed to append status item to tray menu")?;
        menu.append(&PredefinedMenuItem::separator())
            .context("failed to append separator to tray menu")?;
        menu.append(&open_item)
            .context("failed to append Open Dashboard item to tray menu")?;
        menu.append(&quit_item)
            .context("failed to append Quit item to tray menu")?;

        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("Rust-WhatsApp-Digest")
            .with_icon(icon)
            .build()
            .context("failed to register OS system tray icon")?;

        Ok(Self {
            _tray_icon: tray_icon,
            status_item,
            open_item_id,
            quit_item_id,
        })
    }

    fn update_status(&self, status: &ConnectionStatus) {
        self.status_item
            .set_text(format_connection_status_label(status));
    }
}

/// Runs the desktop system tray loop on the calling thread until shutdown or tray Quit.
///
/// If the OS has no active tray host (e.g., headless Linux without D-Bus), logs a warning and
/// waits quietly on `shutdown_rx` so the HTTP dashboard and background scheduler stay alive.
pub fn run_tray_loop(
    dashboard_url: String,
    mut status_rx: watch::Receiver<ConnectionStatus>,
    mut shutdown_rx: watch::Receiver<bool>,
    shutdown_tx: watch::Sender<bool>,
) {
    let initial_status = status_rx.borrow().clone();
    let controller = match TrayController::try_new(&initial_status) {
        Ok(ctrl) => {
            info!("System tray icon initialized");
            Some(ctrl)
        }
        Err(err) => {
            warn!("System tray unavailable; continuing without tray icon: {err:#}");
            None
        }
    };

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        if let Some(ref ctrl) = controller {
            if status_rx.has_changed().unwrap_or(false) {
                let latest = status_rx.borrow_and_update().clone();
                ctrl.update_status(&latest);
            }

            while let Ok(event) = MenuEvent::receiver().try_recv() {
                if event.id == ctrl.open_item_id {
                    if let Err(err) = open::that(&dashboard_url) {
                        warn!("Failed to open dashboard from tray: {err:#}");
                    }
                } else if event.id == ctrl.quit_item_id {
                    info!("Quit selected from system tray; shutting down");
                    let _ = shutdown_tx.send(true);
                    return;
                }
            }

            while let Ok(event) = TrayIconEvent::receiver().try_recv() {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    ..
                } = event
                    && let Err(err) = open::that(&dashboard_url)
                {
                    warn!("Failed to open dashboard on tray click: {err:#}");
                }
            }
        } else if shutdown_rx.has_changed().unwrap_or(false) && *shutdown_rx.borrow_and_update() {
            break;
        }

        std::thread::sleep(TRAY_POLL_INTERVAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_icon_rgba_has_valid_dimensions_and_non_empty_pixels() {
        let (rgba, w, h) = generate_tray_icon_rgba();
        assert_eq!(w, 32);
        assert_eq!(h, 32);
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert!(rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 255));
        assert!(Icon::from_rgba(rgba, w, h).is_ok());
    }

    #[test]
    fn connection_status_labels_never_leak_raw_error_details() {
        assert_eq!(
            format_connection_status_label(&ConnectionStatus::Disconnected),
            "Estado: Desconectado"
        );
        assert_eq!(
            format_connection_status_label(&ConnectionStatus::Connecting),
            "Estado: Conectando con WhatsApp..."
        );
        assert_eq!(
            format_connection_status_label(&ConnectionStatus::AwaitingQr {
                qr_svg: "<svg>secret</svg>".to_string()
            }),
            "Estado: Esperando escaneo QR"
        );
        assert_eq!(
            format_connection_status_label(&ConnectionStatus::Connected { groups_count: 5 }),
            "Estado: Conectado (5 grupos)"
        );
        let err_label = format_connection_status_label(&ConnectionStatus::Error {
            message: "internal token 123".to_string(),
        });
        assert_eq!(err_label, "Estado: Error de conexión");
        assert!(!err_label.contains("123"));
    }
}
