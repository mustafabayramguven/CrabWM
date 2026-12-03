//! Dual Workspace Manager (Per-Monitor Independent vs. Shared) and Scratchpad controller.
//!
//! Ownership: Worker H2 (`crates/wm-core/src/workspace/**`).

use std::collections::{BTreeMap, BTreeSet};

use wm_ipc::{LayoutKind, WorkspaceConfig, WorkspaceInfo, WorkspaceMode};

use crate::state::ManagedWindow;

/// Tracks active workspaces per monitor, per-workspace layout & scroll state,
/// and global scratchpad visibility.
pub struct WorkspaceManager {
    mode: WorkspaceMode,
    default_layout: LayoutKind,
    monitor_active: BTreeMap<String, u32>,
    layouts: BTreeMap<u32, LayoutKind>,
    scroll_offsets: BTreeMap<u32, f64>,
    scratchpad_visible: bool,
}

impl WorkspaceManager {
    pub fn new(config: &WorkspaceConfig) -> Self {
        let layouts = config
            .workspace_layouts
            .iter()
            .map(|(&ws, &layout)| (ws.max(1), layout))
            .collect();
        Self {
            mode: config.mode,
            default_layout: config.default_layout,
            monitor_active: BTreeMap::new(),
            layouts,
            scroll_offsets: BTreeMap::new(),
            scratchpad_visible: false,
        }
    }

    #[allow(dead_code)]
    pub fn mode(&self) -> WorkspaceMode {
        self.mode
    }

    pub fn reconfigure(&mut self, config: &WorkspaceConfig) {
        self.mode = config.mode;
        self.default_layout = config.default_layout;
        for (&ws, &layout) in &config.workspace_layouts {
            self.layouts.insert(ws.max(1), layout);
        }
        if self.mode == WorkspaceMode::Shared {
            self.enforce_shared_uniqueness();
        }
    }

    /// Registers `monitor` if not already tracked.
    ///
    /// - In [`WorkspaceMode::PerMonitor`], initializes the monitor on workspace `1`.
    /// - In [`WorkspaceMode::Shared`], assigns the lowest positive workspace ID not
    ///   currently active on any other monitor.
    pub fn ensure_monitor(&mut self, monitor: &str) {
        if self.monitor_active.contains_key(monitor) {
            return;
        }
        let initial_ws = match self.mode {
            WorkspaceMode::PerMonitor => 1,
            WorkspaceMode::Shared => self.lowest_unused_workspace(),
        };
        self.monitor_active.insert(monitor.to_string(), initial_ws);
    }

    pub fn active_workspace_for(&self, monitor: &str) -> u32 {
        self.monitor_active.get(monitor).copied().unwrap_or(1)
    }

    /// Activates `workspace` (clamped `>= 1`) on `monitor`, returning `(actual_workspace, changed)`.
    ///
    /// - In [`WorkspaceMode::PerMonitor`], each monitor independently activates any workspace ID.
    /// - In [`WorkspaceMode::Shared`], workspaces are globally unique across monitors: if another
    ///   monitor currently displays `workspace`, the two monitors cleanly swap active workspaces.
    pub fn switch_workspace(&mut self, monitor: &str, workspace: u32) -> (u32, bool) {
        let ws = workspace.max(1);
        self.ensure_monitor(monitor);
        let current = self.monitor_active[monitor];
        if current == ws {
            return (ws, false);
        }

        match self.mode {
            WorkspaceMode::PerMonitor => {
                self.monitor_active.insert(monitor.to_string(), ws);
            }
            WorkspaceMode::Shared => {
                let other_owner = self
                    .monitor_active
                    .iter()
                    .find(|(mon, &active_ws)| mon.as_str() != monitor && active_ws == ws)
                    .map(|(mon, _)| mon.clone());

                if let Some(other_mon) = other_owner {
                    self.monitor_active.insert(other_mon, current);
                }
                self.monitor_active.insert(monitor.to_string(), ws);
            }
        }

        (ws, true)
    }

    pub fn layout_for(&self, workspace: u32) -> LayoutKind {
        let ws = workspace.max(1);
        self.layouts
            .get(&ws)
            .copied()
            .unwrap_or(self.default_layout)
    }

    pub fn set_layout(&mut self, workspace: u32, layout: LayoutKind) {
        self.layouts.insert(workspace.max(1), layout);
    }

    pub fn cycle_layout(&mut self, workspace: u32) -> LayoutKind {
        let ws = workspace.max(1);
        let next = self.layout_for(ws).next();
        self.layouts.insert(ws, next);
        next
    }

    pub fn scroll_offset(&self, workspace: u32) -> f64 {
        self.scroll_offsets
            .get(&workspace.max(1))
            .copied()
            .unwrap_or(0.0)
    }

