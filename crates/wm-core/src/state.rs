//! Central compositor state (`WmState`), window metadata registry, client state,
//! and Calloop event-loop data container.
//!
//! Ownership: Orchestrator-frozen contract shared across Worker H1 (`backend`, `render`,
//! `animation`) and Worker H2 (`protocols`, `input`, `workspace`, `layout`, `rules`).

use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use smithay::desktop::{PopupManager, Space, Window};
use smithay::input::pointer::{CursorImageStatus, PointerHandle};
use smithay::input::{keyboard::KeyboardHandle, Seat, SeatState};
use smithay::output::{Mode as OutputMode, Output, Subpixel};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::backend::{ClientData, ClientId, DisconnectReason};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::DisplayHandle;
use smithay::utils::{Clock, Logical, Monotonic, Physical, Point, Size, Transform, SERIAL_COUNTER};
use smithay::wayland::compositor::{
    with_surface_tree_downward, CompositorClientState, CompositorState, SurfaceAttributes,
    TraversalAction,
};
use smithay::wayland::output::OutputManagerState;
use smithay::wayland::selection::data_device::DataDeviceState;
use smithay::wayland::selection::wlr_data_control::DataControlState;
use smithay::wayland::shell::wlr_layer::WlrLayerShellState;
use smithay::wayland::shell::xdg::XdgShellState;
use smithay::wayland::shm::ShmState;
use smithay::wayland::tablet_manager::TabletManagerState;
use tracing::{debug, info, warn};
use wm_ipc::{
    CursorSource, IpcEvent, KeyAction, LayoutKind, MonitorInfo, OsdEvent, Rect, StateSnapshot,
    WindowInfo, WmConfig, WorkspaceMode,
};

use crate::animation::AnimationEngine;
use crate::backend::CompositorBackend;
use crate::input::cursor::CursorManager;
use crate::input::keybinds::KeybindManager;
use crate::layout::{compute_layout, LayoutParams};
use crate::rules::RulesEngine;
use crate::workspace::WorkspaceManager;

/// Per-Wayland-client state stored in `wayland-server`.
#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, client_id: ClientId) {
        debug!(?client_id, "wayland client connected");
    }

    fn disconnected(&self, client_id: ClientId, reason: DisconnectReason) {
        debug!(?client_id, ?reason, "wayland client disconnected");
    }
}

/// Flat metadata record for a managed XDG toplevel window.
pub struct ManagedWindow {
    pub id: u64,
    pub window: Window,
    pub app_id: String,
    pub title: String,
    pub workspace: u32,
    pub monitor: String,
    pub floating: bool,
    pub fullscreen: bool,
    pub scratchpad: bool,
    pub opacity: f32,
    /// Logical target geometry assigned by layout or floating move/resize.
    pub geometry: Rect,
    /// Saved floating geometry restored when exiting fullscreen/tiling.
    pub floating_geometry: Option<Rect>,
    /// Whether the initial XDG configure has been sent.
    pub initial_configured: bool,
    /// Whether window rules have been evaluated for this window.
    pub rules_applied: bool,
}

impl ManagedWindow {
    pub fn wl_surface(&self) -> Option<&WlSurface> {
        self.window.toplevel().map(|t| t.wl_surface())
    }

    pub fn to_window_info(&self, focused: bool) -> WindowInfo {
        WindowInfo {
            id: self.id,
            app_id: self.app_id.clone(),
            title: self.title.clone(),
            workspace: self.workspace,
            monitor: self.monitor.clone(),
            geometry: self.geometry,
            floating: self.floating,
            fullscreen: self.fullscreen,
            scratchpad: self.scratchpad,
            focused,
            opacity: self.opacity,
        }
    }
}

/// Event-loop top-level container holding compositor state alongside the active backend.
pub struct CalloopData {
    pub state: WmState,
    pub display_handle: DisplayHandle,
    pub backend: Box<dyn CompositorBackend>,
}

/// Core compositor state shared across Wayland protocol handlers, IPC server, and renderer.
pub struct WmState {
    // Wayland protocol globals
    pub display_handle: DisplayHandle,
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    /// Keeps the `zxdg_output_manager_v1` Wayland global alive for the compositor's lifetime.
    #[allow(dead_code)]
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Self>,
    pub data_device_state: DataDeviceState,
    pub data_control_state: DataControlState,
    /// Keeps the `zwp_tablet_manager_v2` Wayland global alive for the compositor's lifetime.
    #[allow(dead_code)]
    pub tablet_manager_state: TabletManagerState,

    // Seat & input handles
    pub seat: Seat<Self>,
    #[allow(dead_code)]
    pub seat_name: String,
    pub keyboard: Option<KeyboardHandle<Self>>,
    pub pointer: Option<PointerHandle<Self>>,
    pub pointer_location: Point<f64, Logical>,
    pub cursor_status: CursorImageStatus,
    pub active_cursor_source: CursorSource,

