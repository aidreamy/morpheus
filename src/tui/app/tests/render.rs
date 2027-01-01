use super::{App, HOME_LOCK, isolate_home};
use crate::app::FramePacer;
use crate::app::render::{PendingQueueRow, SPINNER_X_OFFSET};
use std::time::Duration;

#[tokio::test]
async fn native_history_and_chat_headers_use_separate_columns() {
    use crate::app::BACK_LINK_TEXT;
    use crate::left_panel::layout::SessionListLayout;
    use crate::left_panel::sessions::SessionsAction;
    use crate::left_panel::{LEFT_PANEL_WIDTH, MIN_WIDTH_FOR_LEFT_PANEL};
    use crate::session::store::SessionSummary;
    use crate::types::SessionStatus;
    use morpheus::session::native_history::Source;
    use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType, MouseModifiers};
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};

    let _home = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".into());
    let source = Source::OpenCode;
    let brand = "OpenCode";
    let id = "native-chat";
    let title = "First chat";
    app.state.add_empty_session(id.into(), title.into(), 0);
    app.state.current_session_id = Some(id.into());
    app.state
        .current_session_mut()
        .unwrap()
        .execution
        .primary_harness = source.harness();
    app.native_history.source = Some(source);
    app.native_history.rows.push(SessionSummary {
        session_id: id.into(),
        title: title.into(),
        created_at: 0,
        message_count: 0,
        cwd: "/tmp".into(),
        model: None,
        title_generated: false,
    });

    for (width, sidebar_open, sidebar_width) in [
        (MIN_WIDTH_FOR_LEFT_PANEL, true, LEFT_PANEL_WIDTH),
        (MIN_WIDTH_FOR_LEFT_PANEL, false, 0),
        (MIN_WIDTH_FOR_LEFT_PANEL - 1, true, 0),
    ] {
        let height = 30;
        app.sidebar.open = sidebar_open;
        app.set_test_size(width, height);
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.render(frame, 0.0)).unwrap();
        let buffer = terminal.backend().buffer();
        let text_at = |x: u16, y: u16, len: usize| -> String {
            (x..x + len as u16)
                .map(|column| buffer[(column, y)].symbol())
                .collect()
        };

        let link = app.back_link_area.unwrap();
        assert_eq!(link.x, sidebar_width + 1);
        assert_eq!(text_at(link.x, 0, usize::from(link.width)), BACK_LINK_TEXT);
        assert_eq!(text_at(link.right() + 2, 0, brand.len()), brand);

        if sidebar_width > 0 {
            assert_eq!(text_at(2, 0, "Sessions".len()), "Sessions");
            assert_eq!(text_at(2, 1, brand.len()), brand);
            assert_eq!(text_at(1, 2, 1), "─");
            let area = Rect::new(0, 0, sidebar_width, height);
            let title_x = SessionListLayout::title_span(area, title).unwrap().start;
            assert_eq!(text_at(title_x, 3, title.len()), title);
            let click = MouseEvent::new(
                MouseEventType::Up,
                MouseButton::Left,
                title_x,
                3,
                MouseModifiers::none(),
            );
            assert_eq!(
                app.native_history.view.handle_mouse(
                    &click,
                    area,
                    &app.native_history.rows,
                    &SessionStatus::Idle,
                ),
                SessionsAction::SwitchTo(id.into())
            );
        }
    }
}

#[tokio::test]
async fn issue_origin_paints_the_i_flag_after_an_external_agent_in_the_header() {
    use morpheus::session::execution::{AgentTransport, PrimaryHarness};
    use ratatui::{Terminal, backend::TestBackend};

    let _home = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".into());
    app.state
        .add_empty_session("issue-chat".into(), "Issue chat".into(), 0);
    app.state.current_session_id = Some("issue-chat".into());
    app.sidebar.open = false;
    let session = app.state.current_session_mut().unwrap();
    session.execution.primary_harness = PrimaryHarness::External {
        agent: "codex".into(),
        transport: AgentTransport::Acp,
    };
    session.execution.issue_origin = true;
    app.set_test_size(120, 30);
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    terminal.draw(|frame| app.render(frame, 0.0)).unwrap();
    let buf = terminal.backend().buffer();
    let link = app.back_link_area.unwrap();
    let brand_x = link.right() + 2;
    let brand = morpheus_agents::palette::display_name("codex");
    let flag_x = brand_x + brand.chars().count() as u16 + 2;
    assert_eq!(buf[(flag_x + 1, 0)].symbol(), "I");
    assert_eq!(
        buf[(flag_x + 1, 0)].bg,
        crate::theme::rgba_color(app.theme.issue_flag),
        "the header issue flag uses the Issues background"
    );
}

