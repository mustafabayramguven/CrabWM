//! Wayland `wlr-layer-shell` overlay client backed by `smithay-client-toolkit` and Slint's
//! [`MinimalSoftwareWindow`] software renderer, supporting both floating OSD pills and the
//! interactive metadata-based Alt-Tab switcher.

use std::rc::Rc;
use std::time::Duration;

use anyhow::{Context, Result};
use calloop::timer::{TimeoutAction, Timer};
use calloop::{LoopHandle, RegistrationToken};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PhysicalRegion, RepaintBufferType,
};
use slint::platform::{WindowAdapter, WindowEvent};
use slint::{Color, ModelRc, PhysicalSize, SharedString, VecModel};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_dispatch2, delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        Capability, SeatHandler, SeatState,
    },
    shell::{
        wlr_layer::{
            Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
            LayerSurfaceConfigure,
        },
        WaylandSurface,
    },
    shm::{
        slot::{Buffer, SlotPool},
        Shm, ShmHandler,
    },
};
use wayland_client::{
    globals::GlobalList,
    protocol::{wl_keyboard, wl_output, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};
use wm_ipc::{IpcEvent, OsdEvent, WindowInfo};

use crate::ipc::{format_osd_event, IpcSender, OsdAccent, OsdContent};
use crate::platform::Bgra8888Pixel;
use crate::{AltTabItem, MainOverlay};

/// Default logical width of the floating OSD pill in surface-local pixels.
pub const OSD_WIDTH: u32 = 340;
/// Default logical height of the floating OSD pill in surface-local pixels.
pub const OSD_HEIGHT: u32 = 68;
/// Top margin below the output's upper edge (exclusive-zone aware).
pub const OSD_TOP_MARGIN: i32 = 24;
/// Auto-hide timeout for transient OSD pills (one-shot timer, 0 timers at rest).
pub const OSD_AUTO_HIDE_MS: u64 = 1600;

/// Logical width of the centered Alt-Tab switcher overlay.
pub const ALTTAB_WIDTH: u32 = 560;
/// Base chrome height (header + dividers + footer + padding) for the Alt-Tab overlay.
pub const ALTTAB_BASE_HEIGHT: u32 = 96;
/// Row pitch per window entry in the Alt-Tab overlay.
pub const ALTTAB_ROW_HEIGHT: u32 = 48;
/// Minimum clamped height for the Alt-Tab overlay.
pub const ALTTAB_MIN_HEIGHT: u32 = 160;
/// Maximum clamped height for the Alt-Tab overlay.
pub const ALTTAB_MAX_HEIGHT: u32 = 520;

/// Computes the dynamic Alt-Tab overlay height: `clamp(96 + count * 48, 160, 520)`.
pub fn alttab_height_for_count(count: usize) -> u32 {
    let raw = ALTTAB_BASE_HEIGHT.saturating_add((count as u32).saturating_mul(ALTTAB_ROW_HEIGHT));
    raw.clamp(ALTTAB_MIN_HEIGHT, ALTTAB_MAX_HEIGHT)
}

/// Active presentation mode for the single `wlr-layer-shell` `Overlay` surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayMode {
    Osd,
    AltTab,
}

/// Pure-Rust formatted display fields for an Alt-Tab row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormattedAltTabRow {
    pub id: u64,
    pub app_id: String,
    pub title: String,
    pub workspace_badge: String,
    pub flags_badge: String,
    pub focused: bool,
}

/// Formats a [`WindowInfo`] snapshot into display badges and fallback labels for Alt-Tab.
pub fn format_alttab_row(info: &WindowInfo) -> FormattedAltTabRow {
    let trimmed_app = info.app_id.trim();
    let trimmed_title = info.title.trim();

    let app_id = if trimmed_app.is_empty() {
        "unknown".to_string()
    } else {
        trimmed_app.to_string()
    };

    let title = if !trimmed_title.is_empty() {
        trimmed_title.to_string()
    } else if !trimmed_app.is_empty() {
        trimmed_app.to_string()
    } else {
        format!("Window #{}", info.id)
    };

    let workspace_badge = if info.scratchpad {
        "SCRATCH".to_string()
    } else {
        format!("WS {}", info.workspace)
    };

    let mut flags: Vec<&'static str> = Vec::with_capacity(3);
    if info.fullscreen {
        flags.push("FULL");
    }
    if info.floating {
        flags.push("FLOAT");
    }
    if info.focused {
        flags.push("ACTIVE");
    }
    let flags_badge = flags.join(" · ");

    FormattedAltTabRow {
        id: info.id,
        app_id,
        title,
        workspace_badge,
        flags_badge,
        focused: info.focused,
    }
}

/// Converts a [`WindowInfo`] directly into the generated Slint [`AltTabItem`] struct.
pub fn window_info_to_slint_item(info: &WindowInfo) -> AltTabItem {
    let row = format_alttab_row(info);
    AltTabItem {
        id: row.id as i32,
        app_id: SharedString::from(row.app_id),
        title: SharedString::from(row.title),
        workspace_badge: SharedString::from(row.workspace_badge),
        flags_badge: SharedString::from(row.flags_badge),
        focused: row.focused,
    }
}

