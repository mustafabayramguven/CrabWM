//! Seat, keyboard, pointer, layer-shell hit-testing, Alt-Tab modal keys, and tablet input dispatch.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/input/**`).

pub mod cursor;
pub mod keybinds;

use smithay::backend::input::{
    AbsolutePositionEvent, Axis, AxisSource, ButtonState, Device, DeviceCapability, Event,
    InputBackend, InputEvent, KeyState, KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    PointerMotionEvent, ProximityState, TabletToolButtonEvent, TabletToolEvent,
    TabletToolProximityEvent, TabletToolTipEvent, TabletToolTipState,
};
use smithay::delegate_seat;
use smithay::desktop::{layer_map_for_output, WindowSurfaceType};
use smithay::input::keyboard::{FilterResult, XkbConfig};
use smithay::input::pointer::{
    AxisFrame, ButtonEvent, CursorImageStatus, MotionEvent, RelativeMotionEvent,
};
use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{Logical, Point, Serial, Size, SERIAL_COUNTER};
use smithay::wayland::selection::data_device::set_data_device_focus;
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};
use smithay::wayland::tablet_manager::{TabletDescriptor, TabletSeatTrait, TabletToolHandle};
use tracing::warn;
use wm_ipc::{CursorSource, IpcEvent, KeyAction, OsdEvent, WindowInfo};
use xkbcommon::xkb;

use crate::state::WmState;

impl SeatHandler for WmState {
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seat_state
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        let dh = &self.display_handle;
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client);
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: CursorImageStatus) {
        self.cursor_status = image;
        self.schedule_render();
    }
}

pub fn init_seat(state: &mut WmState) {
    let xkb = XkbConfig {
        layout: &state.config.input.xkb_layout,
        variant: &state.config.input.xkb_variant,
        options: if state.config.input.xkb_options.is_empty() {
            None
        } else {
            Some(state.config.input.xkb_options.clone())
        },
        ..Default::default()
    };
    if let Ok(kbd) = state.seat.add_keyboard(
        xkb,
        state.config.input.repeat_delay,
        state.config.input.repeat_rate,
    ) {
        state.keyboard = Some(kbd);
    }
    state.pointer = Some(state.seat.add_pointer());
}

pub fn reload_xkb_config(state: &mut WmState) {
    let Some(kbd) = state.keyboard.clone() else {
        return;
    };
    let layout = state.config.input.xkb_layout.clone();
    let variant = state.config.input.xkb_variant.clone();
    let options = if state.config.input.xkb_options.is_empty() {
        None
    } else {
        Some(state.config.input.xkb_options.clone())
    };
    let repeat_rate = state.config.input.repeat_rate;
    let repeat_delay = state.config.input.repeat_delay;

    let xkb = XkbConfig {
        layout: &layout,
        variant: &variant,
        options,
        ..Default::default()
    };
    if let Err(err) = kbd.set_xkb_config(state, xkb) {
        warn!(error = %err, "failed to reload XKB configuration");
    }
    kbd.change_repeat_info(repeat_rate, repeat_delay);
}

/// Checks `wlr-layer-shell` surfaces on the specified `layers` (in order) at global logical `pos`.
fn layer_surface_under(
    state: &WmState,
    pos: Point<f64, Logical>,
    layers: &[Layer],
) -> Option<(WlSurface, Point<f64, Logical>, KeyboardInteractivity)> {
    let output = state.space.output_under(pos).next()?;
    let out_rect = state.output_logical_rect(output);
    let output_loc = Point::<i32, Logical>::from((out_rect.x, out_rect.y));
    let local_pos = pos - output_loc.to_f64();

    let map = layer_map_for_output(output);
    for &target_layer in layers {
        if let Some(layer) = map.layer_under(target_layer, local_pos) {
            if let Some(geo) = map.layer_geometry(layer) {
                let layer_pos = local_pos - geo.loc.to_f64();
                if let Some((surf, surf_loc)) =
                    layer.surface_under(layer_pos, WindowSurfaceType::ALL)
                {
                    let global_loc = (output_loc + geo.loc + surf_loc).to_f64();
                    let interactivity = layer.cached_state().keyboard_interactivity;
                    return Some((surf, global_loc, interactivity));
                }
            }
        }
    }
    None
}

