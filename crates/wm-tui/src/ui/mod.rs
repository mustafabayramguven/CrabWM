//! Catppuccin Mocha TUI theme, chrome (header, tabs, status toast, key hints), and tab dispatch.

pub mod appearance;
pub mod input;
pub mod rules;
pub mod workspace;

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph, Tabs};
use ratatui::Frame;
use wm_ipc::config::parse_hex_rgba;

use crate::app::{App, EditState, InputPane, RulesPane, StatusLevel, Tab};
use crate::ipc::ConnectionMode;

/// Clean modern dark Catppuccin Mocha palette aligned with CrabWM's default theme.
pub mod theme {
    use ratatui::style::{Color, Modifier, Style};
    use ratatui::widgets::{Block, BorderType, Borders};

    pub const BASE: Color = Color::Rgb(30, 30, 46); // #1E1E2E
    pub const MANTLE: Color = Color::Rgb(24, 24, 37); // #181825
    pub const CRUST: Color = Color::Rgb(17, 17, 27); // #11111B
    pub const SURFACE0: Color = Color::Rgb(49, 50, 68); // #313244
    pub const SURFACE1: Color = Color::Rgb(69, 71, 90); // #45475A
    pub const OVERLAY0: Color = Color::Rgb(108, 112, 134); // #6C7086
    pub const SUBTEXT0: Color = Color::Rgb(166, 173, 200); // #A6ADC8
    pub const TEXT: Color = Color::Rgb(205, 214, 244); // #CDD6F4
    pub const BLUE: Color = Color::Rgb(137, 180, 250); // #89B4FA
    pub const LAVENDER: Color = Color::Rgb(180, 190, 254); // #B4BEFE
    pub const MAUVE: Color = Color::Rgb(203, 166, 247); // #CBA6F7
    pub const GREEN: Color = Color::Rgb(166, 227, 161); // #A6E3A1
    pub const YELLOW: Color = Color::Rgb(249, 226, 175); // #F9E2AF
    pub const PEACH: Color = Color::Rgb(250, 179, 135); // #FAB387
    pub const RED: Color = Color::Rgb(243, 139, 168); // #F38BA8
    pub const TEAL: Color = Color::Rgb(148, 226, 213); // #94E2D5

    pub fn panel_block<'a>(title: &'a str, focused: bool) -> Block<'a> {
        let border_color = if focused { BLUE } else { SURFACE1 };
        let title_color = if focused { LAVENDER } else { SUBTEXT0 };
        Block::default()
            .title(format!(" {title} "))
            .title_style(Style::default().fg(title_color).add_modifier(Modifier::BOLD))
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color))
            .style(Style::default().bg(BASE).fg(TEXT))
    }

    pub fn selected_row_style() -> Style {
        Style::default()
            .bg(SURFACE0)
            .fg(TEXT)
            .add_modifier(Modifier::BOLD)
    }

    pub fn normal_row_style() -> Style {
        Style::default().bg(BASE).fg(TEXT)
    }

    pub fn muted_style() -> Style {
        Style::default().fg(SUBTEXT0)
    }

    pub fn keycap_style() -> Style {
        Style::default()
            .bg(SURFACE0)
            .fg(BLUE)
            .add_modifier(Modifier::BOLD)
    }
}

