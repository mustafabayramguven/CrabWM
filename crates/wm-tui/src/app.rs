//! Core application state, input dispatch, live IPC synchronization, and inline editing logic.

use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use tracing::trace;
use wm_ipc::{
    IpcEvent, IpcRequest, IpcResponse, KeyAction, KeybindConfig, LayoutKind, MatchMode,
    ModifierKey, OsdEvent, ServerMessage, StateSnapshot, WindowRule, WmConfig, WorkspaceInfo,
    WorkspaceMode,
};

use crate::cursors::discover_cursor_themes;
use crate::ipc::{ConnectionMode, InitialSync, IpcBridge, TuiIpcClient};

/// Top-level navigation tabs in `wm-tui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Appearance = 0,
    Workspaces = 1,
    Input = 2,
    WindowRules = 3,
}

impl Tab {
    pub const ALL: [Tab; 4] = [
        Tab::Appearance,
        Tab::Workspaces,
        Tab::Input,
        Tab::WindowRules,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Appearance => "1: Appearance",
            Self::Workspaces => "2: Workspaces & Layout",
            Self::Input => "3: Input & Cursors",
            Self::WindowRules => "4: Window Rules",
        }
    }

    pub fn from_index(index: usize) -> Self {
        match index % Self::ALL.len() {
            0 => Self::Appearance,
            1 => Self::Workspaces,
            2 => Self::Input,
            _ => Self::WindowRules,
        }
    }

    pub fn next(self) -> Self {
        Self::from_index(self.index() + 1)
    }

    pub fn prev(self) -> Self {
        Self::from_index((self.index() + Self::ALL.len() - 1) % Self::ALL.len())
    }
}

/// Interactive rows in the Appearance tab covering every field of [`wm_ipc::AppearanceConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppearanceField {
    BorderWidth = 0,
    ActiveBorderColor = 1,
    InactiveBorderColor = 2,
    BackgroundColor = 3,
    InnerGap = 4,
    OuterGap = 5,
    ActiveOpacity = 6,
    InactiveOpacity = 7,
    AnimationsEnabled = 8,
    AnimationDurationMs = 9,
}

impl AppearanceField {
    pub const ALL: [AppearanceField; 10] = [
        Self::BorderWidth,
        Self::ActiveBorderColor,
        Self::InactiveBorderColor,
        Self::BackgroundColor,
        Self::InnerGap,
        Self::OuterGap,
        Self::ActiveOpacity,
        Self::InactiveOpacity,
        Self::AnimationsEnabled,
        Self::AnimationDurationMs,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::COUNT]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::BorderWidth => "Border Width",
            Self::ActiveBorderColor => "Active Border Color",
            Self::InactiveBorderColor => "Inactive Border Color",
            Self::BackgroundColor => "Background Color",
            Self::InnerGap => "Inner Gap",
            Self::OuterGap => "Outer Gap",
            Self::ActiveOpacity => "Active Opacity",
            Self::InactiveOpacity => "Inactive Opacity",
            Self::AnimationsEnabled => "Animations Enabled",
            Self::AnimationDurationMs => "Animation Duration",
        }
    }

    pub fn toml_key(self) -> &'static str {
        match self {
            Self::BorderWidth => "appearance.border_width",
            Self::ActiveBorderColor => "appearance.active_border_color",
            Self::InactiveBorderColor => "appearance.inactive_border_color",
            Self::BackgroundColor => "appearance.background_color",
            Self::InnerGap => "appearance.inner_gap",
            Self::OuterGap => "appearance.outer_gap",
            Self::ActiveOpacity => "appearance.active_opacity",
            Self::InactiveOpacity => "appearance.inactive_opacity",
            Self::AnimationsEnabled => "appearance.animations_enabled",
            Self::AnimationDurationMs => "appearance.animation_duration_ms",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::BorderWidth => "Window border thickness in logical pixels (0..=24).",
            Self::ActiveBorderColor => {
                "Focused window border RGBA hex color (#RRGGBB or #RRGGBBAA)."
            }
            Self::InactiveBorderColor => {
                "Unfocused window border RGBA hex color (#RRGGBB or #RRGGBBAA)."
            }
            Self::BackgroundColor => "Compositor wallpaper fallback / backdrop RGBA hex color.",
            Self::InnerGap => "Spacing between adjacent tiled windows in pixels (0..=64).",
            Self::OuterGap => "Margin between tiled windows and monitor edges in pixels (0..=64).",
            Self::ActiveOpacity => "Opacity multiplier for focused windows (0.10..=1.00).",
            Self::InactiveOpacity => "Opacity multiplier for unfocused windows (0.10..=1.00).",
            Self::AnimationsEnabled => {
                "Enable smooth compositor geometry and workspace transitions."
            }
            Self::AnimationDurationMs => {
                "Transition animation duration in milliseconds (0..=2000, step 10ms)."
            }
        }
    }

    pub fn control_hint(self) -> &'static str {
        match self {
            Self::ActiveBorderColor | Self::InactiveBorderColor | Self::BackgroundColor => {
                "Enter: edit hex color (#RRGGBBAA)"
            }
            Self::AnimationsEnabled => "Space / Enter / ← / →: toggle",
            _ => "← / → or - / +: adjust value",
        }
    }

    pub fn is_color(self) -> bool {
        matches!(
            self,
            Self::ActiveBorderColor | Self::InactiveBorderColor | Self::BackgroundColor
        )
    }
}

/// Interactive rows in the Workspaces & Layout tab (4 global controls + workspaces 1..=9).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceRow {
    Mode,
    DefaultLayout,
    MasterRatio,
    ScrollColumnWidthRatio,
    Workspace(u32),
}

impl WorkspaceRow {
    pub const GLOBAL_COUNT: usize = 4;
    pub const WORKSPACE_COUNT: usize = 9;
    pub const TOTAL_COUNT: usize = Self::GLOBAL_COUNT + Self::WORKSPACE_COUNT;

    pub fn from_index(index: usize) -> Self {
        match index % Self::TOTAL_COUNT {
            0 => Self::Mode,
            1 => Self::DefaultLayout,
            2 => Self::MasterRatio,
            3 => Self::ScrollColumnWidthRatio,
            n => Self::Workspace((n - Self::GLOBAL_COUNT) as u32 + 1),
        }
    }
}

/// Active focus pane within the Input & Cursors tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputPane {
    Settings,
    Keybinds,
}

/// Interactive rows in the Input & Cursors settings pane covering every field of [`wm_ipc::InputConfig`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputField {
    CursorTheme = 0,
    CursorSize = 1,
    TabletCursorTheme = 2,
    TabletCursorSize = 3,
    XkbLayout = 4,
    XkbVariant = 5,
    XkbOptions = 6,
    RepeatRate = 7,
    RepeatDelay = 8,
}

impl InputField {
    pub const ALL: [InputField; 9] = [
        Self::CursorTheme,
        Self::CursorSize,
        Self::TabletCursorTheme,
        Self::TabletCursorSize,
        Self::XkbLayout,
        Self::XkbVariant,
        Self::XkbOptions,
        Self::RepeatRate,
        Self::RepeatDelay,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::COUNT]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::CursorTheme => "Pointer Cursor Theme",
            Self::CursorSize => "Pointer Cursor Size",
            Self::TabletCursorTheme => "Tablet Cursor Theme",
            Self::TabletCursorSize => "Tablet Cursor Size",
            Self::XkbLayout => "XKB Layout",
            Self::XkbVariant => "XKB Variant",
            Self::XkbOptions => "XKB Options",
            Self::RepeatRate => "Key Repeat Rate",
            Self::RepeatDelay => "Key Repeat Delay",
        }
    }

    pub fn is_text_editable(self) -> bool {
        matches!(
            self,
            Self::CursorTheme
                | Self::TabletCursorTheme
                | Self::XkbLayout
                | Self::XkbVariant
                | Self::XkbOptions
        )
    }
}

/// Active focus pane within the Window Rules tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RulesPane {
    List,
    Detail,
}

/// Editable fields in the Window Rule detail inspector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleField {
    Id = 0,
    Enabled = 1,
    MatchMode = 2,
    AppIdPattern = 3,
    TitlePattern = 4,
    Floating = 5,
    Workspace = 6,
    Opacity = 7,
    InitialSize = 8,
    Scratchpad = 9,
}

impl RuleField {
    pub const ALL: [RuleField; 10] = [
        Self::Id,
        Self::Enabled,
        Self::MatchMode,
        Self::AppIdPattern,
        Self::TitlePattern,
        Self::Floating,
        Self::Workspace,
        Self::Opacity,
        Self::InitialSize,
        Self::Scratchpad,
    ];

    pub const COUNT: usize = Self::ALL.len();

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::COUNT]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Id => "Rule ID",
            Self::Enabled => "Enabled",
            Self::MatchMode => "Match Mode",
            Self::AppIdPattern => "app_id Pattern",
            Self::TitlePattern => "Title Pattern",
            Self::Floating => "Floating",
            Self::Workspace => "Workspace",
            Self::Opacity => "Opacity",
            Self::InitialSize => "Initial Size",
            Self::Scratchpad => "Scratchpad",
        }
    }
}

/// Target field currently being edited inline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditTarget {
    AppearanceColor(AppearanceField),
    InputText(InputField),
    KeybindKey(usize),
    KeybindSubmap(usize),
    KeybindSpawnCmd(usize),
    RuleId(usize),
    RuleAppId(usize),
    RuleTitle(usize),
    RuleInitialSize(usize),
}

/// Inline text-editing state shared across Appearance, Input/Keybinds, and Window Rules tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditState {
    pub target: EditTarget,
    pub label: String,
    pub buffer: String,
    /// Character index (not byte index) within `buffer`.
    pub cursor: usize,
    pub max_len: usize,
    pub error: Option<String>,
}

impl EditState {
    pub fn new(target: EditTarget, label: impl Into<String>, initial: String, max_len: usize) -> Self {
        let cursor = initial.chars().count();
        Self {
            target,
            label: label.into(),
            buffer: initial,
            cursor,
            max_len,
            error: None,
        }
    }

    fn byte_index_at(&self, char_idx: usize) -> usize {
        self.buffer
            .char_indices()
            .nth(char_idx)
            .map(|(byte_idx, _)| byte_idx)
            .unwrap_or(self.buffer.len())
    }

    pub fn insert_char(&mut self, ch: char) {
        if self.buffer.chars().count() >= self.max_len {
            return;
        }
        let byte_idx = self.byte_index_at(self.cursor);
        self.buffer.insert(byte_idx, ch);
        self.cursor += 1;
        self.error = None;
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let start = self.byte_index_at(self.cursor - 1);
        let end = self.byte_index_at(self.cursor);
        self.buffer.replace_range(start..end, "");
        self.cursor -= 1;
        self.error = None;
    }

    pub fn delete(&mut self) {
        let char_len = self.buffer.chars().count();
        if self.cursor >= char_len {
            return;
        }
        let start = self.byte_index_at(self.cursor);
        let end = self.byte_index_at(self.cursor + 1);
        self.buffer.replace_range(start..end, "");
        self.error = None;
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        let char_len = self.buffer.chars().count();
        if self.cursor < char_len {
            self.cursor += 1;
        }
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.buffer.chars().count();
    }

    pub fn clear(&mut self) {
        self.buffer.clear();
        self.cursor = 0;
        self.error = None;
    }
}

/// Severity level for status toast messages in the footer bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// Timestamped status feedback shown in the bottom bar.
#[derive(Debug, Clone)]
pub struct StatusMessage {
    pub text: String,
    pub level: StatusLevel,
    pub timestamp: String,
    #[allow(dead_code)]
    pub created_at: Instant,
}

impl StatusMessage {
    pub fn new(level: StatusLevel, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            level,
            timestamp: format_utc_hms(SystemTime::now()),
            created_at: Instant::now(),
        }
    }
}