/// Computes the initial selected row index when opening `--alttab` from a `StateSnapshot`:
/// highlights the next window after the currently focused one (if multiple windows exist).
pub fn initial_alttab_index(windows: &[WindowInfo], focused_window: Option<u64>) -> usize {
    if windows.len() <= 1 {
        return 0;
    }
    let focused_pos = focused_window
        .and_then(|fid| windows.iter().position(|w| w.id == fid))
        .or_else(|| windows.iter().position(|w| w.focused));
    match focused_pos {
        Some(idx) => (idx + 1) % windows.len(),
        None => 0,
    }
}

/// Action resulting from a keyboard event while the Alt-Tab switcher is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AltTabAction {
    None,
    SelectionChanged(usize),
    Confirm(u64),
    Cancel,
}

/// Pure-Rust state machine governing Alt-Tab window list selection and keyboard bindings.
#[derive(Debug, Default, Clone)]
pub struct AltTabSwitcher {
    windows: Vec<WindowInfo>,
    selected_index: usize,
}

impl AltTabSwitcher {
    /// Populates the switcher with `windows` and wraps/clamps `selected_index` safely.
    /// Returns `false` if `windows` is empty.
    pub fn open(&mut self, windows: Vec<WindowInfo>, selected_index: usize) -> bool {
        if windows.is_empty() {
            self.clear();
            return false;
        }
        self.selected_index = selected_index % windows.len();
        self.windows = windows;
        true
    }

    pub fn clear(&mut self) {
        self.windows.clear();
        self.selected_index = 0;
    }

    pub fn len(&self) -> usize {
        self.windows.len()
    }

    pub fn windows(&self) -> &[WindowInfo] {
        &self.windows
    }

    pub fn selected_index(&self) -> usize {
        self.selected_index
    }

    pub fn selected_window_id(&self) -> Option<u64> {
        self.windows.get(self.selected_index).map(|w| w.id)
    }

    /// Advances selection forward with wrap-around modulo `windows.len()`.
    pub fn select_next(&mut self) -> Option<usize> {
        if self.windows.is_empty() {
            return None;
        }
        self.selected_index = (self.selected_index + 1) % self.windows.len();
        Some(self.selected_index)
    }

    /// Moves selection backward with wrap-around modulo `windows.len()`.
    pub fn select_prev(&mut self) -> Option<usize> {
        let len = self.windows.len();
        if len == 0 {
            return None;
        }
        self.selected_index = (self.selected_index + len - 1) % len;
        Some(self.selected_index)
    }

    /// Handles a key press while Alt-Tab is visible.
    pub fn handle_key_press(&mut self, keysym: Keysym, shift_held: bool) -> AltTabAction {
        match keysym {
            Keysym::ISO_Left_Tab | Keysym::Up | Keysym::Left | Keysym::k => {
                self.select_prev()
                    .map_or(AltTabAction::None, AltTabAction::SelectionChanged)
            }
            Keysym::Tab if shift_held => self
                .select_prev()
                .map_or(AltTabAction::None, AltTabAction::SelectionChanged),
            Keysym::Tab | Keysym::Down | Keysym::Right | Keysym::j => {
                self.select_next()
                    .map_or(AltTabAction::None, AltTabAction::SelectionChanged)
            }
            Keysym::Return | Keysym::KP_Enter => self
                .selected_window_id()
                .map_or(AltTabAction::Cancel, AltTabAction::Confirm),
            Keysym::Escape => AltTabAction::Cancel,
            _ => AltTabAction::None,
        }
    }

    /// Handles a key auto-repeat while Alt-Tab is visible (navigation keys only).
    pub fn handle_key_repeat(&mut self, keysym: Keysym, shift_held: bool) -> AltTabAction {
        match keysym {
            Keysym::ISO_Left_Tab | Keysym::Up | Keysym::Left | Keysym::k => {
                self.select_prev()
                    .map_or(AltTabAction::None, AltTabAction::SelectionChanged)
            }
            Keysym::Tab if shift_held => self
                .select_prev()
                .map_or(AltTabAction::None, AltTabAction::SelectionChanged),
            Keysym::Tab | Keysym::Down | Keysym::Right | Keysym::j => {
                self.select_next()
                    .map_or(AltTabAction::None, AltTabAction::SelectionChanged)
            }
            _ => AltTabAction::None,
        }
    }

    /// Handles a key release while Alt-Tab is visible (releasing `Alt_L` or `Alt_R` confirms).
    pub fn handle_key_release(&mut self, keysym: Keysym) -> AltTabAction {
        match keysym {
            Keysym::Alt_L | Keysym::Alt_R => self
                .selected_window_id()
                .map_or(AltTabAction::Cancel, AltTabAction::Confirm),
            _ => AltTabAction::None,
        }
    }
}

/// Mapping lifecycle state of the `zwlr_layer_surface_v1` surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SurfaceState {
    /// No buffer attached; surface is unmapped and consumes zero compositor pixels/damage.
    Unmapped,
    /// Layer properties were committed without a buffer; awaiting compositor `configure`.
    AwaitingConfigure,
    /// Configured by compositor and ready to present buffers.
    Mapped,
}

