//! Interactive Workspaces & Layout Tab rendering global workspace policy,
//! live compositor monitor summary, and per-workspace (`1..=9`) layout cycling.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Cell, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap};
use ratatui::Frame;
use wm_ipc::{CursorSource, LayoutKind, WorkspaceMode};

use crate::app::{App, WorkspaceRow};
use crate::ui::{render_meter, theme};

/// Renders the Workspaces & Layout Tab inside `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(7), Constraint::Min(10)])
        .split(area);

    if sections[0].width >= 86 {
        let top = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
            .split(sections[0]);
        render_global_settings(frame, top[0], app);
        render_monitor_summary(frame, top[1], app);
    } else {
        render_global_settings(frame, sections[0], app);
    }

    render_workspaces_table(frame, sections[1], app);
}

fn render_global_settings(frame: &mut Frame, area: Rect, app: &App) {
    let global_focused = app.workspace_selected < WorkspaceRow::GLOBAL_COUNT;
    let block = theme::panel_block("Workspace Policy & Layout Ratios", global_focused);
    let ws = &app.config.workspaces;

    let rows = [
        build_mode_row(ws.mode, app.workspace_selected == 0),
        build_default_layout_row(ws.default_layout, app.workspace_selected == 1),
        build_ratio_row(
            "Master Ratio",
            ws.master_ratio,
            (ws.master_ratio - 0.15) / 0.70,
            theme::BLUE,
            app.workspace_selected == 2,
        ),
        build_ratio_row(
            "Scroll Col Width",
            ws.scroll_column_width_ratio,
            (ws.scroll_column_width_ratio - 0.20) / 0.80,
            theme::TEAL,
            app.workspace_selected == 3,
        ),
    ];

    let mut state = ListState::default();
    if global_focused {
        state.select(Some(app.workspace_selected));
    }

    let list = List::new(rows)
        .block(block)
        .style(Style::default().bg(theme::BASE).fg(theme::TEXT))
        .highlight_style(theme::selected_row_style());

    frame.render_stateful_widget(list, area, &mut state);
}

fn build_mode_row(mode: WorkspaceMode, selected: bool) -> ListItem<'static> {
    let marker = row_marker(selected);
    let label = row_label("Workspace Mode", selected);

    let (per_style, shared_style) = match mode {
        WorkspaceMode::PerMonitor => (
            Style::default()
                .bg(theme::BLUE)
                .fg(theme::CRUST)
                .add_modifier(Modifier::BOLD),
            Style::default().bg(theme::SURFACE0).fg(theme::SUBTEXT0),
        ),
        WorkspaceMode::Shared => (
            Style::default().bg(theme::SURFACE0).fg(theme::SUBTEXT0),
            Style::default()
                .bg(theme::MAUVE)
                .fg(theme::CRUST)
                .add_modifier(Modifier::BOLD),
        ),
    };

    let line = Line::from(vec![
        marker,
        label,
        Span::styled(" Per-Monitor ", per_style),
        Span::raw(" "),
        Span::styled(" Shared ", shared_style),
    ]);

    ListItem::new(line).style(if selected {
        theme::selected_row_style()
    } else {
        theme::normal_row_style()
    })
}

fn build_default_layout_row(layout: LayoutKind, selected: bool) -> ListItem<'static> {
    let marker = row_marker(selected);
    let label = row_label("Default Layout", selected);
    let arrow = arrow_style(selected);

    let line = Line::from(vec![
        marker,
        label,
        Span::styled("◀ ", arrow),
        Span::styled(
            format!("{:<14}", layout.display_name()),
            Style::default()
                .fg(layout_color(layout))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ▶", arrow),
    ]);

    ListItem::new(line).style(if selected {
        theme::selected_row_style()
    } else {
        theme::normal_row_style()
    })
}

fn build_ratio_row(
    name: &'static str,
    ratio_val: f32,
    meter_ratio: f32,
    accent: Color,
    selected: bool,
) -> ListItem<'static> {
    let marker = row_marker(selected);
    let label = row_label(name, selected);
    let arrow = arrow_style(selected);

    let line = Line::from(vec![
        marker,
        label,
        Span::styled("◀ ", arrow),
        Span::styled(
            format!("{:>3.0}% ", ratio_val * 100.0),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("▶  ", arrow),
        Span::styled(render_meter(meter_ratio, 10), Style::default().fg(accent)),
    ]);

    ListItem::new(line).style(if selected {
        theme::selected_row_style()
    } else {
        theme::normal_row_style()
    })
}

