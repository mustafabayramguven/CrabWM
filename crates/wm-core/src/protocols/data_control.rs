//! `wlr-data-control` clipboard manager & unified Wayland selection handler.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/protocols/**`).
//!
//! In Smithay 0.7.0, `wl_data_device` and `zwlr_data_control_v1` share a single `SeatData`
//! stored in `Seat::user_data()`. Whenever either a normal client (`wl_data_device.set_selection`)
//! or a clipboard manager / `wl-copy` (`zwlr_data_control_device_v1.set_selection`) updates the
//! clipboard, Smithay invokes [`SelectionHandler::new_selection`] and then automatically calls
//! `SeatData::set_clipboard_selection`, propagating offers bidirectionally between `wl_data_device`
//! and all `wlr-data-control` devices without manual re-propagation (which would overwrite the
//! client's `OfferReplySource::Client` or risk recursion).

use std::os::unix::io::OwnedFd;

use smithay::delegate_data_control;
use smithay::input::Seat;
use smithay::wayland::selection::wlr_data_control::{DataControlHandler, DataControlState};
use smithay::wayland::selection::{SelectionHandler, SelectionSource, SelectionTarget};
use tracing::debug;

use crate::state::WmState;

impl SelectionHandler for WmState {
    type SelectionUserData = ();

    fn new_selection(
        &mut self,
        ty: SelectionTarget,
        source: Option<SelectionSource>,
        seat: Seat<Self>,
    ) {
        let mime_count = source.as_ref().map(|s| s.mime_types().len()).unwrap_or(0);
        debug!(
            target = ?ty,
            seat = seat.name(),
            has_source = source.is_some(),
            mime_count,
            "selection updated on seat (synchronized across wl_data_device & wlr-data-control)"
        );
    }

    fn send_selection(
        &mut self,
        ty: SelectionTarget,
        mime_type: String,
        _fd: OwnedFd,
        seat: Seat<Self>,
        _user_data: &Self::SelectionUserData,
    ) {
        debug!(
            target = ?ty,
            seat = seat.name(),
            %mime_type,
            "compositor-side selection transfer requested"
        );
    }
}

impl DataControlHandler for WmState {
    fn data_control_state(&self) -> &DataControlState {
        &self.data_control_state
    }
}

delegate_data_control!(WmState);