/// Cached SHM buffer reused across frames when released by the compositor so Slint's
/// [`RepaintBufferType::ReusedBuffer`] can repaint dirty regions in place.
struct CachedBuffer {
    width: u32,
    height: u32,
    buffer: Buffer,
}

/// Wayland `wlr-layer-shell` + Slint software overlay state driven by `calloop`.
pub struct LayerApp {
    registry_state: RegistryState,
    compositor_state: CompositorState,
    _layer_shell: LayerShell,
    shm: Shm,
    output_state: OutputState,
    seat_state: SeatState,

    pool: SlotPool,
    layer: LayerSurface,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    modifiers: Modifiers,
    qh: QueueHandle<Self>,
    loop_handle: LoopHandle<'static, Self>,
    ipc_sender: IpcSender,

    overlay: MainOverlay,
    alttab_model: Rc<VecModel<AltTabItem>>,
    slint_window: Rc<MinimalSoftwareWindow>,

    mode: OverlayMode,
    width: u32,
    height: u32,
    scale_factor: i32,
    visible: bool,
    surface_state: SurfaceState,
    needs_full_damage: bool,
    frame_callback_pending: bool,
    cached_buffer: Option<CachedBuffer>,

    hide_timer: Option<RegistrationToken>,
    alttab: AltTabSwitcher,
    exit_on_alttab_done: bool,
    pub exit: bool,
}

impl LayerApp {
    /// Binds required Wayland globals (`wl_compositor`, `zwlr_layer_shell_v1`, `wl_shm`, outputs,
    /// and seats) and initializes the unmapped `Overlay` layer surface (`crabwm-osd`).
    pub fn new(
        globals: &GlobalList,
        qh: QueueHandle<Self>,
        loop_handle: LoopHandle<'static, Self>,
        ipc_sender: IpcSender,
        overlay: MainOverlay,
        slint_window: Rc<MinimalSoftwareWindow>,
        exit_on_alttab_done: bool,
    ) -> Result<Self> {
        let compositor_state =
            CompositorState::bind(globals, &qh).context("wl_compositor global is unavailable")?;
        let layer_shell = LayerShell::bind(globals, &qh)
            .context("zwlr_layer_shell_v1 global is unavailable")?;
        let shm = Shm::bind(globals, &qh).context("wl_shm global is unavailable")?;

        let surface = compositor_state.create_surface(&qh);
        let layer = layer_shell.create_layer_surface(
            &qh,
            surface,
            Layer::Overlay,
            Some("crabwm-osd"),
            None,
        );

        // Pre-allocate pool capacity sufficient for a large Alt-Tab overlay or multiple OSD frames.
        let initial_pool_bytes = (ALTTAB_WIDTH as usize) * (ALTTAB_MAX_HEIGHT as usize) * 4;
        let pool = SlotPool::new(initial_pool_bytes, &shm)
            .context("failed to allocate wl_shm SlotPool")?;

        let alttab_model = Rc::new(VecModel::<AltTabItem>::default());
        overlay.set_alttab_items(ModelRc::from(Rc::clone(&alttab_model)));

        slint_window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
        slint_window.set_size(PhysicalSize::new(OSD_WIDTH, OSD_HEIGHT));

        let app = Self {
            registry_state: RegistryState::new(globals),
            compositor_state,
            _layer_shell: layer_shell,
            shm,
            output_state: OutputState::new(globals, &qh),
            seat_state: SeatState::new(globals, &qh),
            pool,
            layer,
            keyboard: None,
            modifiers: Modifiers::default(),
            qh,
            loop_handle,
            ipc_sender,
            overlay,
            alttab_model,
            slint_window,
            mode: OverlayMode::Osd,
            width: OSD_WIDTH,
            height: OSD_HEIGHT,
            scale_factor: 1,
            visible: false,
            surface_state: SurfaceState::Unmapped,
            needs_full_damage: true,
            frame_callback_pending: false,
            cached_buffer: None,
            hide_timer: None,
            alttab: AltTabSwitcher::default(),
            exit_on_alttab_done,
            exit: false,
        };

        app.configure_osd_layer();
        Ok(app)
    }

    /// Applies OSD-mode `zwlr_layer_surface_v1` configuration (top-centered, 24px margin,
    /// `340x68`, exclusive zone 0, non-interactive keyboard, click-through input region).
    fn configure_osd_layer(&self) {
        self.layer.set_anchor(Anchor::TOP);
        self.layer.set_margin(OSD_TOP_MARGIN, 0, 0, 0);
        self.layer.set_exclusive_zone(0);
        self.layer
            .set_keyboard_interactivity(KeyboardInteractivity::None);
        self.layer.set_size(OSD_WIDTH, OSD_HEIGHT);

        if let Ok(empty_region) = Region::new(&self.compositor_state) {
            self.layer
                .wl_surface()
                .set_input_region(Some(empty_region.wl_region()));
        }
    }

    /// Applies Alt-Tab-mode `zwlr_layer_surface_v1` configuration (centered via `Anchor::empty()`,
    /// margin 0, dynamic `560 x height`, `KeyboardInteractivity::Exclusive`, full input region).
    fn configure_alttab_layer(&self, width: u32, height: u32) {
        self.layer.set_anchor(Anchor::empty());
        self.layer.set_margin(0, 0, 0, 0);
        self.layer.set_exclusive_zone(0);
        self.layer
            .set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        self.layer.set_size(width, height);
        self.layer.wl_surface().set_input_region(None);
    }