    pub fn adjust_scroll_offset(&mut self, workspace: u32, delta: f64) -> f64 {
        let entry = self.scroll_offsets.entry(workspace.max(1)).or_insert(0.0);
        let next = *entry + delta;
        *entry = if next.is_finite() {
            next.max(0.0)
        } else {
            0.0
        };
        *entry
    }

    #[allow(dead_code)]
    pub fn set_scroll_offset(&mut self, workspace: u32, offset: f64) {
        let clamped = if offset.is_finite() {
            offset.max(0.0)
        } else {
            0.0
        };
        self.scroll_offsets.insert(workspace.max(1), clamped);
    }

    pub fn scratchpad_visible(&self) -> bool {
        self.scratchpad_visible
    }

    pub fn toggle_scratchpad(&mut self) -> bool {
        self.scratchpad_visible = !self.scratchpad_visible;
        self.scratchpad_visible
    }

    /// Builds a deterministically sorted list of [`WorkspaceInfo`] records covering
    /// every active workspace on connected monitors as well as every workspace
    /// currently holding at least one non-scratchpad window.
    pub fn workspace_infos(&self, windows: &[ManagedWindow]) -> Vec<WorkspaceInfo> {
        self.workspace_infos_from_windows(
            windows
                .iter()
                .map(|w| (w.monitor.as_str(), w.workspace, w.scratchpad)),
        )
    }

    fn workspace_infos_from_windows<'a>(
        &self,
        windows: impl Iterator<Item = (&'a str, u32, bool)>,
    ) -> Vec<WorkspaceInfo> {
        match self.mode {
            WorkspaceMode::PerMonitor => {
                // Keyed by (workspace_id, monitor_name) for deterministic sorting by ID then monitor.
                let mut map: BTreeMap<(u32, String), (bool, usize)> = BTreeMap::new();
                for (mon, &active_ws) in &self.monitor_active {
                    map.insert((active_ws, mon.clone()), (true, 0));
                }
                for (mon, ws_raw, scratchpad) in windows {
                    if scratchpad {
                        continue;
                    }
                    let ws = ws_raw.max(1);
                    let entry = map.entry((ws, mon.to_string())).or_insert((false, 0));
                    entry.1 += 1;
                }
                map.into_iter()
                    .map(|((ws, monitor), (active, window_count))| WorkspaceInfo {
                        id: ws,
                        name: ws.to_string(),
                        monitor,
                        layout: self.layout_for(ws),
                        active,
                        window_count,
                        scroll_offset: self.scroll_offset(ws),
                    })
                    .collect()
            }
            WorkspaceMode::Shared => {
                // Globally unique workspaces keyed by workspace_id.
                let mut map: BTreeMap<u32, (String, bool, usize)> = BTreeMap::new();
                for (mon, &active_ws) in &self.monitor_active {
                    map.insert(active_ws, (mon.clone(), true, 0));
                }
                for (mon, ws_raw, scratchpad) in windows {
                    if scratchpad {
                        continue;
                    }
                    let ws = ws_raw.max(1);
                    let entry = map.entry(ws).or_insert_with(|| (mon.to_string(), false, 0));
                    entry.2 += 1;
                }
                map.into_iter()
                    .map(|(ws, (monitor, active, window_count))| WorkspaceInfo {
                        id: ws,
                        name: ws.to_string(),
                        monitor,
                        layout: self.layout_for(ws),
                        active,
                        window_count,
                        scroll_offset: self.scroll_offset(ws),
                    })
                    .collect()
            }
        }
    }

    fn lowest_unused_workspace(&self) -> u32 {
        let used: BTreeSet<u32> = self.monitor_active.values().copied().collect();
        let mut candidate = 1u32;
        while used.contains(&candidate) {
            candidate += 1;
        }
        candidate
    }