/// Formats a [`SystemTime`] as `HH:MM:SSZ` using only `std`.
pub fn format_utc_hms(now: SystemTime) -> String {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let day_secs = secs % 86_400;
    let h = day_secs / 3_600;
    let m = (day_secs % 3_600) / 60;
    let s = day_secs % 60;
    format!("{h:02}:{m:02}:{s:02}Z")
}

/// Validates and normalizes `#RRGGBB` / `#RRGGBBAA` (with optional leading `#`) into
/// canonical uppercase `#RRGGBBAA`.
pub fn normalize_and_validate_hex_color(input: &str) -> Result<String, String> {
    let trimmed = input.trim();
    let digits = trimmed.strip_prefix('#').unwrap_or(trimmed);

    if digits.len() != 6 && digits.len() != 8 {
        return Err(
            "Expected 6 or 8 hex digits (#RRGGBB or #RRGGBBAA), e.g. #89B4FAFF".to_string(),
        );
    }

    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Color must contain only hex digits 0-9 and A-F".to_string());
    }

    let upper = digits.to_ascii_uppercase();
    if upper.len() == 6 {
        Ok(format!("#{upper}FF"))
    } else {
        Ok(format!("#{upper}"))
    }
}

/// Parses an optional initial window size `"WxH"` (e.g. `"960x640"`); empty input clears to `None`.
pub fn parse_initial_size(input: &str) -> Result<Option<(u32, u32)>, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Some((w_str, h_str)) = trimmed.split_once(['x', 'X']) else {
        return Err("Expected WxH (e.g. 960x640) or empty to clear".to_string());
    };
    let w = w_str
        .trim()
        .parse::<u32>()
        .map_err(|_| "Width must be a positive integer (e.g. 960x640)".to_string())?;
    let h = h_str
        .trim()
        .parse::<u32>()
        .map_err(|_| "Height must be a positive integer (e.g. 960x640)".to_string())?;
    if w == 0 || h == 0 || w > 16384 || h > 16384 {
        return Err("Dimensions must be between 1 and 16384 pixels".to_string());
    }
    Ok(Some((w, h)))
}

