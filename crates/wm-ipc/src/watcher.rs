//! `notify`-based hot-reload watcher for `~/.config/wm/config.toml`.
//!
//! Watches the parent directory non-recursively so atomic editor saves (write-tmp + rename)
//! always trigger reload notifications without losing the inotify watch descriptor.

use std::fs;
use std::path::{Path, PathBuf};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use thiserror::Error;
use tracing::{debug, warn};

#[derive(Debug, Error)]
pub enum WatchError {
    #[error("failed to create config directory {path}: {source}")]
    CreateDir {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("notify watcher error: {0}")]
    Notify(#[from] notify::Error),
}

/// Keeps a filesystem watch alive for a config file and invokes a callback on modification/rename.
pub struct ConfigWatcher {
    _watcher: RecommendedWatcher,
    config_path: PathBuf,
}

impl ConfigWatcher {
    /// Starts watching `config_path`'s parent directory and calls `on_change` whenever
    /// `config_path` is created, modified, or atomically replaced.
    pub fn start<F>(config_path: PathBuf, mut on_change: F) -> Result<Self, WatchError>
    where
        F: FnMut(PathBuf) + Send + 'static,
    {
        let watch_dir = config_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));

        if !watch_dir.exists() {
            fs::create_dir_all(&watch_dir).map_err(|source| WatchError::CreateDir {
                path: watch_dir.clone(),
                source,
            })?;
        }

        let target_name = config_path.file_name().map(|n| n.to_os_string());
        let target_path = config_path.clone();

        let mut watcher =
            notify::recommended_watcher(move |res: Result<Event, notify::Error>| match res {
                Ok(event) => {
                    let relevant_kind = matches!(
                        event.kind,
                        EventKind::Modify(_) | EventKind::Create(_) | EventKind::Any
                    );
                    if !relevant_kind {
                        return;
                    }
                    let matches_target = event.paths.iter().any(|p| {
                        p == &target_path
                            || (target_name.is_some() && p.file_name() == target_name.as_deref())
                    });
                    if matches_target {
                        debug!(path = %target_path.display(), "detected config file change");
                        on_change(target_path.clone());
                    }
                }
                Err(err) => {
                    warn!(error = %err, "config file watcher error");
                }
            })?;

        watcher.watch(&watch_dir, RecursiveMode::NonRecursive)?;

        Ok(Self {
            _watcher: watcher,
            config_path,
        })
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }
}

#[cfg(test)]
mod tests {
    use crate::config::{parse_hex_rgba, WmConfig};
    use crate::protocol::{ClientMessage, IpcRequest, IpcResponse, OsdEvent, ServerMessage};
    use crate::transport::{decode_line, encode_line};
    use crate::types::LayoutKind;

    #[test]
    fn config_toml_roundtrip() {
        let cfg = WmConfig::default();
        let serialized = toml::to_string_pretty(&cfg).expect("serialize default config");
        let parsed: WmConfig = toml::from_str(&serialized).expect("deserialize default config");
        assert_eq!(cfg, parsed);
    }

    #[test]
    fn hex_rgba_parsing() {
        let rgba = parse_hex_rgba("#89B4FAFF");
        assert!((rgba[0] - 0x89 as f32 / 255.0).abs() < 1e-4);
        assert!((rgba[3] - 1.0).abs() < 1e-4);
        let rgb = parse_hex_rgba("#1E1E2E");
        assert!((rgb[3] - 1.0).abs() < 1e-4);
    }

    #[test]
    fn ipc_line_framing_roundtrip() {
        let req = ClientMessage::with_id(
            7,
            IpcRequest::TriggerOsd(OsdEvent::LayoutChanged {
                workspace: 2,
                layout: LayoutKind::Scrolling,
            }),
        );
        let encoded = encode_line(&req).unwrap();
        assert!(encoded.ends_with('\n'));
        let decoded: ClientMessage = decode_line(&encoded).unwrap();
        assert_eq!(req, decoded);

        let resp = ServerMessage::Response {
            id: Some(7),
            response: IpcResponse::Ok,
        };
        let encoded_resp = encode_line(&resp).unwrap();
        let decoded_resp: ServerMessage = decode_line(&encoded_resp).unwrap();
        assert_eq!(resp, decoded_resp);
    }

    #[test]
    fn tagged_event_and_toml_roundtrip_with_workspace_layouts_map() {
        let mut cfg = WmConfig::default();
        cfg.workspaces
            .workspace_layouts
            .insert(1, LayoutKind::Scrolling);
        cfg.workspaces
            .workspace_layouts
            .insert(3, LayoutKind::Dwindle);

        let toml_str = toml::to_string_pretty(&cfg).expect("serialize config with map");
        let parsed_toml: WmConfig = toml::from_str(&toml_str).expect("deserialize toml with map");
        assert_eq!(cfg, parsed_toml);

        let ev = ServerMessage::Event {
            event: crate::protocol::IpcEvent::ConfigReloaded(cfg.clone()),
        };
        let encoded = encode_line(&ev).unwrap();
        let decoded: ServerMessage = decode_line(&encoded).unwrap();
        assert_eq!(ev, decoded);
    }
}