fn render_monitor_summary(frame: &mut Frame, area: Rect, app: &App) {
    let block = theme::panel_block("Live Compositor State", false);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines = if let Some(snap) = &app.snapshot {
        let mut out = Vec::new();
        if snap.monitors.is_empty() {
            out.push(Line::from(Span::styled(
                " No outputs reported",
                Style::default().fg(theme::OVERLAY0),
            )));
        } else {
            for mon in snap.monitors.iter().take(2) {
                let star = if mon.focused { "★" } else { "·" };
                let star_color = if mon.focused {
                    theme::YELLOW
                } else {
                    theme::OVERLAY0
                };
                out.push(Line::from(vec![
                    Span::styled(format!(" {star} "), Style::default().fg(star_color)),
                    Span::styled(
                        format!("{:<8}", mon.name),
                        Style::default()
                            .fg(theme::TEXT)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{}x{} ", mon.geometry.width, mon.geometry.height),
                        Style::default().fg(theme::SUBTEXT0),
                    ),
                    Span::styled(
                        format!("WS {}", mon.active_workspace),
                        Style::default().fg(theme::GREEN),
                    ),
                ]));
            }
        }

        let cursor_label = match snap.active_cursor_source {
            CursorSource::Pointer => "Pointer",
            CursorSource::Tablet => "Tablet Stylus",
        };
        let submap = if snap.active_submap.is_empty() {
            "normal"
        } else {
            &snap.active_submap
        };
        out.push(Line::from(vec![
            Span::styled(" Windows: ", Style::default().fg(theme::SUBTEXT0)),
            Span::styled(
                format!("{}", snap.windows.len()),
                Style::default()
                    .fg(theme::LAVENDER)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · Submap: ", Style::default().fg(theme::SUBTEXT0)),
            Span::styled(submap.to_string(), Style::default().fg(theme::PEACH)),
        ]));
        out.push(Line::from(vec![
            Span::styled(" Cursor:  ", Style::default().fg(theme::SUBTEXT0)),
            Span::styled(cursor_label, Style::default().fg(theme::TEAL)),
        ]));
        out
    } else {
        vec![
            Line::from(Span::styled(
                " Compositor offline",
                Style::default()
                    .fg(theme::YELLOW)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                " Live monitor & window counts",
                Style::default().fg(theme::SUBTEXT0),
            )),
            Line::from(Span::styled(
                " appear once connected.",
                Style::default().fg(theme::SUBTEXT0),
            )),
            Line::from(Span::styled(
                " Press 'c' to reconnect IPC.",
                Style::default().fg(theme::BLUE),
            )),
        ]
    };

    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme::BASE))
            .wrap(Wrap { trim: true }),
        inner,
    );
}

