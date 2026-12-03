//! Interactive Appearance Tab rendering all [`wm_ipc::AppearanceConfig`] controls,
//! live color swatch previews, inline `#RRGGBBAA` hex editor, and miniature desktop preview.

use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

use crate::app::{
    normalize_and_validate_hex_color, App, AppearanceField, EditState, EditTarget,
};
use crate::ui::{hex_to_color, render_meter, theme};

/// Renders the Appearance Tab inside `area`.
pub fn render(frame: &mut Frame, area: Rect, app: &App) {
    if area.width >= 86 {
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(64), Constraint::Percentage(36)])
            .split(area);
        render_settings_list(frame, panes[0], app);
        render_inspector_and_preview(frame, panes[1], app);
    } else {
        render_settings_list(frame, area, app);
    }
}

fn render_settings_list(frame: &mut Frame, area: Rect, app: &App) {
    let block = theme::panel_block("Appearance Settings (Live Hot-Reload)", true);

    let items: Vec<ListItem<'static>> = AppearanceField::ALL
        .iter()
        .enumerate()
        .map(|(idx, &field)| {
            let selected = idx == app.appearance_selected;
            let active_edit = app
                .editing
                .as_ref()
                .filter(|e| e.target == EditTarget::AppearanceColor(field));
            build_field_row(field, app, selected, active_edit)
        })
        .collect();

    let mut list_state = ListState::default();
    list_state.select(Some(app.appearance_selected));

    let list = List::new(items)
        .block(block)
        .style(Style::default().bg(theme::BASE).fg(theme::TEXT))
        .highlight_style(theme::selected_row_style());

    frame.render_stateful_widget(list, area, &mut list_state);
}

fn build_field_row(
    field: AppearanceField,
    app: &App,
    selected: bool,
    active_edit: Option<&EditState>,
) -> ListItem<'static> {
    let a = &app.config.appearance;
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
    let label = Span::styled(format!("{:<22}", field.label()), label_style);

    let mut spans = vec![marker, label];

    match field {
        AppearanceField::BorderWidth => {
            spans.extend(numeric_spans(
                format!("{:>2} px", a.border_width),
                a.border_width as f32 / 24.0,
                selected,
                theme::BLUE,
            ));
        }
        AppearanceField::ActiveBorderColor => {
            spans.extend(color_spans(&a.active_border_color, selected, active_edit));
        }
        AppearanceField::InactiveBorderColor => {
            spans.extend(color_spans(&a.inactive_border_color, selected, active_edit));
        }
        AppearanceField::BackgroundColor => {
            spans.extend(color_spans(&a.background_color, selected, active_edit));
        }
        AppearanceField::InnerGap => {
            spans.extend(numeric_spans(
                format!("{:>2} px", a.inner_gap),
                a.inner_gap as f32 / 64.0,
                selected,
                theme::TEAL,
            ));
        }
        AppearanceField::OuterGap => {
            spans.extend(numeric_spans(
                format!("{:>2} px", a.outer_gap),
                a.outer_gap as f32 / 64.0,
                selected,
                theme::TEAL,
            ));
        }
        AppearanceField::ActiveOpacity => {
            spans.extend(numeric_spans(
                format!("{:>3.0}%", a.active_opacity * 100.0),
                (a.active_opacity - 0.1) / 0.9,
                selected,
                theme::MAUVE,
            ));
        }
        AppearanceField::InactiveOpacity => {
            spans.extend(numeric_spans(
                format!("{:>3.0}%", a.inactive_opacity * 100.0),
                (a.inactive_opacity - 0.1) / 0.9,
                selected,
                theme::LAVENDER,
            ));
        }
        AppearanceField::AnimationsEnabled => {
            let (badge, bg, fg) = if a.animations_enabled {
                (" ● ENABLED  ", theme::GREEN, theme::CRUST)
            } else {
                (" ○ DISABLED ", theme::SURFACE1, theme::SUBTEXT0)
            };
            spans.push(Span::styled(
                badge,
                Style::default().bg(bg).fg(fg).add_modifier(Modifier::BOLD),
            ));
            if selected {
                spans.push(Span::styled(
                    "  [Space/Enter]",
                    Style::default().fg(theme::OVERLAY0),
                ));
            }
        }
        AppearanceField::AnimationDurationMs => {
            let bar_color = if a.animations_enabled {
                theme::PEACH
            } else {
                theme::OVERLAY0
            };
            spans.extend(numeric_spans(
                format!("{:>4} ms", a.animation_duration_ms),
                a.animation_duration_ms as f32 / 2000.0,
                selected,
                bar_color,
            ));
        }
    }

    let row_style = if selected {
        theme::selected_row_style()
    } else {
        theme::normal_row_style()
    };

    ListItem::new(Line::from(spans)).style(row_style)
}

