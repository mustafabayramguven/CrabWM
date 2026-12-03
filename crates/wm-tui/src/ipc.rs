//! Non-blocking IPC client wrapper around [`wm_ipc::IpcClient`] with clean offline TOML fallback.

use std::path::{Path, PathBuf};
use std::time::Duration;

use tracing::{debug, warn};
use wm_ipc::{
    AppearanceConfig, IpcClient, IpcRequest, IpcResponse, LayoutKind, ServerMessage, StateSnapshot,
    TransportError, WmConfig, WorkspaceConfig, WorkspaceMode,
};

/// Maximum number of queued IPC frames drained in a single event-loop tick.
const MAX_MESSAGES_PER_TICK: usize = 64;

/// Handshake read timeout used while fetching initial state and subscribing.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_millis(500);

/// Current IPC connection status displayed in the TUI header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionMode {
    Connected,
    Offline,
}

impl ConnectionMode {
    pub fn badge_label(self) -> &'static str {
        match self {
            Self::Connected => "CONNECTED",
            Self::Offline => "OFFLINE (TOML)",
        }
    }
}

/// Result of an initial connection or reconnect attempt.
#[derive(Debug, Clone)]
pub struct InitialSync {
    pub config: WmConfig,
    pub snapshot: Option<StateSnapshot>,
    pub mode: ConnectionMode,
    pub status_note: String,
}

/// Transport abstraction so [`crate::app::App`] can run against live Unix sockets
/// in production and deterministic mocks in unit tests.
pub trait IpcBridge {
    fn is_connected(&self) -> bool;
    fn socket_path(&self) -> &Path;
    fn connect(&mut self) -> Result<InitialSync, String>;
    fn send_request(&mut self, request: IpcRequest) -> Result<u64, String>;
    fn poll_messages(&mut self) -> Result<Vec<ServerMessage>, String>;
}

/// Non-blocking IPC client wrapper with automatic disconnect detection and offline fallback.
pub struct TuiIpcClient {
    socket_path: PathBuf,
    client: Option<IpcClient>,
}

impl TuiIpcClient {
    /// Creates an initially disconnected client bound to `socket_path`.
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            client: None,
        }
    }

    /// Creates a client targeting `wm_ipc::socket_path()`, attempting a live handshake and
    /// falling back to reading `config_path` from disk if `wm-core` is unavailable.
    pub fn connect_or_offline(socket_path: PathBuf, config_path: &Path) -> (Self, InitialSync) {
        let mut wrapper = Self::new(socket_path);
        match wrapper.connect() {
            Ok(sync) => (wrapper, sync),
            Err(connect_err) => {
                debug!(error = %connect_err, "wm-core IPC unavailable; entering offline TOML mode");
                let sync = load_offline_fallback(config_path, &connect_err);
                (wrapper, sync)
            }
        }
    }

    /// Sends a live `PatchAppearance` update to `wm-core`.
    #[allow(dead_code)]
    pub fn patch_appearance(&mut self, appearance: AppearanceConfig) -> Result<u64, String> {
        self.send_request(IpcRequest::PatchAppearance(appearance))
    }

    /// Sends a live `PatchWorkspaceConfig` update to `wm-core`.
    #[allow(dead_code)]
    pub fn patch_workspace_config(&mut self, workspaces: WorkspaceConfig) -> Result<u64, String> {
        self.send_request(IpcRequest::PatchWorkspaceConfig(workspaces))
    }

    /// Sends a live `SetWorkspaceLayout` update for a specific workspace.
    #[allow(dead_code)]
    pub fn set_workspace_layout(
        &mut self,
        workspace: u32,
        layout: LayoutKind,
    ) -> Result<u64, String> {
        self.send_request(IpcRequest::SetWorkspaceLayout { workspace, layout })
    }

    /// Sends a live `SetWorkspaceMode` update (`PerMonitor` <-> `Shared`).
    #[allow(dead_code)]
    pub fn set_workspace_mode(&mut self, mode: WorkspaceMode) -> Result<u64, String> {
        self.send_request(IpcRequest::SetWorkspaceMode { mode })
    }

    /// Requests that `wm-core` persist its in-memory config to disk.
    #[allow(dead_code)]
    pub fn save_config(&mut self) -> Result<u64, String> {
        self.send_request(IpcRequest::SaveConfig)
    }

    /// Requests that `wm-core` reload config from `~/.config/wm/config.toml`.
    #[allow(dead_code)]
    pub fn reload_config(&mut self) -> Result<u64, String> {
        self.send_request(IpcRequest::ReloadConfig)
    }

    /// Performs synchronous handshake: connect -> `GetSnapshot` (or `GetConfig`) -> `Subscribe`
    /// -> switch socket into non-blocking mode for event-loop polling.
    fn perform_handshake(&self) -> Result<(IpcClient, WmConfig, Option<StateSnapshot>), String> {
        let mut client = IpcClient::connect(&self.socket_path).map_err(|err| {
            format!(
                "cannot connect to {}: {err}",
                self.socket_path.display()
            )
        })?;

        client
            .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
            .map_err(|err| format!("failed to configure IPC handshake timeout: {err}"))?;

        let (config, snapshot) = match client.request(IpcRequest::GetSnapshot) {
            Ok(IpcResponse::Snapshot(snap)) => {
                let cfg = snap.config.clone();
                (cfg, Some(snap))
            }
            Ok(IpcResponse::Config(cfg)) => (cfg, None),
            Ok(other) => {
                debug!(?other, "GetSnapshot returned non-snapshot response; falling back to GetConfig");
                match client.request(IpcRequest::GetConfig) {
                    Ok(IpcResponse::Config(cfg)) => (cfg, None),
                    Ok(IpcResponse::Error { message }) => {
                        return Err(format!("IPC GetConfig error: {message}"));
                    }
                    Ok(unexpected) => {
                        return Err(format!("unexpected IPC handshake response: {unexpected:?}"));
                    }
                    Err(err) => return Err(format!("IPC GetConfig failed: {err}")),
                }
            }
            Err(err) => return Err(format!("IPC GetSnapshot failed: {err}")),
        };

        match client.request(IpcRequest::Subscribe) {
            Ok(IpcResponse::Subscribed) | Ok(IpcResponse::Ok) => {}
            Ok(IpcResponse::Error { message }) => {
                return Err(format!("IPC Subscribe rejected: {message}"));
            }
            Ok(other) => {
                warn!(?other, "unexpected response to Subscribe; continuing");
            }
            Err(err) => return Err(format!("IPC Subscribe failed: {err}")),
        }

        client
            .set_read_timeout(None)
            .map_err(|err| format!("failed to clear IPC read timeout: {err}"))?;
        client
            .set_nonblocking(true)
            .map_err(|err| format!("failed to switch IPC socket to non-blocking mode: {err}"))?;

        Ok((client, config, snapshot))
    }
}

