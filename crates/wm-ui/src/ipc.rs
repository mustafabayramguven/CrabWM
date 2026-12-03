//! Interrupt-driven `wm-ipc` subscriber, bidirectional non-blocking request sender,
//! line-framing decoder, and pure-Rust [`OsdEvent`] formatter.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use wm_ipc::{
    decode_line, encode_line, socket_path, ClientMessage, CursorSource, IpcRequest, IpcResponse,
    LayoutKind, OsdEvent, ServerMessage, StateSnapshot,
};

/// Accent color role mapped to Catppuccin Mocha palette tokens in the UI layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsdAccent {
    /// Catppuccin Mocha Blue (`#89b4fa`) — default accent.
    Blue,
    /// Catppuccin Mocha Mauve (`#cba6f7`) — layout changes.
    Mauve,
    /// Catppuccin Mocha Peach (`#fab387`) — active keybind submap.
    Peach,
    /// Catppuccin Mocha Teal (`#94e2d5`) — cursor / stylus source changes.
    Teal,
    /// Catppuccin Mocha Yellow (`#f9e2af`) — brightness changes.
    Yellow,
    /// Catppuccin Mocha Red (`#f38ba8`) — muted / alert states.
    Red,
}

/// Formatted presentation model for the floating OSD pill.
#[derive(Debug, Clone, PartialEq)]
pub struct OsdContent {
    pub icon: String,
    pub title: String,
    pub subtitle: String,
    pub show_bar: bool,
    /// Normalized progress bar fill in `0.0..=1.0`.
    pub progress: f32,
    pub accent: OsdAccent,
}

