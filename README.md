# CrabWM

An ultra-lightweight, interrupt-driven Wayland tiling compositor written in Rust (`smithay` + `calloop`), paired with an out-of-process `ratatui` live settings TUI (`wm-tui`) and a software-rendered `.slint` `wlr-layer-shell` OSD & Alt-Tab switcher (`wm-ui`) communicating over a Unix Domain Socket IPC (`wm-ipc`).

> **Current Version:** `v0.1.0` (v1 MVP — nested `winit` + GLES2 backend)
> **Prebuilt Linux `x86_64` Binaries:** [GitHub Releases](https://github.com/mustafabayramguven/CrabWM/releases/tag/v0.1.0)

---

## Features (v1 MVP)

- **Zero-Polling Event Loop (`calloop`):** Fully interrupt-driven Wayland display, nested `winit` input, Unix socket IPC, `notify` config hot-reload, and idle-sleeping animations (`0.0%` idle CPU at rest).
- **Strict Damage-Tracked GLES2 Rendering:** `OutputDamageTracker` skips `eglSwapBuffers` submission on unchanged frames; cached cursor textures and 4-strip external focus borders preserve damage stability and per-window opacity.
- **Wayland Protocols:** XDG Shell (`xdg_toplevel`, `xdg_popup` + grabs), `wlr-layer-shell` (exclusive zones & keyboard interactivity), `wlr-data-control` clipboard, and `zwp_tablet_v2`.
- **Dual Workspaces & 3 Tiling Layouts:**
  - Configurable **Per-Monitor Independent** vs. **Shared** workspace models.
  - Per-workspace **Master-Stack**, **Dwindle (BSP)**, and **Horizontal Scrolling (Niri-style)** layouts.
  - **Floating**, **Fullscreen**, and **Special Workspace (Scratchpad)** states.
- **Window Rules Engine:** Match `app_id` and `title` via **Glob** or **Regex** to apply `floating`, `workspace`, `opacity`, `initial_size`, and `scratchpad`.
- **Per-Device Mouse vs. Graphics Tablet Xcursor Switching:** Loads two independent Xcursor themes/sizes (`cursor_theme`/`cursor_size` and `tablet_cursor_theme`/`tablet_cursor_size`, e.g. `"dot-cursor"` at `16px`) with crisp built-in fallbacks; automatically switches when a tablet stylus enters proximity and reverts immediately on mouse/touchpad input.
- **Live Out-of-Process UI Ecosystem (`0 MB` RAM when closed):**
  - `wm-tui` — Live hot-reload configurator (Appearance, Workspaces & Layout, Input/Cursors & Keybinds, Window Rules) with offline `~/.config/wm/config.toml` fallback.
  - `wm-ui` — Lightweight `.slint` software-rendered `wlr-layer-shell` Floating OSD Pill & instant metadata-based Alt-Tab Switcher.
- **v2-Ready Backend Abstraction:** Clean `CompositorBackend` trait designed for future DRM/KMS/udev TTY backend integration without touching compositor state, layouts, or IPC.

---

## Workspace Architecture

| Crate | Binary / Lib | Description |
|---|---|---|
| [`crates/wm-ipc`](crates/wm-ipc) | Library | Frozen newline-delimited JSON IPC protocol over `$XDG_RUNTIME_DIR/wm.sock`, TOML config (`~/.config/wm/config.toml`), and `notify` hot-reload watcher |
| [`crates/wm-core`](crates/wm-core) | `wm-core` | `smithay` + `calloop` Wayland tiling compositor |
| [`crates/wm-tui`](crates/wm-tui) | `wm-tui` | Standalone `ratatui` + `crossterm` live settings client |
| [`crates/wm-ui`](crates/wm-ui) | `wm-ui` | Standalone `.slint` (software renderer) + `smithay-client-toolkit` `wlr-layer-shell` OSD & Alt-Tab client |

---

## Installation

### Option 1: Download Prebuilt Binaries (Linux `x86_64`)

Download `crabwm-v0.1.0-linux-x86_64.tar.gz` from [Releases](https://github.com/mustafabayramguven/CrabWM/releases/tag/v0.1.0):

```bash
tar -xzf crabwm-v0.1.0-linux-x86_64.tar.gz
chmod +x wm-core wm-tui wm-ui
```

### Option 2: Build from Source

**System Dependencies (Ubuntu 24.04 / Debian):**

```bash
sudo apt-get update
sudo apt-get install -y \
  libxkbcommon-dev \
  libwayland-dev \
  libegl-dev \
  libgles-dev \
  libdrm-dev \
  libfontconfig-dev \
  pkg-config
```

**Build & Test (requires Rust 1.95+):**

```bash
cargo test --workspace
cargo build --workspace --release
```

Optimized binaries (`lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`) are written to `target/release/{wm-core,wm-tui,wm-ui}`.

---

## Quick Start (Nested Testing)

1. **Start nested `wm-core`** and note the Wayland socket printed in the log (for example `wayland-1`):

```bash
RUST_LOG=info,wm_core=debug ./target/release/wm-core
```

2. **Start `wm-ui` (OSD Pill + Alt-Tab daemon)** inside the nested compositor:

```bash
WAYLAND_DISPLAY=wayland-1 ./target/release/wm-ui
```

3. **Launch a terminal and `wm-tui` inside the nested compositor:**

```bash
# Open a tiled terminal (or press Super+Return inside the nested window)
WAYLAND_DISPLAY=wayland-1 foot &

# Launch floating live settings TUI (matched by the default *wm-tui* rule)
WAYLAND_DISPLAY=wayland-1 foot --app-id=wm-tui -e ./target/release/wm-tui
```

4. **One-shot Alt-Tab switcher CLI mode:**

```bash
WAYLAND_DISPLAY=wayland-1 ./target/release/wm-ui --alttab
```

Optional logging flags for `wm-tui` (silent by default so terminal UI is never corrupted):
- `--log-file <path>` or `WM_TUI_LOG=<path>`

---

## Default Keybinds

| Keys | Action |
|---|---|
| `Super + Return` | Spawn terminal (`foot`) |
| `Super + Shift + Q` | Close focused window |
| `Super + Shift + E` | Quit compositor |
| `Super + J` / `K` / `H` / `L` | Focus next / previous / directional window |
| `Super + Space` | Cycle layout (`Master-Stack` → `Dwindle` → `Scrolling`) |
| `Super + F` | Toggle fullscreen |
| `Super + Shift + Space` | Toggle floating |
| `Super + -` / `Super + Shift + -` | Toggle scratchpad / move window to scratchpad |
| `Super + 1..9` / `Super + Shift + 1..9` | Switch workspace / move window to workspace |
| `Super + R` | Enter `resize` submap (`h`/`j`/`k`/`l` resize, `Esc`/`Enter` exit) |
| `Alt + Tab` | Open / cycle Alt-Tab switcher (release `Alt` or press `Enter` to focus, `Esc` to cancel) |
| `Super + Shift + C` | Reload `~/.config/wm/config.toml` |

---

## Configuration & IPC

- **Config File:** `~/.config/wm/config.toml` (or `$XDG_CONFIG_HOME/wm/config.toml`) — automatically watched via `notify` for live hot-reload.
- **IPC Socket:** `$XDG_RUNTIME_DIR/wm.sock` (override with `WM_IPC_SOCKET`) — newline-delimited JSON supporting synchronous requests (`Ping`, `GetSnapshot`, `PatchAppearance`, `PatchWorkspaceConfig`, `PatchInputConfig`, `SetWorkspaceLayout`, `SetWindowRules`, `FocusWindow`, `TriggerOsd`, etc.) and `Subscribe` push event streams.

Example cursor & appearance snippet in `~/.config/wm/config.toml`:

```toml
[appearance]
border_width = 2
active_border_color = "#89B4FAFF"
inactive_border_color = "#45475AFF"
background_color = "#1E1E2EFF"
inner_gap = 8
outer_gap = 12
active_opacity = 1.0
inactive_opacity = 0.94
animations_enabled = true
animation_duration_ms = 160

[input]
xkb_layout = "us"
cursor_theme = "default"
cursor_size = 24
tablet_cursor_theme = "dot-cursor"
tablet_cursor_size = 16
```

---

## Roadmap (Planned for v2)

- Native DRM/KMS/udev TTY backend behind `CompositorBackend`
- NVIDIA Explicit Sync, Direct Scanout, VRR, Tearing Control, Hybrid GPU DMA-BUF
- Rounded-corner / Kawase blur / shadow shaders
- On-demand XWayland, `ext-session-lock-v1`, fractional scaling, PipeWire screencast

---

## License

MIT
