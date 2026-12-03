//! Interactive Input & Per-Device Xcursor Settings + Keybinds Viewer/Editor Tab.

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, List, ListItem, ListState, Paragraph, Row, Table, TableState,
};
use ratatui::Frame;
use wm_ipc::CursorSource;

use crate::app::{
    format_key_action, format_modifiers, App, EditState, EditTarget, InputField, InputPane,
};
use crate::ui::{render_inline_editor_spans, render_meter, theme};

/// Renders the Input & Cursors + Keybinds Tab inside `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),  // Active cursor source banner
            Constraint::Length(11), // 9 InputConfig settings + borders
            Constraint::Min(6),     // Keybinds table
        ])
        .split(area);

    render_cursor_source_banner(frame, sections[0], app);
    render_input_settings(frame, sections[1], app);
    render_keybinds_table(frame, sections[2], app);
}

fn render_cursor_source_banner(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(theme::SURFACE1))
        .style(Style::default().bg(theme::MANTLE).fg(theme::TEXT));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(30), Constraint::Length(26)])
        .split(inner);

    let input = &app.config.input;
    let left_line = match app.snapshot.as_ref().map(|s| s.active_cursor_source) {
        Some(CursorSource::Pointer) => Line::from(vec![
            Span::raw(" "),
            Span::styled(
                " ● ACTIVE SOURCE: POINTER ",
                Style::default()
                    .bg(theme::BLUE)
                    .fg(theme::CRUST)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {} ({} px)", input.cursor_theme, input.cursor_size),
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "   │  Tablet: {} ({} px)",
                    input.tablet_cursor_theme, input.tablet_cursor_size
                ),
                Style::default().fg(theme::SUBTEXT0),
            ),
        ]),
        Some(CursorSource::Tablet) => Line::from(vec![
            Span::raw(" "),
            Span::styled(
                " ● ACTIVE SOURCE: TABLET STYLUS ",
                Style::default()
                    .bg(theme::MAUVE)
                    .fg(theme::CRUST)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "  {} ({} px)",
                    input.tablet_cursor_theme, input.tablet_cursor_size
                ),
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("   │  Pointer: {} ({} px)", input.cursor_theme, input.cursor_size),
                Style::default().fg(theme::SUBTEXT0),
            ),
        ]),
        None => Line::from(vec![
            Span::raw(" "),
            Span::styled(
                " ○ CURSOR SOURCE: OFFLINE ",
                Style::default()
                    .bg(theme::SURFACE1)
                    .fg(theme::YELLOW)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(
                    "  Pointer: {} ({}px) · Tablet: {} ({}px)",
                    input.cursor_theme,
                    input.cursor_size,
                    input.tablet_cursor_theme,
                    input.tablet_cursor_size
                ),
                Style::default().fg(theme::SUBTEXT0),
            ),
        ]),
    };

    frame.render_widget(Paragraph::new(left_line), cols[0]);

    let themes_badge = Line::from(vec![
        Span::styled(
            format!("{} Xcursor themes ", app.cursor_themes.len()),
            Style::default().fg(theme::TEAL),
        ),
        Span::raw(" "),
    ]);
    frame.render_widget(
        Paragraph::new(themes_badge).alignment(Alignment::Right),
        cols[1],
    );
}

fn render_input_settings(frame: &mut Frame, area: Rect, app: &App) {
    let focused = app.input_pane == InputPane::Settings;
    let block = theme::panel_block(
        "Input & Per-Device Xcursor Settings (Live PatchInputConfig · f: Keybinds)",
        focused,
    );

    let items: Vec<ListItem<'static>> = InputField::ALL
        .iter()
        .enumerate()
        .map(|(idx, &field)| {
            let selected = focused && idx == app.input_selected;
            let active_edit = app
                .editing
                .as_ref()
                .filter(|e| e.target == EditTarget::InputText(field));
            build_input_row(field, app, selected, active_edit)
        })
        .collect();

    let mut list_state = ListState::default();
    if focused {
        list_state.select(Some(app.input_selected));
    }

    let list = List::new(items)
        .block(block)
        .style(Style::default().bg(theme::BASE).fg(theme::TEXT))
        .highlight_style(theme::selected_row_style());

    frame.render_stateful_widget(list, area, &mut list_state);
}