/// Formats an [`OsdEvent`] into floating OSD pill display fields.
///
/// Returns `None` for [`OsdEvent::AltTabState`], which is routed to the interactive Alt-Tab
/// switcher rather than the transient OSD pill.
pub fn format_osd_event(event: &OsdEvent) -> Option<OsdContent> {
    match event {
        OsdEvent::LayoutChanged { workspace, layout } => {
            let icon = match layout {
                LayoutKind::MasterStack => "⊞",
                LayoutKind::Dwindle => "◈",
                LayoutKind::Scrolling => "↔",
            };
            Some(OsdContent {
                icon: icon.to_string(),
                title: layout.display_name().to_string(),
                subtitle: format!("Workspace {workspace}"),
                show_bar: false,
                progress: 0.0,
                accent: OsdAccent::Mauve,
            })
        }
        OsdEvent::WorkspaceChanged { workspace, monitor } => Some(OsdContent {
            icon: workspace.to_string(),
            title: format!("Workspace {workspace}"),
            subtitle: monitor.clone(),
            show_bar: false,
            progress: 0.0,
            accent: OsdAccent::Blue,
        }),
        OsdEvent::SubmapChanged { submap } => {
            let trimmed = submap.trim();
            let is_default = trimmed.is_empty()
                || trimmed.eq_ignore_ascii_case("default")
                || trimmed.eq_ignore_ascii_case("reset");
            if is_default {
                Some(OsdContent {
                    icon: "◆".to_string(),
                    title: "Default Mode".to_string(),
                    subtitle: "Submap".to_string(),
                    show_bar: false,
                    progress: 0.0,
                    accent: OsdAccent::Blue,
                })
            } else {
                Some(OsdContent {
                    icon: "⌘".to_string(),
                    title: format!("Mode: {trimmed}"),
                    subtitle: "Submap Active".to_string(),
                    show_bar: false,
                    progress: 0.0,
                    accent: OsdAccent::Peach,
                })
            }
        }
        OsdEvent::CursorSourceChanged {
            source,
            theme,
            size,
        } => {
            let (icon, title) = match source {
                CursorSource::Pointer => ("↖", "Pointer Cursor"),
                CursorSource::Tablet => ("✎", "Tablet Stylus"),
            };
            let subtitle = if theme.trim().is_empty() {
                format!("{size}px")
            } else {
                format!("{} · {size}px", theme.trim())
            };
            Some(OsdContent {
                icon: icon.to_string(),
                title: title.to_string(),
                subtitle,
                show_bar: false,
                progress: 0.0,
                accent: OsdAccent::Teal,
            })
        }
        OsdEvent::VolumeChanged { percent, muted } => {
            let progress = (f32::from(*percent) / 100.0).clamp(0.0, 1.0);
            if *muted {
                Some(OsdContent {
                    icon: "✕".to_string(),
                    title: "Volume Muted".to_string(),
                    subtitle: format!("{percent}%"),
                    show_bar: true,
                    progress,
                    accent: OsdAccent::Red,
                })
            } else {
                let icon = if *percent == 0 { "○" } else { "♪" };
                Some(OsdContent {
                    icon: icon.to_string(),
                    title: "Volume".to_string(),
                    subtitle: format!("{percent}%"),
                    show_bar: true,
                    progress,
                    accent: OsdAccent::Blue,
                })
            }
        }
        OsdEvent::BrightnessChanged { percent } => Some(OsdContent {
            icon: "☀".to_string(),
            title: "Brightness".to_string(),
            subtitle: format!("{percent}%"),
            show_bar: true,
            progress: (f32::from(*percent) / 100.0).clamp(0.0, 1.0),
            accent: OsdAccent::Yellow,
        }),
        OsdEvent::CustomMessage { icon, label, value } => {
            let resolved_icon = if icon.trim().is_empty() {
                "◆".to_string()
            } else {
                icon.clone()
            };
            match value {
                Some(v) => {
                    let progress = if v.is_finite() {
                        v.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    Some(OsdContent {
                        icon: resolved_icon,
                        title: label.clone(),
                        subtitle: format!("{}%", (progress * 100.0).round() as u32),
                        show_bar: true,
                        progress,
                        accent: OsdAccent::Blue,
                    })
                }
                None => Some(OsdContent {
                    icon: resolved_icon,
                    title: label.clone(),
                    subtitle: String::new(),
                    show_bar: false,
                    progress: 0.0,
                    accent: OsdAccent::Blue,
                }),
            }
        }
        OsdEvent::AltTabState { .. } => None,
    }
}

/// Non-blocking IPC request sender paired with a connected `wm-ipc` `UnixStream`.
///
/// Shares the underlying socket with the `calloop::generic::Generic<UnixStream>` reader so
/// `wm-ui` can emit [`IpcRequest::FocusWindow`] and [`IpcRequest::GetSnapshot`] without blocking
/// the event loop.
#[derive(Debug)]
pub struct IpcSender {
    writer: UnixStream,
    next_id: u64,
}

impl IpcSender {
    /// Wraps a cloned [`UnixStream`] for non-blocking newline-delimited JSON writes.
    pub fn new(writer: UnixStream, initial_id: u64) -> Self {
        Self {
            writer,
            next_id: initial_id,
        }
    }

    /// Encodes and writes an [`IpcRequest`] frame onto the connected Unix socket without blocking
    /// the event loop.
    pub fn send_request(&mut self, request: IpcRequest) -> Result<u64> {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        let frame = encode_line(&ClientMessage::with_id(id, request))
            .context("failed to encode IPC request frame")?;
        write_nonblocking_frame(&mut self.writer, frame.as_bytes())
            .context("failed to write IPC request frame")?;
        Ok(id)
    }

    /// Requests the compositor to focus the window identified by `id`.
    pub fn focus_window(&mut self, id: u64) -> Result<u64> {
        self.send_request(IpcRequest::FocusWindow { id })
    }

    /// Requests a fresh [`StateSnapshot`] asynchronously over the connected socket.
    #[allow(dead_code)]
    pub fn request_snapshot(&mut self) -> Result<u64> {
        self.send_request(IpcRequest::GetSnapshot)
    }
}

fn write_nonblocking_frame(writer: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    let mut offset = 0;
    while offset < bytes.len() {
        match writer.write(&bytes[offset..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "IPC socket closed while writing request",
                ));
            }
            Ok(n) => offset += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    writer.flush()
}

/// Connects to the default `wm-ipc` Unix Domain Socket (`wm_ipc::socket_path()`), sends
/// [`IpcRequest::Subscribe`], and switches the socket into non-blocking mode for `calloop`.
///
/// Returns both the reader [`UnixStream`] (for `calloop::generic::Generic`) and a paired
/// [`IpcSender`] for emitting outbound commands such as [`IpcRequest::FocusWindow`].
pub fn connect_and_subscribe_default() -> Result<(UnixStream, IpcSender)> {
    let path = socket_path();
    connect_and_subscribe(&path)
}

/// Connects to `path`, sends [`IpcRequest::Subscribe`], and switches the stream to non-blocking
/// mode ready for registration in `calloop::generic::Generic`.
pub fn connect_and_subscribe(path: &Path) -> Result<(UnixStream, IpcSender)> {
    let stream = UnixStream::connect(path)
        .with_context(|| format!("failed to connect to CrabWM IPC socket at {}", path.display()))?;
    let mut writer = stream
        .try_clone()
        .context("failed to clone IPC UnixStream for bidirectional writes")?;

    let subscribe_frame = encode_line(&ClientMessage::with_id(1, IpcRequest::Subscribe))
        .context("failed to encode Subscribe IPC request")?;
    writer
        .write_all(subscribe_frame.as_bytes())
        .context("failed to write Subscribe IPC request")?;
    writer
        .flush()
        .context("failed to flush Subscribe IPC request")?;

    stream
        .set_nonblocking(true)
        .context("failed to switch IPC UnixStream to non-blocking mode")?;

    Ok((stream, IpcSender::new(writer, 2)))
}

/// Connects to the default `wm-ipc` socket for one-shot `--alttab` mode, synchronously fetches
/// [`IpcRequest::GetSnapshot`], and switches the connection into non-blocking mode so the same
/// socket can emit [`IpcRequest::FocusWindow`] and monitor disconnect events in `calloop`.
pub fn connect_and_fetch_snapshot_default() -> Result<(UnixStream, IpcSender, StateSnapshot)> {
    let path = socket_path();
    connect_and_fetch_snapshot(&path)
}

/// Connects to `path`, fetches [`IpcRequest::GetSnapshot`], and returns the non-blocking reader
/// stream, [`IpcSender`], and live [`StateSnapshot`].
pub fn connect_and_fetch_snapshot(path: &Path) -> Result<(UnixStream, IpcSender, StateSnapshot)> {
    let stream = UnixStream::connect(path)
        .with_context(|| format!("failed to connect to CrabWM IPC socket at {}", path.display()))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .context("failed to set initial IPC snapshot read timeout")?;
    let mut writer = stream
        .try_clone()
        .context("failed to clone IPC UnixStream for snapshot handshake")?;

    let request_frame = encode_line(&ClientMessage::with_id(1, IpcRequest::GetSnapshot))
        .context("failed to encode GetSnapshot IPC request")?;
    writer
        .write_all(request_frame.as_bytes())
        .context("failed to write GetSnapshot IPC request")?;
    writer
        .flush()
        .context("failed to flush GetSnapshot IPC request")?;

    let mut reader = BufReader::new(stream);
    let snapshot = loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .context("failed to read GetSnapshot IPC response")?;
        if n == 0 {
            bail!("IPC server closed connection before returning StateSnapshot");
        }
        match decode_line::<ServerMessage>(&line).context("failed to decode IPC snapshot frame")? {
            ServerMessage::Response {
                id,
                response: IpcResponse::Snapshot(snapshot),
            } if id == Some(1) || id.is_none() => break snapshot,
            ServerMessage::Response {
                response: IpcResponse::Error { message },
                ..
            } => bail!("IPC server rejected GetSnapshot: {message}"),
            ServerMessage::Response { .. } | ServerMessage::Event { .. } => continue,
        }
    };

    let stream = reader.into_inner();
    stream
        .set_read_timeout(None)
        .context("failed to clear IPC read timeout")?;
    stream
        .set_nonblocking(true)
        .context("failed to switch IPC UnixStream to non-blocking mode")?;

    Ok((stream, IpcSender::new(writer, 2), snapshot))
}

