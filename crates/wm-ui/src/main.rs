//! CrabWM Slint Layer-Shell Floating OSD & Fast Metadata-Based Alt-Tab Client (`wm-ui`).
//!
//! Modes:
//! - Default (no flags): resident interrupt-driven daemon subscribing to `wm-ipc` for both
//!   transient floating OSD pills and compositor-triggered `AltTabState` events.
//! - `--alttab`: one-shot CLI mode fetching `IpcRequest::GetSnapshot`, opening the centered
//!   Alt-Tab switcher immediately, emitting `IpcRequest::FocusWindow { id }` on Enter / Alt
//!   release (or cancelling cleanly on Esc), and exiting with code 0.
//!
//! Architecture:
//! - Custom Slint software [`Platform`](slint::platform::Platform) (`MinimalSoftwareWindow`)
//!   rendering zero-copy into Wayland `wl_shm::Format::Argb8888` [`SlotPool`] buffers.
//! - Single-threaded, 100% interrupt-driven `calloop` event loop multiplexing:
//!   1. Wayland `wlr-layer-shell` events via [`WaylandSource`]
//!   2. Non-blocking bidirectional `wm-ipc` `UnixStream` via `calloop::generic::Generic`
//!   3. One-shot `calloop::timer::Timer` (`1600ms`) for OSD auto-hide (0 timers at rest)
//!   4. `SIGINT` / `SIGTERM` via `calloop::signals::Signals`

mod ipc;
mod layer;
mod platform;

slint::include_modules!();

use anyhow::{bail, Context, Result};
use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::{EventLoop, Interest, Mode, PostAction};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use wayland_client::globals::registry_queue_init;
use wayland_client::Connection;
use wm_ipc::{IpcResponse, ServerMessage};

use crate::ipc::{
    connect_and_fetch_snapshot_default, connect_and_subscribe_default, IpcLineReader,
};
use crate::layer::LayerApp;
use crate::platform::CrabWmPlatform;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliMode {
    Daemon,
    AltTabOneShot,
    Help,
}

fn parse_cli_args<I, S>(args: I) -> Result<CliMode>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut mode = CliMode::Daemon;
    for arg in args {
        match arg.as_ref() {
            "--alttab" => mode = CliMode::AltTabOneShot,
            "-h" | "--help" => return Ok(CliMode::Help),
            other => bail!("unknown argument '{other}' (supported: --alttab, --help)"),
        }
    }
    Ok(mode)
}