impl IpcBridge for TuiIpcClient {
    fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    fn connect(&mut self) -> Result<InitialSync, String> {
        let (client, config, snapshot) = self.perform_handshake()?;
        self.client = Some(client);

        let monitor_count = snapshot.as_ref().map_or(0, |s| s.monitors.len());
        let window_count = snapshot.as_ref().map_or(0, |s| s.windows.len());
        let status_note = if snapshot.is_some() {
            format!(
                "Connected to CrabWM IPC ({monitor_count} monitor{}, {window_count} window{})",
                if monitor_count == 1 { "" } else { "s" },
                if window_count == 1 { "" } else { "s" },
            )
        } else {
            format!("Connected to CrabWM IPC ({})", self.socket_path.display())
        };

        Ok(InitialSync {
            config,
            snapshot,
            mode: ConnectionMode::Connected,
            status_note,
        })
    }

    fn send_request(&mut self, request: IpcRequest) -> Result<u64, String> {
        let Some(client) = self.client.as_mut() else {
            return Err("not connected to CrabWM IPC".to_string());
        };

        match client.send_request(request) {
            Ok(id) => Ok(id),
            Err(TransportError::Io(err)) if err.kind() == std::io::ErrorKind::WouldBlock => {
                Err("IPC socket write buffer temporarily full".to_string())
            }
            Err(err) => {
                warn!(error = %err, "IPC send failed; dropping connection");
                self.client = None;
                Err(format!("IPC send failed (disconnected): {err}"))
            }
        }
    }

    fn poll_messages(&mut self) -> Result<Vec<ServerMessage>, String> {
        let Some(client) = self.client.as_mut() else {
            return Ok(Vec::new());
        };

        let mut messages = Vec::new();
        for _ in 0..MAX_MESSAGES_PER_TICK {
            match client.try_read_message() {
                Ok(Some(msg)) => messages.push(msg),
                Ok(None) => break,
                Err(TransportError::Json(err)) => {
                    warn!(error = %err, "ignoring malformed JSON frame from IPC server");
                    continue;
                }
                Err(TransportError::Disconnected) => {
                    warn!("IPC server closed connection");
                    self.client = None;
                    if messages.is_empty() {
                        return Err(
                            "IPC connection closed by wm-core — switched to OFFLINE (TOML)"
                                .to_string(),
                        );
                    }
                    break;
                }
                Err(err) => {
                    warn!(error = %err, "IPC read error; dropping connection");
                    self.client = None;
                    if messages.is_empty() {
                        return Err(format!(
                            "IPC connection lost ({err}) — switched to OFFLINE (TOML)"
                        ));
                    }
                    break;
                }
            }
        }

        Ok(messages)
    }
}

