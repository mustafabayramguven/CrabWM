//! TOML configuration schema (`~/.config/wm/config.toml`) and persistence helpers.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::types::{LayoutKind, WorkspaceMode};

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to write config file {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse TOML config: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("failed to serialize TOML config: {0}")]
    Serialize(#[from] toml::ser::Error),
}

/// Visual appearance, border styling, gaps, opacity, and animation settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppearanceConfig {
    pub border_width: u32,
    pub active_border_color: String,
    pub inactive_border_color: String,
    pub background_color: String,
    pub inner_gap: i32,
    pub outer_gap: i32,
    pub active_opacity: f32,
    pub inactive_opacity: f32,
    pub animations_enabled: bool,
    pub animation_duration_ms: u32,
}

impl Default for AppearanceConfig {
    fn default() -> Self {
        Self {
            border_width: 2,
            active_border_color: "#89B4FAFF".to_string(),
            inactive_border_color: "#45475AFF".to_string(),
            background_color: "#1E1E2EFF".to_string(),
            inner_gap: 8,
            outer_gap: 12,
            active_opacity: 1.0,
            inactive_opacity: 0.94,
            animations_enabled: true,
            animation_duration_ms: 160,
        }
    }
}

/// Parse `#RRGGBB` or `#RRGGBBAA` into normalized `[r, g, b, a]` floats in `0.0..=1.0`.
pub fn parse_hex_rgba(hex: &str) -> [f32; 4] {
    let trimmed = hex.trim().trim_start_matches('#');
    let parse_byte = |range: std::ops::Range<usize>| -> Option<u8> {
        u8::from_str_radix(trimmed.get(range)?, 16).ok()
    };

    match trimmed.len() {
        6 => {
            let r = parse_byte(0..2).unwrap_or(0x30) as f32 / 255.0;
            let g = parse_byte(2..4).unwrap_or(0x30) as f32 / 255.0;
            let b = parse_byte(4..6).unwrap_or(0x40) as f32 / 255.0;
            [r, g, b, 1.0]
        }
        8 => {
            let r = parse_byte(0..2).unwrap_or(0x30) as f32 / 255.0;
            let g = parse_byte(2..4).unwrap_or(0x30) as f32 / 255.0;
            let b = parse_byte(4..6).unwrap_or(0x40) as f32 / 255.0;
            let a = parse_byte(6..8).unwrap_or(0xFF) as f32 / 255.0;
            [r, g, b, a]
        }
        _ => [0.12, 0.12, 0.18, 1.0],
    }
}

mod u32_key_map {
    use std::collections::BTreeMap;
    use std::fmt;

    use serde::de::{self, Deserializer, MapAccess, Visitor};
    use serde::ser::{SerializeMap, Serializer};
    use serde::{Deserialize, Serialize};

    pub fn serialize<V, S>(map: &BTreeMap<u32, V>, serializer: S) -> Result<S::Ok, S::Error>
    where
        V: Serialize,
        S: Serializer,
    {
        let mut ser_map = serializer.serialize_map(Some(map.len()))?;
        for (k, v) in map {
            ser_map.serialize_entry(&k.to_string(), v)?;
        }
        ser_map.end()
    }

    pub fn deserialize<'de, V, D>(deserializer: D) -> Result<BTreeMap<u32, V>, D::Error>
    where
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        struct U32KeyMapVisitor<V>(std::marker::PhantomData<V>);

        impl<'de, V: Deserialize<'de>> Visitor<'de> for U32KeyMapVisitor<V> {
            type Value = BTreeMap<u32, V>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a map with u32 or stringified u32 keys")
            }

            fn visit_map<M>(self, mut access: M) -> Result<Self::Value, M::Error>
            where
                M: MapAccess<'de>,
            {
                let mut map = BTreeMap::new();
                while let Some((key_str, value)) = access.next_entry::<String, V>()? {
                    let key = key_str
                        .parse::<u32>()
                        .map_err(|_| de::Error::custom(format!("invalid u32 key: {key_str}")))?;
                    map.insert(key, value);
                }
                Ok(map)
            }
        }

        deserializer.deserialize_map(U32KeyMapVisitor(std::marker::PhantomData))
    }
}

