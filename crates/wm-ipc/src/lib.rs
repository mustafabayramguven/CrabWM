//! Frozen IPC protocol, state snapshot types, TOML configuration schema,
//! Unix Domain Socket framing, and `notify`-based config hot-reload watcher
//! shared across `wm-core`, `wm-tui`, and `wm-ui`.

pub mod config;
pub mod protocol;
pub mod transport;
pub mod types;
pub mod watcher;

pub use config::{
    AppearanceConfig, Direction, InputConfig, KeyAction, KeybindConfig, MatchMode, ModifierKey,
    WindowRule, WmConfig, WorkspaceConfig,
};
pub use protocol::{ClientMessage, IpcEvent, IpcRequest, IpcResponse, OsdEvent, ServerMessage};
pub use transport::{decode_line, encode_line, socket_path, IpcClient, TransportError};
pub use types::{
    CursorSource, LayoutKind, MonitorInfo, Rect, StateSnapshot, WindowInfo, WorkspaceInfo,
    WorkspaceMode,
};
pub use watcher::ConfigWatcher;
