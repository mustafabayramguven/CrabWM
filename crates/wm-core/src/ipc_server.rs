//! Interrupt-driven Unix Domain Socket IPC server registered directly in `calloop`.
//!
//! Zero polling: listens on `$XDG_RUNTIME_DIR/wm.sock` via non-blocking `UnixListener`
//! + per-client `Generic<UnixStream>` event sources in `calloop`, supporting both
//! synchronous request/response and long-lived `IpcEvent` subscriptions.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction};
use tracing::{debug, info, warn};
use wm_ipc::{
    decode_line, encode_line, socket_path, ClientMessage, IpcEvent, IpcRequest, IpcResponse,
    ServerMessage,
};

use crate::state::{CalloopData, WmState};

struct ClientConnection {
    stream: UnixStream,
    read_buf: String,
    subscribed: bool,
}

/// Manages active IPC clients and event broadcasting to subscribers.
#[derive(Clone, Default)]
pub struct IpcBroadcaster {
    clients: Arc<Mutex<HashMap<u64, Arc<Mutex<ClientConnection>>>>>,
}

impl IpcBroadcaster {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn broadcast(&self, events: &[IpcEvent]) {
        if events.is_empty() {
            return;
        }
        let encoded_lines: Vec<String> = events
            .iter()
            .filter_map(|event| {
                encode_line(&ServerMessage::Event {
                    event: event.clone(),
                })
                .ok()
            })
            .collect();

        if encoded_lines.is_empty() {
            return;
        }

        let mut dead_ids = Vec::new();
        let clients_snapshot: Vec<(u64, Arc<Mutex<ClientConnection>>)> = {
            let guard = self.clients.lock().unwrap();
            guard.iter().map(|(&id, c)| (id, Arc::clone(c))).collect()
        };

        for (id, conn_arc) in clients_snapshot {
            let mut conn = conn_arc.lock().unwrap();
            if !conn.subscribed {
                continue;
            }
            for line in &encoded_lines {
                if let Err(err) = conn.stream.write_all(line.as_bytes()) {
                    if err.kind() != io::ErrorKind::WouldBlock {
                        debug!(client_id = id, error = %err, "dropping disconnected IPC subscriber");
                        dead_ids.push(id);
                        break;
                    }
                }
            }
            let _ = conn.stream.flush();
        }

        if !dead_ids.is_empty() {
            let mut guard = self.clients.lock().unwrap();
            for id in dead_ids {
                guard.remove(&id);
            }
        }
    }
}

/// Owns the bound socket path for cleanup on compositor exit.
pub struct IpcServerGuard {
    path: PathBuf,
    pub broadcaster: IpcBroadcaster,
}