/// Workspace allocation model and per-workspace layout parameters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceConfig {
    pub mode: WorkspaceMode,
    pub default_layout: LayoutKind,
    pub master_ratio: f32,
    pub scroll_column_width_ratio: f32,
    #[serde(with = "u32_key_map")]
    pub workspace_layouts: BTreeMap<u32, LayoutKind>,
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            mode: WorkspaceMode::PerMonitor,
            default_layout: LayoutKind::MasterStack,
            master_ratio: 0.55,
            scroll_column_width_ratio: 0.55,
            workspace_layouts: BTreeMap::new(),
        }
    }
}

/// XKB keyboard settings and independent Pointer vs. Graphics Tablet Xcursor themes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InputConfig {
    pub xkb_layout: String,
    pub xkb_variant: String,
    pub xkb_options: String,
    pub repeat_rate: i32,
    pub repeat_delay: i32,
    /// Standard mouse / touchpad Xcursor theme name.
    pub cursor_theme: String,
    /// Standard mouse / touchpad Xcursor pixel size.
    pub cursor_size: u32,
    /// Graphics tablet stylus Xcursor theme name (e.g. `"dot-cursor"`).
    pub tablet_cursor_theme: String,
    /// Graphics tablet stylus Xcursor pixel size (e.g. `16`).
    pub tablet_cursor_size: u32,
}

impl Default for InputConfig {
    fn default() -> Self {
        Self {
            xkb_layout: "us".to_string(),
            xkb_variant: String::new(),
            xkb_options: String::new(),
            repeat_rate: 35,
            repeat_delay: 250,
            cursor_theme: "default".to_string(),
            cursor_size: 24,
            tablet_cursor_theme: "dot-cursor".to_string(),
            tablet_cursor_size: 16,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModifierKey {
    Super,
    Shift,
    Ctrl,
    Alt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// Actions triggerable by keybinds or `IpcRequest::DispatchAction`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "arg", rename_all = "snake_case")]
pub enum KeyAction {
    Spawn(String),
    CloseFocused,
    FocusNext,
    FocusPrev,
    FocusDirection(Direction),
    SwapMaster,
    MoveDirection(Direction),
    SwitchWorkspace(u32),
    MoveToWorkspace(u32),
    SetLayout(LayoutKind),
    CycleLayout,
    ToggleFloating,
    ToggleFullscreen,
    ToggleScratchpad,
    MoveToScratchpad,
    ResizeDelta { dw: i32, dh: i32 },
    ScrollViewport(i32),
    EnterSubmap(String),
    ExitSubmap,
    ToggleAltTab,
    ReloadConfig,
    Quit,
}

/// Single keybinding definition scoped to an optional submap (`""` = default/normal mode).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct KeybindConfig {
    pub submap: String,
    pub modifiers: Vec<ModifierKey>,
    /// Case-insensitive XKB keysym name (e.g. `"Return"`, `"q"`, `"1"`, `"Tab"`, `"Escape"`).
    pub key: String,
    pub action: KeyAction,
}

impl Default for KeybindConfig {
    fn default() -> Self {
        Self {
            submap: String::new(),
            modifiers: Vec::new(),
            key: String::new(),
            action: KeyAction::ExitSubmap,
        }
    }
}

/// Pattern matching mode for `WindowRule`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchMode {
    #[default]
    Glob,
    Regex,
}

/// Declarative rule applied when a toplevel window opens or updates its `app_id` / `title`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowRule {
    pub id: String,
    pub enabled: bool,
    pub match_mode: MatchMode,
    pub app_id_pattern: Option<String>,
    pub title_pattern: Option<String>,
    pub floating: Option<bool>,
    pub workspace: Option<u32>,
    pub opacity: Option<f32>,
    pub initial_size: Option<(u32, u32)>,
    pub scratchpad: Option<bool>,
}

impl Default for WindowRule {
    fn default() -> Self {
        Self {
            id: "rule-1".to_string(),
            enabled: true,
            match_mode: MatchMode::Glob,
            app_id_pattern: None,
            title_pattern: None,
            floating: None,
            workspace: None,
            opacity: None,
            initial_size: None,
            scratchpad: None,
        }
    }
}

/// Root compositor configuration serialized to `~/.config/wm/config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WmConfig {
    pub appearance: AppearanceConfig,
    pub workspaces: WorkspaceConfig,
    pub input: InputConfig,
    pub keybinds: Vec<KeybindConfig>,
    pub rules: Vec<WindowRule>,
}