fn build_input_row(
    field: InputField,
    app: &App,
    selected: bool,
    active_edit: Option<&EditState>,
) -> ListItem<'static> {
    let inp = &app.config.input;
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
        Span::styled(format!("{:<22}", field.label()), label_style),
    ];

    if let Some(edit) = active_edit {
        spans.extend(render_inline_editor_spans(edit));
    } else {
        match field {
            InputField::CursorTheme => {
                spans.extend(theme_picker_spans(
                    &inp.cursor_theme,
                    &app.cursor_themes,
                    theme::BLUE,
                    selected,
                ));
            }
            InputField::CursorSize => {
                spans.extend(slider_spans(
                    format!("{:>2} px", inp.cursor_size),
                    (inp.cursor_size.saturating_sub(8)) as f32 / 88.0,
                    theme::BLUE,
                    selected,
                ));
            }
            InputField::TabletCursorTheme => {
                spans.extend(theme_picker_spans(
                    &inp.tablet_cursor_theme,
                    &app.cursor_themes,
                    theme::MAUVE,
                    selected,
                ));
            }
            InputField::TabletCursorSize => {
                spans.extend(slider_spans(
                    format!("{:>2} px", inp.tablet_cursor_size),
                    (inp.tablet_cursor_size.saturating_sub(8)) as f32 / 88.0,
                    theme::MAUVE,
                    selected,
                ));
            }
            InputField::XkbLayout => {
                spans.extend(text_value_spans(&inp.xkb_layout, "(none)", selected));
            }
            InputField::XkbVariant => {
                spans.extend(text_value_spans(&inp.xkb_variant, "(none)", selected));
            }
            InputField::XkbOptions => {
                spans.extend(text_value_spans(&inp.xkb_options, "(none)", selected));
            }
            InputField::RepeatRate => {
                spans.extend(slider_spans(
                    format!("{:>3} Hz", inp.repeat_rate),
                    (inp.repeat_rate - 1) as f32 / 119.0,
                    theme::TEAL,
                    selected,
                ));
            }
            InputField::RepeatDelay => {
                spans.extend(slider_spans(
                    format!("{:>4} ms", inp.repeat_delay),
                    (inp.repeat_delay - 100) as f32 / 1400.0,
                    theme::PEACH,
                    selected,
                ));
            }
        }
    }

    ListItem::new(Line::from(spans)).style(if selected {
        theme::selected_row_style()
    } else {
        theme::normal_row_style()
    })
}

fn theme_picker_spans(
    current: &str,
    themes: &[String],
    accent: Color,
    selected: bool,
) -> Vec<Span<'static>> {
    let arrow = if selected {
        Style::default().fg(theme::BLUE).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SURFACE1)
    };
    let pos_hint = themes
        .iter()
        .position(|t| t == current)
        .map(|i| format!(" ({}/{})", i + 1, themes.len()))
        .unwrap_or_default();

    let mut spans = vec![
        Span::styled("◀ ", arrow),
        Span::styled(
            format!("{current:<20}"),
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ▶", arrow),
        Span::styled(pos_hint, Style::default().fg(theme::OVERLAY0)),
    ];
    if selected {
        spans.push(Span::styled(
            "  [Enter: custom]",
            Style::default().fg(theme::BLUE),
        ));
    }
    spans
}

fn slider_spans(value: String, ratio: f32, accent: Color, selected: bool) -> Vec<Span<'static>> {
    let arrow = if selected {
        Style::default().fg(theme::BLUE).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SURFACE1)
    };
    vec![
        Span::styled("◀ ", arrow),
        Span::styled(
            format!("{value:<8}"),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ▶  ", arrow),
        Span::styled(render_meter(ratio, 12), Style::default().fg(accent)),
    ]
}

