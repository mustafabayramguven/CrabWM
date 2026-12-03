//! Frozen newline-delimited JSON IPC request, response, and server event schema.

use serde::{Deserialize, Serialize};

use crate::config::{
    AppearanceConfig, InputConfig, KeyAction, KeybindConfig, WindowRule, WmConfig, WorkspaceConfig,
};
use crate::types::{CursorSource, LayoutKind, StateSnapshot, WindowInfo, WorkspaceMode};

/// Client-to-compositor framed message envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClientMessage {
    /// Optional correlation ID echoed back in [`ServerMessage::Response`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
    pub request: IpcRequest,
}

impl ClientMessage {
    pub fn new(request: IpcRequest) -> Self {
        Self { id: None, request }
    }

    pub fn with_id(id: u64, request: IpcRequest) -> Self {
        Self {
            id: Some(id),
            request,
        }
    }
}

/// Compositor-to-client framed message envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ServerMessage {
    Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<u64>,
        response: IpcResponse,
    },
    Event {
        event: IpcEvent,
    },
}

/// Requests accepted by `wm-core`'s IPC server over `$XDG_RUNTIME_DIR/wm.sock`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "payload", rename_all = "snake_case")]
pub enum IpcRequest {
    Ping,
    GetSnapshot,
    GetConfig,
    /// Replace full configuration in memory, optionally persisting to `~/.config/wm/config.toml`.
    UpdateConfig {
        config: WmConfig,
        persist: bool,
    },
    PatchAppearance(AppearanceConfig),
    PatchWorkspaceConfig(WorkspaceConfig),
    PatchInputConfig(InputConfig),
    SetKeybinds(Vec<KeybindConfig>),
    SetWindowRules(Vec<WindowRule>),
    ReloadConfig,
    SaveConfig,
    FocusWindow {
        id: u64,
    },
    CloseWindow {
        id: u64,
    },
    SwitchWorkspace {
        workspace: u32,
    },
    SetWorkspaceLayout {
        workspace: u32,
        layout: LayoutKind,
    },
    SetWorkspaceMode {
        mode: WorkspaceMode,
    },
    ToggleScratchpad,
    DispatchAction(KeyAction),
    TriggerOsd(OsdEvent),
    /// Promote this socket connection to receive pushed [`IpcEvent`] frames.
    Subscribe,
}

/// Synchronous responses returned for an [`IpcRequest`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", content = "data", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok,
    Pong,
    Snapshot(StateSnapshot),
    Config(WmConfig),
    Subscribed,
    Error { message: String },
}

/// On-screen display and switcher events consumed by `wm-ui`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "osd", rename_all = "snake_case")]
pub enum OsdEvent {
    LayoutChanged {
        workspace: u32,
        layout: LayoutKind,
    },
    WorkspaceChanged {
        workspace: u32,
        monitor: String,
    },
    SubmapChanged {
        submap: String,
    },
    CursorSourceChanged {
        source: CursorSource,
        theme: String,
        size: u32,
    },
    VolumeChanged {
        percent: u8,
        muted: bool,
    },
    BrightnessChanged {
        percent: u8,
    },
    CustomMessage {
        icon: String,
        label: String,
        value: Option<f32>,
    },
    AltTabState {
        visible: bool,
        selected_index: usize,
        windows: Vec<WindowInfo>,
    },
}

/// Asynchronous broadcast events pushed to subscribed IPC clients (`wm-ui`, `wm-tui`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum IpcEvent {
    Osd(OsdEvent),
    StateChanged(StateSnapshot),
    ConfigReloaded(WmConfig),
    FocusChanged { window_id: Option<u64> },
}