    // Desktop, outputs & managed windows
    pub space: Space<Window>,
    pub popups: PopupManager,
    pub outputs: Vec<Output>,
    pub focused_output: Option<String>,
    pub windows: Vec<ManagedWindow>,
    pub focused_window: Option<u64>,
    pub next_window_id: u64,

    // Worker-owned modular subsystems
    pub animations: AnimationEngine,
    pub workspaces: WorkspaceManager,
    pub rules: RulesEngine,
    pub keybinds: KeybindManager,
    pub cursor: CursorManager,

    // Alt-Tab overlay metadata state
    pub alt_tab_active: bool,
    pub alt_tab_index: usize,

    // Configuration & loop control
    pub config: WmConfig,
    pub config_path: PathBuf,
    pub wayland_socket_name: String,
    pub running: bool,
    pub needs_redraw: bool,
    pub damage_all_outputs: bool,
    pub start_time: Instant,
    /// Monotonic compositor clock (v2 presentation timing hook).
    #[allow(dead_code)]
    pub clock: Clock<Monotonic>,
    pub pending_ipc_events: Vec<IpcEvent>,
}

impl WmState {
    pub fn new(
        display_handle: DisplayHandle,
        config: WmConfig,
        config_path: PathBuf,
        wayland_socket_name: String,
    ) -> Self {
        let compositor_state = CompositorState::new::<Self>(&display_handle);
        let xdg_shell_state = XdgShellState::new::<Self>(&display_handle);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&display_handle);
        let shm_state = ShmState::new::<Self>(&display_handle, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&display_handle);
        let data_device_state = DataDeviceState::new::<Self>(&display_handle);
        let data_control_state = DataControlState::new::<Self, _>(&display_handle, None, |_| true);
        let tablet_manager_state = TabletManagerState::new::<Self>(&display_handle);

        let mut seat_state = SeatState::new();
        let seat_name = "seat0".to_string();
        let seat = seat_state.new_wl_seat(&display_handle, seat_name.clone());

        let animations = AnimationEngine::new(
            config.appearance.animations_enabled,
            config.appearance.animation_duration_ms,
        );
        let workspaces = WorkspaceManager::new(&config.workspaces);
        let rules = RulesEngine::new(&config.rules);
        let keybinds = KeybindManager::new(config.keybinds.clone());
        let cursor = CursorManager::new(&config.input);

        let mut state = Self {
            display_handle,
            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            shm_state,
            output_manager_state,
            seat_state,
            data_device_state,
            data_control_state,
            tablet_manager_state,
            seat,
            seat_name,
            keyboard: None,
            pointer: None,
            pointer_location: (0.0, 0.0).into(),
            cursor_status: CursorImageStatus::default_named(),
            active_cursor_source: CursorSource::Pointer,
            space: Space::default(),
            popups: PopupManager::default(),
            outputs: Vec::new(),
            focused_output: None,
            windows: Vec::new(),
            focused_window: None,
            next_window_id: 1,
            animations,
            workspaces,
            rules,
            keybinds,
            cursor,
            alt_tab_active: false,
            alt_tab_index: 0,
            config,
            config_path,
            wayland_socket_name,
            running: true,
            needs_redraw: true,
            damage_all_outputs: true,
            start_time: Instant::now(),
            clock: Clock::new(),
            pending_ipc_events: Vec::new(),
        };

