use super::*;

use crate::game::DEFAULT_ITERS;
use crate::ui::config::{
    COMPARE_FIELD_IDS, CONNECT_FIELD_IDS, DEFAULT_COMPARE_GAMES, DEFAULT_LISTEN, TUNE_FIELD_IDS,
};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

fn test_dashboard() -> Dashboard {
    Dashboard::new(
        TuiConfig::default(),
        None,
        PathBuf::from("/tmp/haipa_engine"),
    )
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
}

fn press(app: &mut Dashboard, code: KeyCode) -> SetupAction {
    app.handle_setup_key(&key(code))
}

fn press_char(app: &mut Dashboard, ch: char) -> SetupAction {
    app.handle_setup_key(&key(KeyCode::Char(ch)))
}

fn render_buffer(width: u16, height: u16, app: &mut Dashboard) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal
        .draw(|frame| render_dashboard(frame, frame.area(), app))
        .unwrap();
    terminal.backend().buffer().clone()
}

fn buffer_text(buffer: &Buffer) -> String {
    let mut text = String::new();
    for y in 0..buffer.area.height {
        for x in 0..buffer.area.width {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text
}

#[test]
fn field_definitions_match_config_field_ids() {
    assert_eq!(
        TUNE_FIELDS.iter().map(|field| field.id).collect::<Vec<_>>(),
        TUNE_FIELD_IDS
    );
    assert_eq!(
        COMPARE_FIELDS
            .iter()
            .map(|field| field.id)
            .collect::<Vec<_>>(),
        COMPARE_FIELD_IDS
    );
    assert_eq!(
        CONNECT_FIELDS
            .iter()
            .map(|field| field.id)
            .collect::<Vec<_>>(),
        CONNECT_FIELD_IDS
    );
    let config = TuiConfig::default();
    for page in Page::ALL {
        for field in page_fields(page) {
            let text = field_value(&config, page, field.id);
            assert_ne!(field.label, "");
            if field.kind == FieldKind::Toggle {
                assert!(text == "yes" || text == "no");
            }
        }
    }
    assert_eq!(field_value(&config, Page::Tune, "position_start"), "0.3");
    assert_eq!(
        field_value(&config, Page::Connect, "address"),
        DEFAULT_LISTEN
    );
    assert_eq!(
        field_value(&config, Page::Compare, "games"),
        DEFAULT_COMPARE_GAMES.to_string()
    );
}

#[test]
fn page_switching_resets_focus_and_scroll() {
    let mut app = test_dashboard();
    app.move_focus(5);
    app.scroll = 3;
    assert_eq!(app.page, Page::Tune);
    assert_eq!(press_char(&mut app, '2'), SetupAction::None);
    assert_eq!(app.page, Page::Compare);
    assert_eq!(app.focus, 0);
    assert_eq!(app.scroll, 0);
    assert_eq!(press_char(&mut app, '3'), SetupAction::None);
    assert_eq!(app.page, Page::Connect);
    assert_eq!(press(&mut app, KeyCode::Tab), SetupAction::None);
    assert_eq!(app.page, Page::Tune);
    assert_eq!(press(&mut app, KeyCode::BackTab), SetupAction::None);
    assert_eq!(app.page, Page::Connect);
    assert_eq!(press_char(&mut app, '1'), SetupAction::None);
    assert_eq!(app.page, Page::Tune);
}

#[test]
fn focus_navigation_wraps_and_keeps_focus_visible() {
    let mut app = test_dashboard();
    app.form_visible_rows = 4;
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.focus, 5);
    assert!(app.scroll <= app.focus && app.focus < app.scroll + 4);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.focus, 4);
    press_char(&mut app, 'j');
    assert_eq!(app.focus, 5);
    press_char(&mut app, 'k');
    assert_eq!(app.focus, 4);
    for _ in 0..5 {
        press(&mut app, KeyCode::Up);
    }
    assert_eq!(app.focus, 14);
    assert_eq!(app.scroll, 11);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.focus, 0);
    assert_eq!(app.scroll, 0);
}

#[test]
fn editing_text_commits_cancels_and_deletes() {
    let mut app = test_dashboard();
    assert_eq!(press(&mut app, KeyCode::Down), SetupAction::None);
    assert_eq!(press(&mut app, KeyCode::Down), SetupAction::None);
    assert_eq!(app.focus, 2);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "8");
    press(&mut app, KeyCode::Backspace);
    press_char(&mut app, '1');
    press_char(&mut app, '6');
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.anchors, 16);
    assert!(app.editing.is_none());
    press(&mut app, KeyCode::Enter);
    press_char(&mut app, '9');
    press(&mut app, KeyCode::Esc);
    assert!(app.editing.is_none());
    assert_eq!(app.config.tune.anchors, 16);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Backspace);
    press_char(&mut app, 'x');
    press(&mut app, KeyCode::Enter);
    assert!(app.editing.is_some());
    let status = app.status.as_ref().unwrap();
    assert_eq!(status.kind, StatusKind::Error);
    assert!(status.text.contains("anchors"), "{}", status.text);
    press(&mut app, KeyCode::Esc);
    assert!(app.editing.is_none());
    assert_eq!(app.config.tune.anchors, 16);
}