#[cfg(debug_assertions)]
#[test]
fn issues_overlay_owns_an_outside_click_on_the_route_header() {
    use crate::routes::issues::Action;
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend};

    let _home = HOME_LOCK.lock();
    isolate_home();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut app = App::new("/tmp".to_string());
        app.set_test_size(106, 31);
        app.open_mock_issues().unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.issues_view.is_refreshing() {
                app.issues_view.tick(0);
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();

        app.run_issues_action(Action::ExplainMetric(0));
        let mut terminal = Terminal::new(TestBackend::new(106, 31)).unwrap();
        terminal.draw(|frame| app.render(frame, 0.0)).unwrap();
        let header = app.back_link_area.unwrap();
        let event = |kind| MouseEvent {
            kind,
            column: header.x,
            row: header.y,
            modifiers: KeyModifiers::NONE,
        };

        app.handle_mouse_event(event(MouseEventKind::Down(MouseButton::Left)))
            .unwrap();
        terminal.draw(|frame| app.render(frame, 0.0)).unwrap();
        app.handle_mouse_event(event(MouseEventKind::Up(MouseButton::Left)))
            .unwrap();
        assert!(app.show_issues);
        assert!(!app.issues_view.captures_mouse());

        app.handle_mouse_event(event(MouseEventKind::Down(MouseButton::Left)))
            .unwrap();
        app.handle_mouse_event(event(MouseEventKind::Up(MouseButton::Left)))
            .unwrap();
        assert!(!app.show_issues);
    });
}

#[tokio::test]
async fn prompt_avatar_only_reserves_space_after_the_first_message() {
    use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
    use ratatui::{Terminal, backend::TestBackend, layout::Rect};

    use crate::component::prompt_avatar;
    use crate::types::{Message, MessageRole, Part, TextPart};
    use morpheus::harness::Mode;

    let _home = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.state
        .add_empty_session("avatar-test".into(), "Avatar".into(), 0);
    app.state.current_session_id = Some("avatar-test".into());
    app.set_test_size(120, 30);
    let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
    let raised = app.compute_prompt_area().unwrap();
    assert_eq!(
        app.session_geometry_for(Rect::new(0, 0, 120, 30))
            .avatar_space,
        0
    );

    app.state
        .current_session_mut()
        .unwrap()
        .messages
        .push(Message {
            id: "avatar-message".into(),
            role: MessageRole::User,
            parts: vec![Part::Text(TextPart {
                text: "Hello".into(),
                synthetic: false,
            })],
            created_at: 0,
            agent: None,
            model: None,
        });
    let lowered = app.compute_prompt_area().unwrap();
    assert!(lowered.y > raised.y);
    let space = app
        .session_geometry_for(Rect::new(0, 0, 120, 30))
        .avatar_space;
    assert_eq!(space, prompt_avatar::WIDTH + 2);
    let mut looks = std::collections::HashSet::new();
    for mode in [
        Mode::Build,
        Mode::Ask,
        Mode::Yolo,
        Mode::Manager,
        Mode::Command,
    ] {
        app.state.mode = mode;
        terminal.draw(|frame| app.render(frame, 0.0)).unwrap();
        let buf = terminal.backend().buffer();
        let x_start = lowered.x - space;
        let avatar_bottom = lowered.bottom() - prompt_avatar::BOTTOM_GAP;
        let cells: Vec<_> = (avatar_bottom - prompt_avatar::HEIGHT..avatar_bottom)
            .flat_map(|y| {
                (x_start..x_start + prompt_avatar::WIDTH).map(move |x| {
                    let cell = &buf[(x, y)];
                    (cell.symbol().to_owned(), cell.fg, cell.bg)
                })
            })
            .collect();
        assert!(
            cells
                .iter()
                .any(|(symbol, _, _)| symbol.contains(['▀', '▄', '█'])),
            "{mode:?}: {cells:?}"
        );
        assert!(looks.insert(cells), "pupil color repeated for {mode:?}");
    }

    let eye = app.prompt_eye_area.expect("lowered prompt has an eye");
    let click = |kind, column| MouseEvent {
        kind,
        column,
        row: eye.y + eye.height / 2,
        modifiers: KeyModifiers::NONE,
    };
    let inside = eye.x + eye.width / 2;
    for next in [Mode::Build, Mode::Ask, Mode::Yolo, Mode::Command] {
        let previous = app.state.mode;
        app.handle_mouse_event(click(MouseEventKind::Down(MouseButton::Left), inside))
            .unwrap();
        assert_eq!(app.state.mode, previous, "press alone does not cycle");
        app.handle_mouse_event(click(MouseEventKind::Up(MouseButton::Left), inside))
            .unwrap();
        assert_eq!(app.state.mode, next);
    }
    app.handle_mouse_event(click(MouseEventKind::Down(MouseButton::Left), inside))
        .unwrap();
    app.handle_mouse_event(click(MouseEventKind::Up(MouseButton::Left), eye.right()))
        .unwrap();
    assert_eq!(
        app.state.mode,
        Mode::Command,
        "release outside cancels the click"
    );
}