impl Default for WmConfig {
    fn default() -> Self {
        Self {
            appearance: AppearanceConfig::default(),
            workspaces: WorkspaceConfig::default(),
            input: InputConfig::default(),
            keybinds: default_keybinds(),
            rules: default_window_rules(),
        }
    }
}

pub fn default_keybinds() -> Vec<KeybindConfig> {
    use Direction::*;
    use KeyAction::*;
    use ModifierKey::*;

    let mut binds = vec![
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "Return".into(),
            action: Spawn("foot".into()),
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super, Shift],
            key: "q".into(),
            action: CloseFocused,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super, Shift],
            key: "e".into(),
            action: Quit,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "j".into(),
            action: FocusNext,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "k".into(),
            action: FocusPrev,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "h".into(),
            action: FocusDirection(Left),
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "l".into(),
            action: FocusDirection(Right),
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "space".into(),
            action: CycleLayout,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "f".into(),
            action: ToggleFullscreen,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super, Shift],
            key: "space".into(),
            action: ToggleFloating,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "minus".into(),
            action: ToggleScratchpad,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super, Shift],
            key: "minus".into(),
            action: MoveToScratchpad,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: "r".into(),
            action: EnterSubmap("resize".into()),
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Alt],
            key: "Tab".into(),
            action: ToggleAltTab,
        },
        KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super, Shift],
            key: "c".into(),
            action: ReloadConfig,
        },
        // Resize submap bindings
        KeybindConfig {
            submap: "resize".into(),
            modifiers: vec![],
            key: "h".into(),
            action: ResizeDelta { dw: -32, dh: 0 },
        },
        KeybindConfig {
            submap: "resize".into(),
            modifiers: vec![],
            key: "l".into(),
            action: ResizeDelta { dw: 32, dh: 0 },
        },
        KeybindConfig {
            submap: "resize".into(),
            modifiers: vec![],
            key: "k".into(),
            action: ResizeDelta { dw: 0, dh: -32 },
        },
        KeybindConfig {
            submap: "resize".into(),
            modifiers: vec![],
            key: "j".into(),
            action: ResizeDelta { dw: 0, dh: 32 },
        },
        KeybindConfig {
            submap: "resize".into(),
            modifiers: vec![],
            key: "Escape".into(),
            action: ExitSubmap,
        },
        KeybindConfig {
            submap: "resize".into(),
            modifiers: vec![],
            key: "Return".into(),
            action: ExitSubmap,
        },
    ];

    for ws in 1..=9 {
        binds.push(KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super],
            key: ws.to_string(),
            action: SwitchWorkspace(ws),
        });
        binds.push(KeybindConfig {
            submap: String::new(),
            modifiers: vec![Super, Shift],
            key: ws.to_string(),
            action: MoveToWorkspace(ws),
        });
    }

    binds
}

pub fn default_window_rules() -> Vec<WindowRule> {
    vec![WindowRule {
        id: "float-wm-tui".into(),
        enabled: true,
        match_mode: MatchMode::Glob,
        app_id_pattern: Some("*wm-tui*".into()),
        title_pattern: None,
        floating: Some(true),
        workspace: None,
        opacity: Some(0.96),
        initial_size: Some((960, 640)),
        scratchpad: None,
    }]
}

impl WmConfig {
    /// Returns `$XDG_CONFIG_HOME/wm/config.toml` or `~/.config/wm/config.toml`.
    pub fn default_config_path() -> PathBuf {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return PathBuf::from(xdg).join("wm").join("config.toml");
            }
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
        PathBuf::from(home)
            .join(".config")
            .join("wm")
            .join("config.toml")
    }

    /// Loads config from `path`, falling back to `Self::default()` if the file does not exist.
    pub fn load_or_default(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(toml::from_str(&raw)?)
    }

    /// Atomically writes TOML config to `path`, creating parent directories as needed.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        let serialized = toml::to_string_pretty(self)?;
        let tmp_path = path.with_extension("toml.tmp");
        fs::write(&tmp_path, serialized).map_err(|source| ConfigError::Write {
            path: tmp_path.clone(),
            source,
        })?;
        fs::rename(&tmp_path, path).map_err(|source| ConfigError::Write {
            path: path.to_path_buf(),
            source,
        })?;
        Ok(())
    }
}