impl Drop for IpcServerGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Binds `$XDG_RUNTIME_DIR/wm.sock` and registers an interrupt-driven listener in `calloop`.
pub fn start_ipc_server(
    loop_handle: &LoopHandle<'static, CalloopData>,
) -> anyhow::Result<IpcServerGuard> {
    let path = socket_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if path.exists() {
        let _ = fs::remove_file(&path);
    }

    let listener = UnixListener::bind(&path)?;
    listener.set_nonblocking(true)?;
    info!(socket = %path.display(), "IPC server listening");

    let broadcaster = IpcBroadcaster::new();
    let clients_map = Arc::clone(&broadcaster.clients);
    let next_client_id = Arc::new(Mutex::new(1u64));
    let handle_clone = loop_handle.clone();

    loop_handle.insert_source(
        Generic::new(listener, Interest::READ, Mode::Level),
        move |_, listener, _data| {
            loop {
                match listener.accept() {
                    Ok((stream, _addr)) => {
                        if let Err(err) = stream.set_nonblocking(true) {
                            warn!(error = %err, "failed to set IPC client nonblocking");
                            continue;
                        }
                        let stream_for_source = match stream.try_clone() {
                            Ok(s) => s,
                            Err(err) => {
                                warn!(error = %err, "failed to clone IPC stream");
                                continue;
                            }
                        };

                        let client_id = {
                            let mut id = next_client_id.lock().unwrap();
                            let current = *id;
                            *id += 1;
                            current
                        };

                        let conn = Arc::new(Mutex::new(ClientConnection {
                            stream,
                            read_buf: String::new(),
                            subscribed: false,
                        }));
                        clients_map
                            .lock()
                            .unwrap()
                            .insert(client_id, Arc::clone(&conn));

                        let clients_ref = Arc::clone(&clients_map);
                        if let Err(err) = handle_clone.insert_source(
                            Generic::new(stream_for_source, Interest::READ, Mode::Level),
                            move |_, stream_wrapper, data| {
                                handle_client_readable(
                                    client_id,
                                    stream_wrapper.as_ref(),
                                    &conn,
                                    &clients_ref,
                                    &mut data.state,
                                )
                            },
                        ) {
                            warn!(error = %err, "failed to register IPC client source");
                            clients_map.lock().unwrap().remove(&client_id);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) => {
                        warn!(error = %err, "IPC accept error");
                        break;
                    }
                }
            }
            Ok(PostAction::Continue)
        },
    )?;

    Ok(IpcServerGuard { path, broadcaster })
}

fn handle_client_readable(
    client_id: u64,
    mut stream: &UnixStream,
    conn_arc: &Arc<Mutex<ClientConnection>>,
    clients_map: &Arc<Mutex<HashMap<u64, Arc<Mutex<ClientConnection>>>>>,
    state: &mut WmState,
) -> io::Result<PostAction> {
    let mut chunk = [0u8; 4096];
    let mut disconnected = false;

    loop {
        match stream.read(&mut chunk) {
            Ok(0) => {
                disconnected = true;
                break;
            }
            Ok(n) => {
                let text = String::from_utf8_lossy(&chunk[..n]);
                let mut conn = conn_arc.lock().unwrap();
                conn.read_buf.push_str(&text);
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
            Err(err) => {
                debug!(client_id, error = %err, "IPC client read error");
                disconnected = true;
                break;
            }
        }
    }

    // Drain all complete newline-delimited messages
    let lines: Vec<String> = {
        let mut conn = conn_arc.lock().unwrap();
        let mut complete = Vec::new();
        while let Some(idx) = conn.read_buf.find('\n') {
            let line = conn.read_buf[..idx].trim().to_string();
            conn.read_buf.drain(..=idx);
            if !line.is_empty() {
                complete.push(line);
            }
        }
        complete
    };

    for line in lines {
        let (msg_id, response, became_subscriber) = match decode_line::<ClientMessage>(&line) {
            Ok(msg) => {
                let is_sub = matches!(msg.request, IpcRequest::Subscribe);
                let resp = handle_ipc_request(state, msg.request);
                (msg.id, resp, is_sub)
            }
            Err(err) => (
                None,
                IpcResponse::Error {
                    message: format!("invalid IPC request: {err}"),
                },
                false,
            ),
        };

        let mut conn = conn_arc.lock().unwrap();
        if became_subscriber {
            conn.subscribed = true;
        }
        if let Ok(encoded) = encode_line(&ServerMessage::Response {
            id: msg_id,
            response,
        }) {
            if let Err(err) = conn.stream.write_all(encoded.as_bytes()) {
                if err.kind() != io::ErrorKind::WouldBlock {
                    disconnected = true;
                    break;
                }
            }
            let _ = conn.stream.flush();
        }
    }

    if disconnected {
        clients_map.lock().unwrap().remove(&client_id);
        return Ok(PostAction::Remove);
    }

    Ok(PostAction::Continue)
}

fn handle_ipc_request(state: &mut WmState, request: IpcRequest) -> IpcResponse {
    match request {
        IpcRequest::Ping => IpcResponse::Pong,
        IpcRequest::GetSnapshot => IpcResponse::Snapshot(state.snapshot()),
        IpcRequest::GetConfig => IpcResponse::Config(state.config.clone()),
        IpcRequest::UpdateConfig { config, persist } => {
            state.apply_config(config);
            if persist {
                if let Err(err) = state.config.save(&state.config_path) {
                    return IpcResponse::Error {
                        message: format!("config applied in memory, failed to persist: {err}"),
                    };
                }
            }
            IpcResponse::Ok
        }
        IpcRequest::PatchAppearance(appearance) => {
            let mut next = state.config.clone();
            next.appearance = appearance;
            state.apply_config(next);
            IpcResponse::Ok
        }
        IpcRequest::PatchWorkspaceConfig(workspaces) => {
            let mut next = state.config.clone();
            next.workspaces = workspaces;
            state.apply_config(next);
            IpcResponse::Ok
        }
        IpcRequest::PatchInputConfig(input) => {
            let mut next = state.config.clone();
            next.input = input;
            state.apply_config(next);
            IpcResponse::Ok
        }
        IpcRequest::SetKeybinds(keybinds) => {
            let mut next = state.config.clone();
            next.keybinds = keybinds;
            state.apply_config(next);
            IpcResponse::Ok
        }
        IpcRequest::SetWindowRules(rules) => {
            let mut next = state.config.clone();
            next.rules = rules;
            state.apply_config(next);
            IpcResponse::Ok
        }
        IpcRequest::ReloadConfig => match state.reload_config_from_disk() {
            Ok(()) => IpcResponse::Ok,
            Err(message) => IpcResponse::Error { message },
        },
        IpcRequest::SaveConfig => match state.config.save(&state.config_path) {
            Ok(()) => IpcResponse::Ok,
            Err(err) => IpcResponse::Error {
                message: err.to_string(),
            },
        },
        IpcRequest::FocusWindow { id } => {
            let was_alt_tab = state.alt_tab_active;
            if state.focus_window_across_workspaces(id) {
                if was_alt_tab {
                    state.alt_tab_active = false;
                    state.alt_tab_index = 0;
                    state.push_ipc_event(IpcEvent::Osd(wm_ipc::OsdEvent::AltTabState {
                        visible: false,
                        selected_index: 0,
                        windows: Vec::new(),
                    }));
                }
                IpcResponse::Ok
            } else {
                IpcResponse::Error {
                    message: format!("window {id} not found"),
                }
            }
        }
        IpcRequest::CloseWindow { id } => {
            if let Some(win) = state.find_window_by_id(id) {
                if let Some(toplevel) = win.window.toplevel() {
                    toplevel.send_close();
                }
                IpcResponse::Ok
            } else {
                IpcResponse::Error {
                    message: format!("window {id} not found"),
                }
            }
        }
        IpcRequest::SwitchWorkspace { workspace } => {
            state.dispatch_action(wm_ipc::KeyAction::SwitchWorkspace(workspace));
            IpcResponse::Ok
        }
        IpcRequest::SetWorkspaceLayout { workspace, layout } => {
            state.set_workspace_layout(workspace, layout);
            IpcResponse::Ok
        }
        IpcRequest::SetWorkspaceMode { mode } => {
            state.set_workspace_mode(mode);
            IpcResponse::Ok
        }
        IpcRequest::ToggleScratchpad => {
            state.dispatch_action(wm_ipc::KeyAction::ToggleScratchpad);
            IpcResponse::Ok
        }
        IpcRequest::DispatchAction(action) => {
            state.dispatch_action(action);
            IpcResponse::Ok
        }
        IpcRequest::TriggerOsd(osd) => {
            state.push_ipc_event(IpcEvent::Osd(osd));
            IpcResponse::Ok
        }
        IpcRequest::Subscribe => IpcResponse::Subscribed,
    }
}