#[test]
fn frame_pacer_uses_60_fps_when_cheap_and_30_fps_under_load() {
    let mut pacer = FramePacer::default();
    assert_eq!(pacer.interval(), Duration::from_micros(16_667));

    for _ in 0..16 {
        pacer.record_draw(Duration::from_millis(12));
    }
    assert_eq!(pacer.interval(), Duration::from_micros(33_333));

    // A brief improvement should not make the rate oscillate.
    pacer.record_draw(Duration::from_millis(7));
    assert_eq!(pacer.interval(), Duration::from_micros(33_333));

    for _ in 0..16 {
        pacer.record_draw(Duration::from_millis(2));
    }
    assert_eq!(pacer.interval(), Duration::from_micros(16_667));
}

/// Long queued messages must be visually TRUNCATED to a single row instead of
/// word-wrapping: `pending_queue_layout` yields exactly ONE `Text` entry per
/// queued message - a display-width-aware prefix of the message fitting the
/// columns outside the mode-colored end cap - bracketed by the message's own
/// `Pad` rows. Only the strip's preview is cut; the queued text itself is
/// untouched.
#[test]
fn pending_queue_layout_truncates_long_messages() {
    use crate::state::PendingQueues;
    use std::collections::VecDeque;

    let queues = PendingQueues {
        next_loop: VecDeque::new(),
        next_request: VecDeque::from([
            "short".to_string(),
            "uma mensagem bem longa que com certeza nao cabe em uma linha so".to_string(),
        ]),
        ..PendingQueues::default()
    };

    // Width 30 → cap width 9 → text width 30 − (9 + 5) = 16 display columns
    // (│ + 2 pad + text + gap + cap + │).
    let rows = App::pending_queue_layout(&queues, 30);

    // Every text line fits within the text width.
    for row in &rows {
        if let PendingQueueRow::Text(_, _, line) = row {
            assert!(
                line.chars().count() <= 16,
                "truncated line exceeds width: {line:?}"
            );
        }
    }
    // A long message yields exactly ONE text row (no wrap): a prefix of the
    // message - nothing invented, the remainder simply vanishes. The layout
    // is [pad, text, pad] per message: message 0's text at rows[1], message
    // 1's at rows[4].
    let text_rows = |qi: usize, mi: usize| {
        rows.iter()
            .filter(|row| matches!(row, PendingQueueRow::Text(q, m, _) if *q == qi && *m == mi))
            .count()
    };
    assert_eq!(text_rows(1, 0), 1);
    assert_eq!(text_rows(1, 1), 1, "a long message must never wrap");
    let truncated = match &rows[4] {
        PendingQueueRow::Text(_, _, line) => line.clone(),
        _ => panic!("expected text row"),
    };
    let long = "uma mensagem bem longa que com certeza nao cabe em uma linha so";
    assert!(long.starts_with(&truncated), "got {truncated:?}");
    assert!(truncated.chars().count() < long.chars().count(), "must cut");
    // The short message is untouched.
    assert_eq!(truncated, "uma mensagem bem"); // 16 cols
    match &rows[1] {
        PendingQueueRow::Text(_, _, line) => assert_eq!(line, "short"),
        _ => panic!("expected text row"),
    }
    // Every message carries its OWN padding: two messages never share a pad
    // row, so the layout interleaves [pad, text, pad] per message.
    let pad_owners: Vec<(usize, usize)> = rows
        .iter()
        .filter_map(|row| match row {
            PendingQueueRow::Pad(qi, mi) => Some((*qi, *mi)),
            _ => None,
        })
        .collect();
    assert_eq!(pad_owners, vec![(1, 0), (1, 0), (1, 1), (1, 1)]);
}

/// Truncation must never split a wide grapheme: a wide (double-column)
/// character that no longer fits is dropped whole, keeping the row within
/// its display-width budget.
#[test]
fn pending_queue_layout_truncation_never_splits_wide_graphemes() {
    use crate::state::PendingQueues;
    use std::collections::VecDeque;

    // 8 wide CJK chars = 16 display columns - exactly the text width at
    // width 30; the 9th wide char does not fit and is dropped whole.
    let queues = PendingQueues {
        next_loop: VecDeque::new(),
        next_request: VecDeque::from(["日本語テキスト日本語テキスト日本".to_string()]),
        ..PendingQueues::default()
    };
    let rows = App::pending_queue_layout(&queues, 30);
    let line = match &rows[1] {
        PendingQueueRow::Text(_, _, line) => line.clone(),
        _ => panic!("expected text row"),
    };
    // Exactly the first 8 wide chars (16 cols) fit; the 9th is dropped whole.
    assert_eq!(line, "日本語テキスト日");
}

/// An empty queued message still renders its text row (plus its own padding)
/// instead of disappearing from the strip.
#[test]
fn pending_queue_layout_keep_empty_messages_visible() {
    use crate::state::PendingQueues;
    use std::collections::VecDeque;

    let queues = PendingQueues {
        next_loop: VecDeque::from([String::new()]),
        next_request: VecDeque::new(),
        ..PendingQueues::default()
    };
    let rows = App::pending_queue_layout(&queues, 40);
    // The empty message owns its top pad, its single (blank) text row and
    // its bottom pad.
    assert_eq!(rows.len(), 3);
    assert!(matches!(rows[0], PendingQueueRow::Pad(0, 0)));
    assert!(matches!(
        rows[1],
        PendingQueueRow::Text(0, 0, ref line) if line.is_empty()
    ));
    assert!(matches!(rows[2], PendingQueueRow::Pad(0, 0)));
}