/// Hit-tests Wayland surfaces at global logical `pos` respecting layer stacking order:
/// 1. `Layer::Overlay` and `Layer::Top`
/// 2. Managed windows in `state.space`
/// 3. `Layer::Bottom` and `Layer::Background`
pub fn surface_under(
    state: &WmState,
    pos: Point<f64, Logical>,
) -> Option<(WlSurface, Point<f64, Logical>)> {
    if let Some((surf, loc, _)) = layer_surface_under(state, pos, &[Layer::Overlay, Layer::Top]) {
        return Some((surf, loc));
    }

    if let Some(hit) = state.space.element_under(pos).and_then(|(window, location)| {
        window
            .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
            .map(|(surface, surface_loc)| (surface, (surface_loc + location).to_f64()))
    }) {
        return Some(hit);
    }

    layer_surface_under(state, pos, &[Layer::Bottom, Layer::Background])
        .map(|(surf, loc, _)| (surf, loc))
}

fn window_under(state: &WmState, pos: Point<f64, Logical>) -> Option<u64> {
    let (window, _) = state.space.element_under(pos)?;
    state
        .windows
        .iter()
        .find(|w| &w.window == window)
        .map(|w| w.id)
}

/// Grants keyboard focus to the topmost interactive surface (overlay/top layer, window, or
/// bottom/background layer) under `pos` on pointer button press or stylus tip down.
fn focus_surface_at(state: &mut WmState, pos: Point<f64, Logical>, serial: Serial) {
    if let Some((surf, _, interactivity)) =
        layer_surface_under(state, pos, &[Layer::Overlay, Layer::Top])
    {
        if matches!(
            interactivity,
            KeyboardInteractivity::OnDemand | KeyboardInteractivity::Exclusive
        ) {
            if let Some(keyboard) = state.keyboard.clone() {
                keyboard.set_focus(state, Some(surf), serial);
                state.schedule_render();
            }
        }
        return;
    }

    if let Some(win_id) = window_under(state, pos) {
        if state.focused_window == Some(win_id) {
            // Re-apply focus in case an OnDemand/Exclusive layer surface previously held focus.
            state.restore_window_focus();
        } else {
            state.focus_window(Some(win_id));
        }
        return;
    }

    if let Some((surf, _, interactivity)) =
        layer_surface_under(state, pos, &[Layer::Bottom, Layer::Background])
    {
        if matches!(
            interactivity,
            KeyboardInteractivity::OnDemand | KeyboardInteractivity::Exclusive
        ) {
            if let Some(keyboard) = state.keyboard.clone() {
                keyboard.set_focus(state, Some(surf), serial);
                state.schedule_render();
            }
        }
    }
}

fn clamp_pointer_to_outputs(state: &WmState, pos: Point<f64, Logical>) -> Point<f64, Logical> {
    if state.outputs.is_empty() {
        return (pos.x.max(0.0), pos.y.max(0.0)).into();
    }

    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;

    for output in &state.outputs {
        let rect = state.output_logical_rect(output);
        min_x = min_x.min(rect.x);
        min_y = min_y.min(rect.y);
        max_x = max_x.max(rect.x + rect.width);
        max_y = max_y.max(rect.y + rect.height);
    }

    let clamped_x = pos.x.clamp(min_x as f64, (max_x - 1).max(min_x) as f64);
    let clamped_y = pos.y.clamp(min_y as f64, (max_y - 1).max(min_y) as f64);
    (clamped_x, clamped_y).into()
}

/// Switches active cursor source (Pointer vs. Tablet), emits `OsdEvent::CursorSourceChanged`,
/// resets cursor image status to the active theme sprite, and schedules a render.
fn switch_cursor_source(state: &mut WmState, source: CursorSource) {
    if state.cursor.set_source(source) {
        state.active_cursor_source = source;
        state.cursor_status = CursorImageStatus::default_named();
        let (theme, size) = state.cursor.active_theme_info();
        let theme = theme.to_string();
        state.push_ipc_event(IpcEvent::Osd(OsdEvent::CursorSourceChanged {
            source,
            theme,
            size,
        }));
        state.schedule_render();
    }
}

enum KeyboardIntercept {
    Action(KeyAction),
    AltTabCommit,
    AltTabCancel,
    AltTabStep(isize),
}

fn step_alt_tab(state: &mut WmState, delta: isize) {
    let windows: Vec<WindowInfo> = state
        .windows
        .iter()
        .map(|w| w.to_window_info(Some(w.id) == state.focused_window))
        .collect();
    if windows.is_empty() {
        state.alt_tab_active = false;
        state.alt_tab_index = 0;
    } else {
        let len = windows.len() as isize;
        state.alt_tab_index = (state.alt_tab_index as isize + delta).rem_euclid(len) as usize;
    }
    state.push_ipc_event(IpcEvent::Osd(OsdEvent::AltTabState {
        visible: state.alt_tab_active,
        selected_index: state.alt_tab_index,
        windows,
    }));
    state.schedule_render();
}