fn render_workspaces_table(frame: &mut Frame, area: Rect, app: &App) {
    let table_focused = app.workspace_selected >= WorkspaceRow::GLOBAL_COUNT;
    let block = theme::panel_block(
        "Workspaces 1–9 Layouts (Space / Enter / ← / → to cycle · Backspace to reset)",
        table_focused,
    );

    let header = Row::new(vec![
        Cell::from(" "),
        Cell::from("WS"),
        Cell::from("State"),
        Cell::from("Monitor"),
        Cell::from("Windows"),
        Cell::from("Assigned Layout"),
        Cell::from("Source"),
    ])
    .style(
        Style::default()
            .fg(theme::LAVENDER)
            .bg(theme::MANTLE)
            .add_modifier(Modifier::BOLD),
    )
    .height(1);

    let rows: Vec<Row<'static>> = (1..=9u32)
        .map(|ws_id| {
            let row_idx = WorkspaceRow::GLOBAL_COUNT + (ws_id as usize - 1);
            let selected = app.workspace_selected == row_idx;
            let snap_info = app.workspace_snapshot_info(ws_id);
            let (layout, is_override) = app.effective_workspace_layout(ws_id);

            let marker_cell = if selected {
                Cell::from(Span::styled(
                    "▸",
                    Style::default()
                        .fg(theme::BLUE)
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Cell::from(" ")
            };

            let ws_cell = Cell::from(Span::styled(
                format!(" {ws_id} "),
                Style::default()
                    .fg(if selected { theme::TEXT } else { theme::SUBTEXT0 })
                    .add_modifier(Modifier::BOLD),
            ));

            let state_cell = match snap_info {
                Some(info) if info.active => Cell::from(Span::styled(
                    "● ACTIVE",
                    Style::default()
                        .fg(theme::GREEN)
                        .add_modifier(Modifier::BOLD),
                )),
                Some(_) => Cell::from(Span::styled(
                    "○ idle",
                    Style::default().fg(theme::OVERLAY0),
                )),
                None => Cell::from(Span::styled(
                    "· offline",
                    Style::default().fg(theme::SURFACE1),
                )),
            };

            let monitor_cell = match snap_info {
                Some(info) if !info.monitor.is_empty() => Cell::from(Span::styled(
                    info.monitor.clone(),
                    Style::default().fg(theme::TEXT),
                )),
                _ => Cell::from(Span::styled("—", Style::default().fg(theme::OVERLAY0))),
            };

            let windows_cell = match snap_info {
                Some(info) => {
                    let color = if info.window_count > 0 {
                        theme::LAVENDER
                    } else {
                        theme::OVERLAY0
                    };
                    Cell::from(Span::styled(
                        format!(
                            "{} win{}",
                            info.window_count,
                            if info.window_count == 1 { "" } else { "s" }
                        ),
                        Style::default().fg(color),
                    ))
                }
                None => Cell::from(Span::styled("—", Style::default().fg(theme::OVERLAY0))),
            };

            let layout_span = if selected {
                Line::from(vec![
                    Span::styled(
                        "◀ ",
                        Style::default()
                            .fg(theme::BLUE)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!("{:<14}", layout.display_name()),
                        Style::default()
                            .fg(layout_color(layout))
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        " ▶",
                        Style::default()
                            .fg(theme::BLUE)
                            .add_modifier(Modifier::BOLD),
                    ),
                ])
            } else {
                Line::from(Span::styled(
                    format!("  {:<14}", layout.display_name()),
                    Style::default().fg(layout_color(layout)),
                ))
            };
            let layout_cell = Cell::from(layout_span);

            let source_cell = if is_override {
                Cell::from(Span::styled(
                    "override",
                    Style::default()
                        .fg(theme::PEACH)
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Cell::from(Span::styled(
                    "default",
                    Style::default().fg(theme::OVERLAY0),
                ))
            };

            Row::new(vec![
                marker_cell,
                ws_cell,
                state_cell,
                monitor_cell,
                windows_cell,
                layout_cell,
                source_cell,
            ])
            .style(if selected {
                theme::selected_row_style()
            } else {
                theme::normal_row_style()
            })
        })
        .collect();

    let widths = [
        Constraint::Length(2),  // Marker
        Constraint::Length(4),  // WS #
        Constraint::Length(11), // State
        Constraint::Length(12), // Monitor
        Constraint::Length(10), // Windows
        Constraint::Min(20),    // Assigned Layout
        Constraint::Length(10), // Source
    ];

    let mut table_state = TableState::default();
    if table_focused {
        table_state.select(Some(app.workspace_selected - WorkspaceRow::GLOBAL_COUNT));
    }

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(theme::selected_row_style())
        .column_spacing(1)
        .style(Style::default().bg(theme::BASE).fg(theme::TEXT));

    frame.render_stateful_widget(table, area, &mut table_state);
}

fn row_marker(selected: bool) -> Span<'static> {
    if selected {
        Span::styled(
            " ▸ ",
            Style::default()
                .fg(theme::BLUE)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::raw("   ")
    }
}

fn row_label(name: &'static str, selected: bool) -> Span<'static> {
    let style = if selected {
        Style::default()
            .fg(theme::TEXT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SUBTEXT0)
    };
    Span::styled(format!("{name:<19}"), style)
}

fn arrow_style(selected: bool) -> Style {
    if selected {
        Style::default()
            .fg(theme::BLUE)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SURFACE1)
    }
}

fn layout_color(layout: LayoutKind) -> Color {
    match layout {
        LayoutKind::MasterStack => theme::BLUE,
        LayoutKind::Dwindle => theme::MAUVE,
        LayoutKind::Scrolling => theme::TEAL,
    }
}
