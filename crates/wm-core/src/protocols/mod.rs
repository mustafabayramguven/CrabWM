//! Core Wayland protocol handlers (`wl_compositor`, `wl_shm`, `wl_output`, `wl_data_device`)
//! and submodules for XDG shell, layer shell, wlr-data-control, and zwp-tablet-v2.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/protocols/**`).

pub mod data_control;
pub mod layer_shell;
pub mod tablet;
pub mod xdg_shell;

use smithay::backend::renderer::utils::on_commit_buffer_handler;
use smithay::reexports::wayland_server::protocol::wl_buffer::WlBuffer;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Client;
use smithay::wayland::buffer::BufferHandler;
use smithay::wayland::compositor::{CompositorClientState, CompositorHandler, CompositorState};
use smithay::wayland::output::OutputHandler;
use smithay::wayland::selection::data_device::{
    ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
};
use smithay::wayland::shm::{ShmHandler, ShmState};
use smithay::{
    delegate_compositor, delegate_data_device, delegate_output, delegate_shm,
};

use crate::state::{ClientState, WmState};

impl CompositorHandler for WmState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("client missing ClientState")
            .compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        xdg_shell::handle_xdg_commit(self, surface);
        layer_shell::handle_layer_commit(self, surface);
        self.space.refresh();
        self.schedule_render();
    }
}

impl BufferHandler for WmState {
    fn buffer_destroyed(&mut self, _buffer: &WlBuffer) {}
}

impl ShmHandler for WmState {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

impl OutputHandler for WmState {}

impl ClientDndGrabHandler for WmState {}

impl ServerDndGrabHandler for WmState {}

impl DataDeviceHandler for WmState {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

delegate_compositor!(WmState);
delegate_shm!(WmState);
delegate_output!(WmState);
delegate_data_device!(WmState);