#[test]
fn optional_and_float_fields_parse_and_keep_defaults() {
    let mut app = test_dashboard();
    press(&mut app, KeyCode::Enter);
    press_char(&mut app, '4');
    press_char(&mut app, '2');
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.threads, Some(42));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.threads, None);
    app.focus = 7;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "0.3");
    for _ in 0..3 {
        press(&mut app, KeyCode::Backspace);
    }
    for ch in "0.55".chars() {
        press_char(&mut app, ch);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.position_start, 0.55);
    press(&mut app, KeyCode::Enter);
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    for ch in "NaN".chars() {
        press_char(&mut app, ch);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.editing.is_some());
    assert!(app.status.as_ref().unwrap().text.contains("finite"));
}

#[test]
fn q_r_and_question_mark_are_text_while_editing() {
    let mut app = test_dashboard();
    app.focus = 5;
    press(&mut app, KeyCode::Enter);
    assert_eq!(press_char(&mut app, 'q'), SetupAction::None);
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    assert_eq!(press_char(&mut app, '?'), SetupAction::None);
    assert_eq!(app.page, Page::Tune);
    assert!(!app.help_visible);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "defaultsqr?");
    assert_eq!(press(&mut app, KeyCode::Tab), SetupAction::None);
    assert_eq!(app.page, Page::Tune);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "defaultsqr?");
    press(&mut app, KeyCode::Esc);
    assert!(app.editing.is_none());
    assert_eq!(app.config.tune.center, "defaults");
}

#[test]
fn toggles_platforms_and_ctrl_s_save_action() {
    let mut app = test_dashboard();
    app.focus = 10;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.platform, Platform::Botris);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.config.tune.platform, Platform::Io);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.config.tune.platform, Platform::Botris);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.config.tune.platform, Platform::Toj);
    app.focus = 11;
    press(&mut app, KeyCode::Enter);
    assert!(app.config.tune.serve);
    press_char(&mut app, ' ');
    assert!(!app.config.tune.serve);
    assert_eq!(app.handle_setup_key(&ctrl('s')), SetupAction::Save);
    assert_eq!(app.handle_setup_key(&ctrl('c')), SetupAction::Quit);
    assert_eq!(press_char(&mut app, 'q'), SetupAction::Quit);
    assert_eq!(press_char(&mut app, '?'), SetupAction::None);
    assert!(app.help_visible);
    assert_eq!(press_char(&mut app, '?'), SetupAction::None);
    assert!(!app.help_visible);
}

#[test]
fn ctrl_s_while_editing_commits_and_returns_save() {
    let mut app = test_dashboard();
    press(&mut app, KeyCode::Enter);
    press_char(&mut app, '7');
    assert_eq!(app.handle_setup_key(&ctrl('s')), SetupAction::Save);
    assert_eq!(app.config.tune.threads, Some(7));
    assert!(app.editing.is_none());
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Backspace);
    press_char(&mut app, 'z');
    assert_eq!(app.handle_setup_key(&ctrl('s')), SetupAction::None);
    assert!(app.editing.is_some());
    assert_eq!(app.status.as_ref().unwrap().kind, StatusKind::Error);
}

#[test]
fn run_key_validates_the_active_page_before_starting() {
    let mut app = test_dashboard();
    assert_eq!(press_char(&mut app, 'r'), SetupAction::Start(Page::Tune));
    app.config.tune.anchors = 0;
    app.config.tune.reserve = Some(2);
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    let status = app.status.as_ref().unwrap();
    assert!(status.text.contains("cannot start"), "{}", status.text);
    assert!(
        status.text.contains("anchors: must be at least 1"),
        "{}",
        status.text
    );
    assert!(
        status.text.contains("reserve: requires listen"),
        "{}",
        status.text
    );
    press_char(&mut app, '2');
    app.config.compare.games = 0;
    app.config.compare.reserve = Some(2);
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    assert!(app
        .status
        .as_ref()
        .unwrap()
        .text
        .contains("games: must be at least 1"));
    assert!(app
        .status
        .as_ref()
        .unwrap()
        .text
        .contains("reserve: requires listen"));
    press_char(&mut app, '3');
    app.config.connect.address = "bad".to_string();
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    assert!(app.status.as_ref().unwrap().text.contains("address"));
    app.config.connect.address = DEFAULT_LISTEN.to_string();
    assert_eq!(press_char(&mut app, 'r'), SetupAction::Start(Page::Connect));
    assert_eq!(
        press(&mut app, KeyCode::F(5)),
        SetupAction::Start(Page::Connect)
    );
}