/// Outcome of draining available bytes from the non-blocking IPC socket.
#[derive(Debug, Default)]
pub struct DrainResult {
    pub messages: Vec<ServerMessage>,
    pub disconnected: bool,
}

/// Incremental newline-delimited JSON reader safe for non-blocking `UnixStream` reads.
///
/// Preserves incomplete trailing lines across `WouldBlock` boundaries so partial socket reads
/// never corrupt or drop IPC frames.
#[derive(Debug, Default)]
pub struct IpcLineReader {
    buf: Vec<u8>,
}

impl IpcLineReader {
    pub fn new() -> Self {
        Self {
            buf: Vec::with_capacity(4096),
        }
    }

    /// Reads all currently available bytes from `reader` until `WouldBlock` or EOF, returning any
    /// complete decoded [`ServerMessage`] frames.
    pub fn drain<R: Read>(&mut self, mut reader: R) -> io::Result<DrainResult> {
        let mut result = DrainResult::default();
        let mut chunk = [0u8; 4096];

        loop {
            match reader.read(&mut chunk) {
                Ok(0) => {
                    result.disconnected = true;
                    break;
                }
                Ok(n) => {
                    self.buf.extend_from_slice(&chunk[..n]);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) => return Err(err),
            }
        }

        self.extract_complete_messages(&mut result.messages);
        Ok(result)
    }