    /// Processes an incoming [`IpcEvent`] pushed by `wm-core`.
    pub fn handle_ipc_event(&mut self, event: IpcEvent) {
        match event {
            IpcEvent::Osd(osd_event) => self.handle_osd_event(osd_event),
            IpcEvent::StateChanged(_)
            | IpcEvent::ConfigReloaded(_)
            | IpcEvent::FocusChanged { .. } => {
                tracing::trace!("ignoring non-OSD IPC event");
            }
        }
    }

    /// Processes an [`OsdEvent`]: routes `AltTabState` to the interactive Alt-Tab switcher and
    /// all other variants to the transient floating OSD pill.
    pub fn handle_osd_event(&mut self, event: OsdEvent) {
        match event {
            OsdEvent::AltTabState {
                visible,
                selected_index,
                windows,
            } => {
                if !visible || windows.is_empty() {
                    self.hide();
                } else {
                    self.show_alttab(windows, selected_index);
                }
            }
            other => {
                if self.visible && self.mode == OverlayMode::AltTab {
                    tracing::debug!("deferring transient OSD event while Alt-Tab is active");
                    return;
                }
                if let Some(content) = format_osd_event(&other) {
                    self.show_osd(&content);
                    self.arm_auto_hide_timer();
                }
            }
        }
    }

    /// Displays (or updates in place) the floating OSD pill with the formatted content.
    pub fn show_osd(&mut self, content: &OsdContent) {
        self.overlay.set_mode(SharedString::from("osd"));
        self.overlay
            .set_osd_icon(SharedString::from(content.icon.as_str()));
        self.overlay
            .set_osd_title(SharedString::from(content.title.as_str()));
        self.overlay
            .set_osd_subtitle(SharedString::from(content.subtitle.as_str()));
        self.overlay.set_osd_show_bar(content.show_bar);
        self.overlay.set_osd_progress(content.progress);
        self.overlay
            .set_osd_accent(accent_to_slint_color(content.accent));

        let geometry_changed =
            self.mode != OverlayMode::Osd || self.width != OSD_WIDTH || self.height != OSD_HEIGHT;
        self.mode = OverlayMode::Osd;
        self.width = OSD_WIDTH;
        self.height = OSD_HEIGHT;
        self.visible = true;
        self.slint_window.window().request_redraw();

        match self.surface_state {
            SurfaceState::Unmapped => {
                self.configure_osd_layer();
                self.layer.commit();
                self.surface_state = SurfaceState::AwaitingConfigure;
                self.needs_full_damage = true;
                tracing::debug!(
                    title = %content.title,
                    subtitle = %content.subtitle,
                    "committed layer state; awaiting configure to present OSD"
                );
            }
            SurfaceState::AwaitingConfigure => {
                if geometry_changed {
                    self.configure_osd_layer();
                    self.layer.commit();
                }
                tracing::debug!(
                    title = %content.title,
                    "updated pending OSD content while awaiting configure"
                );
            }
            SurfaceState::Mapped => {
                if geometry_changed {
                    self.cached_buffer = None;
                    self.configure_osd_layer();
                    self.layer.commit();
                    self.surface_state = SurfaceState::AwaitingConfigure;
                    self.needs_full_damage = true;
                } else {
                    self.render_if_needed();
                }
            }
        }
    }

    /// Opens (or updates) the centered Alt-Tab window switcher from a live [`StateSnapshot`]
    /// (used by one-shot `--alttab` CLI mode).
    pub fn show_alttab_from_snapshot(
        &mut self,
        windows: Vec<WindowInfo>,
        focused_window: Option<u64>,
    ) {
        let selected_index = initial_alttab_index(&windows, focused_window);
        self.show_alttab(windows, selected_index);
    }

    /// Displays (or updates) the centered interactive Alt-Tab switcher with `KeyboardInteractivity::Exclusive`.
    pub fn show_alttab(&mut self, windows: Vec<WindowInfo>, selected_index: usize) {
        if !self.alttab.open(windows, selected_index) {
            self.hide();
            return;
        }

        // Cancel any pending OSD auto-hide timer so Alt-Tab stays visible until confirmed/cancelled.
        if let Some(token) = self.hide_timer.take() {
            self.loop_handle.remove(token);
        }

        let slint_items: Vec<AltTabItem> = self
            .alttab
            .windows()
            .iter()
            .map(window_info_to_slint_item)
            .collect();
        self.alttab_model.set_vec(slint_items);
        self.overlay
            .set_alttab_selected(self.alttab.selected_index() as i32);
        self.overlay.set_mode(SharedString::from("alttab"));

        let target_width = ALTTAB_WIDTH;
        let target_height = alttab_height_for_count(self.alttab.len());
        let geometry_changed = self.mode != OverlayMode::AltTab
            || self.width != target_width
            || self.height != target_height;

        self.mode = OverlayMode::AltTab;
        self.width = target_width;
        self.height = target_height;
        self.visible = true;
        self.slint_window.window().request_redraw();

        match self.surface_state {
            SurfaceState::Unmapped => {
                self.configure_alttab_layer(target_width, target_height);
                self.layer.commit();
                self.surface_state = SurfaceState::AwaitingConfigure;
                self.needs_full_damage = true;
                tracing::debug!(
                    count = self.alttab.len(),
                    selected = self.alttab.selected_index(),
                    width = target_width,
                    height = target_height,
                    "committed layer state; awaiting configure to present Alt-Tab"
                );
            }
            SurfaceState::AwaitingConfigure => {
                if geometry_changed {
                    self.configure_alttab_layer(target_width, target_height);
                    self.layer.commit();
                }
            }
            SurfaceState::Mapped => {
                if geometry_changed {
                    self.cached_buffer = None;
                    self.configure_alttab_layer(target_width, target_height);
                    self.layer.commit();
                    self.surface_state = SurfaceState::AwaitingConfigure;
                    self.needs_full_damage = true;
                } else {
                    self.render_if_needed();
                }
            }
        }
    }