    fn enforce_shared_uniqueness(&mut self) {
        let mut used = BTreeSet::new();
        let mut colliding = Vec::new();
        for (mon, &ws) in &self.monitor_active {
            if !used.insert(ws) {
                colliding.push(mon.clone());
            }
        }
        for mon in colliding {
            let mut candidate = 1u32;
            while used.contains(&candidate) {
                candidate += 1;
            }
            used.insert(candidate);
            self.monitor_active.insert(mon, candidate);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_mode(mode: WorkspaceMode) -> WorkspaceConfig {
        WorkspaceConfig {
            mode,
            default_layout: LayoutKind::MasterStack,
            ..WorkspaceConfig::default()
        }
    }

    #[test]
    fn per_monitor_independent_switching() {
        let mut wm = WorkspaceManager::new(&config_with_mode(WorkspaceMode::PerMonitor));
        wm.ensure_monitor("DP-1");
        wm.ensure_monitor("HDMI-1");

        assert_eq!(wm.active_workspace_for("DP-1"), 1);
        assert_eq!(wm.active_workspace_for("HDMI-1"), 1);

        // Switching DP-1 to workspace 3 does not affect HDMI-1.
        assert_eq!(wm.switch_workspace("DP-1", 3), (3, true));
        assert_eq!(wm.active_workspace_for("DP-1"), 3);
        assert_eq!(wm.active_workspace_for("HDMI-1"), 1);

        // HDMI-1 can also independently activate workspace 3 simultaneously.
        assert_eq!(wm.switch_workspace("HDMI-1", 3), (3, true));
        assert_eq!(wm.active_workspace_for("DP-1"), 3);
        assert_eq!(wm.active_workspace_for("HDMI-1"), 3);

        // Switching to the already-active workspace is a no-op.
        assert_eq!(wm.switch_workspace("HDMI-1", 3), (3, false));
        // Workspace ID 0 clamps to 1.
        assert_eq!(wm.switch_workspace("DP-1", 0), (1, true));
        assert_eq!(wm.active_workspace_for("DP-1"), 1);
    }

    #[test]
    fn shared_mode_swaps_and_enforces_uniqueness() {
        let mut wm = WorkspaceManager::new(&config_with_mode(WorkspaceMode::Shared));
        wm.ensure_monitor("DP-1");
        wm.ensure_monitor("HDMI-1");
        wm.ensure_monitor("eDP-1");

        // Each monitor starts on a distinct workspace.
        assert_eq!(wm.active_workspace_for("DP-1"), 1);
        assert_eq!(wm.active_workspace_for("HDMI-1"), 2);
        assert_eq!(wm.active_workspace_for("eDP-1"), 3);

        // DP-1 requests workspace 2 (owned by HDMI-1) -> cleanly swaps DP-1 <-> HDMI-1.
        assert_eq!(wm.switch_workspace("DP-1", 2), (2, true));
        assert_eq!(wm.active_workspace_for("DP-1"), 2);
        assert_eq!(wm.active_workspace_for("HDMI-1"), 1);
        assert_eq!(wm.active_workspace_for("eDP-1"), 3);

        // DP-1 requests unused workspace 5 -> moves cleanly without disturbing others.
        assert_eq!(wm.switch_workspace("DP-1", 5), (5, true));
        assert_eq!(wm.active_workspace_for("DP-1"), 5);
        assert_eq!(wm.active_workspace_for("HDMI-1"), 1);
        assert_eq!(wm.active_workspace_for("eDP-1"), 3);

        // Requesting current workspace returns changed=false.
        assert_eq!(wm.switch_workspace("DP-1", 5), (5, false));
    }

    #[test]
    fn reconfiguring_per_monitor_to_shared_deduplicates_monitors() {
        let mut wm = WorkspaceManager::new(&config_with_mode(WorkspaceMode::PerMonitor));
        wm.ensure_monitor("DP-1");
        wm.ensure_monitor("HDMI-1");
        wm.ensure_monitor("eDP-1");
        wm.switch_workspace("DP-1", 2);
        wm.switch_workspace("HDMI-1", 2);
        wm.switch_workspace("eDP-1", 1);

        wm.reconfigure(&config_with_mode(WorkspaceMode::Shared));
        assert_eq!(wm.mode(), WorkspaceMode::Shared);

        let active: BTreeSet<u32> = ["DP-1", "HDMI-1", "eDP-1"]
            .into_iter()
            .map(|m| wm.active_workspace_for(m))
            .collect();
        assert_eq!(active.len(), 3, "all monitors must hold unique workspaces in Shared mode");
        assert_eq!(wm.active_workspace_for("DP-1"), 2);
        assert_eq!(wm.active_workspace_for("eDP-1"), 1);
        assert_eq!(wm.active_workspace_for("HDMI-1"), 3);
    }

    #[test]
    fn layout_tracking_and_cycling() {
        let mut cfg = config_with_mode(WorkspaceMode::PerMonitor);
        cfg.default_layout = LayoutKind::Dwindle;
        cfg.workspace_layouts.insert(2, LayoutKind::Scrolling);

        let mut wm = WorkspaceManager::new(&cfg);
        assert_eq!(wm.layout_for(1), LayoutKind::Dwindle);
        assert_eq!(wm.layout_for(2), LayoutKind::Scrolling);

        assert_eq!(wm.cycle_layout(1), LayoutKind::Scrolling);
        assert_eq!(wm.cycle_layout(1), LayoutKind::MasterStack);
        assert_eq!(wm.cycle_layout(1), LayoutKind::Dwindle);

        wm.set_layout(4, LayoutKind::Scrolling);
        assert_eq!(wm.layout_for(4), LayoutKind::Scrolling);
    }

    #[test]
    fn scroll_offset_clamping_and_independence() {
        let mut wm = WorkspaceManager::new(&config_with_mode(WorkspaceMode::PerMonitor));
        assert_eq!(wm.scroll_offset(1), 0.0);

        assert_eq!(wm.adjust_scroll_offset(1, 120.5), 120.5);
        assert_eq!(wm.adjust_scroll_offset(1, -50.0), 70.5);
        assert_eq!(wm.adjust_scroll_offset(1, -500.0), 0.0);
        assert_eq!(wm.scroll_offset(1), 0.0);

        wm.set_scroll_offset(2, -42.0);
        assert_eq!(wm.scroll_offset(2), 0.0);
        wm.set_scroll_offset(2, 300.0);
        assert_eq!(wm.scroll_offset(2), 300.0);
        assert_eq!(wm.scroll_offset(1), 0.0);

        assert_eq!(wm.adjust_scroll_offset(2, f64::NAN), 0.0);
    }

    #[test]
    fn scratchpad_toggle() {
        let mut wm = WorkspaceManager::new(&config_with_mode(WorkspaceMode::PerMonitor));
        assert!(!wm.scratchpad_visible());
        assert!(wm.toggle_scratchpad());
        assert!(wm.scratchpad_visible());
        assert!(!wm.toggle_scratchpad());
        assert!(!wm.scratchpad_visible());
    }

    #[test]
    fn workspace_infos_per_monitor_covers_active_and_populated() {
        let mut wm = WorkspaceManager::new(&config_with_mode(WorkspaceMode::PerMonitor));
        wm.ensure_monitor("DP-1");
        wm.ensure_monitor("HDMI-1");
        wm.set_layout(3, LayoutKind::Scrolling);
        wm.set_scroll_offset(3, 180.0);

        let entries = [
            ("DP-1", 1, false),
            ("DP-1", 3, false),
            ("DP-1", 3, false),
            ("HDMI-1", 1, false),
            ("DP-1", 5, true), // scratchpad window must be excluded
        ];
        let infos = wm.workspace_infos_from_windows(entries.into_iter());
        assert_eq!(infos.len(), 3);

        assert_eq!(infos[0].id, 1);
        assert_eq!(infos[0].monitor, "DP-1");
        assert!(infos[0].active);
        assert_eq!(infos[0].window_count, 1);

        assert_eq!(infos[1].id, 1);
        assert_eq!(infos[1].monitor, "HDMI-1");
        assert!(infos[1].active);
        assert_eq!(infos[1].window_count, 1);

        assert_eq!(infos[2].id, 3);
        assert_eq!(infos[2].monitor, "DP-1");
        assert!(!infos[2].active);
        assert_eq!(infos[2].window_count, 2);
        assert_eq!(infos[2].layout, LayoutKind::Scrolling);
        assert_eq!(infos[2].scroll_offset, 180.0);
    }

    #[test]
    fn workspace_infos_shared_mode_sorted_and_unique() {
        let mut wm = WorkspaceManager::new(&config_with_mode(WorkspaceMode::Shared));
        wm.ensure_monitor("DP-1");
        wm.ensure_monitor("HDMI-1");
        // Swap so DP-1 is on ws 2 and HDMI-1 is on ws 1.
        wm.switch_workspace("DP-1", 2);
        wm.set_layout(4, LayoutKind::Dwindle);

        let entries = [
            ("DP-1", 1, false),
            ("HDMI-1", 1, false),
            ("DP-1", 4, false),
            ("HDMI-1", 9, true), // scratchpad excluded
        ];
        let infos = wm.workspace_infos_from_windows(entries.into_iter());
        assert_eq!(infos.len(), 3);

        assert_eq!(infos[0].id, 1);
        assert_eq!(infos[0].monitor, "HDMI-1");
        assert!(infos[0].active);
        assert_eq!(infos[0].window_count, 2);

        assert_eq!(infos[1].id, 2);
        assert_eq!(infos[1].monitor, "DP-1");
        assert!(infos[1].active);
        assert_eq!(infos[1].window_count, 0);

        assert_eq!(infos[2].id, 4);
        assert_eq!(infos[2].monitor, "DP-1");
        assert!(!infos[2].active);
        assert_eq!(infos[2].window_count, 1);
        assert_eq!(infos[2].layout, LayoutKind::Dwindle);

        // Also exercise the public slice API directly with an empty slice.
        let active_only = wm.workspace_infos(&[]);
        assert_eq!(active_only.len(), 2);
        assert_eq!(active_only[0].id, 1);
        assert_eq!(active_only[1].id, 2);
    }
}