fn tablet_event_position<B, E>(state: &WmState, event: &E) -> Option<Point<f64, Logical>>
where
    B: InputBackend,
    E: AbsolutePositionEvent<B>,
{
    let output = state.active_output()?;
    let rect = state.output_logical_rect(output);
    let size: Size<i32, Logical> = (rect.width, rect.height).into();
    let mut pos = event.position_transformed(size);
    pos.x += rect.x as f64;
    pos.y += rect.y as f64;
    Some(pos)
}

fn apply_tablet_tool_axes<B, E>(tool: &TabletToolHandle, event: &E)
where
    B: InputBackend,
    E: TabletToolEvent<B>,
{
    if event.pressure_has_changed() {
        tool.pressure(event.pressure());
    }
    if event.distance_has_changed() {
        tool.distance(event.distance());
    }
    if event.tilt_has_changed() {
        tool.tilt(event.tilt());
    }
    if event.slider_has_changed() {
        tool.slider_position(event.slider_position());
    }
    if event.rotation_has_changed() {
        tool.rotation(event.rotation());
    }
    if event.wheel_has_changed() {
        tool.wheel(event.wheel_delta(), event.wheel_delta_discrete());
    }
}

pub fn process_input_event<B: InputBackend>(state: &mut WmState, event: InputEvent<B>) {
    match event {
        InputEvent::DeviceAdded { device } => {
            if device.has_capability(DeviceCapability::TabletTool) {
                let desc = TabletDescriptor::from(&device);
                state
                    .seat
                    .tablet_seat()
                    .add_tablet::<WmState>(&state.display_handle, &desc);
            }
        }
        InputEvent::DeviceRemoved { device } => {
            if device.has_capability(DeviceCapability::TabletTool) {
                let desc = TabletDescriptor::from(&device);
                let tablet_seat = state.seat.tablet_seat();
                tablet_seat.remove_tablet(&desc);
                if tablet_seat.count_tablets() == 0 {
                    tablet_seat.clear_tools();
                }
            }
        }
        InputEvent::Keyboard { event } => {
            let Some(keyboard) = state.keyboard.clone() else {
                return;
            };
            let keycode = event.key_code();
            let key_state = event.state();
            let time = event.time_msec();
            let serial = SERIAL_COUNTER.next_serial();

            let mut commit_alt_tab_on_release = false;
            let intercepted = keyboard.input(
                state,
                keycode,
                key_state,
                serial,
                time,
                |state, modifiers, keysym_handle| {
                    let modified_sym = keysym_handle.modified_sym();
                    let mod_name = xkb::keysym_get_name(modified_sym);

                    if state.alt_tab_active {
                        if key_state == KeyState::Released {
                            let is_alt = matches!(mod_name.as_str(), "Alt_L" | "Alt_R")
                                || keysym_handle.raw_syms().iter().any(|sym| {
                                    matches!(
                                        xkb::keysym_get_name(*sym).as_str(),
                                        "Alt_L" | "Alt_R"
                                    )
                                });
                            if is_alt {
                                commit_alt_tab_on_release = true;
                            }
                            return FilterResult::Forward;
                        }

                        if key_state == KeyState::Pressed {
                            let match_alt_tab_key = |name: &str| -> Option<KeyboardIntercept> {
                                match name {
                                    "Return" | "KP_Enter" => Some(KeyboardIntercept::AltTabCommit),
                                    "Escape" => Some(KeyboardIntercept::AltTabCancel),
                                    "ISO_Left_Tab" | "Up" | "Left" => {
                                        Some(KeyboardIntercept::AltTabStep(-1))
                                    }
                                    "Down" | "Right" => Some(KeyboardIntercept::AltTabStep(1)),
                                    "Tab" => {
                                        let delta = if modifiers.shift { -1 } else { 1 };
                                        Some(KeyboardIntercept::AltTabStep(delta))
                                    }
                                    _ => None,
                                }
                            };

                            if let Some(res) = match_alt_tab_key(&mod_name) {
                                return FilterResult::Intercept(res);
                            }
                            for raw_sym in keysym_handle.raw_syms() {
                                let raw_name = xkb::keysym_get_name(raw_sym);
                                if let Some(res) = match_alt_tab_key(&raw_name) {
                                    return FilterResult::Intercept(res);
                                }
                            }
                            return FilterResult::Forward;
                        }
                    }

                    if key_state == KeyState::Pressed {
                        if let Some(action) = state.keybinds.match_key(modifiers, &mod_name) {
                            return FilterResult::Intercept(KeyboardIntercept::Action(action));
                        }
                        for raw_sym in keysym_handle.raw_syms() {
                            let raw_name = xkb::keysym_get_name(raw_sym);
                            if raw_name != mod_name {
                                if let Some(action) = state.keybinds.match_key(modifiers, &raw_name)
                                {
                                    return FilterResult::Intercept(KeyboardIntercept::Action(
                                        action,
                                    ));
                                }
                            }
                        }
                    }
                    FilterResult::Forward
                },
            );

            if commit_alt_tab_on_release {
                state.commit_alt_tab();
            } else if let Some(res) = intercepted {
                match res {
                    KeyboardIntercept::Action(action) => state.dispatch_action(action),
                    KeyboardIntercept::AltTabCommit => state.commit_alt_tab(),
                    KeyboardIntercept::AltTabCancel => state.cancel_alt_tab(),
                    KeyboardIntercept::AltTabStep(delta) => step_alt_tab(state, delta),
                }
            }
        }
        InputEvent::PointerMotionAbsolute { event } => {
            let Some(output) = state.active_output().cloned() else {
                return;
            };
            switch_cursor_source(state, CursorSource::Pointer);

            let rect = state.output_logical_rect(&output);
            let size: Size<i32, Logical> = (rect.width, rect.height).into();
            let mut pos = event.position_transformed(size);
            pos.x += rect.x as f64;
            pos.y += rect.y as f64;

            state.pointer_location = pos;
            let serial = SERIAL_COUNTER.next_serial();
            let time = event.time_msec();
            let under = surface_under(state, pos);

            if let Some(pointer) = state.pointer.clone() {
                pointer.motion(
                    state,
                    under,
                    &MotionEvent {
                        location: pos,
                        serial,
                        time,
                    },
                );
                pointer.frame(state);
            }
            state.schedule_render();
        }
        InputEvent::PointerMotion { event } => {
            switch_cursor_source(state, CursorSource::Pointer);

            let delta = event.delta();
            let delta_unaccel = event.delta_unaccel();
            let pos = clamp_pointer_to_outputs(state, state.pointer_location + delta);
            state.pointer_location = pos;

            if let Some(output_name) = state.space.output_under(pos).next().map(|o| o.name()) {
                state.focused_output = Some(output_name);
            }

            let serial = SERIAL_COUNTER.next_serial();
            let time = event.time_msec();
            let utime = event.time();
            let under = surface_under(state, pos);

            if let Some(pointer) = state.pointer.clone() {
                pointer.motion(
                    state,
                    under.clone(),
                    &MotionEvent {
                        location: pos,
                        serial,
                        time,
                    },
                );
                pointer.relative_motion(
                    state,
                    under,
                    &RelativeMotionEvent {
                        delta,
                        delta_unaccel,
                        utime,
                    },
                );
                pointer.frame(state);
            }
            state.schedule_render();
        }
        InputEvent::PointerButton { event } => {
            switch_cursor_source(state, CursorSource::Pointer);

            let Some(pointer) = state.pointer.clone() else {
                return;
            };
            let serial = SERIAL_COUNTER.next_serial();
            let button = event.button_code();
            let button_state = event.state();
            let time = event.time_msec();

            if button_state == ButtonState::Pressed && !pointer.is_grabbed() {
                focus_surface_at(state, state.pointer_location, serial);
            }

            pointer.button(
                state,
                &ButtonEvent {
                    button,
                    state: button_state,
                    serial,
                    time,
                },
            );
            pointer.frame(state);
        }
        InputEvent::PointerAxis { event } => {
            switch_cursor_source(state, CursorSource::Pointer);

            let Some(pointer) = state.pointer.clone() else {
                return;
            };
            let source = event.source();
            let horizontal_amount = event
                .amount(Axis::Horizontal)
                .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.0);
            let vertical_amount = event
                .amount(Axis::Vertical)
                .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.0);
            let horizontal_amount_discrete = event.amount_v120(Axis::Horizontal);
            let vertical_amount_discrete = event.amount_v120(Axis::Vertical);

            let mut frame = AxisFrame::new(event.time_msec()).source(source);
            if horizontal_amount != 0.0 {
                frame = frame
                    .relative_direction(
                        Axis::Horizontal,
                        event.relative_direction(Axis::Horizontal),
                    )
                    .value(Axis::Horizontal, horizontal_amount);
                if let Some(discrete) = horizontal_amount_discrete {
                    frame = frame.v120(Axis::Horizontal, discrete as i32);
                }
            }
            if vertical_amount != 0.0 {
                frame = frame
                    .relative_direction(Axis::Vertical, event.relative_direction(Axis::Vertical))
                    .value(Axis::Vertical, vertical_amount);
                if let Some(discrete) = vertical_amount_discrete {
                    frame = frame.v120(Axis::Vertical, discrete as i32);
                }
            }
            if source == AxisSource::Finger {
                if event.amount(Axis::Horizontal) == Some(0.0) {
                    frame = frame.stop(Axis::Horizontal);
                }
                if event.amount(Axis::Vertical) == Some(0.0) {
                    frame = frame.stop(Axis::Vertical);
                }
            }

            pointer.axis(state, frame);
            pointer.frame(state);
        }
        InputEvent::TabletToolProximity { event } => {
            let time = event.time_msec();
            let serial = SERIAL_COUNTER.next_serial();
            let dh = state.display_handle.clone();
            let tablet_seat = state.seat.tablet_seat();
            let tablet =
                tablet_seat.add_tablet::<WmState>(&dh, &TabletDescriptor::from(&event.device()));
            let tool = tablet_seat.add_tool::<WmState>(state, &dh, &event.tool());

            match event.state() {
                ProximityState::In => {
                    switch_cursor_source(state, CursorSource::Tablet);
                    if let Some(pos) = tablet_event_position(state, &event) {
                        state.pointer_location = pos;
                        if let Some(output_name) =
                            state.space.output_under(pos).next().map(|o| o.name())
                        {
                            state.focused_output = Some(output_name);
                        }
                        let under = surface_under(state, pos);
                        apply_tablet_tool_axes(&tool, &event);
                        if let Some(focus) = under {
                            tool.proximity_in(pos, focus, &tablet, serial, time);
                        } else {
                            tool.proximity_out(time);
                        }
                    }
                    state.schedule_render();
                }
                ProximityState::Out => {
                    tool.proximity_out(time);
                    state.schedule_render();
                }
            }
        }
        InputEvent::TabletToolAxis { event } => {
            switch_cursor_source(state, CursorSource::Tablet);

            let time = event.time_msec();
            let serial = SERIAL_COUNTER.next_serial();
            let dh = state.display_handle.clone();
            let tablet_seat = state.seat.tablet_seat();
            let tablet =
                tablet_seat.add_tablet::<WmState>(&dh, &TabletDescriptor::from(&event.device()));
            let tool = tablet_seat.add_tool::<WmState>(state, &dh, &event.tool());

            if let Some(pos) = tablet_event_position(state, &event) {
                state.pointer_location = pos;
                if let Some(output_name) = state.space.output_under(pos).next().map(|o| o.name()) {
                    state.focused_output = Some(output_name);
                }
                let under = surface_under(state, pos);
                apply_tablet_tool_axes(&tool, &event);
                tool.motion(pos, under, &tablet, serial, time);
            }
            state.schedule_render();
        }
        InputEvent::TabletToolTip { event } => {
            switch_cursor_source(state, CursorSource::Tablet);

            let time = event.time_msec();
            let serial = SERIAL_COUNTER.next_serial();
            let dh = state.display_handle.clone();
            let tablet_seat = state.seat.tablet_seat();
            let tablet =
                tablet_seat.add_tablet::<WmState>(&dh, &TabletDescriptor::from(&event.device()));
            let tool = tablet_seat.add_tool::<WmState>(state, &dh, &event.tool());

            if let Some(pos) = tablet_event_position(state, &event) {
                state.pointer_location = pos;
                if let Some(output_name) = state.space.output_under(pos).next().map(|o| o.name()) {
                    state.focused_output = Some(output_name);
                }
                let under = surface_under(state, pos);
                apply_tablet_tool_axes(&tool, &event);
                tool.motion(pos, under, &tablet, serial, time);
            }

            match event.tip_state() {
                TabletToolTipState::Down => {
                    focus_surface_at(state, state.pointer_location, serial);
                    tool.tip_down(serial, time);
                }
                TabletToolTipState::Up => {
                    tool.tip_up(time);
                }
            }
            state.schedule_render();
        }
        InputEvent::TabletToolButton { event } => {
            switch_cursor_source(state, CursorSource::Tablet);

            let time = event.time_msec();
            let serial = SERIAL_COUNTER.next_serial();
            let dh = state.display_handle.clone();
            let tablet_seat = state.seat.tablet_seat();
            let tool = tablet_seat
                .get_tool(&event.tool())
                .unwrap_or_else(|| tablet_seat.add_tool::<WmState>(state, &dh, &event.tool()));
            tool.button(event.button(), event.button_state(), serial, time);
            state.schedule_render();
        }
        _ => {}
    }
}

delegate_seat!(WmState);