/// The session chat area must shrink by the right-panel width whenever the
/// panel is visible - and the mouse dispatch shares this exact helper with
/// `render`. A wider mouse area re-wraps every message and shifts `prefix_y`,
/// making tool-box expand/collapse clicks land on the wrong row (the bug was
/// "boxes can't be expanded while the agent loop is active").
#[tokio::test]
async fn session_main_area_matches_render_width_with_right_panel() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    use ratatui::layout::Rect;

    use super::RIGHT_PANEL_WIDTH;
    use crate::routes::session::right_panel::types::RightPanelState;

    let mut app = App::new("/tmp".to_string());
    let id = super::generate_session_id();
    app.state.add_empty_session(id.clone(), "t".into(), 0);
    app.state.current_session_id = Some(id);
    app.state.right_panel = RightPanelState::new();
    app.state.right_panel.start_pty("echo hi".into(), None);

    let area = Rect::new(0, 0, 140, 30);
    let sa = app.session_main_area(area);
    assert_eq!(sa.main.width, 140 - RIGHT_PANEL_WIDTH);
    assert_eq!(sa.right_panel_w, RIGHT_PANEL_WIDTH);

    app.sidebar.open = true;
    let sa = app.session_main_area(area);
    assert_eq!(
        sa.main.width,
        140 - crate::left_panel::LEFT_PANEL_WIDTH - RIGHT_PANEL_WIDTH,
        "open sidebar + right panel must both be subtracted"
    );
}

/// Hidden panel (narrow terminal or no content) must not shrink the area.
#[tokio::test]
async fn session_main_area_ignores_hidden_right_panel() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    use ratatui::layout::Rect;

    use crate::routes::session::right_panel::types::RightPanelState;

    let mut app = App::new("/tmp".to_string());
    app.state.add_empty_session("t".into(), "t".into(), 0);
    app.state.current_session_id = Some("t".into());
    app.state.right_panel = RightPanelState::new();

    // Narrow terminal → panel hidden even if there were content.
    app.state.right_panel.start_pty("echo hi".into(), None);
    let sa = app.session_main_area(Rect::new(0, 0, 90, 30));
    assert_eq!(sa.right_panel_w, 0);
    assert_eq!(sa.main.width, 90);

    // Wide terminal but no todos/pty content → panel hidden.
    let mut app2 = App::new("/tmp".to_string());
    app2.state.add_empty_session("t".into(), "t".into(), 0);
    app2.state.current_session_id = Some("t".into());
    let sa2 = app2.session_main_area(Rect::new(0, 0, 140, 30));
    assert_eq!(sa2.right_panel_w, 0);
    assert_eq!(sa2.main.width, 140);
}

/// The `/agents` split owns the WHOLE main area at full width - the right
/// panel must NOT overlay it (the bound agents surface in the panel in the
/// NORMAL mode, per spec). The split replaces the transcript, so a panel
/// rendered beside it would double-show every bound agent and steal width
/// from the panes. The mouse hit-test shares the same predicate, so the
/// panel's band belongs to the panes for clicks while the split is open,
/// and back to the panel the moment the mode closes.
#[tokio::test]
async fn agents_split_hides_the_right_panel() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    use ratatui::layout::Rect;

    use crate::routes::session::right_panel::types::RightPanelState;

    let mut app = App::new("/tmp".to_string());
    app.state.add_empty_session("t".into(), "t".into(), 0);
    app.state.current_session_id = Some("t".into());
    app.state.right_panel = RightPanelState::new();
    // Content that WOULD show the panel in the normal mode.
    app.state.right_panel.start_pty("echo hi".into(), None);
    // The hit-test path reads the app's OWN terminal size - pin it.
    app.set_test_size(140, 30);
    let area = Rect::new(0, 0, 140, 30);

    // Normal mode: wide terminal + content → the panel shows.
    let sa = app.session_main_area(area);
    assert_eq!(sa.right_panel_w, super::RIGHT_PANEL_WIDTH);
    assert!(app.is_in_right_panel(140 - 1));

    // `/agents` open: the split owns the main area, the panel is hidden
    // (layout AND hit-test agree).
    app.open_agents_split(vec![crate::ui::agents_picker::AgentPick {
        name: "claude".into(),
        instances: 1,
    }]);
    assert!(app.agents_split.is_some());
    let sa = app.session_main_area(area);
    assert_eq!(sa.right_panel_w, 0, "the split suppresses the panel");
    assert_eq!(sa.main.width, 140, "the split gets the full width");
    assert!(
        !app.is_in_right_panel(140 - 1),
        "the panel band belongs to the panes while the split is open"
    );

    // Back to the normal mode (park keeps the panes alive): the panel
    // returns with the bound-agent mirrors still inside it.
    app.park_agents_split();
    assert!(app.agents_split.is_none());
    let sa = app.session_main_area(area);
    assert_eq!(sa.right_panel_w, super::RIGHT_PANEL_WIDTH);
    assert!(app.is_in_right_panel(140 - 1));
}

