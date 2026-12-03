//! CrabWM (`wm-core`) — Ultra-lightweight Wayland tiling compositor.
//!
//! 100% interrupt-driven `calloop` event loop:
//! - Wayland client listening socket (`ListeningSocketSource`)
//! - Wayland display dispatch (`Generic<Display<WmState>>`)
//! - Nested `winit` event source (`WinitEventLoop`)
//! - Unix Domain Socket IPC server (`ipc_server`)
//! - `notify`-driven config hot-reload channel
//! - Idle-sleeping animation frame timer (armed ONLY while transitions are active)

mod animation;
mod backend;
mod input;
mod ipc_server;
mod layout;
mod protocols;
mod render;
mod rules;
mod state;
mod workspace;

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use calloop::channel as calloop_channel;
use calloop::generic::Generic;
use calloop::signals::{Signal, Signals};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{EventLoop, Interest, Mode, PostAction, RegistrationToken};
use smithay::reexports::wayland_server::Display;
use smithay::wayland::socket::ListeningSocketSource;
use tracing::{error, info, warn};
use wm_ipc::{ConfigWatcher, WmConfig};

use crate::backend::winit::WinitBackend;
use crate::ipc_server::start_ipc_server;
use crate::state::{CalloopData, ClientState, WmState};

const ANIMATION_FRAME_INTERVAL: Duration = Duration::from_millis(16);

