use std::time::Duration;

use anyhow::{Context, Result};
use tokio::sync::watch;
use tracing::{info, warn};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use whatsapp_digest_core::ConnectionStatus;

const TRAY_ICON_SIZE: u32 = 32;
#[cfg(any(target_os = "windows", target_os = "macos"))]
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

/// Initializes any OS-level application runtime needed before creating a tray icon.
#[cfg(target_os = "macos")]
fn init_os_tray_runtime() {
    if let Some(mtm) = objc2_foundation::MainThreadMarker::new() {
        let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();
    }
}

#[cfg(not(target_os = "macos"))]
fn init_os_tray_runtime() {}

/// Pumps pending native window/application events so tray clicks & menu actions fire on Windows and macOS.
#[cfg(target_os = "windows")]
fn pump_os_events() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage,
    };
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    unsafe {
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(target_os = "macos")]
fn pump_os_events() {
    use objc2_app_kit::{NSApplication, NSEventMask};
    use objc2_foundation::{MainThreadMarker, NSDate, NSDefaultRunLoopMode};
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    objc2::rc::autoreleasepool(|_| {
        let app = NSApplication::sharedApplication(mtm);
        let mode = unsafe { NSDefaultRunLoopMode };
        let until = NSDate::distantPast();
        while let Some(event) = app.nextEventMatchingMask_untilDate_inMode_dequeue(
            NSEventMask::Any,
            Some(&until),
            mode,
            true,
        ) {
            app.sendEvent(&event);
        }
    });
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
#[derive(Debug)]
enum TrayWakeSignal {
    Status(ConnectionStatus),
    Shutdown,
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn run_linux_tray_loop(
    ctrl: TrayController,
    dashboard_url: String,
    status_rx: watch::Receiver<ConnectionStatus>,
    shutdown_rx: watch::Receiver<bool>,
    shutdown_tx: watch::Sender<bool>,
) {
    let (wake_tx, wake_rx) = crossbeam_channel::unbounded::<TrayWakeSignal>();

    let status_wake_tx = wake_tx.clone();
    let mut status_rx_clone = status_rx.clone();
    let shutdown_wake_tx = wake_tx.clone();
    let mut shutdown_rx_clone = shutdown_rx.clone();

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            while status_rx_clone.changed().await.is_ok() {
                let status = status_rx_clone.borrow().clone();
                if status_wake_tx.send(TrayWakeSignal::Status(status)).is_err() {
                    break;
                }
            }
        });
        handle.spawn(async move {
            while shutdown_rx_clone.changed().await.is_ok() {
                if *shutdown_rx_clone.borrow() {
                    let _ = shutdown_wake_tx.send(TrayWakeSignal::Shutdown);
                    break;
                }
            }
        });
    } else {
        std::thread::spawn(move || {
            while status_rx_clone.has_changed().is_ok() {
                if status_rx_clone.has_changed().unwrap_or(false) {
                    let status = status_rx_clone.borrow_and_update().clone();
                    if status_wake_tx.send(TrayWakeSignal::Status(status)).is_err() {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        std::thread::spawn(move || {
            while shutdown_rx_clone.has_changed().is_ok() {
                if shutdown_rx_clone.has_changed().unwrap_or(false)
                    && *shutdown_rx_clone.borrow_and_update()
                {
                    let _ = shutdown_wake_tx.send(TrayWakeSignal::Shutdown);
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }

    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        crossbeam_channel::select! {
            recv(MenuEvent::receiver()) -> event => {
                if let Ok(event) = event {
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
            }
            recv(TrayIconEvent::receiver()) -> event => {
                if let Ok(TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }) = event
                    && let Err(err) = open::that(&dashboard_url)
                {
                    warn!("Failed to open dashboard on tray click: {err:#}");
                }
            }
            recv(wake_rx) -> wake => {
                match wake {
                    Ok(TrayWakeSignal::Status(status)) => {
                        ctrl.update_status(&status);
                    }
                    Ok(TrayWakeSignal::Shutdown) | Err(_) => {
                        break;
                    }
                }
            }
        }
    }
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
fn run_polled_tray_loop(
    ctrl: TrayController,
    dashboard_url: String,
    mut status_rx: watch::Receiver<ConnectionStatus>,
    mut shutdown_rx: watch::Receiver<bool>,
    shutdown_tx: watch::Sender<bool>,
) {
    loop {
        if *shutdown_rx.borrow() {
            break;
        }

        pump_os_events();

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
            #[cfg(not(target_os = "macos"))]
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
                && let Err(err) = open::that(&dashboard_url)
            {
                warn!("Failed to open dashboard on tray click: {err:#}");
            }
            #[cfg(target_os = "macos")]
            let _ = event;
        }

        if shutdown_rx.has_changed().unwrap_or(false) && *shutdown_rx.borrow_and_update() {
            break;
        }

        std::thread::sleep(TRAY_POLL_INTERVAL);
    }
}

/// Runs the desktop system tray loop on the calling thread until shutdown or tray Quit.
///
/// If the OS has no active tray host (e.g., headless Linux without D-Bus), logs a warning and
/// returns immediately so the application awaits graceful shutdown with zero CPU wakeups.
pub fn run_tray_loop(
    dashboard_url: String,
    status_rx: watch::Receiver<ConnectionStatus>,
    shutdown_rx: watch::Receiver<bool>,
    shutdown_tx: watch::Sender<bool>,
) {
    init_os_tray_runtime();
    let initial_status = status_rx.borrow().clone();
    let ctrl = match TrayController::try_new(&initial_status) {
        Ok(ctrl) => {
            info!("System tray icon initialized");
            ctrl
        }
        Err(err) => {
            warn!("System tray unavailable; continuing without tray icon: {err:#}");
            return;
        }
    };

    if *shutdown_rx.borrow() {
        return;
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    run_linux_tray_loop(ctrl, dashboard_url, status_rx, shutdown_rx, shutdown_tx);

    #[cfg(any(target_os = "windows", target_os = "macos"))]
    run_polled_tray_loop(ctrl, dashboard_url, status_rx, shutdown_rx, shutdown_tx);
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

    #[test]
    fn run_tray_loop_exits_promptly_when_shutdown_signaled() {
        let (_status_tx, status_rx) = watch::channel(ConnectionStatus::Disconnected);
        let (shutdown_tx, shutdown_rx) = watch::channel(true);
        run_tray_loop(
            "http://127.0.0.1:3742".to_string(),
            status_rx,
            shutdown_rx,
            shutdown_tx,
        );
    }

    #[test]
    fn run_tray_loop_returns_immediately_when_tray_unavailable_without_shutdown() {
        let (_status_tx, status_rx) = watch::channel(ConnectionStatus::Disconnected);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let initial_status = ConnectionStatus::Disconnected;
        if TrayController::try_new(&initial_status).is_err() {
            let start = std::time::Instant::now();
            run_tray_loop(
                "http://127.0.0.1:3742".to_string(),
                status_rx,
                shutdown_rx,
                shutdown_tx,
            );
            assert!(start.elapsed() < Duration::from_millis(100));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tray_wake_signal_bridges_status_and_shutdown_channels() {
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let (wake_tx, wake_rx) = crossbeam_channel::unbounded::<TrayWakeSignal>();
            let (status_tx, mut status_rx) = watch::channel(ConnectionStatus::Disconnected);
            let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

            let status_wake_tx = wake_tx.clone();
            tokio::spawn(async move {
                while status_rx.changed().await.is_ok() {
                    let s = status_rx.borrow().clone();
                    if status_wake_tx.send(TrayWakeSignal::Status(s)).is_err() {
                        break;
                    }
                }
            });

            let shutdown_wake_tx = wake_tx.clone();
            tokio::spawn(async move {
                while shutdown_rx.changed().await.is_ok() {
                    if *shutdown_rx.borrow() {
                        let _ = shutdown_wake_tx.send(TrayWakeSignal::Shutdown);
                        break;
                    }
                }
            });

            // Send status change
            status_tx.send(ConnectionStatus::Connecting).unwrap();
            let msg = wake_rx
                .recv_timeout(Duration::from_millis(200))
                .expect("receive status update");
            match msg {
                TrayWakeSignal::Status(ConnectionStatus::Connecting) => {}
                other => panic!("expected Connecting status, got {other:?}"),
            }

            // Send shutdown
            shutdown_tx.send(true).unwrap();
            let msg = wake_rx
                .recv_timeout(Duration::from_millis(200))
                .expect("receive shutdown signal");
            match msg {
                TrayWakeSignal::Shutdown => {}
                other => panic!("expected Shutdown, got {other:?}"),
            }
        }
    }
}
