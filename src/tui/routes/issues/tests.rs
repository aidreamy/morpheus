use chrono::Utc;
use morpheus::github::{
    Repository,
    dashboard::{
        Dashboard, Evidence, Panel, PracticeCatalog, Row, SampleCoverage, SourceProblem,
        history::Month,
    },
};
use morpheus_tui::core::types::MouseModifiers;
use ratatui::{
    buffer::Buffer,
    style::{Color, Modifier, Style},
};

use super::*;

fn fixture() -> IssuesView {
    let today = Utc::now();
    IssuesView {
        loaded: Some(Loaded {
            repository_id: 42.try_into().unwrap(),
            snapshot: Dashboard {
                repository: Repository::from_slug("aidreamy/morpheus").unwrap(),
                since: today - chrono::Duration::days(29),
                updated: today,
                reviews: SampleCoverage {
                    checked: 2,
                    candidates: 3,
                    error: None,
                },
                histories: SampleCoverage {
                    checked: 3,
                    candidates: 3,
                    error: None,
                },
                observations: Vec::new(),
                inbox: None,
                practice_catalog: PracticeCatalog::from_toml(
                    r#"
                    [[practices]]
                    id = "fixture"
                    title = "Fixture"
                    phrases = ["fixture"]
                    guidance = "Verify the fixture."
                "#,
                )
                .unwrap(),
                panels: std::array::from_fn(|index| Panel {
                    title_count: "1 finding".into(),
                    series: if index == 3 {
                        vec![("Specified".into(), 1), ("Outcome".into(), 1)]
                    } else {
                        vec![("Parser".into(), 2), ("Sessions".into(), 1)]
                    },
                    rows: (0..8)
                        .map(|n| Row {
                            title: format!("Finding {n}"),
                            summary: "#7 · check result".into(),
                            impact: "A visible behavior needs validation.".into(),
                            evidence: vec![Evidence {
                                report: morpheus::github::ReportRef {
                                    kind: morpheus::github::ReportKind::Issue,
                                    id: 7.try_into().unwrap(),
                                    number: 7.try_into().unwrap(),
                                },
                                number: 7.try_into().unwrap(),
                                pull_request: false,
                                label: "Issue #7".into(),
                                text: "Expected messages to reappear.".into(),
                                url: "https://github.com/aidreamy/morpheus/issues/7".into(),
                            }],
                            action: RowAction::Draft {
                                label: "Draft test case",
                                text: "Verify session restore.".into(),
                            },
                        })
                        .collect(),
                }),
            },
            rule_root: None,
            history: Vec::new(),
            private: false,
            cached: false,
            history_problem: None,
        }),
        ..IssuesView::default()
    }
}

fn draw_buffer(
    view: &mut IssuesView,
    area: Rect,
    theme: &crate::theme::Theme,
    background: Color,
) -> Buffer {
    let mut buffer = Buffer::empty(area);
    buffer.set_style(area, Style::default().bg(background));
    view.render(
        &mut buffer,
        Rect::new(0, 1, area.width, area.height - 1),
        Rect::new(0, 0, area.width, 1),
        theme,
    );
    buffer
}

fn draw(view: &mut IssuesView, width: u16, height: u16) -> String {
    let theme = crate::theme::ThemeRegistry::new();
    let buffer = draw_buffer(
        view,
        Rect::new(0, 0, width, height),
        theme.default_theme(),
        Color::Reset,
    );
    buffer.content.iter().map(|cell| cell.symbol()).collect()
}

fn mouse_action(view: &mut IssuesView, action: Action, event: MouseEventType) -> Option<Action> {
    let (rect, _) = view
        .hits
        .iter()
        .find(|(_, hit)| *hit == action)
        .copied()
        .expect("visible button");
    view.mouse(
        &MouseEvent::new(
            event,
            MouseButton::Left,
            rect.x,
            rect.y,
            MouseModifiers::none(),
        ),
        |_| {},
    )
}

fn click(view: &mut IssuesView, action: Action) {
    assert_eq!(mouse_action(view, action, MouseEventType::Up), Some(action));
    view.activate(action);
}

fn current_thread_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
}

#[test]
fn issues_dashboard_renders_all_four_cards_at_wide_sizes_and_pages_on_narrow_sizes() {
    let mut view = fixture();
    let wide = draw(&mut view, 106, 31);
    for metric in morpheus::github::dashboard::Metric::ALL {
        assert!(wide.contains(metric.title()), "{metric:?}");
    }
    assert!(wide.contains("PR feedback     2/3"));
    assert!(wide.contains('━'));
    let narrow = draw(&mut view, 46, 19);
    assert!(narrow.contains("Recurring practices"));
    assert!(narrow.contains("Panels ›"));
    click(&mut view, Action::PanelWindow(1));
    let page = draw(&mut view, 46, 19);
    assert!(page.contains("Regressions to cover"));
    assert!(!page.contains("Recurring practices"));
}

#[test]
fn focus_and_ctrl_h_open_the_corresponding_card_help() {
    let mut view = fixture();
    draw(&mut view, 106, 31);
    let (card, _, _) = view.panel_rects[2];
    assert!(
        view.mouse(
            &MouseEvent::new(
                MouseEventType::Up,
                MouseButton::Left,
                card.x,
                card.y,
                MouseModifiers::none(),
            ),
            |_| {}
        )
        .is_none()
    );
    let shortcut = KeyEvent::new(KeyCode::Char('h'), KeyModifiers::CONTROL);
    assert_eq!(view.key(shortcut), Some(Action::ExplainMetric(2)));
    view.activate(Action::ExplainMetric(2));
    assert!(draw(&mut view, 106, 31).contains("Each bar is one week"));
    assert_eq!(view.key(shortcut), Some(Action::Back));
    assert!(view.close_overlay());
    draw(&mut view, 106, 31);
    assert_eq!(view.key(shortcut), Some(Action::ExplainMetric(2)));
    view.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(view.key(shortcut), Some(Action::ExplainMetric(2)));
}

