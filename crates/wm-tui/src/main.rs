//! CrabWM Floating TUI Settings Client (`wm-tui`).
//!
//! Provides a modern live control center over `$XDG_RUNTIME_DIR/wm.sock` with clean
//! offline `~/.config/wm/config.toml` fallback when `wm-core` is not running.

mod app;
mod cursors;
mod ipc;
mod ui;

use std::fs::OpenOptions;
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{self, Event};
use ratatui::DefaultTerminal;
use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::app::App;

/// Event loop poll cadence balancing snappy keyboard responsiveness with non-blocking IPC reads.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// RAII terminal guard guaranteeing raw-mode disable and alternate-screen exit on normal
/// return or early error; panic restoration is additionally armed by `ratatui::try_init()`.
struct TerminalGuard {
    terminal: DefaultTerminal,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        let terminal = ratatui::try_init()
            .context("failed to initialize terminal (raw mode / alternate screen)")?;
        Ok(Self { terminal })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = self.terminal.show_cursor();
        let _ = ratatui::try_restore();
    }
}

/// Optional logging destination so tracing output never corrupts the active TUI screen.
enum LogTarget {
    Disabled,
    File(PathBuf),
    Stderr,
}

fn parse_log_target() -> LogTarget {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--log-file" {
            if let Some(path) = args.next() {
                if !path.is_empty() {
                    return LogTarget::File(PathBuf::from(path));
                }
            }
        } else if let Some(path) = arg.strip_prefix("--log-file=") {
            if !path.is_empty() {
                return LogTarget::File(PathBuf::from(path));
            }
        } else if arg == "--log-stderr" {
            return LogTarget::Stderr;
        }
    }

    if let Ok(path) = std::env::var("WM_TUI_LOG") {
        if !path.is_empty() {
            return LogTarget::File(PathBuf::from(path));
        }
    }
    if matches!(
        std::env::var("WM_TUI_LOG_STDERR").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes")
    ) {
        return LogTarget::Stderr;
    }

    LogTarget::Disabled
}

fn init_tracing() {
    let target = parse_log_target();
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("wm_tui=info,wm_ipc=info"));

    match target {
        LogTarget::Disabled => {}
        LogTarget::Stderr => {
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(io::stderr)
                .try_init();
        }
        LogTarget::File(path) => {
            if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
                let _ = tracing_subscriber::fmt()
                    .with_env_filter(filter)
                    .with_ansi(false)
                    .with_writer(Mutex::new(file))
                    .try_init();
            }
        }
    }
}

fn run_event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    loop {
        // 1. Drain non-blocking IPC events (StateChanged, ConfigReloaded, FocusChanged, responses).
        app.poll_ipc();

        // 2. Render current application frame.
        terminal
            .draw(|frame| ui::render(frame, app))
            .context("failed to draw TUI frame")?;

        if app.should_quit {
            break;
        }

        // 3. Poll keyboard / resize input without blocking IPC updates for more than 50ms.
        if event::poll(POLL_INTERVAL).context("failed to poll terminal events")? {
            handle_terminal_event(event::read().context("failed to read terminal event")?, app);

            // Drain any immediately queued events in the same tick for crisp responsiveness.
            while !app.should_quit && event::poll(Duration::ZERO)? {
                handle_terminal_event(
                    event::read().context("failed to read queued terminal event")?,
                    app,
                );
            }
        }

        if app.should_quit {
            break;
        }
    }

    Ok(())
}

fn handle_terminal_event(ev: Event, app: &mut App) {
    match ev {
        Event::Key(key) => app.handle_key_event(key),
        Event::Resize(_, _) => {
            // Next loop iteration redraws cleanly at the updated viewport size.
        }
        _ => {}
    }
}

fn main() -> Result<()> {
    init_tracing();
    info!("starting wm-tui settings client");

    let mut app = App::new_live();
    let mut guard = TerminalGuard::enter()?;

    let result = run_event_loop(&mut guard.terminal, &mut app);
    drop(guard);

    info!("wm-tui exited cleanly");
    result
}
