//! XDG Shell protocol handler (`xdg_toplevel`, `xdg_popup`, `PopupManager`).
//!
//! Ownership: Worker H2 (`crates/wm-core/src/protocols/**`).

use smithay::delegate_xdg_shell;
use smithay::desktop::{
    find_popup_root_surface, get_popup_toplevel_coords, PopupKeyboardGrab, PopupKind,
    PopupPointerGrab, PopupUngrabStrategy, Window,
};
use smithay::input::pointer::Focus;
use smithay::input::Seat;
use smithay::output::Output;
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_seat::WlSeat;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle, Serial};
use smithay::wayland::compositor::{get_parent, is_sync_subsurface, with_states};
use smithay::wayland::shell::xdg::{
    PopupSurface, PositionerState, ToplevelSurface, XdgPopupSurfaceData, XdgShellHandler,
    XdgShellState, XdgToplevelSurfaceData,
};
use tracing::{debug, warn};
use wm_ipc::{IpcEvent, Rect};

use crate::state::{ManagedWindow, WmState};

fn read_toplevel_metadata(surface: &WlSurface) -> (String, String) {
    with_states(surface, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .map(|data| {
                let guard = data.lock().unwrap();
                (
                    guard.app_id.clone().unwrap_or_default(),
                    guard.title.clone().unwrap_or_default(),
                )
            })
            .unwrap_or_default()
    })
}

/// Evaluates `state.rules` for `win_id`, applies matching overrides, and marks `rules_applied = true`.
/// Returns `true` if any window property was modified by a matching rule.
fn apply_window_rules(state: &mut WmState, win_id: u64) -> bool {
    let Some((app_id, title, monitor)) = state
        .find_window_by_id(win_id)
        .map(|w| (w.app_id.clone(), w.title.clone(), w.monitor.clone()))
    else {
        return false;
    };

    let matched = state.rules.evaluate(&app_id, &title);
    if matched.is_empty() {
        if let Some(win) = state.find_window_by_id_mut(win_id) {
            win.rules_applied = true;
        }
        return false;
    }

    let output_area = state
        .outputs
        .iter()
        .find(|o| o.name() == monitor)
        .or_else(|| state.active_output())
        .map(|o| state.output_logical_rect(o))
        .unwrap_or_else(|| Rect::new(0, 0, 1280, 800));

    let Some(win) = state.find_window_by_id_mut(win_id) else {
        return false;
    };

    let mut modified = false;
    if let Some(floating) = matched.floating {
        win.floating = floating;
        modified = true;
    }
    if let Some(workspace) = matched.workspace {
        win.workspace = workspace.max(1);
        modified = true;
    }
    if let Some(opacity) = matched.opacity {
        if opacity.is_finite() {
            win.opacity = opacity.clamp(0.0, 1.0);
            modified = true;
        }
    }
    if let Some((w, h)) = matched.initial_size {
        let width = i32::try_from(w).unwrap_or(i32::MAX).max(1);
        let height = i32::try_from(h).unwrap_or(i32::MAX).max(1);
        let centered = Rect::new(
            output_area.x + (output_area.width - width) / 2,
            output_area.y + (output_area.height - height) / 2,
            width,
            height,
        );
        win.geometry = centered;
        win.floating_geometry = Some(centered);
        modified = true;
    }
    if let Some(scratchpad) = matched.scratchpad {
        win.scratchpad = scratchpad;
        modified = true;
    }

    win.rules_applied = true;
    if modified {
        debug!(
            id = win_id,
            %app_id,
            %title,
            floating = win.floating,
            workspace = win.workspace,
            opacity = win.opacity,
            scratchpad = win.scratchpad,
            geometry = ?win.geometry,
            "applied window rules"
        );
    }
    modified
}