fn text_value_spans(val: &str, empty_label: &'static str, selected: bool) -> Vec<Span<'static>> {
    let mut spans = if val.is_empty() {
        vec![Span::styled(
            empty_label.to_string(),
            Style::default().fg(theme::OVERLAY0),
        )]
    } else {
        vec![Span::styled(
            val.to_string(),
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        )]
    };
    if selected {
        spans.push(Span::styled(
            "  [Enter: edit]",
            Style::default().fg(theme::BLUE),
        ));
    }
    spans
}

fn render_keybinds_table(frame: &mut Frame, area: Rect, app: &App) {
    let focused = app.input_pane == InputPane::Keybinds;
    let title = format!(
        "Keybinds ({}) — f: focus · a: add · d: del · m: mods · e: key · u: submap · x: spawn · Enter: action",
        app.config.keybinds.len()
    );
    let block = theme::panel_block(&title, focused);

    if app.config.keybinds.is_empty() {
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new(Span::styled(
                "  No keybinds configured. Press 'f' to focus this pane, then 'a' to add one.",
                Style::default().fg(theme::OVERLAY0),
            ))
            .style(Style::default().bg(theme::BASE)),
            inner,
        );
        return;
    }

    let header = Row::new(vec![
        Cell::from(" "),
        Cell::from("Submap"),
        Cell::from("Modifiers"),
        Cell::from("Key"),
        Cell::from("Action"),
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
        .keybinds
        .iter()
        .enumerate()
        .map(|(idx, kb)| {
            let selected = focused && idx == app.keybind_selected;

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

            let submap_cell = match app.editing.as_ref() {
                Some(edit) if edit.target == EditTarget::KeybindSubmap(idx) => {
                    Cell::from(Line::from(render_inline_editor_spans(edit)))
                }
                _ => {
                    if kb.submap.is_empty() {
                        Cell::from(Span::styled(
                            "[default]",
                            Style::default().fg(theme::OVERLAY0),
                        ))
                    } else {
                        Cell::from(Span::styled(
                            format!("[{}]", kb.submap),
                            Style::default()
                                .fg(theme::PEACH)
                                .add_modifier(Modifier::BOLD),
                        ))
                    }
                }
            };

            let mods_str = format_modifiers(&kb.modifiers);
            let mods_cell = Cell::from(Span::styled(
                mods_str,
                Style::default().fg(if kb.modifiers.is_empty() {
                    theme::OVERLAY0
                } else {
                    theme::MAUVE
                }),
            ));

            let key_cell = match app.editing.as_ref() {
                Some(edit) if edit.target == EditTarget::KeybindKey(idx) => {
                    Cell::from(Line::from(render_inline_editor_spans(edit)))
                }
                _ => Cell::from(Span::styled(
                    kb.key.clone(),
                    Style::default()
                        .fg(theme::BLUE)
                        .add_modifier(Modifier::BOLD),
                )),
            };

            let action_cell = match app.editing.as_ref() {
                Some(edit) if edit.target == EditTarget::KeybindSpawnCmd(idx) => {
                    let mut spans = vec![Span::styled("Spawn: ", Style::default().fg(theme::TEAL))];
                    spans.extend(render_inline_editor_spans(edit));
                    Cell::from(Line::from(spans))
                }
                _ => Cell::from(Span::styled(
                    format_key_action(&kb.action),
                    Style::default().fg(theme::TEXT),
                )),
            };

            Row::new(vec![marker_cell, submap_cell, mods_cell, key_cell, action_cell]).style(
                if selected {
                    theme::selected_row_style()
                } else {
                    theme::normal_row_style()
                },
            )
        })
        .collect();

    let widths = [
        Constraint::Length(2),  // Marker
        Constraint::Length(14), // Submap
        Constraint::Length(15), // Modifiers
        Constraint::Length(14), // Key
        Constraint::Min(24),    // Action
    ];

    let mut table_state = TableState::default();
    if focused {
        table_state.select(Some(app.keybind_selected));
    }

    let table = Table::new(rows, widths)
        .header(header)
        .block(block)
        .row_highlight_style(theme::selected_row_style())
        .column_spacing(1)
        .style(Style::default().bg(theme::BASE).fg(theme::TEXT));

    frame.render_stateful_widget(table, area, &mut table_state);
}
