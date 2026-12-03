//! Interactive Window Rules CRUD Tab (`List` + `Detail` inspector) dispatching
//! `IpcRequest::SetWindowRules` live on every add, toggle, edit, or delete.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Cell, List, ListItem, ListState, Paragraph, Row, Table, TableState, Wrap,
};
use ratatui::Frame;
use wm_ipc::{MatchMode, WindowRule};

use crate::app::{format_opt_bool, App, EditState, EditTarget, RuleField, RulesPane};
use crate::ui::{render_inline_editor_spans, render_meter, theme};

/// Renders the Window Rules Tab inside `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    if area.width >= 90 {
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(54), Constraint::Percentage(46)])
            .split(area);
        render_rules_list(frame, panes[0], app);
        render_rule_detail(frame, panes[1], app);
    } else {
        let panes = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
            .split(area);
        render_rules_list(frame, panes[0], app);
        render_rule_detail(frame, panes[1], app);
    }
}

fn render_rules_list(frame: &mut Frame, area: Rect, app: &App) {
    let focused = app.rules_pane == RulesPane::List;
    let title = format!(
        "Window Rules ({}) — a: add · Space: toggle · d: del · Enter: edit",
        app.config.rules.len()
    );
    let block = theme::panel_block(&title, focused);

    if app.config.rules.is_empty() {
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let empty = vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No window rules configured.",
                Style::default()
                    .fg(theme::SUBTEXT0)
                    .add_modifier(Modifier::BOLD),
            )),
            Line::from(Span::styled(
                "  Press 'a' to create a new rule.",
                Style::default().fg(theme::BLUE),
            )),
        ];
        frame.render_widget(
            Paragraph::new(empty).style(Style::default().bg(theme::BASE)),
            inner,
        );
        return;
    }

    let header = Row::new(vec![
        Cell::from(" "),
        Cell::from("On"),
        Cell::from("ID"),
        Cell::from("Mode"),
        Cell::from("Match"),
        Cell::from("Effects"),
    ])
    .style(
        Style::default()
            .fg(theme::LAVENDER)
            .bg(theme::MANTLE)
            .add_modifier(Modifier::BOLD),
    )
    .height(1);

    let rows: Vec<Row<'static>> = app
        .config
        .rules
        .iter()
        .enumerate()
        .map(|(idx, rule)| {
            let selected = idx == app.rule_selected;
            let marker = if selected {
                Cell::from(Span::styled(
                    if focused { "▸" } else { "·" },
                    Style::default()
                        .fg(if focused { theme::BLUE } else { theme::OVERLAY0 })
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Cell::from(" ")
            };

            let checkbox = if rule.enabled {
                Cell::from(Span::styled(
                    "[x]",
                    Style::default()
                        .fg(theme::GREEN)
                        .add_modifier(Modifier::BOLD),
                ))
            } else {
                Cell::from(Span::styled("[ ]", Style::default().fg(theme::OVERLAY0)))
            };

            let id_cell = Cell::from(Span::styled(
                rule.id.clone(),
                Style::default()
                    .fg(if rule.enabled {
                        theme::BLUE
                    } else {
                        theme::OVERLAY0
                    })
                    .add_modifier(Modifier::BOLD),
            ));

            let (mode_str, mode_color) = match rule.match_mode {
                MatchMode::Glob => ("Glob", theme::TEAL),
                MatchMode::Regex => ("Regex", theme::MAUVE),
            };
            let mode_cell = Cell::from(Span::styled(mode_str, Style::default().fg(mode_color)));

            let match_cell = Cell::from(Span::styled(
                summarize_patterns(rule),
                Style::default().fg(theme::TEXT),
            ));

            let effects_cell = Cell::from(Span::styled(
                summarize_effects(rule),
                Style::default().fg(theme::SUBTEXT0),
            ));

            Row::new(vec![
                marker,
                checkbox,
                id_cell,
                mode_cell,
                match_cell,
                effects_cell,
            ])
            .style(if selected && focused {
                theme::selected_row_style()
            } else if selected {
                Style::default().bg(theme::MANTLE).fg(theme::TEXT)
            } else {
                theme::normal_row_style()
            })
        })
        .collect();

    let widths = [
        Constraint::Length(2),  // Marker
        Constraint::Length(4),  // [x]/[ ]
        Constraint::Length(14), // ID
        Constraint::Length(6),  // Mode
        Constraint::Min(14),    // Match patterns
        Constraint::Min(16),    // Compact effects
    ];

    let mut table_state = TableState::default();
    table_state.select(Some(app.rule_selected.min(app.config.rules.len() - 1)));

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(if focused {
            theme::selected_row_style()
        } else {
            Style::default().bg(theme::MANTLE).fg(theme::TEXT)
        })
        .column_spacing(1)
        .style(Style::default().bg(theme::BASE).fg(theme::TEXT));

    frame.render_stateful_widget(table, area, &mut table_state);
}

fn render_rule_detail(frame: &mut Frame, area: Rect, app: &App) {
    let focused = app.rules_pane == RulesPane::Detail;
    let Some(rule) = app.config.rules.get(app.rule_selected) else {
        let block = theme::panel_block("Rule Inspector", false);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new(" Select or add ('a') a window rule to inspect and edit its fields.")
                .style(Style::default().bg(theme::BASE).fg(theme::OVERLAY0))
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    };

    let title = format!("Rule Inspector: {} (f / Esc: list)", rule.id);
    let block = theme::panel_block(&title, focused);

    let rule_idx = app.rule_selected;
    let items: Vec<ListItem<'static>> = RuleField::ALL
        .iter()
        .enumerate()
        .map(|(field_idx, &field)| {
            let selected = focused && field_idx == app.rule_field_selected;
            let active_edit = app.editing.as_ref().filter(|e| {
                matches!(
                    (&e.target, field),
                    (EditTarget::RuleId(i), RuleField::Id)
                        | (EditTarget::RuleAppId(i), RuleField::AppIdPattern)
                        | (EditTarget::RuleTitle(i), RuleField::TitlePattern)
                        | (EditTarget::RuleInitialSize(i), RuleField::InitialSize)
                        if *i == rule_idx
                )
            });
            build_rule_field_row(field, rule, selected, active_edit)
        })
        .collect();

    let mut list_state = ListState::default();
    if focused {
        list_state.select(Some(app.rule_field_selected));
    }

    let list = List::new(items)
        .block(block)
        .style(Style::default().bg(theme::BASE).fg(theme::TEXT))
        .highlight_style(theme::selected_row_style());

    frame.render_stateful_widget(list, area, &mut list_state);
}

fn build_rule_field_row(
    field: RuleField,
    rule: &WindowRule,
    selected: bool,
    active_edit: Option<&EditState>,
) -> ListItem<'static> {
    let marker = if selected {
        Span::styled(
            " ▸ ",
            Style::default()
                .fg(theme::BLUE)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::raw("   ")
    };

    let label_style = if selected {
        Style::default()
            .fg(theme::TEXT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SUBTEXT0)
    };

    let mut spans = vec![
        marker,
        Span::styled(format!("{:<16}", field.label()), label_style),
    ];

    if let Some(edit) = active_edit {
        spans.extend(render_inline_editor_spans(edit));
    } else {
        match field {
            RuleField::Id => {
                spans.push(Span::styled(
                    rule.id.clone(),
                    Style::default()
                        .fg(theme::BLUE)
                        .add_modifier(Modifier::BOLD),
                ));
                if selected {
                    spans.push(Span::styled("  [Enter]", Style::default().fg(theme::OVERLAY0)));
                }
            }
            RuleField::Enabled => {
                let (badge, bg, fg) = if rule.enabled {
                    (" ● ENABLED  ", theme::GREEN, theme::CRUST)
                } else {
                    (" ○ DISABLED ", theme::SURFACE1, theme::SUBTEXT0)
                };
                spans.push(Span::styled(
                    badge,
                    Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD),
                ));
            }
            RuleField::MatchMode => {
                let (glob_st, regex_st) = match rule.match_mode {
                    MatchMode::Glob => (
                        Style::default()
                            .bg(theme::TEAL)
                            .fg(theme::CRUST)
                            .add_modifier(Modifier::BOLD),
                        Style::default().bg(theme::SURFACE0).fg(theme::SUBTEXT0),
                    ),
                    MatchMode::Regex => (
                        Style::default().bg(theme::SURFACE0).fg(theme::SUBTEXT0),
                        Style::default()
                            .bg(theme::MAUVE)
                            .fg(theme::CRUST)
                            .add_modifier(Modifier::BOLD),
                    ),
                };
                spans.push(Span::styled(" Glob ", glob_st));
                spans.push(Span::raw(" "));
                spans.push(Span::styled(" Regex ", regex_st));
            }
            RuleField::AppIdPattern => {
                spans.extend(optional_text_spans(
                    rule.app_id_pattern.as_deref(),
                    "(any app_id)",
                    selected,
                ));
            }
            RuleField::TitlePattern => {
                spans.extend(optional_text_spans(
                    rule.title_pattern.as_deref(),
                    "(any title)",
                    selected,
                ));
            }
            RuleField::Floating => {
                let val = format_opt_bool(rule.floating, "float", "tile");
                let color = match rule.floating {
                    Some(true) => theme::PEACH,
                    Some(false) => theme::BLUE,
                    None => theme::OVERLAY0,
                };
                spans.extend(cycle_spans(val, color, selected));
            }
            RuleField::Workspace => {
                let (val, color) = match rule.workspace {
                    Some(ws) => (format!("WS {ws}"), theme::GREEN),
                    None => ("(auto)".to_string(), theme::OVERLAY0),
                };
                spans.extend(cycle_spans(&val, color, selected));
            }
            RuleField::Opacity => {
                let arrow = arrow_style(selected);
                match rule.opacity {
                    Some(v) => {
                        spans.push(Span::styled("◀ ", arrow));
                        spans.push(Span::styled(
                            format!("{:>3.0}% ", v * 100.0),
                            Style::default()
                                .fg(theme::MAUVE)
                                .add_modifier(Modifier::BOLD),
                        ));
                        spans.push(Span::styled("▶ ", arrow));
                        spans.push(Span::styled(
                            render_meter((v - 0.10) / 0.90, 8),
                            Style::default().fg(theme::MAUVE),
                        ));
                    }
                    None => {
                        spans.extend(cycle_spans("(inherit)", theme::OVERLAY0, selected));
                    }
                }
            }
            RuleField::InitialSize => {
                let formatted = rule.initial_size.map(|(w, h)| format!("{w}x{h}"));
                spans.extend(optional_text_spans(
                    formatted.as_deref(),
                    "(auto — WxH)",
                    selected,
                ));
            }
            RuleField::Scratchpad => {
                let val = format_opt_bool(rule.scratchpad, "yes", "no");
                let color = match rule.scratchpad {
                    Some(true) => theme::YELLOW,
                    Some(false) => theme::SUBTEXT0,
                    None => theme::OVERLAY0,
                };
                spans.extend(cycle_spans(val, color, selected));
            }
        }
    }

    ListItem::new(Line::from(spans)).style(if selected {
        theme::selected_row_style()
    } else {
        theme::normal_row_style()
    })
}