#[test]
fn render_setup_shows_tabs_warning_status_and_help_footer() {
    let mut app = Dashboard::new(
        TuiConfig::default(),
        Some("old preferences were migrated".to_string()),
        PathBuf::from("/opt/haipa_engine"),
    );
    app.set_status(
        StatusKind::Error,
        "cannot start: anchors: must be at least 1",
    );
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("haipa-tune"), "{text}");
    assert!(text.contains("[1 Tune]"), "{text}");
    assert!(text.contains("2 Compare"), "{text}");
    assert!(text.contains("3 Connect"), "{text}");
    assert!(text.contains("engine: /opt/haipa_engine"), "{text}");
    assert!(text.contains("Tune settings"), "{text}");
    assert!(text.contains("threads"), "{text}");
    assert!(text.contains("(default)"), "{text}");
    assert!(text.contains("matches per anchor"), "{text}");
    assert!(
        text.contains("warning: old preferences were migrated"),
        "{text}"
    );
    assert!(
        text.contains("error: cannot start: anchors: must be at least 1"),
        "{text}"
    );
    assert!(text.contains("Up/Down move"), "{text}");
    assert!(text.contains("r run"), "{text}");
    assert!(text.contains("Ctrl+S save"), "{text}");
    assert!(text.contains("? help"), "{text}");
    press_char(&mut app, '?');
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("Keys"), "{text}");
    assert!(text.contains("move field focus"), "{text}");
    assert!(text.contains("close help"), "{text}");
    assert!(
        text.contains("warning: old preferences were migrated"),
        "{text}"
    );
    app.focus = 2;
    press(&mut app, KeyCode::Enter);
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("Enter commit"), "{text}");
    assert!(text.contains("Esc cancel"), "{text}");
    assert!(text.contains("Backspace delete"), "{text}");
}

#[test]
fn form_scrolls_when_more_fields_than_height() {
    let mut app = test_dashboard();
    let buffer = render_buffer(80, 12, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("fields 1-"), "{text}");
    assert!(text.contains("threads"), "{text}");
    assert!(!text.contains("log file"), "{text}");
    for _ in 0..14 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.focus, 14);
    let buffer = render_buffer(80, 12, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("log file"), "{text}");
    assert!(text.contains("reserve"), "{text}");
    assert!(text.contains("fields 10-15 of 15"), "{text}");
}

#[test]
fn narrow_and_tiny_renders_do_not_panic() {
    let mut app = test_dashboard();
    app.set_status(
        StatusKind::Error,
        "a long error message that needs wrapping across several narrow lines to fit",
    );
    for (width, height) in [(1, 1), (10, 4), (20, 8), (40, 12), (60, 18)] {
        let _ = render_buffer(width, height, &mut app);
        app.help_visible = true;
        let _ = render_buffer(width, height, &mut app);
        app.help_visible = false;
        app.focus = 2;
        press(&mut app, KeyCode::Enter);
        let _ = render_buffer(width, height, &mut app);
        press(&mut app, KeyCode::Esc);
        app.focus = 0;
    }
}

#[test]
fn config_helpers_build_match_options_theta_and_seeds() {
    let defaults = vec![1.0, 2.0, 3.0];
    assert_eq!(build_match_options(None).unwrap().iters, DEFAULT_ITERS);
    assert_eq!(build_match_options(Some(250)).unwrap().iters, 250);
    assert!(build_match_options(Some(0)).is_err());
    assert!(build_match_options(Some(100_001)).is_err());
    assert!(optional_theta_spec("defaults", &defaults)
        .unwrap()
        .is_none());
    assert_eq!(
        optional_theta_spec("zero", &defaults).unwrap(),
        Some(vec![0.0; 3])
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("theta.bin");
    crate::theta::write_theta(&path, &[4.0, 5.0, 6.0]).unwrap();
    let specs = path.to_str().unwrap();
    assert_eq!(
        optional_theta_spec(specs, &defaults).unwrap(),
        Some(vec![4.0, 5.0, 6.0])
    );
    assert_eq!(
        required_theta_spec("defaults", &defaults).unwrap(),
        defaults
    );
    assert_eq!(
        required_theta_spec(specs, &defaults).unwrap(),
        vec![4.0, 5.0, 6.0]
    );
    assert!(required_theta_spec("missing.bin", &defaults).is_err());
    let bad = dir.path().join("bad.bin");
    crate::theta::write_theta(&bad, &[1.0, 2.0]).unwrap();
    assert!(optional_theta_spec(bad.to_str().unwrap(), &defaults).is_err());
    assert_eq!(seed_list("").unwrap(), None);
    assert_eq!(seed_list("  ").unwrap(), None);
    assert_eq!(seed_list("5, 6,7").unwrap(), Some(vec![5, 6, 7]));
    assert!(seed_list("5,,6").is_err());
    assert_eq!(resolve_listen(false, "bad", None).unwrap(), (None, None));
    assert!(resolve_listen(false, "127.0.0.1:4321", Some(2)).is_err());
    assert_eq!(
        resolve_listen(true, "127.0.0.1:4321", Some(2)).unwrap(),
        (Some("127.0.0.1:4321".to_string()), Some(2))
    );
    assert!(resolve_listen(true, "bad", None).is_err());
    assert!(resolve_listen(true, "127.0.0.1:4321", Some(0)).is_err());
}