/// Loads local TOML config cleanly when `wm-core` is not running.
pub fn load_offline_fallback(config_path: &Path, reason: &str) -> InitialSync {
    match WmConfig::load_or_default(config_path) {
        Ok(config) => {
            let status_note = if config_path.exists() {
                format!(
                    "Offline mode — loaded {} (press 'c' to reconnect)",
                    config_path.display()
                )
            } else {
                format!(
                    "Offline mode — using defaults (press 's' to save to {}, 'c' to reconnect)",
                    config_path.display()
                )
            };
            InitialSync {
                config,
                snapshot: None,
                mode: ConnectionMode::Offline,
                status_note,
            }
        }
        Err(err) => InitialSync {
            config: WmConfig::default(),
            snapshot: None,
            mode: ConnectionMode::Offline,
            status_note: format!(
                "Offline fallback to defaults (IPC: {reason}; TOML error: {err})"
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;
    use wm_ipc::{
        decode_line, encode_line, ClientMessage, CursorSource, IpcEvent, MonitorInfo, Rect,
        WorkspaceInfo,
    };

    fn unique_temp_path(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("crabwm-tui-test-{name}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn offline_fallback_loads_defaults_when_socket_and_toml_absent() {
        let sock = unique_temp_path("missing.sock");
        let cfg_path = unique_temp_path("missing-config.toml");

        let (client, sync) = TuiIpcClient::connect_or_offline(sock, &cfg_path);
        assert!(!client.is_connected());
        assert_eq!(sync.mode, ConnectionMode::Offline);
        assert!(sync.snapshot.is_none());
        assert_eq!(sync.config, WmConfig::default());
    }

    #[test]
    fn live_handshake_subscribe_and_nonblocking_event_poll() {
        let sock = unique_temp_path("live.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).expect("bind test unix socket");

        let server_thread = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept client");
            let mut writer = stream.try_clone().expect("clone stream");
            let mut reader = BufReader::new(stream);

            let mut read_req = || -> ClientMessage {
                let mut line = String::new();
                reader.read_line(&mut line).expect("read request");
                decode_line(&line).expect("decode client message")
            };

            // 1. Expect GetSnapshot
            let req1 = read_req();
            assert_eq!(req1.request, IpcRequest::GetSnapshot);
            let mut cfg = WmConfig::default();
            cfg.appearance.border_width = 4;
            let snapshot = StateSnapshot {
                monitors: vec![MonitorInfo {
                    id: 1,
                    name: "DP-1".into(),
                    geometry: Rect::new(0, 0, 2560, 1440),
                    scale: 1.0,
                    active_workspace: 1,
                    focused: true,
                }],
                workspaces: vec![WorkspaceInfo {
                    id: 1,
                    name: "1".into(),
                    monitor: "DP-1".into(),
                    layout: LayoutKind::Dwindle,
                    active: true,
                    window_count: 2,
                    scroll_offset: 0.0,
                }],
                windows: Vec::new(),
                focused_window: Some(42),
                active_submap: String::new(),
                active_cursor_source: CursorSource::Pointer,
                scratchpad_visible: false,
                config: cfg.clone(),
            };
            let resp1 = ServerMessage::Response {
                id: req1.id,
                response: IpcResponse::Snapshot(snapshot),
            };
            writer
                .write_all(encode_line(&resp1).unwrap().as_bytes())
                .unwrap();
            writer.flush().unwrap();

            // 2. Expect Subscribe
            let req2 = read_req();
            assert_eq!(req2.request, IpcRequest::Subscribe);
            let resp2 = ServerMessage::Response {
                id: req2.id,
                response: IpcResponse::Subscribed,
            };
            writer
                .write_all(encode_line(&resp2).unwrap().as_bytes())
                .unwrap();
            writer.flush().unwrap();

            // 3. Push an asynchronous event
            let pushed = ServerMessage::Event {
                event: IpcEvent::FocusChanged {
                    window_id: Some(99),
                },
            };
            writer
                .write_all(encode_line(&pushed).unwrap().as_bytes())
                .unwrap();
            writer.flush().unwrap();

            // 4. Expect PatchAppearance from client
            let req3 = read_req();
            assert!(matches!(req3.request, IpcRequest::PatchAppearance(_)));
            let resp3 = ServerMessage::Response {
                id: req3.id,
                response: IpcResponse::Ok,
            };
            writer
                .write_all(encode_line(&resp3).unwrap().as_bytes())
                .unwrap();
            writer.flush().unwrap();
        });

        let cfg_path = unique_temp_path("unused.toml");
        let (mut client, sync) = TuiIpcClient::connect_or_offline(sock.clone(), &cfg_path);
        assert!(client.is_connected());
        assert_eq!(sync.mode, ConnectionMode::Connected);
        assert_eq!(sync.config.appearance.border_width, 4);
        assert!(sync.snapshot.is_some());

        // Give server a moment to push FocusChanged, then poll non-blockingly.
        let mut received_focus = false;
        for _ in 0..20 {
            let msgs = client.poll_messages().expect("poll messages");
            for msg in msgs {
                if matches!(
                    msg,
                    ServerMessage::Event {
                        event: IpcEvent::FocusChanged {
                            window_id: Some(99)
                        }
                    }
                ) {
                    received_focus = true;
                }
            }
            if received_focus {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(received_focus, "should receive pushed FocusChanged event");

        // Send live appearance patch
        client
            .patch_appearance(AppearanceConfig {
                border_width: 5,
                ..AppearanceConfig::default()
            })
            .expect("send PatchAppearance");

        server_thread.join().expect("server thread finish");
        let _ = std::fs::remove_file(&sock);
    }
}
