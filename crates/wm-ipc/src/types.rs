//! Core geometry, layout, workspace, window, monitor, and cursor snapshot types.

use serde::{Deserialize, Serialize};

use crate::config::WmConfig;

/// Logical pixel rectangle in compositor space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn is_empty(&self) -> bool {
        self.width <= 0 || self.height <= 0
    }
}

/// Dual workspace allocation model across monitors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceMode {
    /// Each monitor owns an independent workspace set.
    #[default]
    PerMonitor,
    /// Workspaces are globally shared and pulled onto whichever monitor selects them.
    Shared,
}

impl WorkspaceMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::PerMonitor => "per_monitor",
            Self::Shared => "shared",
        }
    }
}

/// Tiling layout algorithm active on a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutKind {
    /// Primary master pane on the left, stacked secondary panes on the right.
    #[default]
    MasterStack,
    /// Recursive binary space partitioning (dwindle / Fibonacci-style splits).
    Dwindle,
    /// Niri-style horizontal scrolling ribbon of columns.
    Scrolling,
}

impl LayoutKind {
    pub const ALL: [LayoutKind; 3] = [
        LayoutKind::MasterStack,
        LayoutKind::Dwindle,
        LayoutKind::Scrolling,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::MasterStack => Self::Dwindle,
            Self::Dwindle => Self::Scrolling,
            Self::Scrolling => Self::MasterStack,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            Self::MasterStack => "Master-Stack",
            Self::Dwindle => "Dwindle (BSP)",
            Self::Scrolling => "Scrolling",
        }
    }
}

/// Active pointing device class driving dynamic Xcursor theme selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorSource {
    #[default]
    Pointer,
    Tablet,
}

/// Serializable metadata snapshot of a managed XDG toplevel window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace: u32,
    pub monitor: String,
    pub geometry: Rect,
    pub floating: bool,
    pub fullscreen: bool,
    pub scratchpad: bool,
    pub focused: bool,
    pub opacity: f32,
}

/// Serializable metadata snapshot of a workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    pub id: u32,
    pub name: String,
    pub monitor: String,
    pub layout: LayoutKind,
    pub active: bool,
    pub window_count: usize,
    pub scroll_offset: f64,
}

/// Serializable metadata snapshot of a connected output/monitor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub id: u32,
    pub name: String,
    pub geometry: Rect,
    pub scale: f64,
    pub active_workspace: u32,
    pub focused: bool,
}

/// Complete point-in-time snapshot of compositor state sent over `wm-ipc`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub monitors: Vec<MonitorInfo>,
    pub workspaces: Vec<WorkspaceInfo>,
    pub windows: Vec<WindowInfo>,
    pub focused_window: Option<u64>,
    pub active_submap: String,
    pub active_cursor_source: CursorSource,
    pub scratchpad_visible: bool,
    pub config: WmConfig,
}
