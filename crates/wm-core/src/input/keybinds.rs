//! Configurable keybinds and modal submaps (implemented by Worker H2 in Phases 1 & 3).
//!
//! Ownership: Worker H2 (`crates/wm-core/src/input/**`).

use smithay::input::keyboard::ModifiersState;
use wm_ipc::{KeyAction, KeybindConfig, ModifierKey};

pub struct KeybindManager {
    binds: Vec<KeybindConfig>,
    active_submap: String,
}

impl KeybindManager {
    pub fn new(binds: Vec<KeybindConfig>) -> Self {
        Self {
            binds,
            active_submap: String::new(),
        }
    }

    pub fn reload(&mut self, binds: Vec<KeybindConfig>) {
        self.binds = binds;
    }

    pub fn active_submap(&self) -> &str {
        &self.active_submap
    }

    pub fn set_submap(&mut self, submap: String) {
        self.active_submap = submap;
    }

    pub fn match_key(&self, modifiers: &ModifiersState, keysym_name: &str) -> Option<KeyAction> {
        if keysym_name.is_empty() {
            return None;
        }

        for bind in &self.binds {
            if bind.submap != self.active_submap {
                continue;
            }
            if bind.key.is_empty() || !bind.key.eq_ignore_ascii_case(keysym_name) {
                continue;
            }

            let want_super = bind.modifiers.contains(&ModifierKey::Super);
            let want_shift = bind.modifiers.contains(&ModifierKey::Shift);
            let want_ctrl = bind.modifiers.contains(&ModifierKey::Ctrl);
            let want_alt = bind.modifiers.contains(&ModifierKey::Alt);

            if modifiers.logo == want_super
                && modifiers.shift == want_shift
                && modifiers.ctrl == want_ctrl
                && modifiers.alt == want_alt
            {
                return Some(bind.action.clone());
            }
        }

        // Built-in safety escape: pressing Escape in any non-empty submap exits back to normal
        // mode cleanly even if the user did not bind Escape explicitly in that submap.
        if !self.active_submap.is_empty() && keysym_name.eq_ignore_ascii_case("Escape") {
            return Some(KeyAction::ExitSubmap);
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wm_ipc::config::default_keybinds;

    fn mods(logo: bool, shift: bool, ctrl: bool, alt: bool) -> ModifiersState {
        ModifiersState {
            logo,
            shift,
            ctrl,
            alt,
            ..Default::default()
        }
    }

    #[test]
    fn matches_default_super_return_case_insensitively() {
        let mgr = KeybindManager::new(default_keybinds());
        assert_eq!(
            mgr.match_key(&mods(true, false, false, false), "Return"),
            Some(KeyAction::Spawn("foot".into()))
        );
        assert_eq!(
            mgr.match_key(&mods(true, false, false, false), "return"),
            Some(KeyAction::Spawn("foot".into()))
        );
        // Extra modifier must not match
        assert_eq!(
            mgr.match_key(&mods(true, true, false, false), "Return"),
            None
        );
    }

    #[test]
    fn matches_shifted_and_submap_bindings_strictly() {
        let mut mgr = KeybindManager::new(default_keybinds());
        assert_eq!(
            mgr.match_key(&mods(true, true, false, false), "Q"),
            Some(KeyAction::CloseFocused)
        );
        assert_eq!(
            mgr.match_key(&mods(true, true, false, false), "1"),
            Some(KeyAction::MoveToWorkspace(1))
        );
        // Normal mode should not trigger resize submap's unmodified 'h'
        assert_eq!(mgr.match_key(&mods(false, false, false, false), "h"), None);

        mgr.set_submap("resize".into());
        assert_eq!(
            mgr.match_key(&mods(false, false, false, false), "h"),
            Some(KeyAction::ResizeDelta { dw: -32, dh: 0 })
        );
        assert_eq!(
            mgr.match_key(&mods(false, false, false, false), "Escape"),
            Some(KeyAction::ExitSubmap)
        );
        // Normal mode binds should not fire while in resize submap
        assert_eq!(
            mgr.match_key(&mods(true, false, false, false), "Return"),
            None
        );
    }

    #[test]
    fn escape_always_exits_unbound_custom_submap() {
        let mut mgr = KeybindManager::new(vec![KeybindConfig {
            submap: "custom".into(),
            modifiers: vec![],
            key: "a".into(),
            action: KeyAction::CycleLayout,
        }]);

        // In normal mode, unbound Escape does nothing.
        assert_eq!(
            mgr.match_key(&mods(false, false, false, false), "Escape"),
            None
        );

        // In any non-empty submap without an explicit Escape bind, Escape exits cleanly.
        mgr.set_submap("custom".into());
        assert_eq!(
            mgr.match_key(&mods(false, false, false, false), "Escape"),
            Some(KeyAction::ExitSubmap)
        );
        assert_eq!(
            mgr.match_key(&mods(false, false, false, false), "a"),
            Some(KeyAction::CycleLayout)
        );
    }
}