    fn extract_complete_messages(&mut self, out: &mut Vec<ServerMessage>) {
        let mut consumed = 0;
        while let Some(rel_nl) = self.buf[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let raw_line = &self.buf[consumed..line_end];
            consumed = line_end + 1;

            if raw_line.iter().all(|b| b.is_ascii_whitespace()) {
                continue;
            }

            match std::str::from_utf8(raw_line) {
                Ok(line_str) => match decode_line::<ServerMessage>(line_str) {
                    Ok(msg) => out.push(msg),
                    Err(err) => {
                        tracing::warn!("ignoring malformed IPC JSON frame: {err}");
                    }
                },
                Err(err) => {
                    tracing::warn!("ignoring non-UTF8 IPC frame: {err}");
                }
            }
        }

        if consumed > 0 {
            self.buf.drain(..consumed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wm_ipc::{IpcEvent, Rect, WindowInfo, WmConfig};

    #[test]
    fn format_layout_changed_all_kinds() {
        for (kind, expected_icon, expected_title) in [
            (LayoutKind::MasterStack, "⊞", "Master-Stack"),
            (LayoutKind::Dwindle, "◈", "Dwindle (BSP)"),
            (LayoutKind::Scrolling, "↔", "Scrolling"),
        ] {
            let content = format_osd_event(&OsdEvent::LayoutChanged {
                workspace: 3,
                layout: kind,
            })
            .expect("LayoutChanged must format");
            assert_eq!(content.icon, expected_icon);
            assert_eq!(content.title, expected_title);
            assert_eq!(content.subtitle, "Workspace 3");
            assert!(!content.show_bar);
            assert_eq!(content.progress, 0.0);
            assert_eq!(content.accent, OsdAccent::Mauve);
        }
    }

    #[test]
    fn format_workspace_changed() {
        let content = format_osd_event(&OsdEvent::WorkspaceChanged {
            workspace: 5,
            monitor: "DP-1".into(),
        })
        .expect("WorkspaceChanged must format");
        assert_eq!(content.icon, "5");
        assert_eq!(content.title, "Workspace 5");
        assert_eq!(content.subtitle, "DP-1");
        assert!(!content.show_bar);
        assert_eq!(content.accent, OsdAccent::Blue);
    }

    #[test]
    fn format_submap_changed_default_and_named() {
        let active = format_osd_event(&OsdEvent::SubmapChanged {
            submap: "resize".into(),
        })
        .expect("SubmapChanged must format");
        assert_eq!(active.icon, "⌘");
        assert_eq!(active.title, "Mode: resize");
        assert_eq!(active.subtitle, "Submap Active");
        assert!(!active.show_bar);
        assert_eq!(active.accent, OsdAccent::Peach);

        for default_name in ["", "default", "Default", "reset"] {
            let reset = format_osd_event(&OsdEvent::SubmapChanged {
                submap: default_name.into(),
            })
            .expect("SubmapChanged default must format");
            assert_eq!(reset.icon, "◆");
            assert_eq!(reset.title, "Default Mode");
            assert_eq!(reset.subtitle, "Submap");
            assert_eq!(reset.accent, OsdAccent::Blue);
        }
    }

    #[test]
    fn format_cursor_source_changed() {
        let pointer = format_osd_event(&OsdEvent::CursorSourceChanged {
            source: CursorSource::Pointer,
            theme: "Bibata-Modern-Ice".into(),
            size: 24,
        })
        .expect("Pointer cursor must format");
        assert_eq!(pointer.icon, "↖");
        assert_eq!(pointer.title, "Pointer Cursor");
        assert_eq!(pointer.subtitle, "Bibata-Modern-Ice · 24px");
        assert!(!pointer.show_bar);
        assert_eq!(pointer.accent, OsdAccent::Teal);

        let tablet = format_osd_event(&OsdEvent::CursorSourceChanged {
            source: CursorSource::Tablet,
            theme: String::new(),
            size: 16,
        })
        .expect("Tablet cursor must format");
        assert_eq!(tablet.icon, "✎");
        assert_eq!(tablet.title, "Tablet Stylus");
        assert_eq!(tablet.subtitle, "16px");
    }

    #[test]
    fn format_volume_changed_normal_zero_clamped_and_muted() {
        let normal = format_osd_event(&OsdEvent::VolumeChanged {
            percent: 65,
            muted: false,
        })
        .expect("VolumeChanged must format");
        assert_eq!(normal.icon, "♪");
        assert_eq!(normal.title, "Volume");
        assert_eq!(normal.subtitle, "65%");
        assert!(normal.show_bar);
        assert!((normal.progress - 0.65).abs() < 1e-6);
        assert_eq!(normal.accent, OsdAccent::Blue);

        let zero = format_osd_event(&OsdEvent::VolumeChanged {
            percent: 0,
            muted: false,
        })
        .expect("Zero volume must format");
        assert_eq!(zero.icon, "○");
        assert_eq!(zero.progress, 0.0);

        let boosted = format_osd_event(&OsdEvent::VolumeChanged {
            percent: 150,
            muted: false,
        })
        .expect("Boosted volume must format");
        assert_eq!(boosted.subtitle, "150%");
        assert_eq!(boosted.progress, 1.0);

        let muted = format_osd_event(&OsdEvent::VolumeChanged {
            percent: 40,
            muted: true,
        })
        .expect("Muted volume must format");
        assert_eq!(muted.icon, "✕");
        assert_eq!(muted.title, "Volume Muted");
        assert_eq!(muted.subtitle, "40%");
        assert!(muted.show_bar);
        assert!((muted.progress - 0.40).abs() < 1e-6);
        assert_eq!(muted.accent, OsdAccent::Red);
    }

    #[test]
    fn format_brightness_changed() {
        let bright = format_osd_event(&OsdEvent::BrightnessChanged { percent: 80 })
            .expect("BrightnessChanged must format");
        assert_eq!(bright.icon, "☀");
        assert_eq!(bright.title, "Brightness");
        assert_eq!(bright.subtitle, "80%");
        assert!(bright.show_bar);
        assert!((bright.progress - 0.80).abs() < 1e-6);
        assert_eq!(bright.accent, OsdAccent::Yellow);
    }

    #[test]
    fn format_custom_message_with_and_without_value() {
        let plain = format_osd_event(&OsdEvent::CustomMessage {
            icon: String::new(),
            label: "Config Reloaded".into(),
            value: None,
        })
        .expect("CustomMessage without value must format");
        assert_eq!(plain.icon, "◆");
        assert_eq!(plain.title, "Config Reloaded");
        assert_eq!(plain.subtitle, "");
        assert!(!plain.show_bar);
        assert_eq!(plain.progress, 0.0);

        let with_val = format_osd_event(&OsdEvent::CustomMessage {
            icon: "★".into(),
            label: "Zoom".into(),
            value: Some(0.42),
        })
        .expect("CustomMessage with value must format");
        assert_eq!(with_val.icon, "★");
        assert_eq!(with_val.title, "Zoom");
        assert_eq!(with_val.subtitle, "42%");
        assert!(with_val.show_bar);
        assert!((with_val.progress - 0.42).abs() < 1e-6);

        let nan_val = format_osd_event(&OsdEvent::CustomMessage {
            icon: "!".into(),
            label: "Invalid".into(),
            value: Some(f32::NAN),
        })
        .expect("CustomMessage with NaN must clamp cleanly");
        assert_eq!(nan_val.progress, 0.0);
        assert_eq!(nan_val.subtitle, "0%");
    }

    #[test]
    fn format_alttab_state_returns_none() {
        let event = OsdEvent::AltTabState {
            visible: true,
            selected_index: 0,
            windows: vec![WindowInfo {
                id: 1,
                app_id: "foot".into(),
                title: "Terminal".into(),
                workspace: 1,
                monitor: "eDP-1".into(),
                geometry: Rect::new(0, 0, 800, 600),
                floating: false,
                fullscreen: false,
                scratchpad: false,
                focused: true,
                opacity: 1.0,
            }],
        };
        assert_eq!(format_osd_event(&event), None);
    }

    #[test]
    fn line_reader_handles_partial_and_batched_nonblocking_frames() {
        let msg1 = ServerMessage::Response {
            id: Some(1),
            response: IpcResponse::Subscribed,
        };
        let msg2 = ServerMessage::Event {
            event: IpcEvent::Osd(OsdEvent::BrightnessChanged { percent: 50 }),
        };
        let combined = format!(
            "{}{}",
            encode_line(&msg1).unwrap(),
            encode_line(&msg2).unwrap()
        );
        let split_at = combined.len() / 2;

        struct PartialReader<'a> {
            data: &'a [u8],
            pos: usize,
        }
        impl Read for PartialReader<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.pos >= self.data.len() {
                    return Err(io::Error::from(io::ErrorKind::WouldBlock));
                }
                let n = (self.data.len() - self.pos).min(buf.len());
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            }
        }

        let mut reader = IpcLineReader::new();
        let part1 = reader
            .drain(PartialReader {
                data: &combined.as_bytes()[..split_at],
                pos: 0,
            })
            .unwrap();
        assert!(!part1.disconnected);

        let part2 = reader
            .drain(PartialReader {
                data: &combined.as_bytes()[split_at..],
                pos: 0,
            })
            .unwrap();
        assert!(!part2.disconnected);

        let all: Vec<_> = part1.messages.into_iter().chain(part2.messages).collect();
        assert_eq!(all, vec![msg1, msg2]);
    }