fn numeric_spans(value: String, ratio: f32, selected: bool, accent: Color) -> Vec<Span<'static>> {
    let arrow_style = if selected {
        Style::default().fg(theme::BLUE).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme::SURFACE1)
    };
    let val_style = Style::default()
        .fg(theme::TEXT)
        .add_modifier(Modifier::BOLD);

    vec![
        Span::styled("◀ ", arrow_style),
        Span::styled(format!("{value:<8}"), val_style),
        Span::styled(" ▶  ", arrow_style),
        Span::styled(render_meter(ratio, 12), Style::default().fg(accent)),
    ]
}

fn color_spans(
    current_hex: &str,
    selected: bool,
    active_edit: Option<&EditState>,
) -> Vec<Span<'static>> {
    if let Some(edit) = active_edit {
        let preview_color = match normalize_and_validate_hex_color(&edit.buffer) {
            Ok(valid) => hex_to_color(&valid),
            Err(_) => hex_to_color(current_hex),
        };

        let chars: Vec<char> = edit.buffer.chars().collect();
        let cursor = edit.cursor.min(chars.len());
        let before: String = chars[..cursor].iter().collect();
        let cursor_char = chars.get(cursor).copied().unwrap_or(' ');
        let after: String = if cursor < chars.len() {
            chars[cursor + 1..].iter().collect()
        } else {
            String::new()
        };

        let input_border_color = if edit.error.is_some() {
            theme::RED
        } else {
            theme::YELLOW
        };

        let mut spans = vec![
            Span::styled(" ███ ", Style::default().bg(preview_color).fg(preview_color)),
            Span::raw(" "),
            Span::styled(
                "[ ",
                Style::default()
                    .fg(input_border_color)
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
                    .fg(input_border_color)
                    .add_modifier(Modifier::BOLD),
            ),
        ];

        if edit.error.is_some() {
            spans.push(Span::styled(" ✖ invalid", Style::default().fg(theme::RED)));
        } else {
            spans.push(Span::styled(
                " ↵ apply",
                Style::default().fg(theme::GREEN),
            ));
        }

        spans
    } else {
        let swatch = hex_to_color(current_hex);
        let mut spans = vec![
            Span::styled(" ███ ", Style::default().bg(swatch).fg(swatch)),
            Span::raw("  "),
            Span::styled(
                format!("{current_hex:<10}"),
                Style::default()
                    .fg(theme::TEXT)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if selected {
            spans.push(Span::styled(
                " [Enter: edit]",
                Style::default().fg(theme::BLUE),
            ));
        }
        spans
    }
}

fn render_inspector_and_preview(frame: &mut Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
        .split(area);

    render_desktop_preview(frame, chunks[0], app);
    render_field_inspector(frame, chunks[1], app);
}

fn render_desktop_preview(frame: &mut Frame, area: Rect, app: &App) {
    let a = &app.config.appearance;
    let bg_color = hex_to_color(&a.background_color);
    let active_border = hex_to_color(&a.active_border_color);
    let inactive_border = hex_to_color(&a.inactive_border_color);

    let outer = theme::panel_block("Live Theme Preview", false);
    let inner = outer.inner(area);
    frame.render_widget(outer, area);

    if inner.width < 12 || inner.height < 6 {
        return;
    }

    // Paint compositor background preview
    let bg_block = Block::default().style(Style::default().bg(bg_color));
    frame.render_widget(bg_block, inner);

    // Simulate outer gap inset gently within available terminal cells
    let pad_x = if a.outer_gap >= 16 { 2 } else if a.outer_gap > 0 { 1 } else { 0 };
    let pad_y = if a.outer_gap > 0 && inner.height >= 8 { 1 } else { 0 };
    let workspace_area = Rect::new(
        inner.x.saturating_add(pad_x),
        inner.y.saturating_add(pad_y),
        inner.width.saturating_sub(pad_x * 2),
        inner.height.saturating_sub(pad_y * 2),
    );

    if workspace_area.width < 10 || workspace_area.height < 4 {
        return;
    }

    let gap_cols = if a.inner_gap > 0 && workspace_area.width >= 16 {
        1
    } else {
        0
    };
    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(55),
            Constraint::Length(gap_cols),
            Constraint::Min(4),
        ])
        .split(workspace_area);

    let border_type = if a.border_width >= 4 {
        BorderType::Thick
    } else if a.border_width == 0 {
        BorderType::Plain
    } else {
        BorderType::Rounded
    };
    let borders = if a.border_width == 0 {
        Borders::NONE
    } else {
        Borders::ALL
    };

    let active_win = Paragraph::new(vec![
        Line::from(Span::styled(
            "Active",
            Style::default()
                .fg(theme::TEXT)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            format!("α {:.0}%", a.active_opacity * 100.0),
            Style::default().fg(theme::SUBTEXT0),
        )),
        Line::from(Span::styled(
            format!("{}px", a.border_width),
            Style::default().fg(active_border),
        )),
    ])
    .alignment(Alignment::Center)
    .block(
        Block::default()
            .borders(borders)
            .border_type(border_type)
            .border_style(Style::default().fg(active_border))
            .style(Style::default().bg(theme::MANTLE)),
    );

    let inactive_win = Paragraph::new(vec![
        Line::from(Span::styled(
            "Stack",
            Style::default().fg(theme::SUBTEXT0),
        )),
        Line::from(Span::styled(
            format!("α {:.0}%", a.inactive_opacity * 100.0),
            Style::default().fg(theme::OVERLAY0),
        )),
    ])
    .alignment(Alignment::Center)
    .block(
        Block::default()
            .borders(borders)
            .border_type(border_type)
            .border_style(Style::default().fg(inactive_border))
            .style(Style::default().bg(theme::CRUST)),
    );

    frame.render_widget(active_win, panes[0]);
    frame.render_widget(inactive_win, panes[2]);
}

fn render_field_inspector(frame: &mut Frame, area: Rect, app: &App) {
    let field = AppearanceField::from_index(app.appearance_selected);
    let block = theme::panel_block("Selected Option", false);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines = vec![
        Line::from(Span::styled(
            field.label(),
            Style::default()
                .fg(theme::LAVENDER)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            field.toml_key(),
            Style::default().fg(theme::OVERLAY0),
        )),
        Line::from(""),
        Line::from(Span::styled(
            field.description(),
            Style::default().fg(theme::TEXT),
        )),
        Line::from(""),
        Line::from(vec![
            Span::styled("Controls: ", Style::default().fg(theme::SUBTEXT0)),
            Span::styled(field.control_hint(), Style::default().fg(theme::BLUE)),
        ]),
    ];

    if let Some(edit) = &app.editing {
        if let Some(err) = &edit.error {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("Validation: {err}"),
                Style::default()
                    .fg(theme::RED)
                    .add_modifier(Modifier::BOLD),
            )));
        }
    }

    frame.render_widget(
        Paragraph::new(lines)
            .style(Style::default().bg(theme::BASE))
            .wrap(Wrap { trim: true }),
        inner,
    );
}
