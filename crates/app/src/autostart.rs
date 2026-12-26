use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use auto_launch::{
    AutoLaunch, AutoLaunchBuilder, LinuxLaunchMode, MacOSLaunchMode, WindowsEnableMode,
};
use serde::Serialize;
use tracing::warn;

const APP_AUTOSTART_NAME: &str = "rust-whatsapp-digest";
const DEFAULT_PORT: u16 = 3742;

/// Status returned by the autostart endpoints and UI.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Abstraction over OS login-autostart management so HTTP handlers stay testable without touching the host OS.
pub trait AutostartManager: Send + Sync {
    fn status(&self) -> Result<AutostartStatus>;
    fn set_enabled(&self, enabled: bool) -> Result<AutostartStatus>;
}

/// Builds the CLI arguments passed when the OS launches the desktop binary on login.
pub fn build_autostart_args(port: u16, data_dir: Option<&Path>) -> Vec<String> {
    let mut args = vec!["--no-browser".to_string()];
    if port != DEFAULT_PORT {
        args.push("--port".to_string());
        args.push(port.to_string());
    }
    if let Some(dir) = data_dir {
        let abs_dir = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        args.push("--data-dir".to_string());
        args.push(abs_dir.to_string_lossy().to_string());
    }
    args
}

type ExeResolver = Box<dyn Fn() -> Result<PathBuf> + Send + Sync>;

/// Native OS autostart manager backed by `auto-launch` (XDG Autostart, macOS LaunchAgent, Windows Registry).
pub struct OsAutostartManager {
    server_mode: bool,
    args: Vec<String>,
    exe_resolver: Option<ExeResolver>,
}

impl OsAutostartManager {
    pub fn new(server_mode: bool, port: u16, data_dir: Option<PathBuf>) -> Self {
        let args = build_autostart_args(port, data_dir.as_deref());
        Self {
            server_mode,
            args,
            exe_resolver: None,
        }
    }

    #[cfg(test)]
    pub fn with_exe_resolver<F>(
        server_mode: bool,
        port: u16,
        data_dir: Option<PathBuf>,
        resolver: F,
    ) -> Self
    where
        F: Fn() -> Result<PathBuf> + Send + Sync + 'static,
    {
        let args = build_autostart_args(port, data_dir.as_deref());
        Self {
            server_mode,
            args,
            exe_resolver: Some(Box::new(resolver)),
        }
    }

    fn build_launcher(&self) -> Result<AutoLaunch> {
        let exe_path = if let Some(ref resolver) = self.exe_resolver {
            resolver()?
        } else {
            std::env::current_exe().context("No se pudo localizar la ruta del ejecutable actual")?
        };
        let exe_str = exe_path.to_string_lossy().to_string();

        AutoLaunchBuilder::new()
            .set_app_name(APP_AUTOSTART_NAME)
            .set_app_path(&exe_str)
            .set_linux_launch_mode(LinuxLaunchMode::XdgAutostart)
            .set_macos_launch_mode(MacOSLaunchMode::LaunchAgent)
            .set_windows_enable_mode(WindowsEnableMode::CurrentUser)
            .set_args(&self.args)
            .build()
            .map_err(|err| anyhow!("Error configurando inicio automático del sistema: {err}"))
    }
}

impl AutostartManager for OsAutostartManager {
    fn status(&self) -> Result<AutostartStatus> {
        if self.server_mode {
            return Ok(AutostartStatus {
                supported: false,
                enabled: false,
                detail: Some(
                    "El inicio automático de escritorio está desactivado en modo --server."
                        .to_string(),
                ),
            });
        }

        let launcher = match self.build_launcher() {
            Ok(l) => l,
            Err(err) => {
                return Ok(AutostartStatus {
                    supported: false,
                    enabled: false,
                    detail: Some(err.to_string()),
                });
            }
        };

        let enabled = match launcher.is_enabled() {
            Ok(state) => state,
            Err(err) => {
                return Ok(AutostartStatus {
                    supported: false,
                    enabled: false,
                    detail: Some(format!(
                        "No se pudo consultar el estado de inicio automático: {err}"
                    )),
                });
            }
        };

        Ok(AutostartStatus {
            supported: true,
            enabled,
            detail: None,
        })
    }

    fn set_enabled(&self, enabled: bool) -> Result<AutostartStatus> {
        if self.server_mode {
            return Err(anyhow!(
                "El inicio automático de escritorio no está disponible en modo --server."
            ));
        }

        let launcher = self.build_launcher()?;
        if enabled {
            launcher
                .enable()
                .map_err(|err| anyhow!("No se pudo activar el inicio automático: {err}"))?;
        } else {
            launcher
                .disable()
                .map_err(|err| anyhow!("No se pudo desactivar el inicio automático: {err}"))?;
        }

        let current = match launcher.is_enabled() {
            Ok(state) => state,
            Err(err) => {
                warn!("Could not verify autostart status after update: {err}");
                enabled
            }
        };
        Ok(AutostartStatus {
            supported: true,
            enabled: current,
            detail: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_autostart_args_defaults_to_silent_background_flag() {
        assert_eq!(
            build_autostart_args(DEFAULT_PORT, None),
            vec!["--no-browser".to_string()]
        );
    }

    #[test]
    fn build_autostart_args_preserves_custom_port_and_data_dir() {
        let custom_dir = PathBuf::from("/var/lib/rwd-data");
        assert_eq!(
            build_autostart_args(4000, Some(&custom_dir)),
            vec![
                "--no-browser".to_string(),
                "--port".to_string(),
                "4000".to_string(),
                "--data-dir".to_string(),
                "/var/lib/rwd-data".to_string(),
            ]
        );
    }

    #[test]
    fn build_autostart_args_converts_relative_data_dir_to_absolute() {
        let rel_dir = PathBuf::from("relative-rwd-data");
        let args = build_autostart_args(DEFAULT_PORT, Some(&rel_dir));
        assert_eq!(args[0], "--no-browser");
        assert_eq!(args[1], "--data-dir");
        assert!(Path::new(&args[2]).is_absolute(), "got {}", args[2]);
        assert!(args[2].ends_with("relative-rwd-data"));
    }

    #[test]
    fn server_mode_reports_autostart_unsupported_and_rejects_toggle() {
        let mgr = OsAutostartManager::new(true, DEFAULT_PORT, None);
        let status = mgr.status().expect("status should succeed in server mode");
        assert!(!status.supported);
        assert!(!status.enabled);
        assert!(status.detail.is_some());
        assert!(mgr.set_enabled(true).is_err());
    }

    #[test]
    fn os_autostart_manager_status_handles_launcher_failure_gracefully() {
        let mgr = OsAutostartManager::with_exe_resolver(false, DEFAULT_PORT, None, || {
            Err(anyhow!("No se pudo localizar el binario"))
        });
        let status = mgr.status().expect("status must return Ok");
        assert!(!status.supported);
        assert!(!status.enabled);
        assert!(
            status
                .detail
                .unwrap()
                .contains("No se pudo localizar el binario")
        );
    }
}