        crate::input::init_seat(&mut state);
        state
    }

    pub fn register_output(&mut self, output: Output, location: Point<i32, Logical>) {
        let name = output.name();
        output.create_global::<Self>(&self.display_handle);
        self.space.map_output(&output, location);
        self.workspaces.ensure_monitor(&name);
        if self.focused_output.is_none() {
            self.focused_output = Some(name);
        }
        self.outputs.push(output);
        self.schedule_full_damage();
    }

    pub fn update_output_mode(
        &mut self,
        output: &Output,
        size: Size<i32, Physical>,
        scale_factor: f64,
    ) {
        let mode = OutputMode {
            size,
            refresh: 60_000,
        };
        let scale = smithay::output::Scale::Integer(scale_factor.round().max(1.0) as i32);
        output.change_current_state(Some(mode), Some(Transform::Flipped180), Some(scale), None);
        output.set_preferred(mode);
        self.relayout_all();
        self.schedule_full_damage();
    }

    pub fn active_output(&self) -> Option<&Output> {
        if let Some(ref name) = self.focused_output {
            if let Some(out) = self.outputs.iter().find(|o| o.name() == *name) {
                return Some(out);
            }
        }
        self.outputs.first()
    }

    pub fn active_output_name(&self) -> String {
        self.active_output()
            .map(|o| o.name())
            .unwrap_or_else(|| "winit-0".to_string())
    }

    pub fn output_logical_rect(&self, output: &Output) -> Rect {
        let geo = self
            .space
            .output_geometry(output)
            .unwrap_or_else(|| smithay::utils::Rectangle::from_size((1280, 800).into()));
        Rect::new(geo.loc.x, geo.loc.y, geo.size.w, geo.size.h)
    }

    pub fn alloc_window_id(&mut self) -> u64 {
        let id = self.next_window_id;
        self.next_window_id += 1;
        id
    }

    pub fn schedule_render(&mut self) {
        self.needs_redraw = true;
    }

    pub fn schedule_full_damage(&mut self) {
        self.needs_redraw = true;
        self.damage_all_outputs = true;
    }

    pub fn take_needs_redraw(&mut self) -> bool {
        std::mem::take(&mut self.needs_redraw)
    }

    pub fn take_full_damage(&mut self) -> bool {
        std::mem::take(&mut self.damage_all_outputs)
    }

    pub fn push_ipc_event(&mut self, event: IpcEvent) {
        self.pending_ipc_events.push(event);
    }

    pub fn drain_ipc_events(&mut self) -> Vec<IpcEvent> {
        std::mem::take(&mut self.pending_ipc_events)
    }

    pub fn find_window_by_surface(&self, surface: &WlSurface) -> Option<&ManagedWindow> {
        self.windows
            .iter()
            .find(|w| w.wl_surface() == Some(surface))
    }

    pub fn find_window_by_surface_mut(&mut self, surface: &WlSurface) -> Option<&mut ManagedWindow> {
        self.windows
            .iter_mut()
            .find(|w| w.wl_surface() == Some(surface))
    }

    pub fn find_window_by_id(&self, id: u64) -> Option<&ManagedWindow> {
        self.windows.iter().find(|w| w.id == id)
    }

    pub fn find_window_by_id_mut(&mut self, id: u64) -> Option<&mut ManagedWindow> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    /// Returns whether `win` should be displayed on screen given active workspaces & scratchpad state.
    pub fn is_window_visible(&self, win: &ManagedWindow) -> bool {
        if win.scratchpad {
            return self.workspaces.scratchpad_visible();
        }
        let active_ws = self.workspaces.active_workspace_for(&win.monitor);
        win.workspace == active_ws
    }

    /// Focuses window `id` (or clears keyboard focus if `None`), raising it in `Space`.
    pub fn focus_window(&mut self, id: Option<u64>) {
        if self.focused_window == id {
            return;
        }
        self.focused_window = id;

        let target_surface = id.and_then(|wid| {
            let win = self.windows.iter().find(|w| w.id == wid)?;
            let surf = win.wl_surface()?.clone();
            Some((win.window.clone(), surf, win.workspace, win.monitor.clone()))
        });

        // Update XDG Activated state on all windows
        for win in &self.windows {
            let is_active = Some(win.id) == self.focused_window;
            if let Some(toplevel) = win.window.toplevel() {
                toplevel.with_pending_state(|s| {
                    if is_active {
                        s.states.set(xdg_toplevel::State::Activated);
                    } else {
                        s.states.unset(xdg_toplevel::State::Activated);
                    }
                });
                if win.initial_configured {
                    toplevel.send_pending_configure();
                }
            }
        }

        if let Some((window, surface, _ws, monitor)) = target_surface {
            self.focused_output = Some(monitor);
            self.space.raise_element(&window, true);
            if let Some(keyboard) = self.keyboard.clone() {
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.set_focus(self, Some(surface), serial);
            }
        } else if let Some(keyboard) = self.keyboard.clone() {
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.set_focus(self, None, serial);
        }

        self.push_ipc_event(IpcEvent::FocusChanged {
            window_id: self.focused_window,
        });
        self.schedule_render();
    }

    /// Removes a destroyed toplevel window from compositor tracking and triggers relayout.
    pub fn remove_window_by_surface(&mut self, surface: &WlSurface) {
        if let Some(pos) = self
            .windows
            .iter()
            .position(|w| w.wl_surface() == Some(surface))
        {
            let removed = self.windows.remove(pos);
            self.space.unmap_elem(&removed.window);
            self.animations.remove_window(removed.id);
            if self.focused_window == Some(removed.id) {
                let next_focus = self
                    .windows
                    .iter()
                    .rev()
                    .find(|w| self.is_window_visible(w))
                    .map(|w| w.id);
                self.focused_window = None;
                self.focus_window(next_focus);
            }
            self.relayout_all();
            self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            self.schedule_full_damage();
        }
    }

    /// Logical area on `output` excluding `wlr-layer-shell` exclusive zones (bars/docks).
    pub fn usable_output_rect(&self, output: &Output) -> Rect {
        let full = self.output_logical_rect(output);
        let layer_map = smithay::desktop::layer_map_for_output(output);
        let zone = layer_map.non_exclusive_zone();
        if zone.size.w > 0 && zone.size.h > 0 {
            Rect::new(
                full.x + zone.loc.x,
                full.y + zone.loc.y,
                zone.size.w,
                zone.size.h,
            )
        } else {
            full
        }
    }

    /// Re-applies keyboard focus to the currently tracked `focused_window` (e.g., after an
    /// exclusive-keyboard layer-shell overlay like `wm-ui` Alt-Tab hides or closes).
    pub fn restore_window_focus(&mut self) {
        let target_surface = self.focused_window.and_then(|wid| {
            self.windows
                .iter()
                .find(|w| w.id == wid && self.is_window_visible(w))
                .and_then(|w| w.wl_surface().cloned())
        });
        if let Some(keyboard) = self.keyboard.clone() {
            let serial = SERIAL_COUNTER.next_serial();
            keyboard.set_focus(self, target_surface, serial);
        }
        self.schedule_render();
    }

    /// Confirms the active Alt-Tab selection, focusing the chosen window and dismissing the UI.
    pub fn commit_alt_tab(&mut self) {
        if !self.alt_tab_active {
            return;
        }
        let target_id = self.windows.get(self.alt_tab_index).map(|w| w.id);
        self.alt_tab_active = false;
        self.alt_tab_index = 0;

        if let Some(wid) = target_id {
            // Switch to target window's workspace (or reveal scratchpad) if needed
            if let Some(win) = self.find_window_by_id(wid) {
                let is_sp = win.scratchpad;
                let mon = win.monitor.clone();
                let ws = win.workspace;
                if is_sp && !self.workspaces.scratchpad_visible() {
                    self.workspaces.toggle_scratchpad();
                    self.relayout_all();
                } else if !is_sp && self.workspaces.active_workspace_for(&mon) != ws {
                    self.workspaces.switch_workspace(&mon, ws);
                    self.relayout_all();
                }
            }
            self.focus_window(Some(wid));
        }

        self.push_ipc_event(IpcEvent::Osd(OsdEvent::AltTabState {
            visible: false,
            selected_index: 0,
            windows: Vec::new(),
        }));
        self.schedule_render();
    }

    /// Cancels Alt-Tab without changing window focus and dismisses the overlay.
    pub fn cancel_alt_tab(&mut self) {
        if !self.alt_tab_active {
            return;
        }
        self.alt_tab_active = false;
        self.alt_tab_index = 0;
        self.push_ipc_event(IpcEvent::Osd(OsdEvent::AltTabState {
            visible: false,
            selected_index: 0,
            windows: Vec::new(),
        }));
        self.restore_window_focus();
    }

    /// Updates `Space` window locations from in-flight window and scroll animations without
    /// re-queuing animations or emitting redundant XDG configure storms at 60 FPS.
    pub fn sync_animated_positions(&mut self) {
        let outputs: Vec<(String, Rect)> = self
            .outputs
            .iter()
            .map(|o| (o.name(), self.usable_output_rect(o)))
            .collect();

        for (mon_name, area) in &outputs {
            let active_ws = self.workspaces.active_workspace_for(mon_name);
            if let Some(scroll_offset) = self.animations.current_scroll_offset(active_ws) {
                let layout_kind = self.workspaces.layout_for(active_ws);
                if layout_kind == LayoutKind::Scrolling {
                    let tiled_ids: Vec<u64> = self
                        .windows
                        .iter()
                        .filter(|w| {
                            !w.scratchpad
                                && !w.floating
                                && !w.fullscreen
                                && w.monitor == *mon_name
                                && w.workspace == active_ws
                        })
                        .map(|w| w.id)
                        .collect();
                    let params = LayoutParams {
                        area: *area,
                        inner_gap: self.config.appearance.inner_gap,
                        outer_gap: self.config.appearance.outer_gap,
                        border_width: self.config.appearance.border_width,
                        master_ratio: self.config.workspaces.master_ratio,
                        scroll_column_width_ratio: self.config.workspaces.scroll_column_width_ratio,
                        scroll_offset,
                    };
                    for (wid, rect) in compute_layout(layout_kind, &tiled_ids, &params) {
                        if let Some(win) = self.windows.iter().find(|w| w.id == wid) {
                            self.space
                                .map_element(win.window.clone(), (rect.x, rect.y), false);
                        }
                    }
                }
            }
        }

        for win in &self.windows {
            if !self.is_window_visible(win) {
                continue;
            }
            if let Some(draw_rect) = self.animations.current_window_rect(win.id) {
                self.space
                    .map_element(win.window.clone(), (draw_rect.x, draw_rect.y), false);
            } else {
                self.space
                    .map_element(win.window.clone(), (win.geometry.x, win.geometry.y), false);
            }
        }
        self.space.refresh();
    }

    /// Recomputes layout geometry for all outputs/active workspaces, configures toplevels,
    /// updates `Space` mappings, and queues animations when geometry changes.
    pub fn relayout_all(&mut self) {
        let now = Instant::now();
        let outputs: Vec<(String, Rect, Rect)> = self
            .outputs
            .iter()
            .map(|o| (o.name(), self.output_logical_rect(o), self.usable_output_rect(o)))
            .collect();

        // Sync visibility in Space
        let mut visible_ids = Vec::new();
        for (mon_name, full_area, usable_area) in &outputs {
            let active_ws = self.workspaces.active_workspace_for(mon_name);
            let layout_kind = self.workspaces.layout_for(active_ws);
            let scroll_offset = self
                .animations
                .current_scroll_offset(active_ws)
                .unwrap_or_else(|| self.workspaces.scroll_offset(active_ws));

            let tiled_ids: Vec<u64> = self
                .windows
                .iter()
                .filter(|w| {
                    !w.scratchpad
                        && !w.floating
                        && !w.fullscreen
                        && w.monitor == *mon_name
                        && w.workspace == active_ws
                })
                .map(|w| w.id)
                .collect();

            let params = LayoutParams {
                area: *usable_area,
                inner_gap: self.config.appearance.inner_gap,
                outer_gap: self.config.appearance.outer_gap,
                border_width: self.config.appearance.border_width,
                master_ratio: self.config.workspaces.master_ratio,
                scroll_column_width_ratio: self.config.workspaces.scroll_column_width_ratio,
                scroll_offset,
            };

            let placements = compute_layout(layout_kind, &tiled_ids, &params);
            for (wid, target_rect) in placements {
                if let Some(win) = self.windows.iter_mut().find(|w| w.id == wid) {
                    let prev = win.geometry;
                    if prev.is_empty() {
                        // Gentle open transition from inset rect when animations are enabled
                        let inset_x = (target_rect.width / 12).min(24);
                        let inset_y = (target_rect.height / 12).min(24);
                        let start = Rect::new(
                            target_rect.x + inset_x,
                            target_rect.y + inset_y,
                            (target_rect.width - inset_x * 2).max(1),
                            (target_rect.height - inset_y * 2).max(1),
                        );
                        self.animations.animate_window(wid, start, target_rect, now);
                    } else if prev != target_rect {
                        self.animations.animate_window(wid, prev, target_rect, now);
                    }
                    win.geometry = target_rect;
                    visible_ids.push(wid);
                }
            }

            // Fullscreen & floating windows on this active workspace
            for win in &mut self.windows {
                if !win.scratchpad && win.monitor == *mon_name && win.workspace == active_ws {
                    if win.fullscreen {
                        let prev = win.geometry;
                        if !prev.is_empty() && prev != *full_area {
                            self.animations
                                .animate_window(win.id, prev, *full_area, now);
                        }
                        win.geometry = *full_area;
                        visible_ids.push(win.id);
                    } else if win.floating {
                        if win.geometry.is_empty() {
                            let w = (usable_area.width * 60 / 100).max(400);
                            let h = (usable_area.height * 65 / 100).max(300);
                            win.geometry = Rect::new(
                                usable_area.x + (usable_area.width - w) / 2,
                                usable_area.y + (usable_area.height - h) / 2,
                                w,
                                h,
                            );
                        }
                        visible_ids.push(win.id);
                    }
                }
            }
        }

        // Scratchpad windows (centered floating overlay on active output when visible)
        if self.workspaces.scratchpad_visible() {
            if let Some((_, _, area)) = outputs.first() {
                for win in &mut self.windows {
                    if win.scratchpad {
                        if win.geometry.is_empty() {
                            let w = (area.width * 70 / 100).max(480);
                            let h = (area.height * 70 / 100).max(360);
                            win.geometry = Rect::new(
                                area.x + (area.width - w) / 2,
                                area.y + (area.height - h) / 2,
                                w,
                                h,
                            );
                        }
                        visible_ids.push(win.id);
                    }
                }
            }
        }

        // Apply Space mapping + send pending XDG configures
        for win in &mut self.windows {
            let visible = visible_ids.contains(&win.id);
            if visible {
                let draw_rect = self
                    .animations
                    .current_window_rect(win.id)
                    .unwrap_or(win.geometry);
                self.space
                    .map_element(win.window.clone(), (draw_rect.x, draw_rect.y), false);

                if let Some(toplevel) = win.window.toplevel() {
                    toplevel.with_pending_state(|s| {
                        s.size = Some((win.geometry.width.max(1), win.geometry.height.max(1)).into());
                        if win.fullscreen {
                            s.states.set(xdg_toplevel::State::Fullscreen);
                        } else {
                            s.states.unset(xdg_toplevel::State::Fullscreen);
                        }
                        if !win.floating && !win.fullscreen {
                            s.states.set(xdg_toplevel::State::TiledLeft);
                            s.states.set(xdg_toplevel::State::TiledRight);
                            s.states.set(xdg_toplevel::State::TiledTop);
                            s.states.set(xdg_toplevel::State::TiledBottom);
                        } else {
                            s.states.unset(xdg_toplevel::State::TiledLeft);
                            s.states.unset(xdg_toplevel::State::TiledRight);
                            s.states.unset(xdg_toplevel::State::TiledTop);
                            s.states.unset(xdg_toplevel::State::TiledBottom);
                        }
                    });
                    if win.initial_configured {
                        toplevel.send_pending_configure();
                    }
                }
            } else {
                self.space.unmap_elem(&win.window);
            }
        }

        // Raise floating & scratchpad windows above tiled ones
        let floating_to_raise: Vec<Window> = self
            .windows
            .iter()
            .filter(|w| visible_ids.contains(&w.id) && (w.floating || w.scratchpad))
            .map(|w| w.window.clone())
            .collect();
        for w in floating_to_raise {
            self.space.raise_element(&w, false);
        }

        self.space.refresh();
        self.schedule_render();
    }

    /// Switches to a window's workspace (or reveals the scratchpad) if needed, then focuses it.
    pub fn focus_window_across_workspaces(&mut self, id: u64) -> bool {
        let Some((is_sp, mon, ws)) = self
            .find_window_by_id(id)
            .map(|w| (w.scratchpad, w.monitor.clone(), w.workspace))
        else {
            return false;
        };

        if is_sp && !self.workspaces.scratchpad_visible() {
            self.workspaces.toggle_scratchpad();
            self.relayout_all();
        } else if !is_sp && self.workspaces.active_workspace_for(&mon) != ws {
            let (actual_ws, changed) = self.workspaces.switch_workspace(&mon, ws);
            if changed {
                self.relayout_all();
                self.push_ipc_event(IpcEvent::Osd(OsdEvent::WorkspaceChanged {
                    workspace: actual_ws,
                    monitor: mon,
                }));
            }
        }

        self.focus_window(Some(id));
        self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
        true
    }

    /// Hot-reloads compositor configuration and broadcasts updates to IPC subscribers.
    pub fn apply_config(&mut self, new_config: WmConfig) {
        let cursor_changed = self.config.input.cursor_theme != new_config.input.cursor_theme
            || self.config.input.cursor_size != new_config.input.cursor_size
            || self.config.input.tablet_cursor_theme != new_config.input.tablet_cursor_theme
            || self.config.input.tablet_cursor_size != new_config.input.tablet_cursor_size;
        let xkb_changed = self.config.input.xkb_layout != new_config.input.xkb_layout
            || self.config.input.xkb_variant != new_config.input.xkb_variant
            || self.config.input.xkb_options != new_config.input.xkb_options
            || self.config.input.repeat_rate != new_config.input.repeat_rate
            || self.config.input.repeat_delay != new_config.input.repeat_delay;

        self.config = new_config.clone();

        self.animations.reconfigure(
            self.config.appearance.animations_enabled,
            self.config.appearance.animation_duration_ms,
        );
        self.workspaces.reconfigure(&self.config.workspaces);
        self.rules.reload(&self.config.rules);
        self.keybinds.reload(self.config.keybinds.clone());

        if cursor_changed {
            self.cursor.reload(&self.config.input);
            let (theme, size) = self.cursor.active_theme_info();
            self.push_ipc_event(IpcEvent::Osd(OsdEvent::CursorSourceChanged {
                source: self.active_cursor_source,
                theme: theme.to_string(),
                size,
            }));
        }
        if xkb_changed {
            crate::input::reload_xkb_config(self);
        }

        self.relayout_all();
        self.push_ipc_event(IpcEvent::ConfigReloaded(new_config));
        self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
        self.schedule_full_damage();
    }

    /// Reloads `~/.config/wm/config.toml` from disk if present.
    pub fn reload_config_from_disk(&mut self) -> Result<(), String> {
        match WmConfig::load_or_default(&self.config_path) {
            Ok(cfg) => {
                info!(path = %self.config_path.display(), "reloaded configuration from disk");
                self.apply_config(cfg);
                Ok(())
            }
            Err(err) => {
                warn!(error = %err, "failed to reload config from disk");
                Err(err.to_string())
            }
        }
    }

    /// Executes a high-level compositor action triggered by keybind or IPC.
    pub fn dispatch_action(&mut self, action: KeyAction) {
        match action {
            KeyAction::Spawn(cmd) => {
                let mut parts = cmd.split_whitespace();
                if let Some(program) = parts.next() {
                    let args: Vec<&str> = parts.collect();
                    let mut command = Command::new(program);
                    command.args(&args);
                    if !self.wayland_socket_name.is_empty() {
                        command.env("WAYLAND_DISPLAY", &self.wayland_socket_name);
                    }
                    match command.spawn() {
                        Ok(child) => info!(program, pid = child.id(), "spawned client process"),
                        Err(err) => warn!(program, error = %err, "failed to spawn process"),
                    }
                }
            }
            KeyAction::CloseFocused => {
                if let Some(wid) = self.focused_window {
                    if let Some(win) = self.find_window_by_id(wid) {
                        if let Some(toplevel) = win.window.toplevel() {
                            toplevel.send_close();
                        }
                    }
                }
            }
            KeyAction::FocusNext => self.cycle_focus(1),
            KeyAction::FocusPrev => self.cycle_focus(-1),
            KeyAction::FocusDirection(dir) => {
                let step = match dir {
                    wm_ipc::Direction::Left | wm_ipc::Direction::Up => -1,
                    wm_ipc::Direction::Right | wm_ipc::Direction::Down => 1,
                };
                self.cycle_focus(step);
            }
            KeyAction::SwapMaster => {
                let mon = self.active_output_name();
                let ws = self.workspaces.active_workspace_for(&mon);
                if let Some(focused_id) = self.focused_window {
                    let first_idx = self
                        .windows
                        .iter()
                        .position(|w| !w.scratchpad && !w.floating && w.monitor == mon && w.workspace == ws);
                    let focused_idx = self.windows.iter().position(|w| w.id == focused_id);
                    if let (Some(a), Some(b)) = (first_idx, focused_idx) {
                        if a != b {
                            self.windows.swap(a, b);
                            self.relayout_all();
                        }
                    }
                }
            }
            KeyAction::MoveDirection(_) => {
                self.cycle_focus(1);
            }
            KeyAction::SwitchWorkspace(ws) => {
                let mon = self.active_output_name();
                let (actual_ws, changed) = self.workspaces.switch_workspace(&mon, ws);
                if changed {
                    self.relayout_all();
                    let next_focus = self
                        .windows
                        .iter()
                        .rev()
                        .find(|w| self.is_window_visible(w))
                        .map(|w| w.id);
                    self.focus_window(next_focus);
                    self.push_ipc_event(IpcEvent::Osd(OsdEvent::WorkspaceChanged {
                        workspace: actual_ws,
                        monitor: mon,
                    }));
                    self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
                }
            }
            KeyAction::MoveToWorkspace(ws) => {
                if let Some(wid) = self.focused_window {
                    if let Some(win) = self.find_window_by_id_mut(wid) {
                        win.workspace = ws;
                        win.scratchpad = false;
                    }
                    self.relayout_all();
                    self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
                }
            }
            KeyAction::SetLayout(layout) => {
                let mon = self.active_output_name();
                let ws = self.workspaces.active_workspace_for(&mon);
                self.workspaces.set_layout(ws, layout);
                self.relayout_all();
                self.push_ipc_event(IpcEvent::Osd(OsdEvent::LayoutChanged {
                    workspace: ws,
                    layout,
                }));
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            KeyAction::CycleLayout => {
                let mon = self.active_output_name();
                let ws = self.workspaces.active_workspace_for(&mon);
                let layout = self.workspaces.cycle_layout(ws);
                self.relayout_all();
                self.push_ipc_event(IpcEvent::Osd(OsdEvent::LayoutChanged {
                    workspace: ws,
                    layout,
                }));
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            KeyAction::ToggleFloating => {
                if let Some(wid) = self.focused_window {
                    if let Some(win) = self.find_window_by_id_mut(wid) {
                        win.floating = !win.floating;
                        if win.floating {
                            if let Some(saved) = win.floating_geometry {
                                win.geometry = saved;
                            }
                        } else {
                            win.floating_geometry = Some(win.geometry);
                        }
                    }
                    self.relayout_all();
                    self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
                }
            }
            KeyAction::ToggleFullscreen => {
                if let Some(wid) = self.focused_window {
                    if let Some(win) = self.find_window_by_id_mut(wid) {
                        win.fullscreen = !win.fullscreen;
                    }
                    self.relayout_all();
                    self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
                }
            }
            KeyAction::ToggleScratchpad => {
                let visible = self.workspaces.toggle_scratchpad();
                self.relayout_all();
                if visible {
                    if let Some(sp_id) = self.windows.iter().find(|w| w.scratchpad).map(|w| w.id) {
                        self.focus_window(Some(sp_id));
                    }
                }
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            KeyAction::MoveToScratchpad => {
                if let Some(wid) = self.focused_window {
                    if let Some(win) = self.find_window_by_id_mut(wid) {
                        win.scratchpad = !win.scratchpad;
                    }
                    self.relayout_all();
                    self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
                }
            }
            KeyAction::ResizeDelta { dw, dh } => {
                if let Some(wid) = self.focused_window {
                    if let Some(win) = self.find_window_by_id_mut(wid) {
                        if win.floating || win.scratchpad {
                            win.geometry.width = (win.geometry.width + dw).max(160);
                            win.geometry.height = (win.geometry.height + dh).max(120);
                            win.floating_geometry = Some(win.geometry);
                        } else {
                            let delta_ratio = dw as f32 / 1280.0;
                            self.config.workspaces.master_ratio =
                                (self.config.workspaces.master_ratio + delta_ratio).clamp(0.2, 0.85);
                        }
                    }
                    self.relayout_all();
                }
            }
            KeyAction::ScrollViewport(delta) => {
                let mon = self.active_output_name();
                let ws = self.workspaces.active_workspace_for(&mon);
                let prev = self.workspaces.scroll_offset(ws);
                let next = self.workspaces.adjust_scroll_offset(ws, delta as f64);
                self.animations
                    .animate_scroll(ws, prev, next, Instant::now());
                self.relayout_all();
            }
            KeyAction::EnterSubmap(submap) => {
                self.keybinds.set_submap(submap.clone());
                self.push_ipc_event(IpcEvent::Osd(OsdEvent::SubmapChanged { submap }));
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            KeyAction::ExitSubmap => {
                self.keybinds.set_submap(String::new());
                self.push_ipc_event(IpcEvent::Osd(OsdEvent::SubmapChanged {
                    submap: String::new(),
                }));
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            KeyAction::ToggleAltTab => {
                let visible_windows: Vec<WindowInfo> = self
                    .windows
                    .iter()
                    .map(|w| w.to_window_info(Some(w.id) == self.focused_window))
                    .collect();
                if visible_windows.is_empty() {
                    self.alt_tab_active = false;
                    self.alt_tab_index = 0;
                } else if !self.alt_tab_active {
                    self.alt_tab_active = true;
                    self.alt_tab_index = if visible_windows.len() > 1 { 1 } else { 0 };
                } else {
                    self.alt_tab_index = (self.alt_tab_index + 1) % visible_windows.len();
                }
                self.push_ipc_event(IpcEvent::Osd(OsdEvent::AltTabState {
                    visible: self.alt_tab_active,
                    selected_index: self.alt_tab_index,
                    windows: visible_windows,
                }));
            }
            KeyAction::ReloadConfig => {
                let _ = self.reload_config_from_disk();
            }
            KeyAction::Quit => {
                info!("quit action received; shutting down compositor");
                self.running = false;
            }
        }
    }

    fn cycle_focus(&mut self, delta: isize) {
        let visible: Vec<u64> = self
            .windows
            .iter()
            .filter(|w| self.is_window_visible(w))
            .map(|w| w.id)
            .collect();
        if visible.is_empty() {
            return;
        }
        let next = match self
            .focused_window
            .and_then(|fid| visible.iter().position(|&id| id == fid))
        {
            Some(idx) => {
                let len = visible.len() as isize;
                let target = (idx as isize + delta).rem_euclid(len) as usize;
                visible[target]
            }
            None => visible[0],
        };
        self.focus_window(Some(next));
    }

    pub fn set_workspace_mode(&mut self, mode: WorkspaceMode) {
        self.config.workspaces.mode = mode;
        self.workspaces.reconfigure(&self.config.workspaces);
        self.relayout_all();
        self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
    }

    pub fn set_workspace_layout(&mut self, workspace: u32, layout: LayoutKind) {
        self.config
            .workspaces
            .workspace_layouts
            .insert(workspace, layout);
        self.workspaces.set_layout(workspace, layout);
        self.relayout_all();
        self.push_ipc_event(IpcEvent::Osd(OsdEvent::LayoutChanged { workspace, layout }));
        self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
    }

    /// Captures a complete serializable snapshot for `wm-ipc` queries & event broadcasts.
    pub fn snapshot(&self) -> StateSnapshot {
        let monitors: Vec<MonitorInfo> = self
            .outputs
            .iter()
            .enumerate()
            .map(|(idx, output)| {
                let name = output.name();
                MonitorInfo {
                    id: idx as u32,
                    active_workspace: self.workspaces.active_workspace_for(&name),
                    focused: self.focused_output.as_deref() == Some(name.as_str()),
                    geometry: self.output_logical_rect(output),
                    scale: output.current_scale().fractional_scale(),
                    name,
                }
            })
            .collect();

        let workspaces = self.workspaces.workspace_infos(&self.windows);
        let windows = self
            .windows
            .iter()
            .map(|w| w.to_window_info(Some(w.id) == self.focused_window))
            .collect();

        StateSnapshot {
            monitors,
            workspaces,
            windows,
            focused_window: self.focused_window,
            active_submap: self.keybinds.active_submap().to_string(),
            active_cursor_source: self.active_cursor_source,
            scratchpad_visible: self.workspaces.scratchpad_visible(),
            config: self.config.clone(),
        }
    }

    /// Sends Wayland frame callbacks to all mapped windows and layer surfaces.
    pub fn send_frame_callbacks(&self) {
        let time = self.start_time.elapsed().as_millis() as u32;
        for output in &self.outputs {
            for elem in self.space.elements_for_output(output) {
                elem.send_frame(output, self.start_time.elapsed(), None, |_, _| {
                    Some(output.clone())
                });
            }
            let layer_map = smithay::desktop::layer_map_for_output(output);
            for layer in layer_map.layers() {
                layer.send_frame(output, self.start_time.elapsed(), None, |_, _| {
                    Some(output.clone())
                });
            }
        }
        // Also drain any unmapped-yet-committed toplevel callbacks safely
        for win in &self.windows {
            if let Some(surface) = win.wl_surface() {
                send_frames_surface_tree(surface, time);
            }
        }
    }

    /// Creates a `Subpixel::Unknown` output description helper.
    pub fn default_subpixel() -> Subpixel {
        Subpixel::Unknown
    }
}

fn send_frames_surface_tree(surface: &WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(time);
            }
        },
        |_, _, &()| true,
    );
}