#[test]
fn metric_help_pads_above_and_below_the_title_and_copies_dragged_text() {
    let mut view = fixture();
    view.activate(Action::ExplainMetric(0));
    let registry = crate::theme::ThemeRegistry::new();
    let viewport = Rect::new(0, 0, 106, 31);
    let theme = registry.default_theme();
    let buffer = draw_buffer(&mut view, viewport, theme, Color::Reset);
    let area = view.detail_box.area;
    let x = area.x + DetailBox::INSET;
    let title_y = area.y + 1;
    let surface = buffer[(x, title_y)].bg;
    for row in [area.y, title_y + 1] {
        assert!((area.left()..area.right()).all(|column| {
            let cell = &buffer[(column, row)];
            cell.symbol() == " " && cell.bg == surface
        }));
    }
    assert_eq!(buffer[(x, title_y)].symbol(), "R");
    let count_y = title_y + 2;
    assert_eq!(buffer[(x, count_y)].symbol(), "1");

    let mouse =
        |event, x, y| MouseEvent::new(event, MouseButton::Left, x, y, MouseModifiers::none());
    view.mouse(&mouse(MouseEventType::Down, x, title_y), |_| {
        panic!("click copied text")
    });
    view.mouse(&mouse(MouseEventType::Up, x, title_y), |_| {
        panic!("click copied text")
    });

    view.mouse(
        &mouse(MouseEventType::Down, x + 8, count_y),
        |_| unreachable!(),
    );
    view.mouse(&mouse(MouseEventType::Drag, x, title_y), |_| unreachable!());
    let buffer = draw_buffer(&mut view, viewport, theme, Color::Reset);
    assert!(buffer[(x, title_y)].modifier.contains(Modifier::REVERSED));
    assert!(!buffer[(x, area.y)].modifier.contains(Modifier::REVERSED));
    let mut copied = String::new();
    let action = view.mouse(&mouse(MouseEventType::Up, x, title_y), |text| {
        copied = text.into()
    });
    assert_eq!(action, None);
    assert_eq!(copied, "Recurring practices\n1 finding");
    let buffer = draw_buffer(&mut view, viewport, theme, Color::Reset);
    assert!(!buffer[(x, title_y)].modifier.contains(Modifier::REVERSED));
}

#[test]
fn outside_press_dismisses_an_overlay_and_consumes_the_release_after_redraw() {
    let mut view = fixture();
    draw(&mut view, 106, 31);
    let (refresh, _) = view
        .hits
        .iter()
        .find(|(_, action)| *action == Action::Refresh)
        .copied()
        .unwrap();
    view.activate(Action::ExplainMetric(0));
    draw(&mut view, 106, 31);
    let overlay = view.detail_box.area;
    let mouse = |event, button, x, y| MouseEvent::new(event, button, x, y, MouseModifiers::none());

    assert!(
        view.mouse(
            &mouse(
                MouseEventType::Down,
                MouseButton::Left,
                overlay.x,
                overlay.y
            ),
            |_| {}
        )
        .is_none()
    );
    assert!(
        view.mouse(
            &mouse(MouseEventType::Up, MouseButton::Left, refresh.x, refresh.y),
            |_| {}
        )
        .is_none()
    );
    assert!(view.overlay.is_some());
    assert!(
        view.mouse(
            &mouse(
                MouseEventType::Down,
                MouseButton::Right,
                refresh.x,
                refresh.y
            ),
            |_| {}
        )
        .is_none()
    );
    assert!(view.overlay.is_some());

    assert!(
        view.mouse(
            &mouse(
                MouseEventType::Down,
                MouseButton::Left,
                refresh.x,
                refresh.y
            ),
            |_| {}
        )
        .is_none()
    );
    assert!(view.overlay.is_none());
    assert!(view.captures_mouse());
    draw(&mut view, 106, 31);
    assert_eq!(
        mouse_action(&mut view, Action::Refresh, MouseEventType::Up),
        None
    );
    assert!(!view.captures_mouse());
    assert_eq!(
        mouse_action(&mut view, Action::Refresh, MouseEventType::Down),
        None
    );
    assert_eq!(
        mouse_action(&mut view, Action::Refresh, MouseEventType::Up),
        Some(Action::Refresh)
    );
}

#[test]
fn outside_press_closes_nested_details_in_one_click() {
    let mut view = fixture();
    view.activate(Action::Detail(0, 0));
    view.activate(Action::Evidence(0));
    draw(&mut view, 106, 31);
    assert!(
        view.mouse(
            &MouseEvent::new(
                MouseEventType::Down,
                MouseButton::Left,
                0,
                30,
                MouseModifiers::none(),
            ),
            |_| {}
        )
        .is_none()
    );
    assert!(view.overlay.is_none());
}

#[test]
#[cfg(debug_assertions)]
fn inbox_opens_reports_and_keeps_cancelled_edits_out_of_the_saved_draft() {
    let mut view = fixture();
    view.enable_mock().unwrap();
    let (snapshot, _) = morpheus::github::dashboard::mock::sample();
    view.loaded = fixture().loaded;
    view.loaded.as_mut().unwrap().snapshot = snapshot;

    let dashboard = draw(&mut view, 86, 30);
    assert!(dashboard.contains("Open reports"));
    assert!(dashboard.contains("PR reports. Checked"));
    assert!(dashboard.contains("demo-maintainer Issue"));
    assert_eq!(
        mouse_action(&mut view, Action::ExportIssues, MouseEventType::Down),
        None
    );
    assert_eq!(
        mouse_action(&mut view, Action::ExportIssues, MouseEventType::Up),
        Some(Action::ExportIssues)
    );
    click(&mut view, Action::ReportList);
    let report = view
        .loaded
        .as_ref()
        .unwrap()
        .snapshot
        .inbox
        .as_ref()
        .unwrap()
        .reports
        .iter()
        .position(|report| report.agent_prompt().is_some())
        .unwrap();
    let registry = crate::theme::ThemeRegistry::new();
    let inbox = draw_buffer(
        &mut view,
        Rect::new(0, 0, 120, 42),
        registry.default_theme(),
        Color::Reset,
    );
    let mut columns = None;
    for (row, action) in &view.hits {
        let Action::Report(index) = *action else {
            continue;
        };
        let entry = view.inbox_report(index).unwrap().inbox_entry();
        let rendered: String = (row.left()..row.right())
            .map(|x| inbox[(x, row.y)].symbol())
            .collect();
        assert!(rendered.starts_with(&entry.author));
        assert!(!rendered.contains(" · "));
        let source = rendered.find(&entry.source).unwrap();
        let after_source = source + entry.source.len();
        let first_word = entry.headline.split_whitespace().next().unwrap();
        let headline = after_source + rendered[after_source..].find(first_word).unwrap();
        assert_eq!(
            *columns.get_or_insert((source, headline)),
            (source, headline)
        );
    }
    assert!(columns.is_some());
    click(&mut view, Action::Report(report));
    let detail = draw(&mut view, 120, 42);
    assert!(detail.contains("CodeRabbit prompt"));
    assert!(detail.contains("Original report"));
    assert_eq!(
        mouse_action(&mut view, Action::ExportReport, MouseEventType::Down),
        None
    );
    assert_eq!(
        mouse_action(&mut view, Action::ExportReport, MouseEventType::Up),
        Some(Action::ExportReport)
    );
    click(&mut view, Action::EditReport);
    assert_eq!(PromptView::wrapped_lines("界界界界", 4), ["界界", "界界"]);
    view.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    view.paste_draft("First edit\r\nSecond line");
    view.key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL));
    assert_eq!(view.draft.as_deref(), Some("First edit\nSecond line"));
    let detail = draw(&mut view, 120, 42);
    assert!(detail.contains("Delegation draft") && detail.contains("Second line"));
    click(&mut view, Action::EditReport);
    view.paste_draft("Discard this");
    assert!(view.close_overlay());
    assert_eq!(view.draft.as_deref(), Some("First edit\nSecond line"));
}

