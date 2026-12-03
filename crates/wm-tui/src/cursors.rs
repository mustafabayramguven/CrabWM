//! Xcursor theme directory discovery (`~/.icons`, `$XDG_DATA_HOME/icons`, `/usr/share/icons`).

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

/// Built-in theme names always surfaced so users can select them even before installing themes.
const ALWAYS_INCLUDED_THEMES: [&str; 2] = ["default", "dot-cursor"];

/// Returns the standard icon directories scanned for installed Xcursor themes:
/// `~/.icons`, `$XDG_DATA_HOME/icons` (when set), and `/usr/share/icons`.
pub fn default_icon_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    if let Ok(home) = std::env::var("HOME") {
        if !home.is_empty() {
            dirs.push(PathBuf::from(&home).join(".icons"));
        }
    }

    if let Ok(xdg_data) = std::env::var("XDG_DATA_HOME") {
        if !xdg_data.is_empty() {
            dirs.push(PathBuf::from(xdg_data).join("icons"));
        }
    }

    dirs.push(PathBuf::from("/usr/share/icons"));
    dirs
}

/// Scans `dirs` for subdirectories containing a `cursors/` subdirectory, returning a
/// deduplicated, sorted list of Xcursor theme names.
///
/// Always includes `"default"`, `"dot-cursor"`, and any non-empty names in `extras`.
pub fn scan_icon_dirs(dirs: &[PathBuf], extras: &[&str]) -> Vec<String> {
    let mut themes = BTreeSet::new();

    for builtin in ALWAYS_INCLUDED_THEMES {
        themes.insert(builtin.to_string());
    }

    for extra in extras {
        let trimmed = extra.trim();
        if !trimmed.is_empty() {
            themes.insert(trimmed.to_string());
        }
    }

    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.join("cursors").is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() {
                        themes.insert(trimmed.to_string());
                    }
                }
            }
        }
    }

    themes.into_iter().collect()
}

/// Discovers installed Xcursor themes from standard system/user icon paths while guaranteeing
/// the currently configured pointer and tablet themes are selectable.
pub fn discover_cursor_themes(pointer_theme: &str, tablet_theme: &str) -> Vec<String> {
    let dirs = default_icon_dirs();
    scan_icon_dirs(&dirs, &[pointer_theme, tablet_theme])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "crabwm-cursors-test-{name}-{}-{nanos}",
            std::process::id()
        ))
    }

    #[test]
    fn scan_icon_dirs_finds_valid_cursor_themes_and_skips_non_cursor_dirs() {
        let root = unique_temp_dir("scan");
        let dir_a = root.join("icons_a");
        let dir_b = root.join("icons_b");

        // Valid Xcursor themes (contain cursors/ directory)
        fs::create_dir_all(dir_a.join("Bibata-Modern-Ice").join("cursors")).unwrap();
        fs::create_dir_all(dir_a.join("breeze_cursors").join("cursors")).unwrap();
        // Duplicate theme in second search dir
        fs::create_dir_all(dir_b.join("breeze_cursors").join("cursors")).unwrap();
        fs::create_dir_all(dir_b.join("Adwaita").join("cursors")).unwrap();

        // Non-cursor directories and files that must be ignored
        fs::create_dir_all(dir_a.join("Papirus-Icons").join("scalable")).unwrap();
        fs::create_dir_all(dir_a.join("file-cursors-entry")).unwrap();
        fs::write(dir_a.join("file-cursors-entry").join("cursors"), b"not a dir").unwrap();
        fs::write(dir_a.join("README.txt"), b"ignore me").unwrap();

        let missing_dir = root.join("does-not-exist");

        let found = scan_icon_dirs(
            &[dir_a, dir_b, missing_dir],
            &["custom-stylus", "  ", "default"],
        );

        assert_eq!(
            found,
            vec![
                "Adwaita",
                "Bibata-Modern-Ice",
                "breeze_cursors",
                "custom-stylus",
                "default",
                "dot-cursor",
            ]
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn scan_icon_dirs_always_includes_builtins_and_extras_even_when_empty() {
        let found = scan_icon_dirs(&[], &["my-pointer-theme", "my-tablet-theme"]);
        assert_eq!(
            found,
            vec![
                "default",
                "dot-cursor",
                "my-pointer-theme",
                "my-tablet-theme",
            ]
        );
    }
}