    #[test]
    fn subscribe_and_receive_events_over_calloop_unix_socket() {
        use std::os::unix::net::UnixListener;

        use calloop::generic::Generic;
        use calloop::{EventLoop, Interest, Mode, PostAction};

        let sock_path = std::env::temp_dir().join(format!(
            "crabwm-ui-ipc-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&sock_path);

        let listener = UnixListener::bind(&sock_path).expect("bind test unix socket");

        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut req_line = String::new();
            reader.read_line(&mut req_line).expect("read subscribe line");
            let req: ClientMessage = decode_line(&req_line).expect("decode ClientMessage");
            assert_eq!(req.request, IpcRequest::Subscribe);

            let resp = ServerMessage::Response {
                id: req.id,
                response: IpcResponse::Subscribed,
            };
            let ev = ServerMessage::Event {
                event: IpcEvent::Osd(OsdEvent::VolumeChanged {
                    percent: 75,
                    muted: false,
                }),
            };
            conn.write_all(encode_line(&resp).unwrap().as_bytes())
                .unwrap();
            conn.write_all(encode_line(&ev).unwrap().as_bytes())
                .unwrap();
            conn.flush().unwrap();

            // Verify bidirectional FocusWindow command sent back on the same socket.
            let mut focus_line = String::new();
            reader
                .read_line(&mut focus_line)
                .expect("read FocusWindow line");
            let focus_req: ClientMessage =
                decode_line(&focus_line).expect("decode FocusWindow ClientMessage");
            assert_eq!(focus_req.request, IpcRequest::FocusWindow { id: 42 });
        });

        let (stream, mut sender) = connect_and_subscribe(&sock_path).expect("connect_and_subscribe");

        let mut event_loop: EventLoop<Vec<ServerMessage>> = EventLoop::try_new().unwrap();
        let mut reader = IpcLineReader::new();
        event_loop
            .handle()
            .insert_source(
                Generic::new(stream, Interest::READ, Mode::Level),
                move |_, s, received: &mut Vec<ServerMessage>| {
                    let drained = reader.drain(&**s)?;
                    received.extend(drained.messages);
                    if drained.disconnected {
                        Ok(PostAction::Remove)
                    } else {
                        Ok(PostAction::Continue)
                    }
                },
            )
            .unwrap();

        let mut received = Vec::new();
        for _ in 0..10 {
            if received.len() >= 2 {
                break;
            }
            event_loop
                .dispatch(Some(Duration::from_millis(200)), &mut received)
                .unwrap();
        }

        sender.focus_window(42).expect("send FocusWindow request");

        server.join().unwrap();
        let _ = std::fs::remove_file(&sock_path);

        assert_eq!(received.len(), 2);
        assert!(matches!(
            received[0],
            ServerMessage::Response {
                response: IpcResponse::Subscribed,
                ..
            }
        ));
        assert_eq!(
            received[1],
            ServerMessage::Event {
                event: IpcEvent::Osd(OsdEvent::VolumeChanged {
                    percent: 75,
                    muted: false,
                }),
            }
        );
    }