/// Generates the next unused `rule-N` identifier for a newly created [`WindowRule`].
pub fn next_unique_rule_id(rules: &[WindowRule]) -> String {
    let mut n = 1usize;
    loop {
        let candidate = format!("rule-{n}");
        if !rules.iter().any(|r| r.id == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Formats a list of [`ModifierKey`]s for compact display (`Super+Shift`, `(none)`).
pub fn format_modifiers(mods: &[ModifierKey]) -> String {
    if mods.is_empty() {
        return "(none)".to_string();
    }
    mods.iter()
        .map(|m| match m {
            ModifierKey::Super => "Super",
            ModifierKey::Shift => "Shift",
            ModifierKey::Ctrl => "Ctrl",
            ModifierKey::Alt => "Alt",
        })
        .collect::<Vec<_>>()
        .join("+")
}

/// Cycles through common modifier combinations: `Super` -> `Super+Shift` -> `Alt` -> `None`.
pub fn cycle_modifier_combo(current: &[ModifierKey]) -> Vec<ModifierKey> {
    use ModifierKey::*;
    const COMBOS: [&[ModifierKey]; 4] = [&[Super], &[Super, Shift], &[Alt], &[]];
    let idx = COMBOS
        .iter()
        .position(|combo| *combo == current)
        .map(|i| (i + 1) % COMBOS.len())
        .unwrap_or(0);
    COMBOS[idx].to_vec()
}

/// Formats a [`KeyAction`] cleanly for display in the keybinds table.
pub fn format_key_action(action: &KeyAction) -> String {
    match action {
        KeyAction::Spawn(cmd) => format!("Spawn(\"{cmd}\")"),
        KeyAction::CloseFocused => "CloseFocused".to_string(),
        KeyAction::FocusNext => "FocusNext".to_string(),
        KeyAction::FocusPrev => "FocusPrev".to_string(),
        KeyAction::FocusDirection(dir) => format!("FocusDirection({dir:?})"),
        KeyAction::SwapMaster => "SwapMaster".to_string(),
        KeyAction::MoveDirection(dir) => format!("MoveDirection({dir:?})"),
        KeyAction::SwitchWorkspace(ws) => format!("SwitchWorkspace({ws})"),
        KeyAction::MoveToWorkspace(ws) => format!("MoveToWorkspace({ws})"),
        KeyAction::SetLayout(layout) => format!("SetLayout({})", layout.display_name()),
        KeyAction::CycleLayout => "CycleLayout".to_string(),
        KeyAction::ToggleFloating => "ToggleFloating".to_string(),
        KeyAction::ToggleFullscreen => "ToggleFullscreen".to_string(),
        KeyAction::ToggleScratchpad => "ToggleScratchpad".to_string(),
        KeyAction::MoveToScratchpad => "MoveToScratchpad".to_string(),
        KeyAction::ResizeDelta { dw, dh } => format!("ResizeDelta({dw:+}, {dh:+})"),
        KeyAction::ScrollViewport(dx) => format!("ScrollViewport({dx:+})"),
        KeyAction::EnterSubmap(name) => format!("EnterSubmap(\"{name}\")"),
        KeyAction::ExitSubmap => "ExitSubmap".to_string(),
        KeyAction::ToggleAltTab => "ToggleAltTab".to_string(),
        KeyAction::ReloadConfig => "ReloadConfig".to_string(),
        KeyAction::Quit => "Quit".to_string(),
    }
}

/// Cycles a [`KeyAction`] forward (`delta >= 0`) or backward (`delta < 0`) through common actions.
pub fn cycle_key_action(current: &KeyAction, delta: i32) -> KeyAction {
    let presets = [
        KeyAction::Spawn("foot".to_string()),
        KeyAction::CloseFocused,
        KeyAction::FocusNext,
        KeyAction::FocusPrev,
        KeyAction::SwapMaster,
        KeyAction::CycleLayout,
        KeyAction::ToggleFloating,
        KeyAction::ToggleFullscreen,
        KeyAction::ToggleScratchpad,
        KeyAction::MoveToScratchpad,
        KeyAction::ToggleAltTab,
        KeyAction::EnterSubmap("resize".to_string()),
        KeyAction::ExitSubmap,
        KeyAction::ReloadConfig,
        KeyAction::Quit,
    ];

    let cur_idx = presets
        .iter()
        .position(|p| std::mem::discriminant(p) == std::mem::discriminant(current));

    let next_idx = match cur_idx {
        Some(idx) if delta >= 0 => (idx + 1) % presets.len(),
        Some(idx) => (idx + presets.len() - 1) % presets.len(),
        None if delta >= 0 => 0,
        None => presets.len() - 1,
    };

    presets[next_idx].clone()
}

/// Cycles a tri-state `Option<bool>` (`None` <-> `Some(true)` <-> `Some(false)`).
fn cycle_opt_bool(current: Option<bool>, delta: i32) -> Option<bool> {
    if delta >= 0 {
        match current {
            None => Some(true),
            Some(true) => Some(false),
            Some(false) => None,
        }
    } else {
        match current {
            None => Some(false),
            Some(false) => Some(true),
            Some(true) => None,
        }
    }
}

/// Returns the previous [`LayoutKind`] in reverse cycle order.
pub fn prev_layout(layout: LayoutKind) -> LayoutKind {
    match layout {
        LayoutKind::MasterStack => LayoutKind::Scrolling,
        LayoutKind::Dwindle => LayoutKind::MasterStack,
        LayoutKind::Scrolling => LayoutKind::Dwindle,
    }
}

/// Rounds a float cleanly to two decimal places to prevent binary floating-point drift.
fn round_hundredths(v: f32) -> f32 {
    (v * 100.0).round() / 100.0
}

/// Central TUI application state.
pub struct App {
    pub active_tab: Tab,
    pub config: WmConfig,
    pub snapshot: Option<StateSnapshot>,
    pub config_path: PathBuf,
    pub connection_mode: ConnectionMode,
    pub dirty: bool,
    pub should_quit: bool,
    pub appearance_selected: usize,
    pub workspace_selected: usize,
    pub input_pane: InputPane,
    pub input_selected: usize,
    pub keybind_selected: usize,
    pub cursor_themes: Vec<String>,
    pub rules_pane: RulesPane,
    pub rule_selected: usize,
    pub rule_field_selected: usize,
    pub editing: Option<EditState>,
    pub status: StatusMessage,
    ipc: Box<dyn IpcBridge>,
}

impl App {
    /// Connects to the default CrabWM IPC socket, cleanly falling back to `~/.config/wm/config.toml`
    /// if `wm-core` is not currently running.
    pub fn new_live() -> Self {
        let config_path = WmConfig::default_config_path();
        let socket_path = wm_ipc::socket_path();
        let (ipc_client, initial_sync) = TuiIpcClient::connect_or_offline(socket_path, &config_path);
        Self::from_initial_sync(Box::new(ipc_client), config_path, initial_sync)
    }

    /// Constructs an `App` from an explicit [`IpcBridge`] and initial state snapshot/sync.
    pub fn from_initial_sync(
        ipc: Box<dyn IpcBridge>,
        config_path: PathBuf,
        initial: InitialSync,
    ) -> Self {
        let cursor_themes = discover_cursor_themes(
            &initial.config.input.cursor_theme,
            &initial.config.input.tablet_cursor_theme,
        );
        Self::from_initial_sync_with_themes(ipc, config_path, initial, cursor_themes)
    }

    /// Constructs an `App` with an explicit list of discovered cursor themes (useful for deterministic tests).
    pub fn from_initial_sync_with_themes(
        ipc: Box<dyn IpcBridge>,
        config_path: PathBuf,
        initial: InitialSync,
        mut cursor_themes: Vec<String>,
    ) -> Self {
        ensure_theme_present(&mut cursor_themes, &initial.config.input.cursor_theme);
        ensure_theme_present(
            &mut cursor_themes,
            &initial.config.input.tablet_cursor_theme,
        );
        let level = match initial.mode {
            ConnectionMode::Connected => StatusLevel::Success,
            ConnectionMode::Offline => StatusLevel::Warning,
        };
        Self {
            active_tab: Tab::Appearance,
            config: initial.config,
            snapshot: initial.snapshot,
            config_path,
            connection_mode: initial.mode,
            dirty: false,
            should_quit: false,
            appearance_selected: 0,
            workspace_selected: 0,
            input_pane: InputPane::Settings,
            input_selected: 0,
            keybind_selected: 0,
            cursor_themes,
            rules_pane: RulesPane::List,
            rule_selected: 0,
            rule_field_selected: 0,
            editing: None,
            status: StatusMessage::new(level, initial.status_note),
            ipc,
        }
    }

    /// Ensures configured cursor themes exist in `self.cursor_themes` and clamps dynamic list cursors.
    fn sync_dynamic_bounds(&mut self) {
        ensure_theme_present(&mut self.cursor_themes, &self.config.input.cursor_theme);
        ensure_theme_present(
            &mut self.cursor_themes,
            &self.config.input.tablet_cursor_theme,
        );
        if self.config.keybinds.is_empty() {
            self.keybind_selected = 0;
        } else if self.keybind_selected >= self.config.keybinds.len() {
            self.keybind_selected = self.config.keybinds.len() - 1;
        }
        if self.config.rules.is_empty() {
            self.rule_selected = 0;
            self.rules_pane = RulesPane::List;
        } else if self.rule_selected >= self.config.rules.len() {
            self.rule_selected = self.config.rules.len() - 1;
        }
    }

    /// Returns a display string for the configured IPC socket path.
    pub fn ipc_socket_display(&self) -> String {
        self.ipc.socket_path().display().to_string()
    }

    /// Sets the footer status toast message with a fresh timestamp.
    pub fn set_status(&mut self, level: StatusLevel, text: impl Into<String>) {
        self.status = StatusMessage::new(level, text);
    }

    /// Polls any pending non-blocking IPC messages (`IpcEvent`s and asynchronous `IpcResponse`s).
    pub fn poll_ipc(&mut self) {
        if self.connection_mode != ConnectionMode::Connected {
            return;
        }

        match self.ipc.poll_messages() {
            Ok(messages) => {
                for msg in messages {
                    self.handle_server_message(msg);
                }
                if !self.ipc.is_connected() {
                    self.connection_mode = ConnectionMode::Offline;
                    self.set_status(
                        StatusLevel::Warning,
                        "IPC disconnected — switched to OFFLINE (TOML). Press 'c' to reconnect.",
                    );
                }
            }
            Err(err) => {
                self.connection_mode = ConnectionMode::Offline;
                self.set_status(StatusLevel::Warning, err);
            }
        }
    }

    /// Processes a single framed [`ServerMessage`] received from `wm-core`.
    pub fn handle_server_message(&mut self, msg: ServerMessage) {
        match msg {
            ServerMessage::Event { event } => self.apply_ipc_event(event),
            ServerMessage::Response { id, response } => match response {
                IpcResponse::Snapshot(snap) => {
                    self.config = snap.config.clone();
                    self.snapshot = Some(snap);
                    self.sync_dynamic_bounds();
                }
                IpcResponse::Config(cfg) => {
                    self.config = cfg;
                    self.sync_dynamic_bounds();
                }
                IpcResponse::Error { message } => {
                    self.set_status(StatusLevel::Error, format!("Compositor error: {message}"));
                }
                IpcResponse::Ok | IpcResponse::Pong | IpcResponse::Subscribed => {
                    trace!(?id, ?response, "received IPC response");
                }
            },
        }
    }

    /// Applies an asynchronous [`IpcEvent`] broadcast from `wm-core`.
    pub fn apply_ipc_event(&mut self, event: IpcEvent) {
        match event {
            IpcEvent::StateChanged(snapshot) => {
                self.config = snapshot.config.clone();
                self.snapshot = Some(snapshot);
                self.sync_dynamic_bounds();
            }
            IpcEvent::ConfigReloaded(config) => {
                self.config = config;
                self.dirty = false;
                self.sync_dynamic_bounds();
                self.set_status(StatusLevel::Info, "Config reloaded from compositor");
            }
            IpcEvent::FocusChanged { window_id } => {
                if let Some(ref mut snap) = self.snapshot {
                    snap.focused_window = window_id;
                    for win in &mut snap.windows {
                        win.focused = Some(win.id) == window_id;
                    }
                }
            }
            IpcEvent::Osd(osd) => match osd {
                OsdEvent::LayoutChanged { workspace, layout } => {
                    if let Some(ref mut snap) = self.snapshot {
                        if let Some(ws) = snap.workspaces.iter_mut().find(|w| w.id == workspace) {
                            ws.layout = layout;
                        }
                    }
                }
                OsdEvent::SubmapChanged { submap } => {
                    if let Some(ref mut snap) = self.snapshot {
                        snap.active_submap = submap;
                    }
                }
                OsdEvent::CursorSourceChanged { source, .. } => {
                    if let Some(ref mut snap) = self.snapshot {
                        snap.active_cursor_source = source;
                    }
                }
                _ => {}
            },
        }
    }

    /// Returns the live [`WorkspaceInfo`] from the latest [`StateSnapshot`] for `workspace_id`, if any.
    pub fn workspace_snapshot_info(&self, workspace_id: u32) -> Option<&WorkspaceInfo> {
        self.snapshot
            .as_ref()
            .and_then(|snap| snap.workspaces.iter().find(|w| w.id == workspace_id))
    }

    /// Returns `(effective_layout, is_explicit_override)` for workspace `workspace_id` (`1..=9`).
    pub fn effective_workspace_layout(&self, workspace_id: u32) -> (LayoutKind, bool) {
        if let Some(&layout) = self.config.workspaces.workspace_layouts.get(&workspace_id) {
            return (layout, true);
        }
        if let Some(info) = self.workspace_snapshot_info(workspace_id) {
            let is_override = info.layout != self.config.workspaces.default_layout;
            return (info.layout, is_override);
        }
        (self.config.workspaces.default_layout, false)
    }

    /// Handles a terminal keyboard event.
    pub fn handle_key_event(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }

        // Ctrl+C always exits cleanly, even during inline text editing.
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return;
        }

        if self.editing.is_some() {
            self.handle_edit_key(key);
            return;
        }

        // Global shortcuts (when not editing text).
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return;
            }
            KeyCode::Tab => {
                self.active_tab = self.active_tab.next();
                return;
            }
            KeyCode::BackTab => {
                self.active_tab = self.active_tab.prev();
                return;
            }
            KeyCode::Char('1') => {
                self.active_tab = Tab::Appearance;
                return;
            }
            KeyCode::Char('2') => {
                self.active_tab = Tab::Workspaces;
                return;
            }
            KeyCode::Char('3') => {
                self.active_tab = Tab::Input;
                return;
            }
            KeyCode::Char('4') => {
                self.active_tab = Tab::WindowRules;
                return;
            }
            KeyCode::Char('s') => {
                self.action_save_config();
                return;
            }
            KeyCode::Char('r') => {
                self.action_reload_config();
                return;
            }
            KeyCode::Char('c') => {
                self.action_reconnect_ipc();
                return;
            }
            _ => {}
        }

        match self.active_tab {
            Tab::Appearance => self.handle_appearance_key(key),
            Tab::Workspaces => self.handle_workspace_key(key),
            Tab::Input => self.handle_input_tab_key(key),
            Tab::WindowRules => self.handle_rules_tab_key(key),
        }
    }

    fn handle_edit_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
            if let Some(edit) = self.editing.as_mut() {
                edit.clear();
            }
            return;
        }

        match key.code {
            KeyCode::Esc => {
                let label = self
                    .editing
                    .as_ref()
                    .map(|e| e.label.clone())
                    .unwrap_or_else(|| "Edit".to_string());
                self.editing = None;
                self.set_status(StatusLevel::Info, format!("{label} edit cancelled"));
            }
            KeyCode::Enter => self.commit_inline_edit(),
            KeyCode::Backspace => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.backspace();
                }
            }
            KeyCode::Delete => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.delete();
                }
            }
            KeyCode::Left => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.move_left();
                }
            }
            KeyCode::Right => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.move_right();
                }
            }
            KeyCode::Home => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.move_home();
                }
            }
            KeyCode::End => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.move_end();
                }
            }
            KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(edit) = self.editing.as_mut() {
                    edit.insert_char(ch);
                }
            }
            _ => {}
        }
    }

    fn commit_inline_edit(&mut self) {
        let Some(edit) = self.editing.as_ref() else {
            return;
        };
        let target = edit.target.clone();
        let buffer = edit.buffer.clone();

        match target {
            EditTarget::AppearanceColor(field) => match normalize_and_validate_hex_color(&buffer) {
                Ok(normalized) => {
                    match field {
                        AppearanceField::ActiveBorderColor => {
                            self.config.appearance.active_border_color = normalized.clone();
                        }
                        AppearanceField::InactiveBorderColor => {
                            self.config.appearance.inactive_border_color = normalized.clone();
                        }
                        AppearanceField::BackgroundColor => {
                            self.config.appearance.background_color = normalized.clone();
                        }
                        _ => {}
                    }
                    self.editing = None;
                    self.dirty = true;
                    self.dispatch_appearance_patch(format!(
                        "Updated {} → {normalized}",
                        field.label()
                    ));
                }
                Err(err_msg) => self.fail_inline_edit(format!("Invalid color: {err_msg}"), err_msg),
            },
            EditTarget::InputText(field) => {
                let trimmed = buffer.trim().to_string();
                let requires_non_empty = matches!(
                    field,
                    InputField::CursorTheme | InputField::TabletCursorTheme | InputField::XkbLayout
                );
                if requires_non_empty && trimmed.is_empty() {
                    let msg = format!("{} cannot be empty", field.label());
                    self.fail_inline_edit(msg.clone(), msg);
                    return;
                }
                match field {
                    InputField::CursorTheme => {
                        self.config.input.cursor_theme = trimmed.clone();
                        ensure_theme_present(&mut self.cursor_themes, &trimmed);
                    }
                    InputField::TabletCursorTheme => {
                        self.config.input.tablet_cursor_theme = trimmed.clone();
                        ensure_theme_present(&mut self.cursor_themes, &trimmed);
                    }
                    InputField::XkbLayout => self.config.input.xkb_layout = trimmed.clone(),
                    InputField::XkbVariant => self.config.input.xkb_variant = trimmed.clone(),
                    InputField::XkbOptions => self.config.input.xkb_options = trimmed.clone(),
                    _ => {}
                }
                self.editing = None;
                self.dirty = true;
                let shown = if trimmed.is_empty() {
                    "(none)".to_string()
                } else {
                    trimmed
                };
                self.dispatch_input_patch(format!("Updated {} → {shown}", field.label()));
            }
            EditTarget::KeybindKey(idx) => {
                let trimmed = buffer.trim().to_string();
                if trimmed.is_empty() {
                    let msg = "Keysym name cannot be empty (e.g. Return, t, space)".to_string();
                    self.fail_inline_edit(msg.clone(), msg);
                    return;
                }
                if let Some(kb) = self.config.keybinds.get_mut(idx) {
                    kb.key = trimmed.clone();
                    self.editing = None;
                    self.dirty = true;
                    self.dispatch_keybinds_update(format!("Keybind key → {trimmed}"));
                } else {
                    self.editing = None;
                }
            }
            EditTarget::KeybindSubmap(idx) => {
                let trimmed = buffer.trim().to_string();
                if let Some(kb) = self.config.keybinds.get_mut(idx) {
                    kb.submap = trimmed.clone();
                    self.editing = None;
                    self.dirty = true;
                    let shown = if trimmed.is_empty() {
                        "default".to_string()
                    } else {
                        trimmed
                    };
                    self.dispatch_keybinds_update(format!("Keybind submap → [{shown}]"));
                } else {
                    self.editing = None;
                }
            }
            EditTarget::KeybindSpawnCmd(idx) => {
                let trimmed = buffer.trim().to_string();
                if trimmed.is_empty() {
                    let msg = "Spawn command cannot be empty".to_string();
                    self.fail_inline_edit(msg.clone(), msg);
                    return;
                }
                if let Some(kb) = self.config.keybinds.get_mut(idx) {
                    kb.action = KeyAction::Spawn(trimmed.clone());
                    self.editing = None;
                    self.dirty = true;
                    self.dispatch_keybinds_update(format!("Keybind action → Spawn(\"{trimmed}\")"));
                } else {
                    self.editing = None;
                }
            }
            EditTarget::RuleId(idx) => {
                let trimmed = buffer.trim().to_string();
                if trimmed.is_empty() {
                    let msg = "Rule ID cannot be empty".to_string();
                    self.fail_inline_edit(msg.clone(), msg);
                    return;
                }
                if let Some(rule) = self.config.rules.get_mut(idx) {
                    rule.id = trimmed.clone();
                    self.editing = None;
                    self.dirty = true;
                    self.dispatch_rules_update(format!("Rule ID → {trimmed}"));
                } else {
                    self.editing = None;
                }
            }
            EditTarget::RuleAppId(idx) => {
                let trimmed = buffer.trim().to_string();
                if let Some(rule) = self.config.rules.get_mut(idx) {
                    let id = rule.id.clone();
                    rule.app_id_pattern = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.clone())
                    };
                    self.editing = None;
                    self.dirty = true;
                    let shown = if trimmed.is_empty() {
                        "(any)".to_string()
                    } else {
                        trimmed
                    };
                    self.dispatch_rules_update(format!("Rule '{id}' app_id → {shown}"));
                } else {
                    self.editing = None;
                }
            }
            EditTarget::RuleTitle(idx) => {
                let trimmed = buffer.trim().to_string();
                if let Some(rule) = self.config.rules.get_mut(idx) {
                    let id = rule.id.clone();
                    rule.title_pattern = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.clone())
                    };
                    self.editing = None;
                    self.dirty = true;
                    let shown = if trimmed.is_empty() {
                        "(any)".to_string()
                    } else {
                        trimmed
                    };
                    self.dispatch_rules_update(format!("Rule '{id}' title → {shown}"));
                } else {
                    self.editing = None;
                }
            }
            EditTarget::RuleInitialSize(idx) => match parse_initial_size(&buffer) {
                Ok(parsed) => {
                    if let Some(rule) = self.config.rules.get_mut(idx) {
                        let id = rule.id.clone();
                        rule.initial_size = parsed;
                        self.editing = None;
                        self.dirty = true;
                        let shown = match parsed {
                            Some((w, h)) => format!("{w}x{h}"),
                            None => "(auto)".to_string(),
                        };
                        self.dispatch_rules_update(format!("Rule '{id}' initial_size → {shown}"));
                    } else {
                        self.editing = None;
                    }
                }
                Err(err_msg) => {
                    self.fail_inline_edit(format!("Invalid size: {err_msg}"), err_msg);
                }
            },
        }
    }

    fn fail_inline_edit(&mut self, toast: String, field_error: String) {
        if let Some(edit) = self.editing.as_mut() {
            edit.error = Some(field_error);
        }
        self.set_status(StatusLevel::Error, toast);
    }

    // -------------------------------------------------------------------------
    // Tab 1: Appearance
    // -------------------------------------------------------------------------

    fn handle_appearance_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.appearance_selected =
                    (self.appearance_selected + AppearanceField::COUNT - 1) % AppearanceField::COUNT;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.appearance_selected = (self.appearance_selected + 1) % AppearanceField::COUNT;
            }
            KeyCode::Home => self.appearance_selected = 0,
            KeyCode::End => self.appearance_selected = AppearanceField::COUNT - 1,
            KeyCode::Left | KeyCode::Char('-') => self.adjust_appearance(-1),
            KeyCode::Right | KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_appearance(1),
            KeyCode::Enter => self.activate_appearance_field(),
            KeyCode::Char(' ') => {
                let field = AppearanceField::from_index(self.appearance_selected);
                if field == AppearanceField::AnimationsEnabled {
                    self.toggle_animations();
                } else if field.is_color() {
                    self.begin_color_edit(field);
                }
            }
            _ => {}
        }
    }

    fn activate_appearance_field(&mut self) {
        let field = AppearanceField::from_index(self.appearance_selected);
        if field.is_color() {
            self.begin_color_edit(field);
        } else if field == AppearanceField::AnimationsEnabled {
            self.toggle_animations();
        }
    }

    fn begin_color_edit(&mut self, field: AppearanceField) {
        let current = match field {
            AppearanceField::ActiveBorderColor => self.config.appearance.active_border_color.clone(),
            AppearanceField::InactiveBorderColor => {
                self.config.appearance.inactive_border_color.clone()
            }
            AppearanceField::BackgroundColor => self.config.appearance.background_color.clone(),
            _ => return,
        };
        self.editing = Some(EditState::new(
            EditTarget::AppearanceColor(field),
            field.label(),
            current,
            16,
        ));
        self.set_status(
            StatusLevel::Info,
            format!("Editing {} — Enter to apply, Esc to cancel", field.label()),
        );
    }

    fn toggle_animations(&mut self) {
        self.config.appearance.animations_enabled = !self.config.appearance.animations_enabled;
        self.dirty = true;
        let state = if self.config.appearance.animations_enabled {
            "enabled"
        } else {
            "disabled"
        };
        self.dispatch_appearance_patch(format!("Animations {state}"));
    }

    fn adjust_appearance(&mut self, delta: i32) {
        let field = AppearanceField::from_index(self.appearance_selected);
        let a = &mut self.config.appearance;

        let summary = match field {
            AppearanceField::BorderWidth => {
                let next = (a.border_width as i32 + delta).clamp(0, 24) as u32;
                if next == a.border_width {
                    return;
                }
                a.border_width = next;
                format!("Border Width → {next} px")
            }
            AppearanceField::InnerGap => {
                let next = (a.inner_gap + delta).clamp(0, 64);
                if next == a.inner_gap {
                    return;
                }
                a.inner_gap = next;
                format!("Inner Gap → {next} px")
            }
            AppearanceField::OuterGap => {
                let next = (a.outer_gap + delta).clamp(0, 64);
                if next == a.outer_gap {
                    return;
                }
                a.outer_gap = next;
                format!("Outer Gap → {next} px")
            }
            AppearanceField::ActiveOpacity => {
                let next =
                    round_hundredths((a.active_opacity + delta as f32 * 0.05).clamp(0.1, 1.0));
                if (next - a.active_opacity).abs() < f32::EPSILON {
                    return;
                }
                a.active_opacity = next;
                format!("Active Opacity → {:.2}", next)
            }
            AppearanceField::InactiveOpacity => {
                let next =
                    round_hundredths((a.inactive_opacity + delta as f32 * 0.05).clamp(0.1, 1.0));
                if (next - a.inactive_opacity).abs() < f32::EPSILON {
                    return;
                }
                a.inactive_opacity = next;
                format!("Inactive Opacity → {:.2}", next)
            }
            AppearanceField::AnimationsEnabled => {
                self.toggle_animations();
                return;
            }
            AppearanceField::AnimationDurationMs => {
                let next = (a.animation_duration_ms as i32 + delta * 10).clamp(0, 2000) as u32;
                if next == a.animation_duration_ms {
                    return;
                }
                a.animation_duration_ms = next;
                format!("Animation Duration → {next} ms")
            }
            AppearanceField::ActiveBorderColor
            | AppearanceField::InactiveBorderColor
            | AppearanceField::BackgroundColor => {
                self.set_status(
                    StatusLevel::Info,
                    format!("Press Enter to edit {} hex value", field.label()),
                );
                return;
            }
        };

        self.dirty = true;
        self.dispatch_appearance_patch(summary);
    }

    fn dispatch_appearance_patch(&mut self, summary: String) {
        let req = IpcRequest::PatchAppearance(self.config.appearance.clone());
        self.dispatch_live_mutation(req, summary);
    }

    // -------------------------------------------------------------------------
    // Tab 2: Workspaces & Layout
    // -------------------------------------------------------------------------

    fn handle_workspace_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.workspace_selected = (self.workspace_selected + WorkspaceRow::TOTAL_COUNT - 1)
                    % WorkspaceRow::TOTAL_COUNT;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.workspace_selected =
                    (self.workspace_selected + 1) % WorkspaceRow::TOTAL_COUNT;
            }
            KeyCode::Home => self.workspace_selected = 0,
            KeyCode::End => self.workspace_selected = WorkspaceRow::TOTAL_COUNT - 1,
            KeyCode::Left | KeyCode::Char('-') => self.adjust_workspace(-1),
            KeyCode::Right | KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_workspace(1),
            KeyCode::Char(' ') | KeyCode::Enter => self.activate_workspace_row(),
            KeyCode::Backspace => self.reset_selected_workspace_layout(),
            _ => {}
        }
    }

    fn activate_workspace_row(&mut self) {
        match WorkspaceRow::from_index(self.workspace_selected) {
            WorkspaceRow::Mode => self.toggle_workspace_mode(),
            WorkspaceRow::DefaultLayout => self.cycle_default_layout(1),
            WorkspaceRow::Workspace(ws) => self.cycle_workspace_layout(ws, 1),
            WorkspaceRow::MasterRatio | WorkspaceRow::ScrollColumnWidthRatio => {}
        }
    }

    fn adjust_workspace(&mut self, delta: i32) {
        match WorkspaceRow::from_index(self.workspace_selected) {
            WorkspaceRow::Mode => self.toggle_workspace_mode(),
            WorkspaceRow::DefaultLayout => self.cycle_default_layout(delta),
            WorkspaceRow::MasterRatio => {
                let next = round_hundredths(
                    (self.config.workspaces.master_ratio + delta as f32 * 0.05).clamp(0.15, 0.85),
                );
                if (next - self.config.workspaces.master_ratio).abs() < f32::EPSILON {
                    return;
                }
                self.config.workspaces.master_ratio = next;
                self.dirty = true;
                let req = IpcRequest::PatchWorkspaceConfig(self.config.workspaces.clone());
                self.dispatch_live_mutation(req, format!("Master Ratio → {:.0}%", next * 100.0));
            }
            WorkspaceRow::ScrollColumnWidthRatio => {
                let next = round_hundredths(
                    (self.config.workspaces.scroll_column_width_ratio + delta as f32 * 0.05)
                        .clamp(0.20, 1.0),
                );
                if (next - self.config.workspaces.scroll_column_width_ratio).abs() < f32::EPSILON {
                    return;
                }
                self.config.workspaces.scroll_column_width_ratio = next;
                self.dirty = true;
                let req = IpcRequest::PatchWorkspaceConfig(self.config.workspaces.clone());
                self.dispatch_live_mutation(
                    req,
                    format!("Scroll Column Width → {:.0}%", next * 100.0),
                );
            }
            WorkspaceRow::Workspace(ws) => self.cycle_workspace_layout(ws, delta),
        }
    }

    fn toggle_workspace_mode(&mut self) {
        let next_mode = match self.config.workspaces.mode {
            WorkspaceMode::PerMonitor => WorkspaceMode::Shared,
            WorkspaceMode::Shared => WorkspaceMode::PerMonitor,
        };
        self.config.workspaces.mode = next_mode;
        self.dirty = true;
        let label = match next_mode {
            WorkspaceMode::PerMonitor => "Per-Monitor",
            WorkspaceMode::Shared => "Shared",
        };
        self.dispatch_live_mutation(
            IpcRequest::SetWorkspaceMode { mode: next_mode },
            format!("Workspace Mode → {label}"),
        );
    }

    fn cycle_default_layout(&mut self, delta: i32) {
        let current = self.config.workspaces.default_layout;
        let next = if delta >= 0 {
            current.next()
        } else {
            prev_layout(current)
        };
        self.config.workspaces.default_layout = next;
        self.dirty = true;
        let req = IpcRequest::PatchWorkspaceConfig(self.config.workspaces.clone());
        self.dispatch_live_mutation(req, format!("Default Layout → {}", next.display_name()));
    }

    fn cycle_workspace_layout(&mut self, workspace: u32, delta: i32) {
        let (current, _) = self.effective_workspace_layout(workspace);
        let next = if delta >= 0 {
            current.next()
        } else {
            prev_layout(current)
        };
        self.config
            .workspaces
            .workspace_layouts
            .insert(workspace, next);
        if let Some(ref mut snap) = self.snapshot {
            if let Some(ws_info) = snap.workspaces.iter_mut().find(|w| w.id == workspace) {
                ws_info.layout = next;
            }
        }
        self.dirty = true;
        self.dispatch_live_mutation(
            IpcRequest::SetWorkspaceLayout {
                workspace,
                layout: next,
            },
            format!("Workspace {workspace} Layout → {}", next.display_name()),
        );
    }

    fn reset_selected_workspace_layout(&mut self) {
        let WorkspaceRow::Workspace(workspace) = WorkspaceRow::from_index(self.workspace_selected)
        else {
            return;
        };

        let default_layout = self.config.workspaces.default_layout;
        let had_override = self
            .config
            .workspaces
            .workspace_layouts
            .remove(&workspace)
            .is_some();

        if let Some(ref mut snap) = self.snapshot {
            if let Some(ws_info) = snap.workspaces.iter_mut().find(|w| w.id == workspace) {
                ws_info.layout = default_layout;
            }
        }

        if had_override {
            self.dirty = true;
        }

        self.dispatch_live_mutation(
            IpcRequest::SetWorkspaceLayout {
                workspace,
                layout: default_layout,
            },
            format!(
                "Workspace {workspace} Layout reset to default ({})",
                default_layout.display_name()
            ),
        );
    }

    // -------------------------------------------------------------------------
    // Tab 3: Input & Cursors + Keybinds
    // -------------------------------------------------------------------------

    fn handle_input_tab_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('f') {
            self.input_pane = match self.input_pane {
                InputPane::Settings => InputPane::Keybinds,
                InputPane::Keybinds => InputPane::Settings,
            };
            return;
        }

        match self.input_pane {
            InputPane::Settings => self.handle_input_settings_key(key),
            InputPane::Keybinds => self.handle_keybinds_key(key),
        }
    }

    fn handle_input_settings_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.input_selected > 0 {
                    self.input_selected -= 1;
                } else if !self.config.keybinds.is_empty() {
                    self.input_pane = InputPane::Keybinds;
                    self.keybind_selected = self.config.keybinds.len() - 1;
                } else {
                    self.input_selected = InputField::COUNT - 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.input_selected + 1 < InputField::COUNT {
                    self.input_selected += 1;
                } else if !self.config.keybinds.is_empty() {
                    self.input_pane = InputPane::Keybinds;
                    self.keybind_selected = 0;
                } else {
                    self.input_selected = 0;
                }
            }
            KeyCode::Home => self.input_selected = 0,
            KeyCode::End => self.input_selected = InputField::COUNT - 1,
            KeyCode::Left | KeyCode::Char('-') => self.adjust_input_setting(-1),
            KeyCode::Right | KeyCode::Char('+') | KeyCode::Char('=') => self.adjust_input_setting(1),
            KeyCode::Enter => {
                let field = InputField::from_index(self.input_selected);
                if field.is_text_editable() {
                    self.begin_input_text_edit(field);
                }
            }
            KeyCode::Char(' ') => {
                let field = InputField::from_index(self.input_selected);
                if matches!(field, InputField::CursorTheme | InputField::TabletCursorTheme) {
                    self.adjust_input_setting(1);
                } else if field.is_text_editable() {
                    self.begin_input_text_edit(field);
                }
            }
            _ => {}
        }
    }

    fn begin_input_text_edit(&mut self, field: InputField) {
        let initial = match field {
            InputField::CursorTheme => self.config.input.cursor_theme.clone(),
            InputField::TabletCursorTheme => self.config.input.tablet_cursor_theme.clone(),
            InputField::XkbLayout => self.config.input.xkb_layout.clone(),
            InputField::XkbVariant => self.config.input.xkb_variant.clone(),
            InputField::XkbOptions => self.config.input.xkb_options.clone(),
            _ => return,
        };
        self.editing = Some(EditState::new(
            EditTarget::InputText(field),
            field.label(),
            initial,
            96,
        ));
        self.set_status(
            StatusLevel::Info,
            format!("Editing {} — Enter to apply, Esc to cancel", field.label()),
        );
    }

    fn adjust_input_setting(&mut self, delta: i32) {
        let field = InputField::from_index(self.input_selected);
        let summary = match field {
            InputField::CursorTheme => {
                let next = cycle_theme(&self.cursor_themes, &self.config.input.cursor_theme, delta);
                if next == self.config.input.cursor_theme {
                    return;
                }
                self.config.input.cursor_theme = next.clone();
                format!("Pointer Cursor Theme → {next}")
            }
            InputField::CursorSize => {
                let next = (self.config.input.cursor_size as i32 + delta * 2).clamp(8, 96) as u32;
                if next == self.config.input.cursor_size {
                    return;
                }
                self.config.input.cursor_size = next;
                format!("Pointer Cursor Size → {next} px")
            }
            InputField::TabletCursorTheme => {
                let next = cycle_theme(
                    &self.cursor_themes,
                    &self.config.input.tablet_cursor_theme,
                    delta,
                );
                if next == self.config.input.tablet_cursor_theme {
                    return;
                }
                self.config.input.tablet_cursor_theme = next.clone();
                format!("Tablet Cursor Theme → {next}")
            }
            InputField::TabletCursorSize => {
                let next =
                    (self.config.input.tablet_cursor_size as i32 + delta * 2).clamp(8, 96) as u32;
                if next == self.config.input.tablet_cursor_size {
                    return;
                }
                self.config.input.tablet_cursor_size = next;
                format!("Tablet Cursor Size → {next} px")
            }
            InputField::RepeatRate => {
                let next = (self.config.input.repeat_rate + delta).clamp(1, 120);
                if next == self.config.input.repeat_rate {
                    return;
                }
                self.config.input.repeat_rate = next;
                format!("Key Repeat Rate → {next} Hz")
            }
            InputField::RepeatDelay => {
                let next = (self.config.input.repeat_delay + delta * 25).clamp(100, 1500);
                if next == self.config.input.repeat_delay {
                    return;
                }
                self.config.input.repeat_delay = next;
                format!("Key Repeat Delay → {next} ms")
            }
            InputField::XkbLayout | InputField::XkbVariant | InputField::XkbOptions => {
                self.set_status(
                    StatusLevel::Info,
                    format!("Press Enter to edit {}", field.label()),
                );
                return;
            }
        };

        self.dirty = true;
        self.dispatch_input_patch(summary);
    }

    fn dispatch_input_patch(&mut self, summary: String) {
        let req = IpcRequest::PatchInputConfig(self.config.input.clone());
        self.dispatch_live_mutation(req, summary);
    }

    fn handle_keybinds_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                if self.keybind_selected > 0 {
                    self.keybind_selected -= 1;
                } else {
                    self.input_pane = InputPane::Settings;
                    self.input_selected = InputField::COUNT - 1;
                }
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.keybind_selected + 1 < self.config.keybinds.len() {
                    self.keybind_selected += 1;
                } else {
                    self.input_pane = InputPane::Settings;
                    self.input_selected = 0;
                }
            }
            KeyCode::Home => self.keybind_selected = 0,
            KeyCode::End => {
                self.keybind_selected = self.config.keybinds.len().saturating_sub(1);
            }
            KeyCode::Char('a') => self.add_keybind(),
            KeyCode::Char('d') | KeyCode::Delete => self.delete_selected_keybind(),
            KeyCode::Char('m') => self.cycle_selected_keybind_modifiers(),
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right | KeyCode::Char('+') => {
                self.cycle_selected_keybind_action(1);
            }
            KeyCode::Left | KeyCode::Char('-') => self.cycle_selected_keybind_action(-1),
            KeyCode::Char('e') => self.begin_keybind_key_edit(),
            KeyCode::Char('u') => self.begin_keybind_submap_edit(),
            KeyCode::Char('x') => self.begin_keybind_spawn_cmd_edit(),
            _ => {}
        }
    }

    fn add_keybind(&mut self) {
        let new_bind = KeybindConfig {
            submap: String::new(),
            modifiers: vec![ModifierKey::Super],
            key: "t".to_string(),
            action: KeyAction::Spawn("foot".to_string()),
        };
        self.config.keybinds.push(new_bind);
        self.keybind_selected = self.config.keybinds.len() - 1;
        self.dirty = true;
        self.dispatch_keybinds_update("Added keybind Super+t → Spawn(\"foot\")".to_string());
    }

    fn delete_selected_keybind(&mut self) {
        if self.config.keybinds.is_empty() {
            return;
        }
        let idx = self.keybind_selected.min(self.config.keybinds.len() - 1);
        let removed = self.config.keybinds.remove(idx);
        if !self.config.keybinds.is_empty() && self.keybind_selected >= self.config.keybinds.len() {
            self.keybind_selected = self.config.keybinds.len() - 1;
        }
        self.dirty = true;
        self.dispatch_keybinds_update(format!(
            "Deleted keybind {}+{}",
            format_modifiers(&removed.modifiers),
            removed.key
        ));
    }

    fn cycle_selected_keybind_modifiers(&mut self) {
        let Some(kb) = self.config.keybinds.get_mut(self.keybind_selected) else {
            return;
        };
        kb.modifiers = cycle_modifier_combo(&kb.modifiers);
        let mods_str = format_modifiers(&kb.modifiers);
        let key_str = kb.key.clone();
        self.dirty = true;
        self.dispatch_keybinds_update(format!("Keybind modifiers → {mods_str}+{key_str}"));
    }

    fn cycle_selected_keybind_action(&mut self, delta: i32) {
        let Some(kb) = self.config.keybinds.get_mut(self.keybind_selected) else {
            return;
        };
        kb.action = cycle_key_action(&kb.action, delta);
        let action_str = format_key_action(&kb.action);
        self.dirty = true;
        self.dispatch_keybinds_update(format!("Keybind action → {action_str}"));
    }

    fn begin_keybind_key_edit(&mut self) {
        let Some(kb) = self.config.keybinds.get(self.keybind_selected) else {
            return;
        };
        self.editing = Some(EditState::new(
            EditTarget::KeybindKey(self.keybind_selected),
            "Keybind Keysym",
            kb.key.clone(),
            48,
        ));
        self.set_status(
            StatusLevel::Info,
            "Editing keybind keysym — Enter to apply, Esc to cancel",
        );
    }

    fn begin_keybind_submap_edit(&mut self) {
        let Some(kb) = self.config.keybinds.get(self.keybind_selected) else {
            return;
        };
        self.editing = Some(EditState::new(
            EditTarget::KeybindSubmap(self.keybind_selected),
            "Keybind Submap",
            kb.submap.clone(),
            48,
        ));
        self.set_status(
            StatusLevel::Info,
            "Editing keybind submap (empty = default) — Enter to apply, Esc to cancel",
        );
    }

    fn begin_keybind_spawn_cmd_edit(&mut self) {
        let Some(kb) = self.config.keybinds.get(self.keybind_selected) else {
            return;
        };
        let initial = match &kb.action {
            KeyAction::Spawn(cmd) => cmd.clone(),
            _ => "foot".to_string(),
        };
        self.editing = Some(EditState::new(
            EditTarget::KeybindSpawnCmd(self.keybind_selected),
            "Spawn Command",
            initial,
            128,
        ));
        self.set_status(
            StatusLevel::Info,
            "Editing Spawn command — Enter to apply, Esc to cancel",
        );
    }

    fn dispatch_keybinds_update(&mut self, summary: String) {
        let req = IpcRequest::SetKeybinds(self.config.keybinds.clone());
        self.dispatch_live_mutation(req, summary);
    }

    // -------------------------------------------------------------------------
    // Tab 4: Window Rules
    // -------------------------------------------------------------------------

    fn handle_rules_tab_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('a') => {
                self.add_window_rule();
                return;
            }
            KeyCode::Char('d') | KeyCode::Delete => {
                self.delete_selected_window_rule();
                return;
            }
            KeyCode::Char('f') => {
                if self.config.rules.is_empty() {
                    self.rules_pane = RulesPane::List;
                } else {
                    self.rules_pane = match self.rules_pane {
                        RulesPane::List => RulesPane::Detail,
                        RulesPane::Detail => RulesPane::List,
                    };
                }
                return;
            }
            _ => {}
        }

        match self.rules_pane {
            RulesPane::List => self.handle_rules_list_key(key),
            RulesPane::Detail => self.handle_rules_detail_key(key),
        }
    }

    fn handle_rules_list_key(&mut self, key: KeyEvent) {
        if self.config.rules.is_empty() {
            return;
        }
        let len = self.config.rules.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.rule_selected = (self.rule_selected + len - 1) % len;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.rule_selected = (self.rule_selected + 1) % len;
            }
            KeyCode::Home => self.rule_selected = 0,
            KeyCode::End => self.rule_selected = len - 1,
            KeyCode::Char(' ') => self.toggle_selected_rule_enabled(),
            KeyCode::Enter | KeyCode::Right => {
                self.rules_pane = RulesPane::Detail;
            }
            _ => {}
        }
    }

    fn handle_rules_detail_key(&mut self, key: KeyEvent) {
        if self.config.rules.is_empty() {
            self.rules_pane = RulesPane::List;
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.rules_pane = RulesPane::List;
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.rule_field_selected =
                    (self.rule_field_selected + RuleField::COUNT - 1) % RuleField::COUNT;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.rule_field_selected = (self.rule_field_selected + 1) % RuleField::COUNT;
            }
            KeyCode::Home => self.rule_field_selected = 0,
            KeyCode::End => self.rule_field_selected = RuleField::COUNT - 1,
            KeyCode::Left | KeyCode::Char('-') => self.adjust_selected_rule_field(-1),
            KeyCode::Right | KeyCode::Char('+') | KeyCode::Char('=') => {
                self.adjust_selected_rule_field(1);
            }
            KeyCode::Enter => self.activate_selected_rule_field(false),
            KeyCode::Char(' ') => self.activate_selected_rule_field(true),
            KeyCode::Backspace => self.clear_selected_rule_field(),
            _ => {}
        }
    }

    fn add_window_rule(&mut self) {
        let id = next_unique_rule_id(&self.config.rules);
        let new_rule = WindowRule {
            id: id.clone(),
            enabled: true,
            match_mode: MatchMode::Glob,
            app_id_pattern: Some("*".to_string()),
            title_pattern: None,
            floating: Some(true),
            workspace: None,
            opacity: None,
            initial_size: None,
            scratchpad: None,
        };
        self.config.rules.push(new_rule);
        self.rule_selected = self.config.rules.len() - 1;
        self.dirty = true;
        self.dispatch_rules_update(format!("Added window rule '{id}'"));
    }

    fn delete_selected_window_rule(&mut self) {
        if self.config.rules.is_empty() {
            return;
        }
        let idx = self.rule_selected.min(self.config.rules.len() - 1);
        let removed = self.config.rules.remove(idx);
        if self.config.rules.is_empty() {
            self.rule_selected = 0;
            self.rules_pane = RulesPane::List;
        } else if self.rule_selected >= self.config.rules.len() {
            self.rule_selected = self.config.rules.len() - 1;
        }
        self.dirty = true;
        self.dispatch_rules_update(format!("Deleted window rule '{}'", removed.id));
    }

    fn toggle_selected_rule_enabled(&mut self) {
        let Some(rule) = self.config.rules.get_mut(self.rule_selected) else {
            return;
        };
        rule.enabled = !rule.enabled;
        let state = if rule.enabled { "enabled" } else { "disabled" };
        let id = rule.id.clone();
        self.dirty = true;
        self.dispatch_rules_update(format!("Rule '{id}' {state}"));
    }

    fn activate_selected_rule_field(&mut self, is_space: bool) {
        let field = RuleField::from_index(self.rule_field_selected);
        match field {
            RuleField::Enabled => self.toggle_selected_rule_enabled(),
            RuleField::MatchMode => self.adjust_selected_rule_field(1),
            RuleField::Floating | RuleField::Workspace | RuleField::Scratchpad => {
                self.adjust_selected_rule_field(1);
            }
            RuleField::Opacity => {
                let Some(rule) = self.config.rules.get_mut(self.rule_selected) else {
                    return;
                };
                let id = rule.id.clone();
                rule.opacity = if rule.opacity.is_some() {
                    None
                } else {
                    Some(0.95)
                };
                let shown = rule
                    .opacity
                    .map(|o| format!("{o:.2}"))
                    .unwrap_or_else(|| "(inherit)".into());
                self.dirty = true;
                self.dispatch_rules_update(format!("Rule '{id}' opacity → {shown}"));
            }
            RuleField::Id | RuleField::AppIdPattern | RuleField::TitlePattern | RuleField::InitialSize => {
                if is_space {
                    self.toggle_selected_rule_enabled();
                } else {
                    self.begin_rule_field_edit(field);
                }
            }
        }
    }

    fn begin_rule_field_edit(&mut self, field: RuleField) {
        let Some(rule) = self.config.rules.get(self.rule_selected) else {
            return;
        };
        let (target, initial, max_len) = match field {
            RuleField::Id => (EditTarget::RuleId(self.rule_selected), rule.id.clone(), 64),
            RuleField::AppIdPattern => (
                EditTarget::RuleAppId(self.rule_selected),
                rule.app_id_pattern.clone().unwrap_or_default(),
                128,
            ),
            RuleField::TitlePattern => (
                EditTarget::RuleTitle(self.rule_selected),
                rule.title_pattern.clone().unwrap_or_default(),
                128,
            ),
            RuleField::InitialSize => (
                EditTarget::RuleInitialSize(self.rule_selected),
                rule.initial_size
                    .map(|(w, h)| format!("{w}x{h}"))
                    .unwrap_or_default(),
                24,
            ),
            _ => return,
        };
        self.editing = Some(EditState::new(target, field.label(), initial, max_len));
        self.set_status(
            StatusLevel::Info,
            format!("Editing {} — Enter to apply, Esc to cancel", field.label()),
        );
    }

    fn adjust_selected_rule_field(&mut self, delta: i32) {
        let field = RuleField::from_index(self.rule_field_selected);
        let Some(rule) = self.config.rules.get_mut(self.rule_selected) else {
            return;
        };
        let id = rule.id.clone();

        let summary = match field {
            RuleField::Enabled => {
                rule.enabled = !rule.enabled;
                format!(
                    "Rule '{id}' {}",
                    if rule.enabled { "enabled" } else { "disabled" }
                )
            }
            RuleField::MatchMode => {
                rule.match_mode = match rule.match_mode {
                    MatchMode::Glob => MatchMode::Regex,
                    MatchMode::Regex => MatchMode::Glob,
                };
                format!("Rule '{id}' match_mode → {:?}", rule.match_mode)
            }
            RuleField::Floating => {
                rule.floating = cycle_opt_bool(rule.floating, delta);
                format!(
                    "Rule '{id}' floating → {}",
                    format_opt_bool(rule.floating, "float", "tile")
                )
            }
            RuleField::Workspace => {
                rule.workspace = if delta >= 0 {
                    match rule.workspace {
                        None => Some(1),
                        Some(w) if w < 9 => Some(w + 1),
                        Some(_) => None,
                    }
                } else {
                    match rule.workspace {
                        None => Some(9),
                        Some(w) if w > 1 => Some(w - 1),
                        Some(_) => None,
                    }
                };
                let shown = rule
                    .workspace
                    .map(|w| format!("WS {w}"))
                    .unwrap_or_else(|| "(auto)".into());
                format!("Rule '{id}' workspace → {shown}")
            }
            RuleField::Opacity => {
                let next = if delta >= 0 {
                    match rule.opacity {
                        None => Some(1.0),
                        Some(v) => Some(round_hundredths((v + 0.05).clamp(0.10, 1.00))),
                    }
                } else {
                    match rule.opacity {
                        None => Some(0.95),
                        Some(v) if v <= 0.10 + 1e-4 => None,
                        Some(v) => Some(round_hundredths((v - 0.05).clamp(0.10, 1.00))),
                    }
                };
                if next == rule.opacity {
                    return;
                }
                rule.opacity = next;
                let shown = next
                    .map(|o| format!("{o:.2}"))
                    .unwrap_or_else(|| "(inherit)".into());
                format!("Rule '{id}' opacity → {shown}")
            }
            RuleField::Scratchpad => {
                rule.scratchpad = cycle_opt_bool(rule.scratchpad, delta);
                format!(
                    "Rule '{id}' scratchpad → {}",
                    format_opt_bool(rule.scratchpad, "yes", "no")
                )
            }
            RuleField::Id | RuleField::AppIdPattern | RuleField::TitlePattern | RuleField::InitialSize => {
                self.set_status(
                    StatusLevel::Info,
                    format!("Press Enter to edit {}", field.label()),
                );
                return;
            }
        };

        self.dirty = true;
        self.dispatch_rules_update(summary);
    }

    fn clear_selected_rule_field(&mut self) {
        let field = RuleField::from_index(self.rule_field_selected);
        let Some(rule) = self.config.rules.get_mut(self.rule_selected) else {
            return;
        };
        let id = rule.id.clone();

        let cleared = match field {
            RuleField::AppIdPattern => rule.app_id_pattern.take().is_some(),
            RuleField::TitlePattern => rule.title_pattern.take().is_some(),
            RuleField::Floating => rule.floating.take().is_some(),
            RuleField::Workspace => rule.workspace.take().is_some(),
            RuleField::Opacity => rule.opacity.take().is_some(),
            RuleField::InitialSize => rule.initial_size.take().is_some(),
            RuleField::Scratchpad => rule.scratchpad.take().is_some(),
            RuleField::Id | RuleField::Enabled | RuleField::MatchMode => false,
        };

        if cleared {
            self.dirty = true;
            self.dispatch_rules_update(format!("Cleared '{}' on rule '{id}'", field.label()));
        }
    }

    fn dispatch_rules_update(&mut self, summary: String) {
        let req = IpcRequest::SetWindowRules(self.config.rules.clone());
        self.dispatch_live_mutation(req, summary);
    }

    // -------------------------------------------------------------------------
    // Shared IPC dispatch & global config actions
    // -------------------------------------------------------------------------

    /// Dispatches a live IPC mutation when connected, or updates local offline state gracefully.
    fn dispatch_live_mutation(&mut self, request: IpcRequest, summary: String) {
        if self.connection_mode == ConnectionMode::Connected {
            match self.ipc.send_request(request) {
                Ok(_) => self.set_status(StatusLevel::Success, format!("{summary} [live IPC]")),
                Err(err) => {
                    if !self.ipc.is_connected() {
                        self.connection_mode = ConnectionMode::Offline;
                    }
                    self.set_status(
                        StatusLevel::Warning,
                        format!("{summary} (IPC failed: {err})"),
                    );
                }
            }
        } else {
            self.set_status(
                StatusLevel::Info,
                format!("{summary} [offline — press 's' to save]"),
            );
        }
    }

    fn action_save_config(&mut self) {
        if self.connection_mode == ConnectionMode::Connected {
            match self.ipc.send_request(IpcRequest::SaveConfig) {
                Ok(_) => {
                    self.dirty = false;
                    self.set_status(StatusLevel::Success, "Saved config via compositor IPC");
                }
                Err(err) => {
                    if !self.ipc.is_connected() {
                        self.connection_mode = ConnectionMode::Offline;
                    }
                    self.set_status(
                        StatusLevel::Error,
                        format!("IPC SaveConfig failed: {err} (press 's' again to save locally)"),
                    );
                }
            }
        } else {
            match self.config.save(&self.config_path) {
                Ok(()) => {
                    self.dirty = false;
                    self.set_status(
                        StatusLevel::Success,
                        format!("Saved config to {} (offline)", self.config_path.display()),
                    );
                }
                Err(err) => {
                    self.set_status(StatusLevel::Error, format!("Failed to save config: {err}"));
                }
            }
        }
    }

    fn action_reload_config(&mut self) {
        if self.connection_mode == ConnectionMode::Connected {
            match self.ipc.send_request(IpcRequest::ReloadConfig) {
                Ok(_) => {
                    self.set_status(StatusLevel::Info, "Requested config reload from compositor");
                }
                Err(err) => {
                    if !self.ipc.is_connected() {
                        self.connection_mode = ConnectionMode::Offline;
                    }
                    self.set_status(StatusLevel::Error, format!("IPC ReloadConfig failed: {err}"));
                }
            }
        } else {
            match WmConfig::load_or_default(&self.config_path) {
                Ok(config) => {
                    self.config = config;
                    self.dirty = false;
                    self.sync_dynamic_bounds();
                    self.set_status(
                        StatusLevel::Info,
                        format!(
                            "Reloaded config from {} (offline)",
                            self.config_path.display()
                        ),
                    );
                }
                Err(err) => {
                    self.set_status(StatusLevel::Error, format!("Failed to reload config: {err}"));
                }
            }
        }
    }

    fn action_reconnect_ipc(&mut self) {
        match self.ipc.connect() {
            Ok(sync) => {
                self.config = sync.config;
                self.snapshot = sync.snapshot;
                self.connection_mode = sync.mode;
                self.dirty = false;
                self.sync_dynamic_bounds();
                self.set_status(StatusLevel::Success, sync.status_note);
            }
            Err(err) => {
                self.connection_mode = ConnectionMode::Offline;
                self.set_status(
                    StatusLevel::Warning,
                    format!("Reconnect failed ({err}) — staying OFFLINE (TOML)"),
                );
            }
        }
    }
}