    /// Hides the overlay by attaching a null buffer, restoring `KeyboardInteractivity::None`,
    /// and committing so the compositor unmaps the surface cleanly (0 pixels, 0 damage).
    pub fn hide(&mut self) {
        if let Some(token) = self.hide_timer.take() {
            self.loop_handle.remove(token);
        }

        let was_alttab = self.mode == OverlayMode::AltTab;
        self.visible = false;
        self.frame_callback_pending = false;
        self.modifiers = Modifiers::default();
        self.alttab.clear();
        self.alttab_model.set_vec(Vec::new());
        self.mode = OverlayMode::Osd;
        self.width = OSD_WIDTH;
        self.height = OSD_HEIGHT;

        if self.surface_state != SurfaceState::Unmapped {
            self.configure_osd_layer();
            self.layer.wl_surface().attach(None, 0, 0);
            self.layer.commit();
            self.surface_state = SurfaceState::Unmapped;
            self.needs_full_damage = true;
            tracing::debug!("hid overlay (detached null buffer, KeyboardInteractivity::None)");
        }

        if was_alttab && self.exit_on_alttab_done {
            self.exit = true;
        }
    }

    /// Applies an [`AltTabAction`] produced by keyboard input while in Alt-Tab mode.
    fn apply_alttab_action(&mut self, action: AltTabAction) {
        match action {
            AltTabAction::None => {}
            AltTabAction::SelectionChanged(index) => {
                self.overlay.set_alttab_selected(index as i32);
                self.slint_window.window().request_redraw();
                self.render_if_needed();
            }
            AltTabAction::Confirm(window_id) => {
                tracing::debug!(window_id, "confirming Alt-Tab window selection");
                if let Err(err) = self.ipc_sender.focus_window(window_id) {
                    tracing::error!("failed to send FocusWindow({window_id}) over IPC: {err}");
                }
                self.hide();
            }
            AltTabAction::Cancel => {
                tracing::debug!("cancelled Alt-Tab switcher");
                self.hide();
            }
        }
    }

    /// Arms (or resets) a single one-shot `calloop` timer to hide the OSD pill after
    /// [`OSD_AUTO_HIDE_MS`]. Returning [`TimeoutAction::Drop`] guarantees zero timers at rest.
    fn arm_auto_hide_timer(&mut self) {
        if let Some(token) = self.hide_timer.take() {
            self.loop_handle.remove(token);
        }

        let timer = Timer::from_duration(Duration::from_millis(OSD_AUTO_HIDE_MS));
        match self.loop_handle.insert_source(timer, |_, _, state| {
            state.hide_timer = None;
            state.hide();
            TimeoutAction::Drop
        }) {
            Ok(token) => {
                self.hide_timer = Some(token);
            }
            Err(err) => {
                tracing::error!("failed to schedule OSD auto-hide timer: {err}");
            }
        }
    }