    #[test]
    fn fetch_snapshot_and_focus_window_over_unix_socket() {
        use std::os::unix::net::UnixListener;

        let sock_path = std::env::temp_dir().join(format!(
            "crabwm-ui-snapshot-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&sock_path);

        let listener = UnixListener::bind(&sock_path).expect("bind test unix socket");
        let expected_window = WindowInfo {
            id: 99,
            app_id: "firefox".into(),
            title: "CrabWM Docs".into(),
            workspace: 2,
            monitor: "DP-1".into(),
            geometry: Rect::new(0, 0, 1280, 720),
            floating: false,
            fullscreen: false,
            scratchpad: false,
            focused: true,
            opacity: 1.0,
        };
        let server_win = expected_window.clone();

        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(conn.try_clone().unwrap());

            let mut req_line = String::new();
            reader.read_line(&mut req_line).expect("read GetSnapshot");
            let req: ClientMessage = decode_line(&req_line).expect("decode GetSnapshot");
            assert_eq!(req.request, IpcRequest::GetSnapshot);

            let snapshot = StateSnapshot {
                monitors: vec![],
                workspaces: vec![],
                windows: vec![server_win],
                focused_window: Some(99),
                active_submap: String::new(),
                active_cursor_source: CursorSource::Pointer,
                scratchpad_visible: false,
                config: WmConfig::default(),
            };
            let resp = ServerMessage::Response {
                id: req.id,
                response: IpcResponse::Snapshot(snapshot),
            };
            conn.write_all(encode_line(&resp).unwrap().as_bytes())
                .unwrap();
            conn.flush().unwrap();

            let mut focus_line = String::new();
            reader.read_line(&mut focus_line).expect("read FocusWindow");
            let focus_req: ClientMessage = decode_line(&focus_line).expect("decode FocusWindow");
            assert_eq!(focus_req.request, IpcRequest::FocusWindow { id: 99 });
        });

        let (_stream, mut sender, snapshot) =
            connect_and_fetch_snapshot(&sock_path).expect("connect_and_fetch_snapshot");
        assert_eq!(snapshot.windows, vec![expected_window]);
        assert_eq!(snapshot.focused_window, Some(99));

        sender.focus_window(99).expect("focus_window");

        server.join().unwrap();
        let _ = std::fs::remove_file(&sock_path);
    }
}