fn main() -> Result<()> {
    let cli_mode = parse_cli_args(std::env::args().skip(1))?;
    if cli_mode == CliMode::Help {
        println!("Usage: wm-ui [--alttab]");
        println!("  (default)  Run interrupt-driven OSD & Alt-Tab layer-shell daemon");
        println!("  --alttab   Fetch live window snapshot, show Alt-Tab switcher, and exit");
        return Ok(());
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("wm_ui=info")),
        )
        .init();

    // 1. Connect to wm-ipc (fetch live snapshot upfront in one-shot --alttab mode).
    let (ipc_stream, ipc_sender, initial_snapshot) = match cli_mode {
        CliMode::Daemon => {
            let (stream, sender) = connect_and_subscribe_default()?;
            (stream, sender, None)
        }
        CliMode::AltTabOneShot => {
            let (stream, sender, snapshot) = connect_and_fetch_snapshot_default()?;
            if snapshot.windows.is_empty() {
                tracing::info!("no open windows in compositor snapshot; exiting --alttab");
                return Ok(());
            }
            (stream, sender, Some(snapshot))
        }
        CliMode::Help => unreachable!(),
    };

    // 2. Register custom Slint software platform before instantiating any Slint component.
    let (slint_platform, slint_window) = CrabWmPlatform::new();
    slint::platform::set_platform(Box::new(slint_platform))
        .context("failed to register custom Slint software platform")?;

    let overlay = MainOverlay::new().context("failed to instantiate Slint MainOverlay")?;

    // 3. Connect to the Wayland compositor and initialize wlr-layer-shell state.
    let conn = Connection::connect_to_env()
        .context("failed to connect to Wayland display (is WAYLAND_DISPLAY set?)")?;
    let (globals, event_queue) =
        registry_queue_init::<LayerApp>(&conn).context("failed to query Wayland globals")?;
    let qh = event_queue.handle();

    let mut event_loop: EventLoop<LayerApp> =
        EventLoop::try_new().context("failed to create calloop event loop")?;
    let loop_handle = event_loop.handle();

    let mut app = LayerApp::new(
        &globals,
        qh,
        loop_handle.clone(),
        ipc_sender,
        overlay,
        slint_window,
        cli_mode == CliMode::AltTabOneShot,
    )?;

    // 4. Register Wayland event queue into calloop (zero polling).
    WaylandSource::new(conn.clone(), event_queue)
        .insert(loop_handle.clone())
        .map_err(|err| anyhow::anyhow!("failed to insert WaylandSource into calloop: {err}"))?;

    // 5. Register non-blocking wm-ipc reader Generic source into calloop.
    let mut ipc_reader = IpcLineReader::new();
    loop_handle
        .insert_source(
            Generic::new(ipc_stream, Interest::READ, Mode::Level),
            move |_readiness, stream, state: &mut LayerApp| {
                let drained = ipc_reader.drain(&**stream)?;
                for msg in drained.messages {
                    match msg {
                        ServerMessage::Response {
                            response: IpcResponse::Subscribed,
                            ..
                        } => {
                            tracing::info!("subscribed to CrabWM IPC event stream");
                        }
                        ServerMessage::Response {
                            response: IpcResponse::Error { message },
                            ..
                        } => {
                            tracing::warn!("IPC server returned error: {message}");
                        }
                        ServerMessage::Response { .. } => {}
                        ServerMessage::Event { event } => {
                            state.handle_ipc_event(event);
                        }
                    }
                }

                if drained.disconnected {
                    tracing::info!("CrabWM IPC server closed connection; shutting down wm-ui");
                    state.hide();
                    state.exit = true;
                    return Ok(PostAction::Remove);
                }

                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to insert IPC Generic source into calloop: {err}"))?;

    // 6. Handle SIGINT / SIGTERM cleanly via signalfd.
    if let Ok(signals) = Signals::new(&[Signal::SIGINT, Signal::SIGTERM]) {
        let _ = loop_handle.insert_source(signals, |event, _, state: &mut LayerApp| {
            tracing::info!(signal = ?event.signal(), "received termination signal; exiting wm-ui");
            state.hide();
            state.exit = true;
        });
    }

    // 7. In --alttab one-shot mode, open the switcher immediately with live window metadata.
    if let Some(snapshot) = initial_snapshot {
        app.show_alttab_from_snapshot(snapshot.windows, snapshot.focused_window);
    }

    tracing::info!(
        mode = ?cli_mode,
        socket = %wm_ipc::socket_path().display(),
        "wm-ui layer-shell overlay running (interrupt-driven)"
    );

    // 8. Block indefinitely until an interrupt (Wayland, IPC, or one-shot auto-hide timer) fires.
    while !app.exit {
        event_loop
            .dispatch(None, &mut app)
            .context("calloop event loop dispatch failed")?;
    }

    app.hide();
    let _ = conn.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    use crate::layer::{
        alttab_height_for_count, window_info_to_slint_item, ALTTAB_WIDTH, OSD_HEIGHT, OSD_WIDTH,
    };
    use crate::platform::Bgra8888Pixel;
    use slint::platform::{WindowAdapter, WindowEvent};
    use slint::{Color, ModelRc, PhysicalSize, SharedString, VecModel};
    use wm_ipc::{Rect, WindowInfo};

    #[test]
    fn cli_arg_parsing() {
        assert_eq!(parse_cli_args::<_, &str>([]).unwrap(), CliMode::Daemon);
        assert_eq!(
            parse_cli_args(["--alttab"]).unwrap(),
            CliMode::AltTabOneShot
        );
        assert_eq!(parse_cli_args(["--help"]).unwrap(), CliMode::Help);
        assert!(parse_cli_args(["--unknown"]).is_err());
    }

    #[test]
    fn render_main_overlay_offscreen_into_bgra8888_buffer() {
        // Run on a dedicated thread so Slint's thread-local platform slot stays isolated even
        // under `--test-threads=1`.
        std::thread::spawn(|| {
            let (slint_platform, slint_window) = CrabWmPlatform::new();
            slint::platform::set_platform(Box::new(slint_platform))
                .expect("register custom Slint software platform");

            let overlay = MainOverlay::new().expect("instantiate MainOverlay");
            overlay.set_mode(SharedString::from("osd"));
            overlay.set_osd_icon(SharedString::from("♪"));
            overlay.set_osd_title(SharedString::from("Volume"));
            overlay.set_osd_subtitle(SharedString::from("75%"));
            overlay.set_osd_show_bar(true);
            overlay.set_osd_progress(0.75);
            overlay.set_osd_accent(Color::from_rgb_u8(0x89, 0xb4, 0xfa));

            slint_window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
            slint_window.set_size(PhysicalSize::new(OSD_WIDTH, OSD_HEIGHT));
            slint_window.window().request_redraw();
            slint::platform::update_timers_and_animations();

            let mut raw_shm = vec![0u8; (OSD_WIDTH as usize) * (OSD_HEIGHT as usize) * 4];
            let mut rendered = false;
            slint_window.draw_if_needed(|renderer| {
                let pixels = Bgra8888Pixel::slice_from_bytes_mut(&mut raw_shm);
                let region = renderer.render(pixels, OSD_WIDTH as usize);
                assert!(region.bounding_box_size().width > 0);
                assert!(region.bounding_box_size().height > 0);
                rendered = true;
            });
            assert!(rendered, "Slint software renderer must paint OSD frame");

            // Corner pixel (0, 0) lies outside the 16px rounded border and must remain transparent.
            assert_eq!(&raw_shm[0..4], &[0, 0, 0, 0]);

            // Interior pixels must contain non-zero rendered surface/accent content.
            let non_empty_pixels = raw_shm
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count();
            assert!(
                non_empty_pixels > (OSD_WIDTH as usize * OSD_HEIGHT as usize) / 2,
                "expected OSD pill body to cover majority of buffer, got {non_empty_pixels} pixels"
            );
        })
        .join()
        .expect("OSD render test thread panicked");
    }

    #[test]
    fn render_main_overlay_alttab_offscreen_into_bgra8888_buffer() {
        std::thread::spawn(|| {
            let (slint_platform, slint_window) = CrabWmPlatform::new();
            slint::platform::set_platform(Box::new(slint_platform))
                .expect("register custom Slint software platform");

            let overlay = MainOverlay::new().expect("instantiate MainOverlay");
            let sample_windows = [
                WindowInfo {
                    id: 1,
                    app_id: "foot".into(),
                    title: "cargo test — CrabWM".into(),
                    workspace: 1,
                    monitor: "DP-1".into(),
                    geometry: Rect::new(0, 0, 960, 1080),
                    floating: false,
                    fullscreen: false,
                    scratchpad: false,
                    focused: true,
                    opacity: 1.0,
                },
                WindowInfo {
                    id: 2,
                    app_id: "firefox".into(),
                    title: "Wayland Layer Shell Documentation".into(),
                    workspace: 2,
                    monitor: "DP-1".into(),
                    geometry: Rect::new(0, 0, 1920, 1080),
                    floating: false,
                    fullscreen: true,
                    scratchpad: false,
                    focused: false,
                    opacity: 1.0,
                },
                WindowInfo {
                    id: 3,
                    app_id: "pavucontrol".into(),
                    title: "Volume Control".into(),
                    workspace: 1,
                    monitor: "DP-1".into(),
                    geometry: Rect::new(400, 200, 640, 480),
                    floating: true,
                    fullscreen: false,
                    scratchpad: true,
                    focused: false,
                    opacity: 1.0,
                },
            ];

            let width = ALTTAB_WIDTH;
            let height = alttab_height_for_count(sample_windows.len());
            assert_eq!(width, 560);
            assert_eq!(height, 240);

            let items: Vec<AltTabItem> = sample_windows
                .iter()
                .map(window_info_to_slint_item)
                .collect();
            let model = Rc::new(VecModel::from(items));

            overlay.set_mode(SharedString::from("alttab"));
            overlay.set_alttab_items(ModelRc::from(model));
            overlay.set_alttab_selected(1);

            slint_window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
            slint_window.set_size(PhysicalSize::new(width, height));
            slint_window.window().request_redraw();
            slint::platform::update_timers_and_animations();

            let mut raw_shm = vec![0u8; (width as usize) * (height as usize) * 4];
            let mut rendered = false;
            slint_window.draw_if_needed(|renderer| {
                let pixels = Bgra8888Pixel::slice_from_bytes_mut(&mut raw_shm);
                let region = renderer.render(pixels, width as usize);
                assert!(region.bounding_box_size().width > 0);
                assert!(region.bounding_box_size().height > 0);
                rendered = true;
            });
            assert!(rendered, "Slint software renderer must paint Alt-Tab frame");

            // Corner pixels outside the 16px rounded border must remain transparent.
            assert_eq!(&raw_shm[0..4], &[0, 0, 0, 0]);
            let last_px = raw_shm.len() - 4;
            assert_eq!(&raw_shm[last_px..], &[0, 0, 0, 0]);

            // Interior pixels across the full 560x240 bounds must be rendered.
            let non_empty_pixels = raw_shm
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count();
            assert!(
                non_empty_pixels > (width as usize * height as usize) * 9 / 10,
                "expected Alt-Tab overlay to fill 560x240 rounded bounds, got {non_empty_pixels} pixels"
            );
        })
        .join()
        .expect("Alt-Tab render test thread panicked");
    }
}