    /// Renders Slint's [`MinimalSoftwareWindow`] directly into a `wl_shm` `ARGB8888` [`SlotPool`]
    /// buffer if dirty, applies Wayland buffer damage, attaches, and commits.
    ///
    /// Returns `true` if a frame was committed to the compositor.
    pub fn render_if_needed(&mut self) -> bool {
        slint::platform::update_timers_and_animations();

        if !self.visible || self.surface_state != SurfaceState::Mapped {
            return false;
        }

        let scale = self.scale_factor.max(1) as u32;
        let phys_width = self.width.saturating_mul(scale).max(1);
        let phys_height = self.height.saturating_mul(scale).max(1);
        let stride = (phys_width * 4) as i32;
        let byte_len = (phys_width as usize) * (phys_height as usize) * 4;

        let target_size = PhysicalSize::new(phys_width, phys_height);
        if self.slint_window.window().size() != target_size {
            self.slint_window.set_size(target_size);
            self.needs_full_damage = true;
        }

        let pool = &mut self.pool;
        let cached_buffer = &mut self.cached_buffer;
        let needs_full_damage = &mut self.needs_full_damage;
        let layer = &self.layer;
        let wl_surface = layer.wl_surface();
        let mut committed = false;

        self.slint_window.draw_if_needed(|renderer| {
            // Fast path: reuse the previously allocated SHM buffer in place if released.
            let mut reused = false;
            if let Some(cached) = cached_buffer.as_ref() {
                if cached.width == phys_width && cached.height == phys_height {
                    if let Some(canvas) = cached.buffer.canvas(pool) {
                        reused = true;
                        renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                        let pixels = Bgra8888Pixel::slice_from_bytes_mut(&mut canvas[..byte_len]);
                        let region = renderer.render(pixels, phys_width as usize);

                        let bb = region.bounding_box_size();
                        if (bb.width == 0 || bb.height == 0) && !*needs_full_damage {
                            return;
                        }

                        if let Err(err) = cached.buffer.attach_to(wl_surface) {
                            tracing::error!("failed to attach reused SHM buffer: {err}");
                            return;
                        }
                        apply_damage(
                            wl_surface,
                            &region,
                            *needs_full_damage,
                            phys_width,
                            phys_height,
                        );
                        *needs_full_damage = false;
                        committed = true;
                    }
                }
            }

            // Fallback path: allocate a fresh buffer from the SlotPool (first frame, resize, or
            // previous buffer still held by the compositor) and force a full repaint.
            if !reused {
                let (buffer, canvas) = match pool.create_buffer(
                    phys_width as i32,
                    phys_height as i32,
                    stride,
                    wl_shm::Format::Argb8888,
                ) {
                    Ok(pair) => pair,
                    Err(err) => {
                        tracing::error!("failed to allocate wl_shm buffer: {err}");
                        return;
                    }
                };

                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                let pixels = Bgra8888Pixel::slice_from_bytes_mut(&mut canvas[..byte_len]);
                let region = renderer.render(pixels, phys_width as usize);
                renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);

                if let Err(err) = buffer.attach_to(wl_surface) {
                    tracing::error!("failed to attach fresh SHM buffer: {err}");
                    return;
                }
                apply_damage(wl_surface, &region, true, phys_width, phys_height);
                *cached_buffer = Some(CachedBuffer {
                    width: phys_width,
                    height: phys_height,
                    buffer,
                });
                *needs_full_damage = false;
                committed = true;
            }
        });

        if committed {
            if self.slint_window.window().has_active_animations() && !self.frame_callback_pending {
                wl_surface.frame(&self.qh, FrameCallbackData(wl_surface.clone()));
                self.frame_callback_pending = true;
            }
            self.layer.commit();
        }

        committed
    }
}

fn apply_damage(
    wl_surface: &wl_surface::WlSurface,
    region: &PhysicalRegion,
    full_damage: bool,
    phys_width: u32,
    phys_height: u32,
) {
    if full_damage {
        wl_surface.damage_buffer(0, 0, phys_width as i32, phys_height as i32);
        return;
    }

    let mut damaged_any = false;
    for (pos, size) in region.iter() {
        if size.width > 0 && size.height > 0 {
            wl_surface.damage_buffer(pos.x, pos.y, size.width as i32, size.height as i32);
            damaged_any = true;
        }
    }
    if !damaged_any {
        wl_surface.damage_buffer(0, 0, phys_width as i32, phys_height as i32);
    }
}

fn accent_to_slint_color(accent: OsdAccent) -> Color {
    match accent {
        OsdAccent::Blue => Color::from_rgb_u8(0x89, 0xb4, 0xfa),
        OsdAccent::Mauve => Color::from_rgb_u8(0xcb, 0xa6, 0xf7),
        OsdAccent::Peach => Color::from_rgb_u8(0xfa, 0xb3, 0x87),
        OsdAccent::Teal => Color::from_rgb_u8(0x94, 0xe2, 0xd5),
        OsdAccent::Yellow => Color::from_rgb_u8(0xf9, 0xe2, 0xaf),
        OsdAccent::Red => Color::from_rgb_u8(0xf3, 0x8b, 0xa8),
    }
}

impl CompositorHandler for LayerApp {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if surface != self.layer.wl_surface() {
            return;
        }
        let clamped = new_factor.max(1);
        if clamped == self.scale_factor {
            return;
        }
        self.scale_factor = clamped;
        surface.set_buffer_scale(clamped);
        self.slint_window
            .dispatch_event(WindowEvent::ScaleFactorChanged {
                scale_factor: clamped as f32,
            });
        self.slint_window.set_size(PhysicalSize::new(
            self.width * clamped as u32,
            self.height * clamped as u32,
        ));
        self.cached_buffer = None;
        self.needs_full_damage = true;
        self.slint_window.window().request_redraw();

        if self.visible && self.surface_state == SurfaceState::Mapped {
            self.render_if_needed();
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
        if surface != self.layer.wl_surface() {
            return;
        }
        self.frame_callback_pending = false;
        if self.visible && self.surface_state == SurfaceState::Mapped {
            self.render_if_needed();
        }
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _output: &wl_output::WlOutput,
    ) {
    }
}

impl OutputHandler for LayerApp {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn update_output(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }

    fn output_destroyed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _output: wl_output::WlOutput,
    ) {
    }
}