fn optional_text_spans(
    value: Option<&str>,
    placeholder: &'static str,
    selected: bool,
) -> Vec<Span<'static>> {
    let mut spans = match value {
        Some(v) => vec![Span::styled(
            v.to_string(),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        )],
        None => vec![Span::styled(
            placeholder.to_string(),
            Style::default().fg(theme::OVERLAY0),
        )],
    };
    if selected {
        spans.push(Span::styled(
            "  [Enter: edit · Bksp: clear]",
            Style::default().fg(theme::BLUE),
        ));
    }
    spans
}

fn cycle_spans(value: &str, color: Color, selected: bool) -> Vec<Span<'static>> {
    let arrow = arrow_style(selected);
    vec![
        Span::styled("◀ ", arrow),
        Span::styled(
            format!("{value:<10}"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ▶", arrow),
    ]
}

fn arrow_style(selected: bool) -> Style {
    if selected {
        Style::default().fg(theme::BLUE).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SURFACE1)
    }
}

fn summarize_patterns(rule: &WindowRule) -> String {
    match (&rule.app_id_pattern, &rule.title_pattern) {
        (Some(app), Some(title)) => format!("app:{app} · title:{title}"),
        (Some(app), None) => format!("app:{app}"),
        (None, Some(title)) => format!("title:{title}"),
        (None, None) => "(any)".to_string(),
    }
}

fn summarize_effects(rule: &WindowRule) -> String {
    let mut parts = Vec::new();
    if let Some(f) = rule.floating {
        parts.push(if f { "float".to_string() } else { "tile".to_string() });
    }
    if let Some(ws) = rule.workspace {
        parts.push(format!("ws:{ws}"));
    }
    if let Some(o) = rule.opacity {
        parts.push(format!("α:{o:.2}"));
    }
    if let Some((w, h)) = rule.initial_size {
        parts.push(format!("{w}x{h}"));
    }
    if let Some(sp) = rule.scratchpad {
        parts.push(if sp {
            "scratch".to_string()
        } else {
            "no-scratch".to_string()
        });
    }
    if parts.is_empty() {
        "(none)".to_string()
    } else {
        parts.join(" · ")
    }
}