/// The DEFINITIVE check for the Charm header bug: a real HarnessEvent::Usage
/// carrying `remaining_credits` must (a) land in `hypercredit_balance` after
/// `poll_events`, and (b) make the rendered header show the ◆ BALANCE - not
/// the dollar total. Regression for "header stays in dollars while using
/// Charm".
#[tokio::test]
async fn charm_usage_event_switches_header_to_credits_balance() {
    let _guard = HOME_LOCK.lock();
    isolate_home();
    use aiface::connector::TokenUsage;

    let mut app = App::new("/tmp".to_string());
    app.state.add_empty_session("t".into(), "t".into(), 0);
    app.state.current_session_id = Some("t".into());
    // The header cost widget only renders once the session has content
    // (same precondition a real Charm session has after the first exchange).
    app.state
        .current_session_mut()
        .unwrap()
        .messages
        .push(crate::types::Message {
            id: "m1".into(),
            role: crate::types::MessageRole::User,
            parts: vec![crate::types::Part::Text(crate::types::TextPart {
                text: "hi".into(),
                synthetic: false,
            })],
            created_at: 0,
            agent: None,
            model: None,
        });

    let usage = morpheus::harness::HarnessEvent::Usage {
        usage: TokenUsage::default(),
        provider: "charm".into(),
        model: "glm-5.3-flash".into(),
        reported_cost: Some(0.000012),
        reported_cost_credits: Some(12.0),
        remaining_credits: Some(88.0),
    };
    app.event_tx.send(usage).unwrap();
    app.poll_events();

    // (a) The balance landed.
    assert_eq!(app.hypercredit_balance, Some(88.0));

    // (b) The header renders the BALANCE in credits mode - scan the top row
    // of a real backend render for what was actually drawn.
    use ratatui::{Terminal, backend::TestBackend};
    let backend = TestBackend::new(140, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f, 0.0)).unwrap();
    let area = terminal.backend().buffer().area;
    let row: String = (area.x..area.right())
        .filter_map(|x| {
            terminal
                .backend()
                .buffer()
                .cell((x, area.y))
                .map(|c| c.symbol().to_string())
        })
        .collect();
    assert!(
        row.contains('\u{25c6}'),
        "header must show the ◆ credit glyph, got: {row:?}"
    );
    assert!(
        !row.contains('$'),
        "header must NOT show dollars in credits mode, got: {row:?}"
    );
    assert!(
        row.contains(" 88"),
        "header must show the remaining BALANCE 88, got: {row:?}"
    );
}