/// Converts a `#RRGGBB` / `#RRGGBBAA` hex string into a true-color `ratatui::style::Color`.
pub fn hex_to_color(hex: &str) -> Color {
    let [r, g, b, _] = parse_hex_rgba(hex);
    Color::Rgb(
        (r * 255.0).round().clamp(0.0, 255.0) as u8,
        (g * 255.0).round().clamp(0.0, 255.0) as u8,
        (b * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Renders a compact Unicode horizontal progress bar (`█` filled / `░` empty) for numeric sliders.
pub fn render_meter(ratio: f32, width: usize) -> String {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = (clamped * width as f32).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

/// Renders a uniform inline text input box with block cursor and validation badge.
pub fn render_inline_editor_spans(edit: &EditState) -> Vec<Span<'static>> {
    let chars: Vec<char> = edit.buffer.chars().collect();
    let cursor = edit.cursor.min(chars.len());
    let before: String = chars[..cursor].iter().collect();
    let cursor_char = chars.get(cursor).copied().unwrap_or(' ');
    let after: String = if cursor < chars.len() {
        chars[cursor + 1..].iter().collect()
    } else {
        String::new()
    };

    let border_color = if edit.error.is_some() {
        theme::RED
    } else {
        theme::YELLOW
    };

    let mut spans = vec![
        Span::styled(
            "[ ",
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(before, Style::default().fg(theme::YELLOW).bg(theme::CRUST)),
        Span::styled(
            cursor_char.to_string(),
            Style::default()
                .fg(theme::CRUST)
                .bg(theme::YELLOW)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(after, Style::default().fg(theme::YELLOW).bg(theme::CRUST)),
        Span::styled(
            " ]",
            Style::default()
                .fg(border_color)
                .add_modifier(Modifier::BOLD),
        ),
    ];

    if edit.error.is_some() {
        spans.push(Span::styled(" ✖ invalid", Style::default().fg(theme::RED)));
    } else {
        spans.push(Span::styled(" ↵ apply", Style::default().fg(theme::GREEN)));
    }
    spans
}

/// Renders the entire `wm-tui` interface for a single frame.
pub fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();

    // Paint cohesive dark base background across the entire viewport.
    let backdrop = Block::default().style(Style::default().bg(theme::BASE).fg(theme::TEXT));
    frame.render_widget(backdrop, area);

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Header bar
            Constraint::Length(3), // Tab bar
            Constraint::Min(8),    // Main active tab content
            Constraint::Length(3), // Footer: status toast + key hints
        ])
        .split(area);

    render_header(frame, root[0], app);
    render_tabs(frame, root[1], app);

    match app.active_tab {
        Tab::Appearance => appearance::render(frame, root[2], app),
        Tab::Workspaces => workspace::render(frame, root[2], app),
        Tab::Input => input::render(frame, root[2], app),
        Tab::WindowRules => rules::render(frame, root[2], app),
    }

    render_footer(frame, root[3], app);
}

fn render_header(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::SURFACE1))
        .style(Style::default().bg(theme::MANTLE).fg(theme::TEXT));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(28), Constraint::Length(36)])
        .split(inner);

    let brand = Line::from(vec![
        Span::styled(
            " 🦀 CrabWM ",
            Style::default()
                .fg(theme::MAUVE)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("│ ", Style::default().fg(theme::SURFACE1)),
        Span::styled(
            "Settings Control Center",
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  v0.1", Style::default().fg(theme::OVERLAY0)),
    ]);
    frame.render_widget(Paragraph::new(brand), cols[0]);

    let dirty_span = if app.dirty {
        Span::styled(
            " ● UNSAVED ",
            Style::default()
                .fg(theme::PEACH)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(" ✓ SAVED ", Style::default().fg(theme::OVERLAY0))
    };

    let (badge_dot, badge_bg) = match app.connection_mode {
        ConnectionMode::Connected => ("● ", theme::GREEN),
        ConnectionMode::Offline => ("○ ", theme::YELLOW),
    };
    let conn_badge = Span::styled(
        format!(" {badge_dot}{} ", app.connection_mode.badge_label()),
        Style::default()
            .bg(badge_bg)
            .fg(theme::CRUST)
            .add_modifier(Modifier::BOLD),
    );

    let right = Line::from(vec![dirty_span, Span::raw(" "), conn_badge, Span::raw(" ")]);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
}

fn render_tabs(frame: &mut Frame, area: Rect, app: &App) {
    let titles: Vec<Line<'static>> = Tab::ALL
        .iter()
        .map(|tab| {
            let is_active = *tab == app.active_tab;
            if is_active {
                Line::from(Span::styled(
                    format!(" {} ", tab.title()),
                    Style::default()
                        .fg(theme::CRUST)
                        .bg(theme::BLUE)
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Line::from(Span::styled(
                    format!(" {} ", tab.title()),
                    Style::default().fg(theme::SUBTEXT0),
                ))
            }
        })
        .collect();

    let tabs = Tabs::new(titles)
        .select(app.active_tab.index())
        .divider(Span::styled(" │ ", Style::default().fg(theme::SURFACE1)))
        .style(Style::default().bg(theme::BASE).fg(theme::SUBTEXT0))
        .highlight_style(
            Style::default()
                .fg(theme::CRUST)
                .bg(theme::BLUE)
                .add_modifier(Modifier::BOLD),
        )
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(theme::SURFACE1))
                .style(Style::default().bg(theme::BASE)),
        );

    frame.render_widget(tabs, area);
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(theme::SURFACE1))
        .style(Style::default().bg(theme::MANTLE).fg(theme::TEXT));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Length(1)])
        .split(inner);

    // Row 1: Timestamped status toast + endpoint info
    let (icon, level_color) = match app.status.level {
        StatusLevel::Info => ("ℹ", theme::BLUE),
        StatusLevel::Success => ("✓", theme::GREEN),
        StatusLevel::Warning => ("▲", theme::YELLOW),
        StatusLevel::Error => ("✖", theme::RED),
    };

    let status_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(30), Constraint::Length(34)])
        .split(rows[0]);

    let status_line = Line::from(vec![
        Span::styled(
            format!(" [{}] ", app.status.timestamp),
            Style::default().fg(theme::OVERLAY0),
        ),
        Span::styled(
            format!("{icon} "),
            Style::default()
                .fg(level_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(app.status.text.as_str(), Style::default().fg(theme::TEXT)),
    ]);
    frame.render_widget(Paragraph::new(status_line), status_cols[0]);

    let endpoint_label = match app.connection_mode {
        ConnectionMode::Connected => format!("IPC: {} ", app.ipc_socket_display()),
        ConnectionMode::Offline => format!("TOML: {} ", app.config_path.display()),
    };
    frame.render_widget(
        Paragraph::new(Span::styled(
            endpoint_label,
            Style::default().fg(theme::OVERLAY0),
        ))
        .alignment(Alignment::Right),
        status_cols[1],
    );

    // Row 2: Context-sensitive key hints
    let hints = build_key_hints(app);
    frame.render_widget(Paragraph::new(hints), rows[1]);
}

fn key_hint<'a>(key: &'a str, label: &'a str) -> Vec<Span<'a>> {
    vec![
        Span::styled(format!(" {key} "), theme::keycap_style()),
        Span::styled(format!(" {label}  "), theme::muted_style()),
    ]
}

fn build_key_hints(app: &App) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    if app.editing.is_some() {
        spans.extend(key_hint("Enter", "Confirm"));
        spans.extend(key_hint("Esc", "Cancel"));
        spans.extend(key_hint("←/→", "Cursor"));
        spans.extend(key_hint("Backspace", "Delete"));
        spans.extend(key_hint("Ctrl+U", "Clear"));
        return Line::from(spans);
    }

    match app.active_tab {
        Tab::Appearance => {
            spans.extend(key_hint("↑/↓", "Select"));
            spans.extend(key_hint("←/→ -/+", "Adjust"));
            spans.extend(key_hint("Enter/Space", "Edit/Toggle"));
        }
        Tab::Workspaces => {
            spans.extend(key_hint("↑/↓", "Select"));
            spans.extend(key_hint("←/→ Space", "Cycle/Adjust"));
            spans.extend(key_hint("Bksp", "Reset WS"));
        }
        Tab::Input => match app.input_pane {
            InputPane::Settings => {
                spans.extend(key_hint("↑/↓", "Select"));
                spans.extend(key_hint("←/→", "Cycle/Adjust"));
                spans.extend(key_hint("Enter", "Edit Text"));
                spans.extend(key_hint("f", "Keybinds"));
            }
            InputPane::Keybinds => {
                spans.extend(key_hint("a/d", "Add/Del"));
                spans.extend(key_hint("m", "Mods"));
                spans.extend(key_hint("e/u/x", "Key/Map/Cmd"));
                spans.extend(key_hint("Enter", "Action"));
                spans.extend(key_hint("f", "Input"));
            }
        },
        Tab::WindowRules => match app.rules_pane {
            RulesPane::List => {
                spans.extend(key_hint("a/d", "Add/Del"));
                spans.extend(key_hint("Space", "Toggle"));
                spans.extend(key_hint("Enter/f", "Inspect"));
            }
            RulesPane::Detail => {
                spans.extend(key_hint("←/→ Space", "Cycle"));
                spans.extend(key_hint("Enter", "Edit"));
                spans.extend(key_hint("Bksp", "Clear"));
                spans.extend(key_hint("Esc/f", "List"));
            }
        },
    }

    spans.extend(key_hint("Tab/1-4", "Tabs"));
    spans.extend(key_hint("s", "Save"));
    spans.extend(key_hint("r", "Reload"));
    spans.extend(key_hint("c", "Reconnect"));
    spans.extend(key_hint("q", "Quit"));
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use wm_ipc::{CursorSource, LayoutKind, MonitorInfo, StateSnapshot, WmConfig, WorkspaceInfo};

    use crate::app::{AppearanceField, InputField, RuleField, Tab};
    use crate::ipc::{ConnectionMode, InitialSync, TuiIpcClient};

    fn make_render_app(connected: bool, cursor_source: CursorSource) -> App {
        let client = TuiIpcClient::new(PathBuf::from("/tmp/nonexistent-wm.sock"));
        let snapshot = if connected {
            Some(StateSnapshot {
                monitors: vec![MonitorInfo {
                    id: 1,
                    name: "DP-1".into(),
                    geometry: wm_ipc::Rect::new(0, 0, 2560, 1440),
                    scale: 1.0,
                    active_workspace: 1,
                    focused: true,
                }],
                workspaces: vec![WorkspaceInfo {
                    id: 1,
                    name: "1".into(),
                    monitor: "DP-1".into(),
                    layout: LayoutKind::MasterStack,
                    active: true,
                    window_count: 2,
                    scroll_offset: 0.0,
                }],
                windows: Vec::new(),
                focused_window: None,
                active_submap: String::new(),
                active_cursor_source: cursor_source,
                scratchpad_visible: false,
                config: WmConfig::default(),
            })
        } else {
            None
        };
        let sync = InitialSync {
            config: WmConfig::default(),
            snapshot,
            mode: if connected {
                ConnectionMode::Connected
            } else {
                ConnectionMode::Offline
            },
            status_note: "Ready".into(),
        };
        App::from_initial_sync_with_themes(
            Box::new(client),
            PathBuf::from("/tmp/crabwm-render-test.toml"),
            sync,
            vec!["default".into(), "dot-cursor".into(), "Bibata-Modern".into()],
        )
    }

    #[test]
    fn renders_all_four_completed_tabs_and_inline_editors_without_panic() {
        for (width, height) in [(120, 38), (76, 26)] {
            let backend = TestBackend::new(width, height);
            let mut terminal = Terminal::new(backend).expect("create test terminal");

            // Connected state with Pointer source: render all 4 tabs
            let mut app = make_render_app(true, CursorSource::Pointer);
            for tab in Tab::ALL {
                app.active_tab = tab;
                terminal
                    .draw(|frame| render(frame, &app))
                    .expect("draw connected tab");
            }

            // Tab 1: Appearance inline hex editor
            app.active_tab = Tab::Appearance;
            app.appearance_selected = AppearanceField::ActiveBorderColor as usize;
            app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            terminal
                .draw(|frame| render(frame, &app))
                .expect("draw appearance hex editor");
            app.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

            // Tab 3: Input & Cursors (Tablet active source + inline edit + Keybinds pane)
            let mut tablet_app = make_render_app(true, CursorSource::Tablet);
            tablet_app.active_tab = Tab::Input;
            tablet_app.input_selected = InputField::XkbLayout as usize;
            tablet_app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            terminal
                .draw(|frame| render(frame, &tablet_app))
                .expect("draw input inline editor");
            tablet_app.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

            tablet_app.handle_key_event(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::NONE));
            tablet_app.handle_key_event(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
            terminal
                .draw(|frame| render(frame, &tablet_app))
                .expect("draw keybinds inline key editor");

            // Tab 4: Window Rules (Detail pane + inline size editor + empty rules state)
            app.active_tab = Tab::WindowRules;
            app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            app.rule_field_selected = RuleField::InitialSize as usize;
            app.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            terminal
                .draw(|frame| render(frame, &app))
                .expect("draw window rule inline size editor");
            app.handle_key_event(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

            app.config.rules.clear();
            app.rules_pane = RulesPane::List;
            terminal
                .draw(|frame| render(frame, &app))
                .expect("draw empty window rules tab");

            // Offline state on Workspaces & Input tabs
            let mut offline_app = make_render_app(false, CursorSource::Pointer);
            offline_app.active_tab = Tab::Workspaces;
            terminal
                .draw(|frame| render(frame, &offline_app))
                .expect("draw offline workspaces tab");
            offline_app.active_tab = Tab::Input;
            terminal
                .draw(|frame| render(frame, &offline_app))
                .expect("draw offline input tab");
        }
    }
}