fn ensure_theme_present(themes: &mut Vec<String>, name: &str) {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return;
    }
    if !themes.iter().any(|t| t == trimmed) {
        themes.push(trimmed.to_string());
        themes.sort();
    }
}

fn cycle_theme(themes: &[String], current: &str, delta: i32) -> String {
    if themes.is_empty() {
        return current.to_string();
    }
    let idx = themes.iter().position(|t| t == current);
    let next_idx = match idx {
        Some(i) if delta >= 0 => (i + 1) % themes.len(),
        Some(i) => (i + themes.len() - 1) % themes.len(),
        None if delta >= 0 => 0,
        None => themes.len() - 1,
    };
    themes[next_idx].clone()
}

pub fn format_opt_bool(val: Option<bool>, true_label: &'static str, false_label: &'static str) -> &'static str {
    match val {
        None => "(unset)",
        Some(true) => true_label,
        Some(false) => false_label,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::path::Path;
    use std::rc::Rc;
    use wm_ipc::{CursorSource, MonitorInfo, Rect, WindowInfo};

    #[derive(Default)]
    struct MockState {
        connected: bool,
        sent_requests: Vec<IpcRequest>,
        incoming: Vec<ServerMessage>,
        reconnect_result: Option<Result<InitialSync, String>>,
    }

    struct MockIpcBridge {
        socket: PathBuf,
        state: Rc<RefCell<MockState>>,
        next_id: u64,
    }

    impl MockIpcBridge {
        fn new(connected: bool) -> (Self, Rc<RefCell<MockState>>) {
            let state = Rc::new(RefCell::new(MockState {
                connected,
                ..Default::default()
            }));
            (
                Self {
                    socket: PathBuf::from("/tmp/mock-wm.sock"),
                    state: Rc::clone(&state),
                    next_id: 1,
                },
                state,
            )
        }
    }

    impl IpcBridge for MockIpcBridge {
        fn is_connected(&self) -> bool {
            self.state.borrow().connected
        }

        fn socket_path(&self) -> &Path {
            &self.socket
        }

        fn connect(&mut self) -> Result<InitialSync, String> {
            let mut st = self.state.borrow_mut();
            if let Some(res) = st.reconnect_result.take() {
                st.connected = res.is_ok();
                return res;
            }
            st.connected = true;
            Ok(InitialSync {
                config: WmConfig::default(),
                snapshot: None,
                mode: ConnectionMode::Connected,
                status_note: "Reconnected".into(),
            })
        }

        fn send_request(&mut self, request: IpcRequest) -> Result<u64, String> {
            let mut st = self.state.borrow_mut();
            if !st.connected {
                return Err("mock disconnected".into());
            }
            st.sent_requests.push(request);
            let id = self.next_id;
            self.next_id += 1;
            Ok(id)
        }

        fn poll_messages(&mut self) -> Result<Vec<ServerMessage>, String> {
            let mut st = self.state.borrow_mut();
            Ok(std::mem::take(&mut st.incoming))
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.handle_key_event(key(KeyCode::Char(ch)));
        }
    }

    fn make_test_app(connected: bool) -> (App, Rc<RefCell<MockState>>) {
        let (bridge, state) = MockIpcBridge::new(connected);
        let sync = InitialSync {
            config: WmConfig::default(),
            snapshot: if connected {
                Some(StateSnapshot {
                    monitors: vec![MonitorInfo {
                        id: 1,
                        name: "DP-1".into(),
                        geometry: Rect::new(0, 0, 1920, 1080),
                        scale: 1.0,
                        active_workspace: 1,
                        focused: true,
                    }],
                    workspaces: vec![
                        WorkspaceInfo {
                            id: 1,
                            name: "1".into(),
                            monitor: "DP-1".into(),
                            layout: LayoutKind::MasterStack,
                            active: true,
                            window_count: 3,
                            scroll_offset: 0.0,
                        },
                        WorkspaceInfo {
                            id: 2,
                            name: "2".into(),
                            monitor: "DP-1".into(),
                            layout: LayoutKind::Dwindle,
                            active: false,
                            window_count: 1,
                            scroll_offset: 0.0,
                        },
                    ],
                    windows: vec![WindowInfo {
                        id: 10,
                        app_id: "foot".into(),
                        title: "terminal".into(),
                        workspace: 1,
                        monitor: "DP-1".into(),
                        geometry: Rect::new(0, 0, 900, 1000),
                        floating: false,
                        fullscreen: false,
                        scratchpad: false,
                        focused: true,
                        opacity: 1.0,
                    }],
                    focused_window: Some(10),
                    active_submap: String::new(),
                    active_cursor_source: CursorSource::Pointer,
                    scratchpad_visible: false,
                    config: WmConfig::default(),
                })
            } else {
                None
            },
            mode: if connected {
                ConnectionMode::Connected
            } else {
                ConnectionMode::Offline
            },
            status_note: "Test init".into(),
        };
        let themes = vec![
            "Adwaita".to_string(),
            "Bibata-Modern".to_string(),
            "default".to_string(),
            "dot-cursor".to_string(),
        ];
        let app = App::from_initial_sync_with_themes(
            Box::new(bridge),
            PathBuf::from("/tmp/crabwm-test-unused.toml"),
            sync,
            themes,
        );
        (app, state)
    }

    #[test]
    fn tab_switching_with_tab_backtab_and_number_keys() {
        let (mut app, _) = make_test_app(true);
        assert_eq!(app.active_tab, Tab::Appearance);

        app.handle_key_event(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::Workspaces);

        app.handle_key_event(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::Input);

        app.handle_key_event(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::WindowRules);

        app.handle_key_event(key(KeyCode::Tab));
        assert_eq!(app.active_tab, Tab::Appearance);

        app.handle_key_event(key(KeyCode::BackTab));
        assert_eq!(app.active_tab, Tab::WindowRules);

        app.handle_key_event(key(KeyCode::Char('2')));
        assert_eq!(app.active_tab, Tab::Workspaces);

        app.handle_key_event(key(KeyCode::Char('3')));
        assert_eq!(app.active_tab, Tab::Input);

        app.handle_key_event(key(KeyCode::Char('4')));
        assert_eq!(app.active_tab, Tab::WindowRules);

        app.handle_key_event(key(KeyCode::Char('1')));
        assert_eq!(app.active_tab, Tab::Appearance);
    }

    #[test]
    fn appearance_mutations_update_config_and_dispatch_patch_appearance() {
        let (mut app, mock) = make_test_app(true);
        assert!(!app.dirty);

        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.appearance.border_width, 3);
        assert!(app.dirty);
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::PatchAppearance(a)) if a.border_width == 3
        ));

        app.appearance_selected = AppearanceField::InnerGap as usize;
        app.handle_key_event(key(KeyCode::Char('-')));
        assert_eq!(app.config.appearance.inner_gap, 7);

        app.appearance_selected = AppearanceField::OuterGap as usize;
        app.handle_key_event(key(KeyCode::Char('+')));
        assert_eq!(app.config.appearance.outer_gap, 13);

        app.appearance_selected = AppearanceField::ActiveOpacity as usize;
        app.handle_key_event(key(KeyCode::Left));
        assert!((app.config.appearance.active_opacity - 0.95).abs() < 1e-5);
        for _ in 0..30 {
            app.handle_key_event(key(KeyCode::Left));
        }
        assert!((app.config.appearance.active_opacity - 0.10).abs() < 1e-5);
        for _ in 0..30 {
            app.handle_key_event(key(KeyCode::Right));
        }
        assert!((app.config.appearance.active_opacity - 1.00).abs() < 1e-5);

        app.appearance_selected = AppearanceField::InactiveOpacity as usize;
        app.handle_key_event(key(KeyCode::Left));
        assert!((app.config.appearance.inactive_opacity - 0.89).abs() < 1e-5);

        app.appearance_selected = AppearanceField::AnimationsEnabled as usize;
        app.handle_key_event(key(KeyCode::Char(' ')));
        assert!(!app.config.appearance.animations_enabled);

        app.appearance_selected = AppearanceField::AnimationDurationMs as usize;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.appearance.animation_duration_ms, 170);
        app.handle_key_event(key(KeyCode::Left));
        assert_eq!(app.config.appearance.animation_duration_ms, 160);

        assert!(mock
            .borrow()
            .sent_requests
            .iter()
            .all(|r| matches!(r, IpcRequest::PatchAppearance(_))));
    }

    #[test]
    fn hex_color_validation_and_inline_editing() {
        assert_eq!(
            normalize_and_validate_hex_color("#aabbcc").unwrap(),
            "#AABBCCFF"
        );
        assert_eq!(
            normalize_and_validate_hex_color("112233cc").unwrap(),
            "#112233CC"
        );
        assert!(normalize_and_validate_hex_color("#12345").is_err());
        assert!(normalize_and_validate_hex_color("#GGGGGGFF").is_err());
        assert!(normalize_and_validate_hex_color("").is_err());

        let (mut app, mock) = make_test_app(true);
        app.appearance_selected = AppearanceField::ActiveBorderColor as usize;

        app.handle_key_event(key(KeyCode::Enter));
        assert!(app.editing.is_some());

        app.handle_key_event(key(KeyCode::Char('q')));
        assert!(!app.should_quit);

        app.handle_key_event(key(KeyCode::Enter));
        assert!(app.editing.is_some());
        assert!(app.editing.as_ref().unwrap().error.is_some());
        assert!(mock.borrow().sent_requests.is_empty());

        let original = app.config.appearance.active_border_color.clone();
        app.handle_key_event(key(KeyCode::Esc));
        assert!(app.editing.is_none());
        assert_eq!(app.config.appearance.active_border_color, original);

        app.handle_key_event(key(KeyCode::Enter));
        app.handle_key_event(ctrl('u'));
        type_text(&mut app, "#cba6f7");
        app.handle_key_event(key(KeyCode::Enter));

        assert!(app.editing.is_none());
        assert_eq!(app.config.appearance.active_border_color, "#CBA6F7FF");
        assert!(app.dirty);
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::PatchAppearance(a)) if a.active_border_color == "#CBA6F7FF"
        ));
    }

    #[test]
    fn workspace_mode_global_params_and_per_workspace_layout_cycling() {
        let (mut app, mock) = make_test_app(true);
        app.handle_key_event(key(KeyCode::Char('2')));
        assert_eq!(app.active_tab, Tab::Workspaces);

        app.workspace_selected = 0;
        app.handle_key_event(key(KeyCode::Char(' ')));
        assert_eq!(app.config.workspaces.mode, WorkspaceMode::Shared);
        assert_eq!(
            mock.borrow().sent_requests.last(),
            Some(&IpcRequest::SetWorkspaceMode {
                mode: WorkspaceMode::Shared
            })
        );

        app.workspace_selected = 1;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.workspaces.default_layout, LayoutKind::Dwindle);
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::PatchWorkspaceConfig(w)) if w.default_layout == LayoutKind::Dwindle
        ));

        app.workspace_selected = 2;
        app.handle_key_event(key(KeyCode::Right));
        assert!((app.config.workspaces.master_ratio - 0.60).abs() < 1e-5);

        app.workspace_selected = 3;
        app.handle_key_event(key(KeyCode::Left));
        assert!((app.config.workspaces.scroll_column_width_ratio - 0.50).abs() < 1e-5);

        app.workspace_selected = WorkspaceRow::GLOBAL_COUNT;
        app.handle_key_event(key(KeyCode::Char(' ')));
        assert_eq!(
            app.config.workspaces.workspace_layouts.get(&1),
            Some(&LayoutKind::Dwindle)
        );
        assert_eq!(
            mock.borrow().sent_requests.last(),
            Some(&IpcRequest::SetWorkspaceLayout {
                workspace: 1,
                layout: LayoutKind::Dwindle,
            })
        );

        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(
            app.config.workspaces.workspace_layouts.get(&1),
            Some(&LayoutKind::Scrolling)
        );

        app.handle_key_event(key(KeyCode::Left));
        assert_eq!(
            app.config.workspaces.workspace_layouts.get(&1),
            Some(&LayoutKind::Dwindle)
        );

        app.handle_key_event(key(KeyCode::Backspace));
        assert!(!app.config.workspaces.workspace_layouts.contains_key(&1));
        assert_eq!(
            mock.borrow().sent_requests.last(),
            Some(&IpcRequest::SetWorkspaceLayout {
                workspace: 1,
                layout: app.config.workspaces.default_layout,
            })
        );
    }

    #[test]
    fn input_and_cursor_theme_size_xkb_updates_dispatch_patch_input_config() {
        let (mut app, mock) = make_test_app(true);
        app.handle_key_event(key(KeyCode::Char('3')));
        assert_eq!(app.active_tab, Tab::Input);
        assert_eq!(app.input_pane, InputPane::Settings);

        // 0: Pointer Cursor Theme ("default" -> Right -> "dot-cursor")
        app.input_selected = InputField::CursorTheme as usize;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.input.cursor_theme, "dot-cursor");
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::PatchInputConfig(i)) if i.cursor_theme == "dot-cursor"
        ));

        // 1: Pointer Cursor Size (24 -> Right -> 26, clamped 8..=96)
        app.input_selected = InputField::CursorSize as usize;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.input.cursor_size, 26);
        for _ in 0..60 {
            app.handle_key_event(key(KeyCode::Right));
        }
        assert_eq!(app.config.input.cursor_size, 96);
        for _ in 0..60 {
            app.handle_key_event(key(KeyCode::Left));
        }
        assert_eq!(app.config.input.cursor_size, 8);

        // 2: Tablet Cursor Theme inline custom edit
        app.input_selected = InputField::TabletCursorTheme as usize;
        app.handle_key_event(key(KeyCode::Enter));
        app.handle_key_event(ctrl('u'));
        type_text(&mut app, "wacom-crosshair");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(app.config.input.tablet_cursor_theme, "wacom-crosshair");
        assert!(app.cursor_themes.contains(&"wacom-crosshair".to_string()));
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::PatchInputConfig(i)) if i.tablet_cursor_theme == "wacom-crosshair"
        ));

        // 3: Tablet Cursor Size (16 -> +2 -> 18)
        app.input_selected = InputField::TabletCursorSize as usize;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.input.tablet_cursor_size, 18);

        // 4: XKB Layout inline edit ("us" -> "us,tr")
        app.input_selected = InputField::XkbLayout as usize;
        app.handle_key_event(key(KeyCode::Enter));
        app.handle_key_event(ctrl('u'));
        type_text(&mut app, "us,tr");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(app.config.input.xkb_layout, "us,tr");

        // 7 & 8: Repeat Rate & Repeat Delay
        app.input_selected = InputField::RepeatRate as usize;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.input.repeat_rate, 36);

        app.input_selected = InputField::RepeatDelay as usize;
        app.handle_key_event(key(KeyCode::Left));
        assert_eq!(app.config.input.repeat_delay, 225);

        assert!(mock
            .borrow()
            .sent_requests
            .iter()
            .all(|r| matches!(r, IpcRequest::PatchInputConfig(_))));
    }

    #[test]
    fn keybind_add_edit_modifiers_action_and_delete_dispatch_set_keybinds() {
        let (mut app, mock) = make_test_app(true);
        app.handle_key_event(key(KeyCode::Char('3')));
        app.handle_key_event(key(KeyCode::Char('f')));
        assert_eq!(app.input_pane, InputPane::Keybinds);

        let initial_len = app.config.keybinds.len();

        // Add new keybind ('a')
        app.handle_key_event(key(KeyCode::Char('a')));
        assert_eq!(app.config.keybinds.len(), initial_len + 1);
        assert_eq!(app.keybind_selected, initial_len);
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::SetKeybinds(k)) if k.len() == initial_len + 1
        ));

        // Cycle modifiers ('m'): [Super] -> [Super, Shift] -> [Alt] -> []
        app.handle_key_event(key(KeyCode::Char('m')));
        assert_eq!(
            app.config.keybinds[app.keybind_selected].modifiers,
            vec![ModifierKey::Super, ModifierKey::Shift]
        );
        app.handle_key_event(key(KeyCode::Char('m')));
        assert_eq!(
            app.config.keybinds[app.keybind_selected].modifiers,
            vec![ModifierKey::Alt]
        );
        app.handle_key_event(key(KeyCode::Char('m')));
        assert!(app.config.keybinds[app.keybind_selected].modifiers.is_empty());

        // Edit key ('e') -> "p"
        app.handle_key_event(key(KeyCode::Char('e')));
        app.handle_key_event(ctrl('u'));
        type_text(&mut app, "p");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(app.config.keybinds[app.keybind_selected].key, "p");

        // Edit submap ('u') -> "launch"
        app.handle_key_event(key(KeyCode::Char('u')));
        app.handle_key_event(ctrl('u'));
        type_text(&mut app, "launch");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(app.config.keybinds[app.keybind_selected].submap, "launch");

        // Edit Spawn command ('x') -> "fuzzel"
        app.handle_key_event(key(KeyCode::Char('x')));
        app.handle_key_event(ctrl('u'));
        type_text(&mut app, "fuzzel");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(
            app.config.keybinds[app.keybind_selected].action,
            KeyAction::Spawn("fuzzel".into())
        );

        // Cycle action ('Enter'): Spawn -> CloseFocused
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(
            app.config.keybinds[app.keybind_selected].action,
            KeyAction::CloseFocused
        );

        // Delete keybind ('d')
        app.handle_key_event(key(KeyCode::Char('d')));
        assert_eq!(app.config.keybinds.len(), initial_len);
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::SetKeybinds(k)) if k.len() == initial_len
        ));
        assert!(mock
            .borrow()
            .sent_requests
            .iter()
            .all(|r| matches!(r, IpcRequest::SetKeybinds(_))));
    }

    #[test]
    fn window_rules_add_toggle_edit_and_delete_dispatch_set_window_rules() {
        assert_eq!(parse_initial_size("").unwrap(), None);
        assert_eq!(parse_initial_size("960x640").unwrap(), Some((960, 640)));
        assert_eq!(parse_initial_size("1280 X 720").unwrap(), Some((1280, 720)));
        assert!(parse_initial_size("bad").is_err());
        assert!(parse_initial_size("0x640").is_err());

        let (mut app, mock) = make_test_app(true);
        app.handle_key_event(key(KeyCode::Char('4')));
        assert_eq!(app.active_tab, Tab::WindowRules);
        assert_eq!(app.rules_pane, RulesPane::List);

        let initial_len = app.config.rules.len();

        // Add new rule ('a') -> auto-generates unique "rule-1"
        app.handle_key_event(key(KeyCode::Char('a')));
        assert_eq!(app.config.rules.len(), initial_len + 1);
        assert_eq!(app.rule_selected, initial_len);
        assert_eq!(app.config.rules[app.rule_selected].id, "rule-1");
        assert!(matches!(
            mock.borrow().sent_requests.last(),
            Some(IpcRequest::SetWindowRules(r)) if r.len() == initial_len + 1
        ));

        // Toggle enabled directly from list ('Space')
        app.handle_key_event(key(KeyCode::Char(' ')));
        assert!(!app.config.rules[app.rule_selected].enabled);
        app.handle_key_event(key(KeyCode::Char(' ')));
        assert!(app.config.rules[app.rule_selected].enabled);

        // Enter detail pane
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(app.rules_pane, RulesPane::Detail);

        // MatchMode: Glob -> Regex
        app.rule_field_selected = RuleField::MatchMode as usize;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.rules[app.rule_selected].match_mode, MatchMode::Regex);

        // AppIdPattern inline edit
        app.rule_field_selected = RuleField::AppIdPattern as usize;
        app.handle_key_event(key(KeyCode::Enter));
        app.handle_key_event(ctrl('u'));
        type_text(&mut app, "^firefox$");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(
            app.config.rules[app.rule_selected].app_id_pattern.as_deref(),
            Some("^firefox$")
        );

        // TitlePattern inline edit -> empty clears to None
        app.rule_field_selected = RuleField::TitlePattern as usize;
        app.handle_key_event(key(KeyCode::Enter));
        type_text(&mut app, "Picture-in-Picture");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(
            app.config.rules[app.rule_selected].title_pattern.as_deref(),
            Some("Picture-in-Picture")
        );
        app.handle_key_event(key(KeyCode::Enter));
        app.handle_key_event(ctrl('u'));
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(app.config.rules[app.rule_selected].title_pattern, None);

        // Floating tri-state: Some(true) -> Some(false) -> None
        app.rule_field_selected = RuleField::Floating as usize;
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.rules[app.rule_selected].floating, Some(false));
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.rules[app.rule_selected].floating, None);

        // Workspace: None -> Some(1) -> Some(2)
        app.rule_field_selected = RuleField::Workspace as usize;
        app.handle_key_event(key(KeyCode::Right));
        app.handle_key_event(key(KeyCode::Right));
        assert_eq!(app.config.rules[app.rule_selected].workspace, Some(2));

        // Opacity: None -> Left -> Some(0.95) -> Left -> Some(0.90)
        app.rule_field_selected = RuleField::Opacity as usize;
        app.handle_key_event(key(KeyCode::Left));
        assert_eq!(app.config.rules[app.rule_selected].opacity, Some(0.95));
        app.handle_key_event(key(KeyCode::Left));
        assert_eq!(app.config.rules[app.rule_selected].opacity, Some(0.90));

        // InitialSize inline edit ("1024x768")
        app.rule_field_selected = RuleField::InitialSize as usize;
        app.handle_key_event(key(KeyCode::Enter));
        type_text(&mut app, "1024x768");
        app.handle_key_event(key(KeyCode::Enter));
        assert_eq!(
            app.config.rules[app.rule_selected].initial_size,
            Some((1024, 768))
        );

        // Scratchpad tri-state: None -> Some(true)
        app.rule_field_selected = RuleField::Scratchpad as usize;
        app.handle_key_event(key(KeyCode::Char(' ')));
        assert_eq!(app.config.rules[app.rule_selected].scratchpad, Some(true));

        // Delete rule ('Delete')
        app.handle_key_event(key(KeyCode::Delete));
        assert_eq!(app.config.rules.len(), initial_len);
        assert!(mock
            .borrow()
            .sent_requests
            .iter()
            .all(|r| matches!(r, IpcRequest::SetWindowRules(_))));
    }

    #[test]
    fn save_reload_ipc_events_and_offline_toml_persistence() {
        let (mut app, mock) = make_test_app(true);
        app.handle_key_event(key(KeyCode::Right));
        assert!(app.dirty);

        app.handle_key_event(key(KeyCode::Char('s')));
        assert!(!app.dirty);
        assert_eq!(
            mock.borrow().sent_requests.last(),
            Some(&IpcRequest::SaveConfig)
        );

        app.handle_key_event(key(KeyCode::Char('r')));
        assert_eq!(
            mock.borrow().sent_requests.last(),
            Some(&IpcRequest::ReloadConfig)
        );

        let mut reloaded_cfg = WmConfig::default();
        reloaded_cfg.appearance.inner_gap = 20;
        mock.borrow_mut().incoming.push(ServerMessage::Event {
            event: IpcEvent::ConfigReloaded(reloaded_cfg),
        });
        mock.borrow_mut().incoming.push(ServerMessage::Event {
            event: IpcEvent::FocusChanged { window_id: None },
        });
        app.poll_ipc();
        assert_eq!(app.config.appearance.inner_gap, 20);
        assert_eq!(app.snapshot.as_ref().unwrap().focused_window, None);

        let (mut offline_app, _) = make_test_app(false);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let tmp_path = std::env::temp_dir().join(format!(
            "crabwm-tui-offline-{}-{nanos}.toml",
            std::process::id()
        ));
        offline_app.config_path = tmp_path.clone();

        offline_app.handle_key_event(key(KeyCode::Right));
        assert_eq!(offline_app.config.appearance.border_width, 3);
        offline_app.handle_key_event(key(KeyCode::Char('s')));
        assert!(!offline_app.dirty);
        assert!(tmp_path.exists());

        offline_app.config.appearance.border_width = 9;
        offline_app.handle_key_event(key(KeyCode::Char('r')));
        assert_eq!(offline_app.config.appearance.border_width, 3);

        let _ = std::fs::remove_file(&tmp_path);
    }
}