fn main() -> anyhow::Result<()> {
    init_tracing();

    let config_path = WmConfig::default_config_path();
    let config = match WmConfig::load_or_default(&config_path) {
        Ok(cfg) => cfg,
        Err(err) => {
            warn!(
                path = %config_path.display(),
                error = %err,
                "failed to load config; falling back to defaults"
            );
            WmConfig::default()
        }
    };

    let mut event_loop: EventLoop<CalloopData> =
        EventLoop::try_new().context("failed to create calloop event loop")?;
    let loop_handle = event_loop.handle();

    let display: Display<WmState> = Display::new().context("failed to create Wayland display")?;
    let display_handle = display.handle();

    let listening_socket =
        ListeningSocketSource::new_auto().context("failed to bind Wayland listening socket")?;
    let socket_name = listening_socket.socket_name().to_string_lossy().into_owned();
    info!(wayland_display = %socket_name, "Wayland compositor socket ready");

    let mut state = WmState::new(
        display_handle.clone(),
        config,
        config_path.clone(),
        socket_name.clone(),
    );

    // Initialize nested winit backend + GLES2 damage-tracked renderer
    let (winit_backend, winit_event_loop) =
        WinitBackend::init(&mut state).context("failed to initialize winit backend")?;

    // Register Wayland client acceptor
    loop_handle
        .insert_source(listening_socket, |client_stream, _, data| {
            if let Err(err) = data
                .display_handle
                .insert_client(client_stream, Arc::new(ClientState::default()))
            {
                warn!(error = %err, "failed to insert Wayland client");
            }
        })
        .map_err(|e| anyhow::anyhow!("failed to register Wayland listening socket: {}", e.error))?;

    // Register Wayland Display dispatch source
    loop_handle
        .insert_source(
            Generic::new(display, Interest::READ, Mode::Level),
            |_, display, data| {
                // SAFETY: Generic holds Display exclusively while callback executes.
                match unsafe { display.get_mut().dispatch_clients(&mut data.state) } {
                    Ok(_) => Ok(PostAction::Continue),
                    Err(err) => {
                        error!(error = %err, "Wayland display dispatch error");
                        Ok(PostAction::Continue)
                    }
                }
            },
        )
        .map_err(|e| anyhow::anyhow!("failed to register Wayland display source: {}", e.error))?;

    // Register nested Winit event source (interrupt-driven)
    loop_handle
        .insert_source(winit_event_loop, |event, _, data| {
            WinitBackend::handle_winit_event(&mut *data.backend, &mut data.state, event);
        })
        .map_err(|e| anyhow::anyhow!("failed to register winit event source: {}", e.error))?;

    // Register graceful shutdown signals (SIGINT / SIGTERM)
    if let Ok(signals) = Signals::new(&[Signal::SIGINT, Signal::SIGTERM]) {
        let _ = loop_handle.insert_source(signals, |sig, _, data| {
            info!(signal = ?sig.signal(), "received termination signal");
            data.state.running = false;
        });
    }

    // Register Unix Domain Socket IPC server
    let ipc_guard = start_ipc_server(&loop_handle).context("failed to start IPC server")?;

    // Register notify-based config hot-reload watcher over a calloop channel
    let (cfg_tx, cfg_rx) = calloop_channel::channel::<()>();
    let _config_watcher = match ConfigWatcher::start(config_path.clone(), move |_changed_path| {
        let _ = cfg_tx.send(());
    }) {
        Ok(watcher) => {
            info!(path = %config_path.display(), "watching config file for live hot-reload");
            Some(watcher)
        }
        Err(err) => {
            warn!(error = %err, "could not start config file watcher");
            None
        }
    };

    loop_handle
        .insert_source(cfg_rx, |event, _, data| {
            if matches!(event, calloop_channel::Event::Msg(())) {
                let _ = data.state.reload_config_from_disk();
            }
        })
        .map_err(|e| anyhow::anyhow!("failed to register config reload channel: {}", e.error))?;

    let mut data = CalloopData {
        state,
        display_handle,
        backend: Box::new(winit_backend),
    };

    // Perform initial frame render so the nested window presents immediately
    if let Err(err) = data.backend.render_frame(&mut data.state) {
        warn!(error = %err, "initial frame render failed");
    }
    let _ = data.display_handle.flush_clients();

    let mut anim_timer_token: Option<RegistrationToken> = None;

    // 100% interrupt-driven main loop (blocks in epoll when idle -> 0.0% idle CPU)
    while data.state.running {
        // Arm animation frame timer ONLY when animations are actively running; disarm at rest.
        let anim_active = data.state.animations.is_active();
        if anim_active && anim_timer_token.is_none() {
            let timer = Timer::from_duration(ANIMATION_FRAME_INTERVAL);
            match loop_handle.insert_source(timer, |_, _, data| {
                let now = Instant::now();
                if data.state.animations.tick(now) {
                    data.state.sync_animated_positions();
                    data.state.schedule_render();
                }
                if data.state.animations.is_active() {
                    TimeoutAction::ToDuration(ANIMATION_FRAME_INTERVAL)
                } else {
                    TimeoutAction::Drop
                }
            }) {
                Ok(token) => anim_timer_token = Some(token),
                Err(err) => warn!(error = %err, "failed to arm animation timer"),
            }
        } else if !anim_active {
            if let Some(token) = anim_timer_token.take() {
                loop_handle.remove(token);
            }
        }

        // Wait indefinitely until an OS/Wayland/IPC/winit/animation interrupt occurs
        if let Err(err) = event_loop.dispatch(None, &mut data) {
            error!(error = %err, "calloop dispatch failed");
            break;
        }

        // Broadcast any pending IPC events to subscribed wm-ui / wm-tui clients
        let ipc_events = data.state.drain_ipc_events();
        if !ipc_events.is_empty() {
            ipc_guard.broadcaster.broadcast(&ipc_events);
        }

        // Render only when damage or redraw was scheduled
        if data.state.take_needs_redraw() {
            if data.state.take_full_damage() {
                data.backend.reset_damage();
            }
            if let Err(err) = data.backend.render_frame(&mut data.state) {
                warn!(error = %err, "frame render error");
            }
        }

        let _ = data.display_handle.flush_clients();
    }

    info!("CrabWM exited cleanly");
    Ok(())
}

fn init_tracing() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info,wm_core=debug"));
    tracing_subscriber::fmt().with_env_filter(filter).init();
}