/// Applies rules on late metadata updates (after initial configure) if rules have not yet run
/// and either `app_id` or `title` is non-empty, relayouting and updating focus when needed.
fn try_apply_late_rules(state: &mut WmState, win_id: u64) -> bool {
    let should_apply = state
        .find_window_by_id(win_id)
        .map(|w| {
            w.initial_configured
                && !w.rules_applied
                && (!w.app_id.is_empty() || !w.title.is_empty())
        })
        .unwrap_or(false);
    if !should_apply {
        return false;
    }

    let modified = apply_window_rules(state, win_id);
    if modified {
        state.relayout_all();
        if state.focused_window == Some(win_id) {
            let still_visible = state
                .find_window_by_id(win_id)
                .map(|w| state.is_window_visible(w))
                .unwrap_or(false);
            if !still_visible {
                let next_focus = state
                    .windows
                    .iter()
                    .rev()
                    .find(|w| state.is_window_visible(w))
                    .map(|w| w.id);
                state.focus_window(next_focus);
            }
        }
    }
    modified
}

fn unconstrain_popup(state: &WmState, popup: &PopupSurface) {
    let kind = PopupKind::Xdg(popup.clone());
    let Ok(root) = find_popup_root_surface(&kind) else {
        return;
    };
    let Some(win) = state.find_window_by_surface(&root) else {
        return;
    };

    let output = state
        .space
        .outputs_for_element(&win.window)
        .into_iter()
        .next()
        .or_else(|| state.active_output().cloned());
    let Some(output) = output else {
        return;
    };

    let output_geo: Rectangle<i32, Logical> =
        state.space.output_geometry(&output).unwrap_or_else(|| {
            let r = state.output_logical_rect(&output);
            Rectangle::new((r.x, r.y).into(), (r.width, r.height).into())
        });
    let window_geo: Rectangle<i32, Logical> =
        state.space.element_geometry(&win.window).unwrap_or_else(|| {
            Rectangle::new(
                (win.geometry.x, win.geometry.y).into(),
                (win.geometry.width, win.geometry.height).into(),
            )
        });

    let mut target = output_geo;
    target.loc -= get_popup_toplevel_coords(&kind);
    target.loc -= window_geo.loc;

    popup.with_pending_state(|pending| {
        pending.geometry = pending.positioner.get_unconstrained_geometry(target);
    });
}