#[test]
fn issues_dashboard_mouse_drills_down_into_evidence_and_drafts() {
    let mut view = fixture();
    draw(&mut view, 106, 31);
    click(&mut view, Action::Detail(0, 0));
    let detail = draw(&mut view, 106, 31);
    assert!(detail.contains("Sources"));
    assert!(detail.contains("Draft test case"));
    assert!(
        view.hits
            .iter()
            .all(|(_, action)| !matches!(action, Action::Detail(_, _)))
    );
    click(&mut view, Action::Evidence(0));
    let evidence = draw(&mut view, 106, 31);
    assert!(evidence.contains("Expected messages to reappear."));
    assert!(evidence.contains("Open GitHub"));
    assert!(view.close_overlay());
    draw(&mut view, 106, 31);
    click(&mut view, Action::Prepare);
    assert!(draw(&mut view, 106, 31).contains("Verify session restore."));
    assert!(
        view.hits
            .iter()
            .any(|(_, action)| *action == Action::CopyDraft)
    );
}

#[test]
fn report_handoff_needs_a_live_matching_checkout_and_an_intentional_click() {
    let mut view = fixture();
    view.activate(Action::Detail(0, 0));
    view.activate(Action::Evidence(0));
    assert!(!draw(&mut view, 106, 31).contains("Send to agent"));

    view.loaded.as_mut().unwrap().rule_root = Some("/tmp/checkout".into());
    assert!(draw(&mut view, 106, 31).contains("Send to agent"));
    assert_eq!(
        mouse_action(&mut view, Action::SendToAgent(0), MouseEventType::Up),
        None
    );
    mouse_action(&mut view, Action::SendToAgent(0), MouseEventType::Down);
    assert_eq!(
        mouse_action(&mut view, Action::SendToAgent(0), MouseEventType::Up),
        Some(Action::SendToAgent(0))
    );

    view.loaded.as_mut().unwrap().cached = true;
    assert!(!draw(&mut view, 106, 31).contains("Send to agent"));
    assert!(view.take_delegation(true).is_none());
}