impl ShmHandler for LayerApp {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl LayerShellHandler for LayerApp {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        tracing::info!("layer surface closed by compositor; exiting wm-ui");
        self.exit = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        if configure.new_size.0 > 0 {
            self.width = configure.new_size.0;
        }
        if configure.new_size.1 > 0 {
            self.height = configure.new_size.1;
        }

        let scale = self.scale_factor.max(1) as u32;
        self.slint_window.set_size(PhysicalSize::new(
            self.width * scale,
            self.height * scale,
        ));

        if !self.visible {
            self.configure_osd_layer();
            self.layer.wl_surface().attach(None, 0, 0);
            self.layer.commit();
            self.surface_state = SurfaceState::Unmapped;
            return;
        }

        self.surface_state = SurfaceState::Mapped;
        self.needs_full_damage = true;
        self.slint_window.window().request_redraw();
        self.render_if_needed();
    }
}

impl SeatHandler for LayerApp {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }

    fn new_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _conn: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seat_state.get_keyboard(qh, &seat, None) {
                Ok(kb) => self.keyboard = Some(kb),
                Err(err) => tracing::warn!("failed to acquire wl_keyboard: {err}"),
            }
        }
    }

    fn remove_capability(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard {
            if let Some(kb) = self.keyboard.take() {
                kb.release();
            }
        }
    }

    fn remove_seat(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _seat: wl_seat::WlSeat) {
    }
}

impl KeyboardHandler for LayerApp {
    fn enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
        _raw: &[u32],
        _keysyms: &[Keysym],
    ) {
        if surface == self.layer.wl_surface() {
            tracing::trace!("keyboard entered wm-ui layer surface");
        }
    }

    fn leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        surface: &wl_surface::WlSurface,
        _serial: u32,
    ) {
        if surface == self.layer.wl_surface() {
            self.modifiers = Modifiers::default();
        }
    }

    fn press_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if self.visible && self.mode == OverlayMode::AltTab {
            let action = self
                .alttab
                .handle_key_press(event.keysym, self.modifiers.shift);
            self.apply_alttab_action(action);
        }
    }

    fn repeat_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if self.visible && self.mode == OverlayMode::AltTab {
            let action = self
                .alttab
                .handle_key_repeat(event.keysym, self.modifiers.shift);
            self.apply_alttab_action(action);
        }
    }

    fn release_key(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        event: KeyEvent,
    ) {
        if self.visible && self.mode == OverlayMode::AltTab {
            let action = self.alttab.handle_key_release(event.keysym);
            self.apply_alttab_action(action);
        }
    }

    fn update_modifiers(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _keyboard: &wl_keyboard::WlKeyboard,
        _serial: u32,
        modifiers: Modifiers,
        _raw_modifiers: RawModifiers,
        _layout: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl ProvidesRegistryState for LayerApp {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }

    registry_handlers![OutputState, SeatState];
}

