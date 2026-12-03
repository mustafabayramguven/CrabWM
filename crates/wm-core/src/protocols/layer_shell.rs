//! `wlr-layer-shell` protocol handler (layer mapping, exclusive zones, popups, keyboard interactivity).
//!
//! Ownership: Worker H2 (`crates/wm-core/src/protocols/**`).

use smithay::backend::renderer::utils::with_renderer_surface_state;
use smithay::delegate_layer_shell;
use smithay::desktop::{
    get_popup_toplevel_coords, layer_map_for_output, LayerSurface as DesktopLayerSurface,
    PopupKind, WindowSurfaceType,
};
use smithay::output::Output;
use smithay::reexports::wayland_server::protocol::wl_output::WlOutput;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Rectangle, SERIAL_COUNTER};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::wlr_layer::{
    KeyboardInteractivity, Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData,
    WlrLayerShellHandler, WlrLayerShellState,
};
use smithay::wayland::shell::xdg::PopupSurface;
use tracing::{debug, warn};

use crate::state::WmState;

impl WlrLayerShellHandler for WmState {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        output: Option<WlOutput>,
        layer: Layer,
        namespace: String,
    ) {
        let target_output = output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.active_output().cloned());

        debug!(
            ?layer,
            %namespace,
            output = target_output.as_ref().map(|o| o.name()),
            "new wlr-layer-shell surface"
        );

        let Some(out) = target_output else {
            // No output registered yet; still answer configure so client won't stall.
            surface.send_configure();
            return;
        };

        let desktop_layer = DesktopLayerSurface::new(surface, namespace);
        {
            let mut map = layer_map_for_output(&out);
            if let Err(err) = map.map_layer(&desktop_layer) {
                warn!(?err, "failed to map wlr-layer-shell surface");
            }
            map.arrange();
        }
        self.relayout_all();
        self.schedule_full_damage();
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let destroyed_wl = surface.wl_surface();
        let had_kbd_focus = self
            .keyboard
            .as_ref()
            .and_then(|kbd| kbd.current_focus())
            .is_some_and(|focused| focused == *destroyed_wl);

        debug!(had_kbd_focus, "wlr-layer-shell surface destroyed");

        for output in &self.outputs {
            let mut map = layer_map_for_output(output);
            let matching = map
                .layers()
                .find(|l| l.layer_surface() == &surface)
                .cloned();
            if let Some(layer) = matching {
                map.unmap_layer(&layer);
                map.arrange();
            }
        }

        if had_kbd_focus {
            self.restore_window_focus();
        }
        self.relayout_all();
        self.schedule_full_damage();
    }

    fn new_popup(&mut self, parent: WlrLayerSurface, popup: PopupSurface) {
        let kind = PopupKind::Xdg(popup.clone());
        let parent_wl = parent.wl_surface();

        let mut unconstrain_target = None;
        for output in &self.outputs {
            let map = layer_map_for_output(output);
            if let Some(layer) = map.layer_for_surface(parent_wl, WindowSurfaceType::TOPLEVEL) {
                if let Some(layer_geo) = map.layer_geometry(layer) {
                    let out_rect = self.output_logical_rect(output);
                    let mut target = Rectangle::<i32, Logical>::new(
                        (out_rect.x, out_rect.y).into(),
                        (out_rect.width, out_rect.height).into(),
                    );
                    target.loc -= get_popup_toplevel_coords(&kind);
                    target.loc -= layer_geo.loc;
                    unconstrain_target = Some(target);
                    break;
                }
            }
        }

        if let Some(target) = unconstrain_target {
            popup.with_pending_state(|pending| {
                pending.geometry = pending.positioner.get_unconstrained_geometry(target);
            });
        }

        if let Err(err) = self.popups.track_popup(kind) {
            warn!(?err, "failed to track layer-shell popup");
        }
        if let Err(err) = popup.send_configure() {
            warn!(error = %err, "failed to send layer-shell popup configure");
        }
    }
}

/// Processes commits on `wlr-layer-shell` surfaces:
/// - Arranges output layer maps and sends initial configure on first commit.
/// - Manages Wayland keyboard focus for `KeyboardInteractivity::Exclusive` overlay/top surfaces
///   and restores window focus when a focused layer unmaps (null buffer) or drops interactivity.
/// - Recomputes workspace layouts whenever exclusive zones change.
pub fn handle_layer_commit(state: &mut WmState, surface: &WlSurface) {
    let mut matched_layer: Option<(DesktopLayerSurface, bool, bool)> = None;

    for output in &state.outputs {
        let mut map = layer_map_for_output(output);
        let found = map.layers().find(|l| l.wl_surface() == surface).cloned();
        if let Some(layer) = found {
            let old_zone = map.non_exclusive_zone();
            let initial_configure_sent = with_states(surface, |states| {
                states
                    .data_map
                    .get::<LayerSurfaceData>()
                    .map(|data| data.lock().unwrap().initial_configure_sent)
                    .unwrap_or(true)
            });

            map.arrange();
            if !initial_configure_sent {
                layer.layer_surface().send_configure();
            }

            let new_zone = map.non_exclusive_zone();
            matched_layer = Some((layer, !initial_configure_sent, old_zone != new_zone));
            break;
        }
    }

    let Some((layer, initial_configured_now, zone_changed)) = matched_layer else {
        return;
    };

    let cached = layer.cached_state();
    let has_buffer =
        with_renderer_surface_state(surface, |s| s.buffer().is_some()).unwrap_or(false);
    let is_currently_focused = state
        .keyboard
        .as_ref()
        .and_then(|kbd| kbd.current_focus())
        .is_some_and(|focused| focused == *surface);

    let wants_exclusive_focus = has_buffer
        && matches!(cached.layer, Layer::Overlay | Layer::Top)
        && cached.keyboard_interactivity == KeyboardInteractivity::Exclusive;

    if wants_exclusive_focus {
        if !is_currently_focused {
            if let Some(keyboard) = state.keyboard.clone() {
                let serial = SERIAL_COUNTER.next_serial();
                keyboard.set_focus(state, Some(surface.clone()), serial);
            }
        }
    } else if is_currently_focused
        && (!has_buffer || cached.keyboard_interactivity == KeyboardInteractivity::None)
    {
        state.restore_window_focus();
    }

    if zone_changed || initial_configured_now {
        state.relayout_all();
        state.schedule_full_damage();
    }
}

delegate_layer_shell!(WmState);