/// End-to-end scroll-to-bottom pill: after wheel-scrolling far up through the
/// history, a full App render paints the centered `↓` pill just above the
/// prompt box; clicking it jumps back to the latest content (sticky follow
/// re-engaged) and the next render hides the pill again. While the user is
/// following the bottom, nothing is painted.
#[tokio::test]
async fn scroll_to_bottom_pill_jumps_back_and_rehides() {
    use crossterm::event::{
        KeyModifiers, MouseButton as CBtn, MouseEvent as CMouse, MouseEventKind as CKind,
    };
    use ratatui::{Terminal, backend::TestBackend};

    use crate::types::{Message, MessageRole, Part, TextPart};

    fn screen_has_glyph(terminal: &Terminal<TestBackend>) -> bool {
        let buf = terminal.backend().buffer();
        let area = buf.area;
        (area.y..area.bottom()).any(|y| {
            (area.x..area.right())
                .any(|x| buf.cell((x, y)).is_some_and(|c| c.symbol() == "\u{2B9F}"))
        })
    }

    let _home = HOME_LOCK.lock();
    isolate_home();

    let mut app = App::new("/tmp".to_string());
    let id = crate::session::store::generate_session_id();
    app.state.add_empty_session(id.clone(), "long".into(), 0);
    app.state.current_session_id = Some(id);
    if let Some(s) = app.state.current_session_mut() {
        // One message far taller than the viewport.
        s.messages.push(Message {
            id: "msg-0".into(),
            role: MessageRole::User,
            parts: vec![Part::Text(TextPart {
                text: "lorem ipsum dolor sit amet\n".repeat(60),
                synthetic: false,
            })],
            created_at: 0,
            agent: None,
            model: None,
        });
    }

    let (w, h) = (80u16, 24u16);
    app.set_test_size(w, h);
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();

    let mouse = |kind: CKind, x: u16, y: u16| CMouse {
        kind,
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    };

    // Following the bottom: no pill anywhere on screen.
    terminal.draw(|f| app.render(f, 0.016)).unwrap();
    assert!(
        !screen_has_glyph(&terminal),
        "pill must stay hidden while the user follows the bottom"
    );

    // Scroll far up; render after each wheel notch (the live loop's behavior)
    // so the pop-in animation runs to completion. The wheel handler debounces
    // notches within 50ms (tmux/kitty emit several per physical tick), so the
    // test spaces them out like a real user's wheel does.
    for _ in 0..6 {
        app.handle_mouse_event(mouse(CKind::ScrollUp, w / 2, h / 2))
            .unwrap();
        terminal.draw(|f| app.render(f, 0.016)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
    let pill = app
        .session_view
        .pill
        .area
        .expect("pill rect must be set after scrolling away from the bottom");
    assert!(screen_has_glyph(&terminal), "pill glyph must be painted");
    // The pill must sit exactly one row above the prompt's control band - the
    // spinner's line, the gap row under the transcript - not on top of the
    // prompt input.
    let prompt_area = app.compute_prompt_area().unwrap();
    assert_eq!(
        pill.y,
        prompt_area.y - app.prompt_band_h() - 1,
        "pill must sit on the row directly above the prompt"
    );

    // Click the pill: back to the latest content, sticky follow re-engaged.
    app.handle_mouse_event(mouse(CKind::Down(CBtn::Left), pill.x + 2, pill.y))
        .unwrap();
    app.handle_mouse_event(mouse(CKind::Up(CBtn::Left), pill.x + 2, pill.y))
        .unwrap();
    assert!(
        app.session_view.is_at_bottom(),
        "click must return to the bottom"
    );
    assert!(
        !app.session_view.has_manual_scroll,
        "click must re-engage the sticky follow"
    );

    // Next frames: the pill retracts - its rect clears on the first rendered
    // frame (the renderer owns it), the glyph then fades out over a few more.
    // The user is following again.
    terminal.draw(|f| app.render(f, 0.016)).unwrap();
    assert!(
        app.session_view.pill.area.is_none(),
        "rect must clear at the bottom"
    );
    for _ in 0..4 {
        terminal.draw(|f| app.render(f, 0.016)).unwrap();
    }
    assert_eq!(app.session_view.pill_progress(), 0.0, "retract must finish");
    assert!(
        !screen_has_glyph(&terminal),
        "pill must be gone from screen"
    );
}

/// The pill must stay put when the agent spinner appears: the spinner shrinks
/// the transcript viewport by one row, which used to drag the bottom-anchored
/// arrow upward. It must remain exactly where it was - on the spinner's line.
#[tokio::test]
async fn scroll_to_bottom_pill_stays_put_when_the_spinner_appears() {
    use crossterm::event::{KeyModifiers, MouseEvent as CMouse, MouseEventKind as CKind};
    use ratatui::{Terminal, backend::TestBackend};

    use crate::component::any_spinner::AnySpinner as AgentSpinner;
    use crate::types::{Message, MessageRole, Part, TextPart};

    let _home = HOME_LOCK.lock();
    isolate_home();

    let mut app = App::new("/tmp".to_string());
    let id = crate::session::store::generate_session_id();
    app.state.add_empty_session(id.clone(), "long".into(), 0);
    app.state.current_session_id = Some(id);
    if let Some(s) = app.state.current_session_mut() {
        s.messages.push(Message {
            id: "msg-0".into(),
            role: MessageRole::User,
            parts: vec![Part::Text(TextPart {
                text: "lorem ipsum dolor sit amet\n".repeat(60),
                synthetic: false,
            })],
            created_at: 0,
            agent: None,
            model: None,
        });
    }

    let (w, h) = (80u16, 24u16);
    app.set_test_size(w, h);
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();

    // Scroll far up and let the pill settle (wheel notches spaced beyond the
    // 50 ms debounce, like a real wheel).
    for _ in 0..6 {
        app.handle_mouse_event(CMouse {
            kind: CKind::ScrollUp,
            column: w / 2,
            row: h / 2,
            modifiers: KeyModifiers::NONE,
        })
        .unwrap();
        terminal.draw(|f| app.render(f, 0.016)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(60));
    }
    let before = app
        .session_view
        .pill
        .area
        .expect("pill must be visible while scrolled away");

    // The agent loop starts: the spinner appears on the line above the
    // prompt, shrinking the transcript viewport by one row.
    app.state.status = crate::types::SessionStatus::Working;
    app.agent_spinner = Some(AgentSpinner::new(
        "Working",
        &app.theme,
        morpheus::setup::SpinnerStyle::Bass,
    ));
    terminal.draw(|f| app.render(f, 0.016)).unwrap();

    let after = app
        .session_view
        .pill
        .area
        .expect("pill must stay visible once the spinner appears");
    assert_eq!(
        after.y, before.y,
        "pill must not shift when the spinner appears"
    );
    assert_eq!(after.x, before.x, "pill must stay centered");
}

/// Prompt correction uses the same row as the loop spinner, but must yield
/// completely whenever the agent loop owns that row.
#[tokio::test]
async fn prompt_correction_spinner_yields_to_the_agent_loop_spinner() {
    use ratatui::{Terminal, backend::TestBackend};

    use crate::component::any_spinner::AnySpinner as AgentSpinner;

    let _home = HOME_LOCK.lock();
    isolate_home();

    let mut app = App::new("/tmp".to_string());
    let id = crate::session::store::generate_session_id();
    app.state.add_empty_session(id.clone(), "session".into(), 0);
    app.state.current_session_id = Some(id);
    app.prompt_view.input = "correct this text".into();
    app.prompt_correction_active = true;
    app.prompt_correction_spinner = Some(AgentSpinner::new(
        "",
        &app.theme,
        morpheus::setup::SpinnerStyle::Bass,
    ));

    let (w, h) = (80u16, 24u16);
    app.set_test_size(w, h);
    let prompt_area = app.compute_prompt_area().unwrap();
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|frame| app.render(frame, 0.016)).unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(!rendered.contains("correcting"));
    // The empty session centers the prompt, so the spinner must begin relative
    // to that narrow prompt area rather than the full session width - and one
    // row above the prompt's control band, which owns the rows under it.
    let correction_spinner_x = prompt_area.x + SPINNER_X_OFFSET;
    let spinner_y = prompt_area
        .y
        .saturating_sub(crate::component::prompt::CONTROL_BAND_H + 1);
    assert_ne!(
        terminal
            .backend()
            .buffer()
            .cell((correction_spinner_x, spinner_y))
            .map(|cell| cell.symbol()),
        Some(" ")
    );

    app.state.status = crate::types::SessionStatus::Working;
    app.agent_spinner = Some(AgentSpinner::new(
        "Working",
        &app.theme,
        morpheus::setup::SpinnerStyle::Bass,
    ));
    terminal.draw(|frame| app.render(frame, 0.016)).unwrap();
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();

    assert!(rendered.contains("Working"));
}

/// A finalized answer keeps its voice controls while the NEXT answer streams:
/// only the message currently being written withholds them, so the speak
/// button of an earlier answer no longer vanishes for the whole turn.
#[cfg(feature = "speak")]
#[tokio::test]
async fn finalized_speak_controls_survive_while_the_next_answer_streams() {
    let _guard = HOME_LOCK.lock();
    isolate_home();

    let mut app = App::new("/tmp".to_string());
    app.state.add_empty_session("s1".into(), "t".into(), 0);
    app.state.current_session_id = Some("s1".into());
    if let Some(session) = app.state.current_session_mut() {
        for (id, text) in [("msg-0", "the finished answer"), ("msg-1", "partial")] {
            session.messages.push(crate::types::Message {
                id: id.into(),
                role: crate::types::MessageRole::Assistant,
                parts: vec![crate::types::Part::Text(crate::types::TextPart {
                    text: text.into(),
                    synthetic: false,
                })],
                created_at: 0,
                agent: None,
                model: None,
            });
        }
    }
    app.speech.set_targets(
        "s1",
        vec![crate::speech::VoiceTarget {
            slot: 0,
            closure_id: Some(1),
            text: "the finished answer".into(),
            audio: Some("/tmp/a.wav".into()),
        }],
    );

    app.state.status = crate::types::SessionStatus::Working;
    assert!(
        app.speech_controls_visible(),
        "a finalized answer keeps its controls while the agent works"
    );

    // Only the streaming message is withheld; the finished one still shows.
    app.replies.insert(
        "s1".into(),
        morpheus::session::reply::ReplyAttempt::for_message("msg-1"),
    );
    assert_eq!(app.streaming_answer_slot(), Some(1));

    // A stream owned by another session suppresses nothing in this one.
    app.replies.clear();
    app.replies.insert(
        "other".into(),
        morpheus::session::reply::ReplyAttempt::for_message("msg-1"),
    );
    assert_eq!(app.streaming_answer_slot(), None);
}

/// The prompt is the split's ONE mode surface: its existing indicator names
/// the FOCUSED pane's own mode (Tab on the pane gives it Ask, the session
/// mode stays Build) and returns to the session mode once the pane loses
/// the focus. No pane header paints a mode badge of its own.
#[tokio::test]
async fn prompt_mode_indicator_follows_the_focused_pane() {
    use crossterm::event::{KeyCode, KeyModifiers};
    use morpheus::harness::Mode;
    use ratatui::{Terminal, backend::TestBackend};

    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.state.add_empty_session("t".into(), "t".into(), 0);
    app.state.current_session_id = Some("t".into());
    app.set_test_size(100, 30);
    app.open_agents_split(vec![crate::ui::agents_picker::AgentPick {
        name: "claude".into(),
        instances: 1,
    }]);
    assert_eq!(app.state.mode, Mode::Build);

    // Tab on the focused pane gives THAT pane the next mode; the session's
    // own mode is untouched.
    app.process_key_event(super::mod_key(KeyCode::Tab, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.state.mode, Mode::Build);
    assert_eq!(
        app.agents_split.as_ref().unwrap().panes[0].harness_mode,
        Some(Mode::Ask)
    );

    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    let prompt_text = |app: &mut App, terminal: &mut Terminal<TestBackend>| {
        terminal.draw(|frame| app.render(frame, 0.0)).unwrap();
        let area = app.compute_prompt_area().expect("a session prompt area");
        let buf = terminal.backend().buffer();
        (area.y..area.bottom())
            .map(|y| {
                (area.x..area.right())
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let focused = prompt_text(&mut app, &mut terminal);
    assert!(
        focused.contains("Ask") && !focused.contains("Build"),
        "the prompt names the focused pane's mode: {focused:?}"
    );

    // Alt+0 unfocuses every pane: the prompt is the main agent's again.
    app.process_key_event(super::mod_key(KeyCode::Char('0'), KeyModifiers::ALT))
        .unwrap();
    let unfocused = prompt_text(&mut app, &mut terminal);
    assert!(
        unfocused.contains("Build") && !unfocused.contains("Ask"),
        "unfocused, the prompt is back to the session mode: {unfocused:?}"
    );
}

/// Manager and Command never reach a pane, so opening `/agents` from one of
/// them starts every fresh pane in Yolo - never in the workspace mode - and
/// the card/profile reports that same mode.
/// The internal morpheus pane is an agent instance like any other: the
/// manager must see a card for it (mode, model, tools), not just its name in
/// the availability list.
#[tokio::test]
async fn morpheus_pane_reaches_the_agent_cards() {
    use morpheus::harness::Mode;

    let _guard = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.state.add_empty_session("t".into(), "t".into(), 0);
    app.state.current_session_id = Some("t".into());
    app.state.mode = Mode::Manager;
    app.llm_config.model = Some("auto".into());
    app.open_agents_split(vec![crate::ui::agents_picker::AgentPick {
        name: "morpheus".into(),
        instances: 1,
    }]);

    let split = app.agents_split.as_ref().unwrap();
    let profile = app.pane_profile(split, 0).unwrap();
    assert_eq!(profile.id, "morpheus");
    assert_eq!(profile.agent, "morpheus");
    assert_eq!(profile.mode, "Yolo");
    assert_eq!(
        profile.model.as_deref(),
        Some("auto"),
        "a Morpheus pane's card names the model its turns run on"
    );

    let cards = morpheus::agent_profiles::render_cards(&[profile]).unwrap();
    assert!(cards.contains("**morpheus**"), "{cards}");
    assert!(cards.contains("mode Yolo"), "{cards}");
}

#[tokio::test]
async fn panes_created_in_workspace_modes_start_in_yolo() {
    use morpheus::harness::Mode;

    let _guard = HOME_LOCK.lock();
    isolate_home();
    for session_mode in [Mode::Manager, Mode::Command] {
        let mut app = App::new("/tmp".to_string());
        app.state.add_empty_session("t".into(), "t".into(), 0);
        app.state.current_session_id = Some("t".into());
        app.state.mode = session_mode;
        app.open_agents_split(vec![crate::ui::agents_picker::AgentPick {
            name: "claude".into(),
            instances: 1,
        }]);

        let split = app.agents_split.as_ref().unwrap();
        assert_eq!(
            split.panes[0].harness_mode,
            Some(Mode::Yolo),
            "a pane created in {session_mode:?} starts in Yolo"
        );
        let profile = app.pane_profile(split, 0).unwrap();
        assert_eq!(profile.mode, "Yolo", "the card reports the pane's mode");
    }
}

/// The control band's only focus is hover: it rests at its shorter height
/// and grows to its full height while the cursor is on it.
#[tokio::test]
async fn control_band_rests_short_and_grows_while_hovered() {
    use ratatui::{Terminal, backend::TestBackend};

    use crate::component::prompt::{CONTROL_BAND_FOCUS_H, CONTROL_BAND_H, CONTROL_BAND_INSET};

    let _home = HOME_LOCK.lock();
    isolate_home();
    let mut app = App::new("/tmp".to_string());
    app.state.add_empty_session("band".into(), "band".into(), 0);
    app.state.current_session_id = Some("band".into());
    app.set_test_size(100, 30);

    let prompt_area = app.compute_prompt_area().unwrap();
    let band_left = prompt_area.x + CONTROL_BAND_INSET;
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();

    // Cursor parked away from the band: the resting height.
    app.last_mouse_x = 0;
    app.last_mouse_y = 0;
    assert_eq!(
        app.prompt_band_h(),
        CONTROL_BAND_H,
        "the band rests short without the cursor"
    );

    // Cursor on the band's own row: the full height, drawn above the box.
    app.last_mouse_x = band_left;
    app.last_mouse_y = prompt_area.y - 1;
    assert_eq!(
        app.prompt_band_h(),
        CONTROL_BAND_FOCUS_H,
        "hovering the band lifts it to its full height"
    );
    terminal.draw(|frame| app.render(frame, 0.016)).unwrap();
    for y in prompt_area.y - CONTROL_BAND_FOCUS_H..prompt_area.y {
        assert_eq!(
            terminal
                .backend()
                .buffer()
                .cell((band_left, y))
                .map(|cell| cell.symbol()),
            Some("│"),
            "focused band rail at y={y}"
        );
    }

    // One column outside the band's inset span: back to the resting height.
    app.last_mouse_x = prompt_area.x + 1;
    assert_eq!(
        app.prompt_band_h(),
        CONTROL_BAND_H,
        "the box's own rail is not the band"
    );
}