#[test]
fn empty_metrics_fill_the_viewport_with_uniform_sections_and_visible_actions() {
    let mut view = fixture();
    let data = &mut view.loaded.as_mut().unwrap().snapshot;
    for panel in &mut data.panels {
        panel.rows.clear();
        for (_, count) in &mut panel.series {
            *count = 0;
        }
    }
    data.panels[0].series.clear();
    data.panels[1].series.clear();
    let area = Rect::new(0, 0, 120, 40);
    let background = Color::Rgb(9, 12, 16);
    let registry = crate::theme::ThemeRegistry::new();
    let theme = registry.default_theme();
    let buffer = draw_buffer(&mut view, area, theme, background);

    let rows: Vec<String> = buffer
        .content
        .chunks(120)
        .map(|row| row.iter().map(|cell| cell.symbol()).collect())
        .collect();
    assert!(!rows[0].contains("Issues"));
    assert!(rows[1].contains("Issues"));
    assert!(rows[0].contains("Refresh"));
    assert!(!rows[0].contains("GitHub"));
    assert!(!rows.iter().any(|row| row.contains("Settings")));
    assert!(
        !rows
            .iter()
            .any(|row| row.contains(['╭', '╮', '╰', '╯', '│', '─']))
    );
    let field_positions = ["Repository", "Period", "PR feedback", "Issue histories"].map(|field| {
        let row = rows.iter().find(|row| row.contains(field)).unwrap();
        let offset = row.find(field).unwrap();
        unicode_width::UnicodeWidthStr::width(&row[..offset])
    });
    assert_eq!(field_positions[0], field_positions[1]);
    assert_eq!(field_positions[2], field_positions[3]);
    assert_ne!(field_positions[0], field_positions[2]);
    assert_eq!(view.panel_rects.len(), 4);

    let panels: Vec<_> = view.panel_rects.iter().map(|(rect, _, _)| *rect).collect();
    assert_eq!(panels[0].y, panels[1].y);
    assert_eq!(panels[2].y, panels[3].y);
    assert_eq!(panels[2].y - panels[0].bottom(), 1);
    assert_eq!(panels[2].bottom(), 40);
    assert_eq!(panels[3].right(), 119);
    for y in 1..panels[0].y {
        for x in 0..area.width {
            assert_eq!(buffer[(x, y)].bg, background, "global row at {x},{y}");
        }
    }

    let card_background = super::palette::Palette::for_theme(theme)
        .cards(theme)
        .surface;
    for (panel, metric, _) in &view.panel_rects {
        let header = &buffer[(panel.x + 2, panel.y + 1)];
        assert_eq!(header.bg, card_background);
        for y in [panel.y, panel.bottom() - 1] {
            for x in panel.x..panel.right() {
                assert_eq!(buffer[(x, y)].bg, card_background);
                assert_eq!(buffer[(x, y)].symbol(), " ");
            }
        }
        for y in panel.y + 1..panel.bottom() {
            assert_eq!(buffer[(panel.x, y)].bg, card_background);
            assert_eq!(buffer[(panel.right() - 1, y)].bg, card_background);
        }
        let lines = (panel.y..panel.bottom())
            .map(|y| {
                (panel.x..panel.right())
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>();
        let content = lines.join("\n");
        let title = morpheus::github::dashboard::Metric::ALL[*metric].title();
        assert!(lines[1].trim_start().starts_with(title));
        let (chart_labels, indicator, action) = match metric {
            0 => (["Occurrences", "0"], '░', "Preview rule"),
            1 => (["Reports", "0"], '░', "Draft test"),
            2 => (["W1 0", "W5 0"], '▁', "Draft validation"),
            3 => (["Ready 0", "Both 0"], '░', "Draft question"),
            _ => unreachable!(),
        };
        assert!(chart_labels.iter().all(|label| content.contains(label)));
        assert!(content.contains(indicator));
        assert!(content.contains("Findings") && !content.contains(action));
        assert!(content.find(indicator).unwrap() < content.find("Findings").unwrap());
        assert!(lines[1].contains('!'));
        assert!(
            view.hits
                .iter()
                .any(|(area, action)| panel.contains((area.x, area.y).into())
                    && *action == Action::ExplainMetric(*metric))
        );
        assert!(
            !view
                .hits
                .iter()
                .any(|(_, action)| matches!(action, Action::PrepareRow(_, _)))
        );
    }

    click(&mut view, Action::ExplainMetric(0));
    let about = draw(&mut view, 120, 40);
    assert!(about.contains("two distinct occurrences"));
}

#[test]
fn card_surfaces_follow_the_active_theme_even_with_a_transparent_viewport() {
    use morpheus_tui::core::lib::rgba::RGBA;

    let registry = crate::theme::ThemeRegistry::new();
    let mut view = fixture();
    let area = Rect::new(0, 0, 112, 40);
    let mut previous_surface = None;
    for (name, transparent) in [
        ("morpheus", false),
        ("indigo", false),
        ("sakura", false),
        ("sakura", true),
    ] {
        let mut theme = registry.get(name).unwrap().clone();
        let (r, g, b, _) = theme.background.to_ints();
        if transparent {
            theme.background = RGBA::from_ints(r, g, b, 0);
        }
        let background = crate::theme::rgba_color(theme.background);
        let buffer = draw_buffer(&mut view, area, &theme, background);

        assert_eq!(buffer[(3, 2)].bg, background);
        assert_eq!(view.panel_rects.len(), 4);
        let (text_r, text_g, text_b, _) = theme.text.to_ints();
        let channel = |base: u8, text: u8| {
            (f64::from(base) + (f64::from(text) - f64::from(base)) / 10.0).round() as u8
        };
        let surface = Color::Rgb(channel(r, text_r), channel(g, text_g), channel(b, text_b));
        for (card, _, _) in &view.panel_rects {
            assert_eq!(buffer[(card.x, card.y)].bg, surface, "{name}");
        }
        assert_eq!(Some(surface) == previous_surface, transparent, "{name}");
        previous_surface = Some(surface);
    }
}

#[test]
fn card_text_and_chart_tracks_keep_contrast_in_every_builtin_theme() {
    fn relative_luminance(color: Color) -> f64 {
        let Color::Rgb(r, g, b) = color else {
            panic!("expected an RGB card color, got {color:?}");
        };
        let linear = |channel: u8| {
            let srgb = f64::from(channel) / 255.0;
            if srgb <= 0.04045 {
                srgb / 12.92
            } else {
                ((srgb + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
    }

    let registry = crate::theme::ThemeRegistry::new();
    for name in registry.names() {
        let theme = registry.get(name).unwrap();
        let cards = super::palette::Palette::for_theme(theme).cards(theme);
        let background = relative_luminance(cards.surface);
        let contrast = |color| {
            let foreground = relative_luminance(color);
            (background.max(foreground) + 0.05) / (background.min(foreground) + 0.05)
        };
        for color in [cards.text, cards.caption]
            .into_iter()
            .chain(cards.metrics)
            .chain(cards.clarification)
        {
            assert!(contrast(color) >= 4.5, "{name} text {color:?}");
        }
        assert!(contrast(cards.track) >= 3.0, "{name} chart track");
    }
}

#[test]
fn light_theme_keeps_global_metadata_unfilled_and_finding_titles_unmarked() {
    use ratatui::style::Modifier;

    let mut view = fixture();
    view.loaded.as_mut().unwrap().history.push(Month {
        month: "2026-12".into(),
        collections: 1,
        ..Month::default()
    });
    let registry = crate::theme::ThemeRegistry::new();
    let theme = registry.get("sakura").unwrap();
    let cards = super::palette::Palette::for_theme(theme).cards(theme);
    let background = crate::theme::rgba_color(theme.background);
    let area = Rect::new(0, 0, 112, 40);
    let buffer = draw_buffer(&mut view, area, theme, background);

    assert_eq!(buffer[(3, 1)].bg, background);
    assert_eq!(buffer[(3, 2)].bg, background);
    let (rect, _) = view
        .hits
        .iter()
        .find(|(_, action)| *action == Action::Detail(0, 0))
        .unwrap();
    let title_cell = &buffer[(rect.x, rect.y)];
    assert_eq!(title_cell.symbol(), "F");
    assert_eq!(title_cell.bg, cards.surface);
    assert_eq!(title_cell.fg, cards.text);

    let history = view
        .hits
        .iter()
        .find(|(_, action)| *action == Action::History)
        .unwrap()
        .0;
    let draft = view
        .hits
        .iter()
        .find(|(_, action)| *action == Action::PrepareRow(1, 0))
        .unwrap()
        .0;
    assert_eq!(buffer[(draft.x + 1, draft.y)].bg, cards.surface);
    assert!(
        buffer[(draft.x + 1, draft.y)]
            .modifier
            .contains(Modifier::BOLD)
    );

    view.focus = Some(Action::History);
    view.pointer = Some(Position::new(draft.x, draft.y));
    let buffer = draw_buffer(&mut view, area, theme, background);
    let history_cell = &buffer[(history.x + 1, history.y)];
    let draft_cell = &buffer[(draft.x + 1, draft.y)];
    assert_eq!(history_cell.bg, background);
    assert_eq!(draft_cell.bg, cards.surface);
    assert!(history_cell.modifier.contains(Modifier::UNDERLINED));
    assert!(draft_cell.modifier.contains(Modifier::UNDERLINED));
}

#[test]
fn refresh_uses_the_route_header_color_and_hit_box() {
    let mut view = fixture();
    let registry = crate::theme::ThemeRegistry::new();
    let theme = registry.default_theme();
    let area = Rect::new(0, 0, 100, 27);
    let mut buffer = Buffer::empty(area);
    let body = Rect::new(0, 1, 100, 26);
    let header = Rect::new(0, 0, 100, 1);
    view.render(&mut buffer, body, header, theme);
    let refresh = view
        .hits
        .iter()
        .find_map(|(area, action)| (*action == Action::Refresh).then_some(*area))
        .unwrap();
    assert_eq!(refresh.y, 0);
    let idle = buffer[(refresh.x, 0)].clone();
    assert_eq!(idle.fg, crate::theme::rgba_color(theme.text_muted));
    view.pointer = Some(Position::new(refresh.x, 0));
    view.render(&mut buffer, body, header, theme);
    let hovered = &buffer[(refresh.x, 0)];
    assert_eq!(hovered.fg, crate::theme::rgba_color(theme.text));
    assert_eq!(hovered.bg, idle.bg);
    let mouse = MouseEvent::new(
        MouseEventType::Up,
        MouseButton::Left,
        refresh.x,
        0,
        MouseModifiers::none(),
    );
    assert_eq!(view.mouse(&mouse, |_| {}), Some(Action::Refresh));
}

#[test]
fn refresh_animates_the_shared_spinner_until_the_request_finishes() {
    use crate::component::spinner::SPINNER_FRAMES;

    let mut view = fixture();
    draw(&mut view, 106, 31);
    let panel_rects = view.panel_rects.clone();
    let runtime = current_thread_runtime();
    let pending = |view: &mut IssuesView| {
        let (tx, result) = oneshot::channel();
        view.job = Some(Job {
            target: RefreshTarget::default(),
            initial: None,
            result,
            task: runtime.spawn(std::future::pending()),
            spinner: SpinnerState::new(),
        });
        tx
    };
    let tx = pending(&mut view);

    let initial = draw(&mut view, 106, 31);
    assert_eq!(initial.chars().nth(104), Some(SPINNER_FRAMES[0]));
    assert_eq!(view.panel_rects, panel_rects);
    assert!(view.is_refreshing());
    assert!(!view.hits.iter().any(|(_, hit)| *hit == Action::Refresh));

    view.tick(2);
    let next = draw(&mut view, 106, 31);
    assert_eq!(next.chars().nth(104), Some(SPINNER_FRAMES[1]));

    assert!(tx.send(Ok(fixture().loaded.unwrap())).is_ok());
    view.tick(0);
    let done = draw(&mut view, 106, 31);
    assert_eq!(&done[98..105], "Refresh");
    assert!(!view.is_refreshing());
    assert!(view.hits.iter().any(|(_, hit)| *hit == Action::Refresh));

    view.invalidate();
    let tx = pending(&mut view);
    let loading = draw(&mut view, 106, 31);
    assert!(loading.contains("Issues"));
    assert_eq!(loading.chars().nth(104), Some(SPINNER_FRAMES[0]));
    assert!(!view.hits.iter().any(|(_, hit)| *hit == Action::Refresh));
    assert!(loading.contains("Repository      _"));
    assert!(loading.contains("Issue histories _"));
    for metric in morpheus::github::dashboard::Metric::ALL {
        assert!(loading.contains(metric.title()));
    }
    assert_eq!(view.panel_rects, panel_rects);
    assert!(!loading.contains("Loading"));
    view.refresh(
        runtime.handle(),
        PathBuf::new(),
        String::new(),
        RefreshTrigger::Requested,
    );
    assert_eq!(
        draw(&mut view, 106, 31).chars().nth(104),
        Some(SPINNER_FRAMES[0])
    );

    assert!(tx.send(Err(SourceProblem::AccountRequired.into())).is_ok());
    view.tick(0);
    let failed = draw(&mut view, 106, 31);
    assert_eq!(&failed[98..105], "Refresh");
    assert!(failed.contains("No GitHub account connected"));
    assert!(failed.contains("Recurring practices"));
    assert!(!view.is_refreshing());
    assert!(view.hits.iter().any(|(_, hit)| *hit == Action::Refresh));
}

#[test]
fn changing_the_practice_catalog_invalidates_old_findings_during_refresh() {
    let mut view = fixture();
    let runtime = current_thread_runtime();
    let (publish_initial, initial) = oneshot::channel();
    let (publish_result, result) = oneshot::channel();
    view.job = Some(Job {
        target: RefreshTarget::default(),
        initial: Some(initial),
        result,
        task: runtime.spawn(std::future::pending()),
        spinner: SpinnerState::new(),
    });
    view.activate(Action::Detail(Metric::Practices as usize, 0));
    assert!(
        publish_initial
            .send(InitialIssues {
                repository: view.loaded.as_ref().unwrap().snapshot.repository.clone(),
                catalog: PracticeCatalog::default(),
                cached: None,
            })
            .is_ok()
    );
    view.tick(0);
    assert!(view.overlay.is_none());
    assert!(
        view.loaded.as_ref().unwrap().snapshot.panels[0]
            .rows
            .is_empty()
    );
    assert_eq!(
        view.loaded.as_ref().unwrap().snapshot.panels[1].rows.len(),
        8
    );

    assert!(
        publish_result
            .send(Err(SourceProblem::Unavailable.into()))
            .is_ok()
    );
    view.tick(0);
    let screen = draw(&mut view, 120, 38);
    assert!(screen.contains("Add .morpheus/practice-catalog.toml"));
    assert!(
        !view
            .hits
            .iter()
            .any(|(_, action)| matches!(action, Action::PrepareRow(0, _)))
    );
}

#[test]
fn detection_only_practice_opens_sources_without_offering_a_rule() {
    let mut view = fixture();
    let loaded = view.loaded.as_mut().unwrap();
    loaded.rule_root = Some(std::path::PathBuf::from("/fixture"));
    loaded.snapshot.panels[Metric::Practices as usize].rows[0].action = RowAction::None;
    draw(&mut view, 128, 40);
    assert!(
        !view
            .hits
            .iter()
            .any(|(_, action)| *action == Action::PrepareRow(0, 0))
    );

    click(&mut view, Action::Detail(0, 0));
    let detail = draw(&mut view, 128, 40);
    assert!(detail.contains("Issue #7"));
    assert!(
        !view
            .hits
            .iter()
            .any(|(_, action)| *action == Action::Prepare)
    );
}

#[test]
fn cached_metrics_and_history_are_accessible_while_http_is_pending() {
    let mut view = IssuesView::default();
    let runtime = current_thread_runtime();
    let (publish_initial, initial) = oneshot::channel();
    let (publish_result, result) = oneshot::channel();
    view.job = Some(Job {
        target: RefreshTarget::default(),
        initial: Some(initial),
        result,
        task: runtime.spawn(std::future::pending()),
        spinner: SpinnerState::new(),
    });
    let mut data = fixture().loaded.unwrap();
    for panel in &mut data.snapshot.panels {
        panel.rows.clear();
    }
    data.cached = true;
    data.history.push(Month {
        month: "2026-12".into(),
        collections: 2,
        partial_reviews: 1,
        practices: vec![("Ignored errors".into(), 3)],
        awaiting_clarification: Some(0),
        ..Month::default()
    });
    assert!(
        publish_initial
            .send(InitialIssues {
                repository: data.snapshot.repository.clone(),
                catalog: data.snapshot.practice_catalog.clone(),
                cached: Some(data),
            })
            .is_ok()
    );
    view.tick(0);
    let cached = draw(&mut view, 112, 38);
    assert!(cached.contains("Saved period"));
    assert!(cached.contains("1 finding"));
    assert!(view.is_refreshing());
    assert!(
        !view
            .hits
            .iter()
            .any(|(_, hit)| matches!(hit, Action::PrepareRow(..)))
    );
    click(&mut view, Action::History);
    let history = draw(&mut view, 112, 38);
    assert!(history.contains("Issues history"));
    assert!(history.contains("Practices ≥3"));
    assert!(history.contains("To clarify 0"));
    assert!(
        publish_result
            .send(Err(SourceProblem::Unavailable.into()))
            .is_ok()
    );
    view.tick(0);
    assert!(draw(&mut view, 112, 38).contains("2026-12"));
    assert!(!view.is_refreshing());
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn mock_issues_preserves_route_interactions_without_touching_the_checkout() {
    use morpheus::github::dashboard::Metric;

    let project = tempfile::tempdir().unwrap();
    let project_rules = project.path().join("AGENTS.md");
    std::fs::write(&project_rules, "Existing checkout rules\n").unwrap();
    let mut view = IssuesView::default();
    view.enable_mock().unwrap();
    let mock_rules = view
        .mock_workspace
        .as_ref()
        .unwrap()
        .path()
        .join("AGENTS.md");

    let refresh = |view: &mut IssuesView, trigger| {
        view.refresh(
            &Handle::current(),
            project.path().to_owned(),
            "invalid-repository".into(),
            trigger,
        );
    };
    refresh(&mut view, RefreshTrigger::Background);
    assert!(view.is_refreshing());
    (&mut view.job.as_mut().unwrap().task).await.unwrap();
    view.tick(0);
    let chart = draw(&mut view, 128, 40);
    assert!(chart.contains("fixtures/issues-demo"));
    assert!(chart.contains("W2 0"));
    for metric in Metric::ALL {
        let panel = &view.loaded.as_ref().unwrap().snapshot.panels[metric as usize];
        assert!(!panel.rows.is_empty(), "{metric:?}");
        assert!(
            panel.series.iter().any(|(_, value)| *value > 0),
            "{metric:?}"
        );
    }

    click(&mut view, Action::History);
    let history = draw(&mut view, 128, 40);
    let (_, december) = history.split_once("2026-12").unwrap();
    let (december, november) = december.split_once("2026-11").unwrap();
    assert!(december.contains("Collections 4"));
    assert!(november.contains("Collections 9") && november.contains("To clarify 11"));
    view.activate(Action::ScrollDetails(i16::MAX));
    let history = draw(&mut view, 128, 40);
    let (_, october) = history.split_once("2026-10").unwrap();
    assert!(october.contains("Practices _") && october.contains("To clarify _"));
    assert!(view.close_overlay());
    draw(&mut view, 128, 40);
    click(&mut view, Action::Detail(0, 0));
    draw(&mut view, 128, 40);
    click(&mut view, Action::Evidence(0));
    let evidence = draw(&mut view, 128, 40);
    assert!(!evidence.contains("Open GitHub"));
    assert!(!evidence.contains("Send to agent"));
    assert!(view.close_overlay());
    assert!(view.close_overlay());
    draw(&mut view, 128, 40);

    click(&mut view, Action::PrepareRow(0, 0));
    let preview = draw(&mut view, 128, 40);
    assert!(preview.contains("Create AGENTS.md"));
    assert!(
        view.hits
            .iter()
            .any(|(_, action)| *action == Action::SaveRule)
    );
    assert!(!mock_rules.exists());
    assert_eq!(
        mouse_action(&mut view, Action::SaveRule, MouseEventType::Down),
        None
    );
    assert!(view.close_overlay());
    view.activate(Action::Prepare);
    draw(&mut view, 128, 40);
    assert_eq!(
        mouse_action(&mut view, Action::SaveRule, MouseEventType::Up),
        None
    );
    view.activate(Action::SaveRule);
    assert!(
        std::fs::read_to_string(&mock_rules)
            .unwrap()
            .contains("Silently ignored errors")
    );
    assert_eq!(
        std::fs::read_to_string(project_rules).unwrap(),
        "Existing checkout rules\n"
    );

    view.close();
    refresh(&mut view, RefreshTrigger::Requested);
    assert!(view.is_refreshing());
    (&mut view.job.as_mut().unwrap().task).await.unwrap();
    view.tick(0);
    assert!(draw(&mut view, 128, 40).contains("fixtures/issues-demo"));
    assert!(mock_rules.exists());
}

#[test]
fn summary_values_remain_visible_in_a_narrow_terminal() {
    let mut view = fixture();
    let narrow = draw(&mut view, 21, 19);
    assert!(narrow.contains("Repo"));
    assert!(narrow.contains("aidre"));
    assert!(narrow.contains("2/3"));
    assert!(narrow.contains("3/3"));
}

#[test]
fn compact_cards_keep_actions_and_both_pagination_directions() {
    let mut view = fixture();
    view.panel_start = 2;
    view.row_offsets[2] = 1;
    for width in [16, 21] {
        let text = draw(&mut view, width, 19);
        assert!(text.contains("Check"));
        assert!(text.contains('!'));
        let (_, panel, page_size) = view.panel_rects[0];
        assert_eq!(panel, 2);
        for action in [
            Action::PrepareRow(2, 1),
            Action::ExplainMetric(2),
            Action::RowPage(2, 0),
            Action::RowPage(2, 1 + page_size),
            Action::PanelWindow(1),
            Action::PanelWindow(3),
        ] {
            assert!(
                view.hits.iter().any(|(_, hit)| *hit == action),
                "{action:?}"
            );
        }
    }
    click(&mut view, Action::PrepareRow(2, 1));
    let draft = draw(&mut view, 16, 19);
    assert!(draft.contains("Back") && draft.contains("Copy"));
    assert_eq!(
        view.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
        Some(Action::Back)
    );
    assert!(view.hits.iter().any(|(_, hit)| *hit == Action::CopyDraft));
}

#[test]
fn clarification_graph_gives_rare_nonzero_values_a_visible_segment() {
    let mut view = fixture();
    view.loaded.as_mut().unwrap().snapshot.panels[3].series = vec![
        ("Specified".into(), 10_000),
        ("Outcome".into(), 1),
        ("Reproduction".into(), 0),
        ("Both".into(), 0),
    ];
    let registry = crate::theme::ThemeRegistry::new();
    let theme = registry.default_theme();
    let area = Rect::new(0, 0, 110, 30);
    let buffer = draw_buffer(&mut view, area, theme, Color::Reset);
    let (panel, _, _) = view
        .panel_rects
        .iter()
        .find(|(_, metric, _)| *metric == 3)
        .unwrap();
    let color = super::palette::Palette::for_theme(theme)
        .cards(theme)
        .clarification[1];
    assert!(
        (panel.y..panel.bottom()).any(|y| (panel.x..panel.right()).any(|x| {
            let cell = &buffer[(x, y)];
            cell.symbol() == "━" && cell.fg == color
        }))
    );
}

#[test]
fn connection_required_has_the_same_readable_guidance_for_empty_and_partial_loads() {
    let mut unavailable = IssuesView {
        error: Some(Problem::from(SourceProblem::AccountRequired)),
        ..IssuesView::default()
    };
    let mut partial = fixture();
    partial.loaded.as_mut().unwrap().snapshot.reviews.error = Some(SourceProblem::AccountRequired);
    for view in [&mut unavailable, &mut partial] {
        let text = draw(view, 108, 33);
        assert!(text.contains("No GitHub account connected"));
        assert!(text.contains("/settings → Integrations"));
        assert!(!text.contains("403"));
        assert!(!text.contains("Forbidden"));
        assert!(
            view.hits
                .iter()
                .any(|(_, action)| *action == Action::Refresh)
        );
    }
}

#[test]
fn a_finding_can_open_its_details_or_draft_directly_from_the_card() {
    let mut view = fixture();
    let text = draw(&mut view, 124, 42);
    assert!(text.contains("Findings"));
    assert!(text.contains("Actions"));
    assert!(text.contains("Draft test"));
    click(&mut view, Action::PrepareRow(1, 0));
    let draft = draw(&mut view, 124, 42);
    assert!(draft.contains("Verify session restore."));
    assert!(
        view.hits
            .iter()
            .any(|(_, action)| *action == Action::CopyDraft)
    );

    assert!(view.close_overlay());
    assert!(view.close_overlay());
    draw(&mut view, 124, 42);
    click(&mut view, Action::Detail(1, 0));
    assert!(draw(&mut view, 124, 42).contains("Issue #7"));
}

#[test]
fn issues_grid_distributes_the_entire_viewport_on_wide_and_stacked_layouts() {
    let theme = crate::theme::ThemeRegistry::new();
    for (width, height, columns, with_status) in [
        (80, 23, 2, false),
        (80, 24, 2, false),
        (80, 24, 2, true),
        (98, 29, 2, false),
        (125, 42, 2, false),
        (191, 55, 2, false),
        (46, 58, 1, false),
        (47, 59, 1, false),
    ] {
        let mut view = fixture();
        if with_status {
            view.error = Some(Problem::from(SourceProblem::Unavailable));
        }
        let mut buffer = Buffer::empty(Rect::new(0, 0, width, height));
        let viewport = Rect::new(0, 2, width, height - 3);
        view.render(
            &mut buffer,
            viewport,
            Rect::new(0, 0, width, 1),
            theme.default_theme(),
        );
        let panels: Vec<_> = view.panel_rects.iter().map(|(rect, _, _)| *rect).collect();
        assert_eq!(panels.len(), 4, "at {width}×{height}");
        assert_eq!(panels.last().unwrap().bottom(), viewport.bottom());

        for row in panels.chunks_exact(columns) {
            assert_eq!(row[0].x, 1);
            assert_eq!(row.last().unwrap().right(), width - 1);
            assert!(
                row.iter()
                    .all(|rect| rect.y == row[0].y && rect.height == row[0].height)
            );
            if columns == 2 {
                assert_eq!(row[1].x - row[0].right(), 2);
                assert!(row[0].width.abs_diff(row[1].width) <= 1);
            }
            for rect in row {
                assert_eq!(buffer[(rect.x + 2, rect.y)].symbol(), " ");
                assert_ne!(buffer[(rect.x + 2, rect.y + 1)].symbol(), " ");
                assert_eq!(buffer[(rect.x + 2, rect.bottom() - 1)].symbol(), " ");
            }
        }
        for (upper, lower) in panels
            .iter()
            .step_by(columns)
            .zip(panels.iter().skip(columns).step_by(columns))
        {
            assert_eq!(lower.y - upper.bottom(), 1);
            assert!(upper.height.abs_diff(lower.height) <= 1);
        }
        let covered: u32 = panels
            .iter()
            .map(|rect| u32::from(rect.width) * u32::from(rect.height))
            .sum();
        let total_width = width - 2 - 2 * (columns as u16 - 1);
        let total_height = viewport.bottom() - panels[0].y - (4 / columns as u16 - 1);
        assert_eq!(covered, u32::from(total_width) * u32::from(total_height));
    }
}

#[test]
fn issue_configuration_is_scrolled_into_view_below_the_dashboard() {
    let mut view = fixture();
    let before = draw(&mut view, 110, 38);
    let panels = view.panel_rects.clone();
    assert!(!before.contains("Open Issues settings"));
    assert!(!before[..110].contains("Routing"));

    let key = |code| KeyEvent::new(code, KeyModifiers::NONE);
    let action = view.key(key(KeyCode::PageDown)).unwrap();
    view.activate(action);
    let scrolled = draw(&mut view, 110, 38);
    assert!(scrolled.contains("Configure issue delegation"));
    assert!(scrolled.contains("Issues destination"));
    assert_eq!(
        mouse_action(&mut view, Action::OpenIssueSettings, MouseEventType::Up),
        Some(Action::OpenIssueSettings)
    );

    let (rect, panel, _) = view.panel_rects[0];
    view.row_offsets[panel] = 1;
    let wheel = MouseEvent::new(
        MouseEventType::ScrollUp,
        MouseButton::Left,
        rect.x,
        rect.y,
        MouseModifiers::none(),
    );
    assert_eq!(
        view.mouse(&wheel, |_| {}),
        Some(Action::ScrollDashboard(-3))
    );
    view.row_offsets[panel] = 0;

    let action = view.key(key(KeyCode::PageUp)).unwrap();
    view.activate(action);
    draw(&mut view, 110, 38);
    assert_eq!(view.panel_rects, panels);

    draw(&mut view, 21, 11);
    view.activate(Action::ScrollDashboard(i16::MAX));
    let compact = draw(&mut view, 21, 11);
    assert!(compact.contains("Open Issues set"));
}

#[test]
fn reopening_issues_reuses_public_data_and_retries_failed_refreshes() {
    let mut view = fixture();
    let runtime = current_thread_runtime();
    let repository = "aidreamy/morpheus".to_owned();
    view.loaded_target = Some(RefreshTarget {
        cwd: "/checkout".into(),
        repository: repository.clone(),
    });

    let reopen = |view: &mut IssuesView| {
        view.close();
        view.refresh(
            runtime.handle(),
            "/checkout".into(),
            repository.clone(),
            RefreshTrigger::Background,
        );
    };
    reopen(&mut view);
    assert!(view.loaded.is_some());
    assert!(
        view.job.is_none(),
        "a fresh public sample avoids a second collection"
    );

    view.error = Some(SourceProblem::Unavailable.into());
    reopen(&mut view);
    let pending = view.job.as_ref().unwrap().task.id();
    assert!(view.loaded.is_some());
    assert!(!view.can_send_report());
    reopen(&mut view);
    assert_eq!(view.job.as_ref().unwrap().task.id(), pending);

    view.job = None;
    view.loaded.as_mut().unwrap().private = true;
    reopen(&mut view);
    assert!(
        view.loaded.is_none(),
        "private samples require fresh access verification"
    );
    assert!(view.job.is_some());
}

#[test]
fn issues_refresh_coalesces_matches_and_replaces_a_job_for_another_target() {
    let runtime = current_thread_runtime();
    let mut view = fixture();
    view.loaded.as_mut().unwrap().snapshot.updated -= chrono::Duration::minutes(2);
    view.loaded_target = Some(RefreshTarget {
        cwd: "/first".into(),
        repository: "owner/first".into(),
    });
    view.refresh(
        runtime.handle(),
        "/first".into(),
        "owner/first".into(),
        RefreshTrigger::Background,
    );
    let original = view.job.as_ref().unwrap().task.id();
    view.refresh(
        runtime.handle(),
        "/first".into(),
        "owner/first".into(),
        RefreshTrigger::Requested,
    );
    assert_eq!(view.job.as_ref().unwrap().task.id(), original);
    assert!(view.loaded.is_some() && view.is_refreshing());
    view.refresh(
        runtime.handle(),
        "/second".into(),
        "owner/first".into(),
        RefreshTrigger::Background,
    );
    assert_ne!(view.job.as_ref().unwrap().task.id(), original);
    assert!(view.loaded.is_none());
    let second = view.job.as_ref().unwrap().task.id();
    view.refresh(
        runtime.handle(),
        "/second".into(),
        "owner/second".into(),
        RefreshTrigger::Background,
    );
    assert_ne!(view.job.as_ref().unwrap().task.id(), second);
}

#[test]
fn compact_issues_keep_dates_week_counts_and_all_clarification_counts() {
    let mut view = fixture();
    let loaded = view.loaded.as_mut().unwrap();
    loaded.snapshot.since = "2026-11-08T00:00:00Z".parse().unwrap();
    loaded.snapshot.updated = "2026-12-07T00:00:00Z".parse().unwrap();
    loaded.snapshot.panels[3].series = [
        ("Specified", 3),
        ("Outcome", 12),
        ("Reproduction", 0),
        ("Both", 4),
    ]
    .into_iter()
    .map(|(label, count)| (label.into(), count))
    .collect();
    view.panel_start = 3;
    let narrow = draw(&mut view, 16, 21);
    for fragment in ["08 Nov", "07 Dec UTC", "S 3", "O 12", "R 0", "B 4"] {
        assert!(narrow.contains(fragment), "{fragment}: {narrow}");
    }
    view.loaded.as_mut().unwrap().cached = true;
    let cached = draw(&mut view, 16, 24);
    for fragment in ["Saved", "08 Nov", "07 Dec UTC"] {
        assert!(cached.contains(fragment), "{fragment}: {cached}");
    }
    view.loaded.as_mut().unwrap().cached = false;
    view.loaded.as_mut().unwrap().snapshot.panels[2].series[0].1 = 123;
    view.panel_start = 2;
    let week = draw(&mut view, 35, 21);
    assert!(week.contains("123") && !week.contains("W1 12"));
}

#[test]
fn exact_height_issues_grid_keeps_its_first_band_and_navigation() {
    let mut view = fixture();
    draw(&mut view, 80, 13);
    assert_eq!(view.panel_rects.len(), 2);
    assert!(
        view.hits
            .iter()
            .any(|(_, hit)| *hit == Action::PanelWindow(2))
    );
}

#[test]
fn issues_overlay_keeps_draft_content_and_clamps_the_scroll_after_a_resize() {
    let mut view = fixture();
    view.activate(Action::PrepareRow(1, 0));
    assert!(draw(&mut view, 16, 7).contains("Verify"));
    let narrow_limit = view.overlay_scroll_limit;
    view.activate(Action::ScrollDetails(100));
    assert_eq!(view.overlay.as_ref().unwrap().scroll, narrow_limit);
    draw(&mut view, 22, 7);
    assert!(view.overlay_scroll_limit < narrow_limit);
    assert_eq!(
        view.overlay.as_ref().unwrap().scroll,
        view.overlay_scroll_limit
    );
    view.activate(Action::ScrollDetails(-1));
    assert_eq!(
        view.overlay.as_ref().unwrap().scroll,
        view.overlay_scroll_limit.saturating_sub(1)
    );
}