impl XdgShellHandler for WmState {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.xdg_shell_state
    }

    fn new_toplevel(&mut self, surface: ToplevelSurface) {
        let window = Window::new_wayland_window(surface.clone());
        let id = self.alloc_window_id();
        let monitor = self.active_output_name();
        let workspace = self.workspaces.active_workspace_for(&monitor);
        let (app_id, title) = read_toplevel_metadata(surface.wl_surface());

        debug!(id, %monitor, workspace, %app_id, %title, "new xdg toplevel");

        self.windows.push(ManagedWindow {
            id,
            window,
            app_id,
            title,
            workspace,
            monitor,
            floating: false,
            fullscreen: false,
            scratchpad: false,
            opacity: self.config.appearance.active_opacity,
            geometry: Rect::default(),
            floating_geometry: None,
            initial_configured: false,
            rules_applied: false,
        });
        // Per XDG shell spec, defer initial configure until the surface's initial commit.
    }

    fn toplevel_destroyed(&mut self, surface: ToplevelSurface) {
        debug!("xdg toplevel destroyed");
        self.remove_window_by_surface(surface.wl_surface());
    }

    fn app_id_changed(&mut self, surface: ToplevelSurface) {
        let (app_id, _) = read_toplevel_metadata(surface.wl_surface());
        let update = self
            .find_window_by_surface_mut(surface.wl_surface())
            .map(|win| {
                let changed = win.app_id != app_id;
                if changed {
                    win.app_id = app_id;
                }
                (win.id, changed)
            });
        if let Some((win_id, changed)) = update {
            let rules_modified = try_apply_late_rules(self, win_id);
            if changed || rules_modified {
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
        }
    }

    fn title_changed(&mut self, surface: ToplevelSurface) {
        let (_, title) = read_toplevel_metadata(surface.wl_surface());
        let update = self
            .find_window_by_surface_mut(surface.wl_surface())
            .map(|win| {
                let changed = win.title != title;
                if changed {
                    win.title = title;
                }
                (win.id, changed)
            });
        if let Some((win_id, changed)) = update {
            let rules_modified = try_apply_late_rules(self, win_id);
            if changed || rules_modified {
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
        }
    }

    fn new_popup(&mut self, surface: PopupSurface, _positioner: PositionerState) {
        unconstrain_popup(self, &surface);
        if let Err(err) = self.popups.track_popup(PopupKind::Xdg(surface)) {
            warn!(?err, "failed to track new xdg popup");
        }
    }

    fn popup_destroyed(&mut self, _surface: PopupSurface) {
        self.popups.cleanup();
        self.schedule_render();
    }

    fn grab(&mut self, surface: PopupSurface, seat: WlSeat, serial: Serial) {
        let Some(seat) = Seat::<WmState>::from_resource(&seat) else {
            return;
        };
        let kind = PopupKind::Xdg(surface);
        let Ok(root) = find_popup_root_surface(&kind) else {
            return;
        };

        if let Ok(mut grab) = self.popups.grab_popup(root, kind, &seat, serial) {
            if let Some(keyboard) = seat.get_keyboard() {
                if keyboard.is_grabbed()
                    && !(keyboard.has_grab(serial)
                        || keyboard.has_grab(grab.previous_serial().unwrap_or(serial)))
                {
                    grab.ungrab(PopupUngrabStrategy::All);
                    return;
                }
                keyboard.set_focus(self, grab.current_grab(), serial);
                keyboard.set_grab(self, PopupKeyboardGrab::new(&grab), serial);
            }
            if let Some(pointer) = seat.get_pointer() {
                pointer.set_grab(self, PopupPointerGrab::new(&grab), serial, Focus::Keep);
            }
        }
    }

    fn reposition_request(
        &mut self,
        surface: PopupSurface,
        positioner: PositionerState,
        token: u32,
    ) {
        surface.with_pending_state(|state| {
            state.geometry = positioner.get_geometry();
            state.positioner = positioner;
        });
        unconstrain_popup(self, &surface);
        surface.send_repositioned(token);
    }

    fn fullscreen_request(&mut self, surface: ToplevelSurface, output: Option<WlOutput>) {
        if !surface
            .current_state()
            .capabilities
            .contains(xdg_toplevel::WmCapabilities::Fullscreen)
        {
            return;
        }
        let target_monitor = output
            .as_ref()
            .and_then(Output::from_resource)
            .map(|o| o.name());

        let mut found = false;
        let mut changed = false;
        if let Some(win) = self.find_window_by_surface_mut(surface.wl_surface()) {
            if let Some(mon) = target_monitor {
                if win.monitor != mon {
                    win.monitor = mon;
                    changed = true;
                }
            }
            if !win.fullscreen {
                if win.floating {
                    win.floating_geometry = Some(win.geometry);
                }
                win.fullscreen = true;
                changed = true;
            }
            found = true;
        }

        if found {
            let is_visible = self
                .find_window_by_surface(surface.wl_surface())
                .map(|w| self.is_window_visible(w))
                .unwrap_or(false);
            if changed {
                self.relayout_all();
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            if surface.is_initial_configure_sent() && (!changed || !is_visible) {
                surface.send_configure();
            }
        } else if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unfullscreen_request(&mut self, surface: ToplevelSurface) {
        let mut found = false;
        let mut changed = false;
        if let Some(win) = self.find_window_by_surface_mut(surface.wl_surface()) {
            if win.fullscreen {
                win.fullscreen = false;
                if win.floating {
                    if let Some(saved) = win.floating_geometry {
                        win.geometry = saved;
                    }
                }
                changed = true;
            }
            found = true;
        }

        if found {
            let is_visible = self
                .find_window_by_surface(surface.wl_surface())
                .map(|w| self.is_window_visible(w))
                .unwrap_or(false);
            if changed {
                self.relayout_all();
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            if surface.is_initial_configure_sent() && (!changed || !is_visible) {
                surface.send_configure();
            }
        } else if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn maximize_request(&mut self, surface: ToplevelSurface) {
        let mut found = false;
        let mut changed = false;
        if let Some(win) = self.find_window_by_surface_mut(surface.wl_surface()) {
            if !win.fullscreen {
                if win.floating {
                    win.floating_geometry = Some(win.geometry);
                }
                win.fullscreen = true;
                changed = true;
            }
            found = true;
        }

        if found {
            let is_visible = self
                .find_window_by_surface(surface.wl_surface())
                .map(|w| self.is_window_visible(w))
                .unwrap_or(false);
            if changed {
                self.relayout_all();
                self.push_ipc_event(IpcEvent::StateChanged(self.snapshot()));
            }
            if surface.is_initial_configure_sent() && (!changed || !is_visible) {
                surface.send_configure();
            }
        } else if surface.is_initial_configure_sent() {
            surface.send_configure();
        }
    }

    fn unmaximize_request(&mut self, surface: ToplevelSurface) {
        self.unfullscreen_request(surface);
    }
}

pub fn handle_xdg_commit(state: &mut WmState, surface: &WlSurface) {
    // Update cached bounding box for the root toplevel on root or desync subsurface commits.
    if !is_sync_subsurface(surface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        if let Some(win) = state.find_window_by_surface(&root) {
            win.window.on_commit();
        }
    }

    // Handle managed toplevel metadata updates and initial configure sequence.
    let win_match = state
        .find_window_by_surface(surface)
        .map(|w| (w.id, w.window.toplevel().cloned()));
    if let Some((win_id, Some(toplevel))) = win_match {
        let (app_id, title) = read_toplevel_metadata(surface);
        let mut metadata_changed = false;
        if let Some(win) = state.find_window_by_id_mut(win_id) {
            if win.app_id != app_id {
                win.app_id = app_id;
                metadata_changed = true;
            }
            if win.title != title {
                win.title = title;
                metadata_changed = true;
            }
        }

        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<XdgToplevelSurfaceData>()
                .map(|data| data.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });

        if !initial_configure_sent {
            // Apply window rules before initial layout/configure when metadata is present.
            let has_metadata = state
                .find_window_by_id(win_id)
                .map(|w| !w.rules_applied && (!w.app_id.is_empty() || !w.title.is_empty()))
                .unwrap_or(false);
            if has_metadata {
                apply_window_rules(state, win_id);
            }

            // Defer sending configure until relayout_all and focus_window populate pending state
            // so the initial configure carries both tiled geometry and Activated state cleanly.
            if let Some(win) = state.find_window_by_id_mut(win_id) {
                win.initial_configured = false;
            }
            state.relayout_all();
            let visible = state
                .find_window_by_id(win_id)
                .map(|w| state.is_window_visible(w))
                .unwrap_or(false);
            if visible {
                state.focus_window(Some(win_id));
            }
            if let Some(win) = state.find_window_by_id_mut(win_id) {
                win.initial_configured = true;
            }
            toplevel.send_configure();
            state.push_ipc_event(IpcEvent::StateChanged(state.snapshot()));
        } else if metadata_changed {
            try_apply_late_rules(state, win_id);
            state.push_ipc_event(IpcEvent::StateChanged(state.snapshot()));
        }
        return;
    }

    // Handle popup commits & initial popup configure.
    state.popups.commit(surface);
    if let Some(PopupKind::Xdg(popup)) = state.popups.find_popup(surface) {
        let initial_configure_sent = with_states(surface, |states| {
            states
                .data_map
                .get::<XdgPopupSurfaceData>()
                .map(|data| data.lock().unwrap().initial_configure_sent)
                .unwrap_or(true)
        });
        if !initial_configure_sent {
            unconstrain_popup(state, &popup);
            if let Err(err) = popup.send_configure() {
                warn!(error = %err, "failed to send initial xdg popup configure");
            }
        }
    }
}

delegate_xdg_shell!(WmState);