delegate_registry!(LayerApp);
delegate_dispatch2!(LayerApp);

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::os::unix::net::{UnixListener, UnixStream};
    use wm_ipc::{decode_line, ClientMessage, IpcRequest, Rect};

    #[allow(clippy::too_many_arguments)]
    fn sample_window(
        id: u64,
        app_id: &str,
        title: &str,
        workspace: u32,
        floating: bool,
        fullscreen: bool,
        scratchpad: bool,
        focused: bool,
    ) -> WindowInfo {
        WindowInfo {
            id,
            app_id: app_id.to_string(),
            title: title.to_string(),
            workspace,
            monitor: "DP-1".to_string(),
            geometry: Rect::new(0, 0, 1280, 720),
            floating,
            fullscreen,
            scratchpad,
            focused,
            opacity: 1.0,
        }
    }

    #[test]
    fn format_alttab_row_badges_and_fallbacks() {
        let tiled = sample_window(1, "foot", "zsh — CrabWM", 2, false, false, false, true);
        let row = format_alttab_row(&tiled);
        assert_eq!(row.id, 1);
        assert_eq!(row.app_id, "foot");
        assert_eq!(row.title, "zsh — CrabWM");
        assert_eq!(row.workspace_badge, "WS 2");
        assert_eq!(row.flags_badge, "ACTIVE");
        assert!(row.focused);

        let scratch_float = sample_window(2, "pavucontrol", "", 1, true, false, true, false);
        let row = format_alttab_row(&scratch_float);
        assert_eq!(row.app_id, "pavucontrol");
        assert_eq!(row.title, "pavucontrol"); // falls back to app_id when title empty
        assert_eq!(row.workspace_badge, "SCRATCH");
        assert_eq!(row.flags_badge, "FLOAT");
        assert!(!row.focused);

        let full_combo = sample_window(42, "  ", "  ", 4, true, true, false, true);
        let row = format_alttab_row(&full_combo);
        assert_eq!(row.app_id, "unknown");
        assert_eq!(row.title, "Window #42");
        assert_eq!(row.workspace_badge, "WS 4");
        assert_eq!(row.flags_badge, "FULL · FLOAT · ACTIVE");
    }

    #[test]
    fn alttab_height_clamps_to_spec_bounds() {
        assert_eq!(alttab_height_for_count(0), 160);
        assert_eq!(alttab_height_for_count(1), 160);
        assert_eq!(alttab_height_for_count(2), 192);
        assert_eq!(alttab_height_for_count(5), 336);
        assert_eq!(alttab_height_for_count(8), 480);
        assert_eq!(alttab_height_for_count(9), 520);
        assert_eq!(alttab_height_for_count(100), 520);
    }

    #[test]
    fn alttab_navigation_wrap_around_and_bindings() {
        let windows = vec![
            sample_window(10, "foot", "Term", 1, false, false, false, true),
            sample_window(20, "firefox", "Browser", 1, false, false, false, false),
            sample_window(30, "code", "Editor", 2, true, false, false, false),
        ];

        assert_eq!(initial_alttab_index(&windows, Some(10)), 1);
        assert_eq!(initial_alttab_index(&windows, Some(30)), 0);
        assert_eq!(initial_alttab_index(&windows[..1], Some(10)), 0);

        let mut switcher = AltTabSwitcher::default();
        assert!(switcher.open(windows, 0));
        assert_eq!(switcher.selected_window_id(), Some(10));

        // Forward navigation with wrap-around: Tab, Down, Right, j
        assert_eq!(
            switcher.handle_key_press(Keysym::Tab, false),
            AltTabAction::SelectionChanged(1)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::Down, false),
            AltTabAction::SelectionChanged(2)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::Right, false),
            AltTabAction::SelectionChanged(0)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::j, false),
            AltTabAction::SelectionChanged(1)
        );

        // Backward navigation with wrap-around: ISO_Left_Tab, Shift+Tab, Up, Left, k
        assert_eq!(
            switcher.handle_key_press(Keysym::ISO_Left_Tab, false),
            AltTabAction::SelectionChanged(0)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::Tab, true),
            AltTabAction::SelectionChanged(2)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::Up, false),
            AltTabAction::SelectionChanged(1)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::Left, false),
            AltTabAction::SelectionChanged(0)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::k, false),
            AltTabAction::SelectionChanged(2)
        );

        // Key repeat moves selection but does not accidentally confirm on Return repeat
        assert_eq!(
            switcher.handle_key_repeat(Keysym::Down, false),
            AltTabAction::SelectionChanged(0)
        );
        assert_eq!(
            switcher.handle_key_repeat(Keysym::Return, false),
            AltTabAction::None
        );

        // Confirm via Return, KP_Enter, Alt_L release, Alt_R release
        assert_eq!(
            switcher.handle_key_press(Keysym::Return, false),
            AltTabAction::Confirm(10)
        );
        assert_eq!(
            switcher.handle_key_press(Keysym::KP_Enter, false),
            AltTabAction::Confirm(10)
        );
        assert_eq!(
            switcher.handle_key_release(Keysym::Alt_L),
            AltTabAction::Confirm(10)
        );
        assert_eq!(
            switcher.handle_key_release(Keysym::Alt_R),
            AltTabAction::Confirm(10)
        );

        // Cancel via Escape
        assert_eq!(
            switcher.handle_key_press(Keysym::Escape, false),
            AltTabAction::Cancel
        );
    }

    #[test]
    fn alttab_confirm_sends_focus_window_and_escape_cancels_over_unix_socket() {
        let sock_path = std::env::temp_dir().join(format!(
            "crabwm-ui-alttab-action-test-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&sock_path);

        let listener = UnixListener::bind(&sock_path).expect("bind test unix socket");
        let server = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept client");
            let mut reader = BufReader::new(conn);
            let mut received = Vec::new();
            let mut line = String::new();
            while reader.read_line(&mut line).expect("read request") > 0 {
                let msg: ClientMessage = decode_line(&line).expect("decode ClientMessage");
                received.push(msg.request);
                line.clear();
            }
            received
        });

        let client_stream = UnixStream::connect(&sock_path).expect("connect to test socket");
        client_stream.set_nonblocking(true).unwrap();
        let mut sender = IpcSender::new(client_stream, 10);

        let windows = vec![
            sample_window(101, "foot", "Shell", 1, false, false, false, true),
            sample_window(202, "firefox", "Web", 2, false, false, false, false),
        ];

        // 1. Navigate to second window and confirm via Alt_L release -> FocusWindow { id: 202 }
        let mut switcher = AltTabSwitcher::default();
        assert!(switcher.open(windows.clone(), 0));
        assert_eq!(
            switcher.handle_key_press(Keysym::Tab, false),
            AltTabAction::SelectionChanged(1)
        );
        match switcher.handle_key_release(Keysym::Alt_L) {
            AltTabAction::Confirm(id) => {
                assert_eq!(id, 202);
                sender.focus_window(id).expect("send FocusWindow");
            }
            other => panic!("expected Confirm(202), got {other:?}"),
        }

        // 2. Re-open and press Escape -> Cancel (no IPC request emitted)
        assert!(switcher.open(windows, 1));
        assert_eq!(
            switcher.handle_key_press(Keysym::Escape, false),
            AltTabAction::Cancel
        );

        drop(sender);
        let requests = server.join().unwrap();
        let _ = std::fs::remove_file(&sock_path);

        assert_eq!(requests, vec![IpcRequest::FocusWindow { id: 202 }]);
    }
}
