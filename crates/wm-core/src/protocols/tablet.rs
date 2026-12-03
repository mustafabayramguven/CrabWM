//! `zwp_tablet_v2` tablet manager protocol handler.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/protocols/**`).

use smithay::backend::input::TabletToolDescriptor;
use smithay::delegate_tablet_manager;
use smithay::input::pointer::CursorImageStatus;
use smithay::wayland::tablet_manager::TabletSeatHandler;
use tracing::debug;

use crate::state::WmState;

impl TabletSeatHandler for WmState {
    fn tablet_tool_image(&mut self, tool: &TabletToolDescriptor, image: CursorImageStatus) {
        debug!(tool_type = ?tool.tool_type, "tablet tool cursor image updated");
        self.cursor_status = image;
        self.schedule_render();
    }
}

delegate_tablet_manager!(WmState);

