use super::*;

use std::fs;

use crate::game::runner::default_threads;
use crate::game::DEFAULT_BUDGET;
use crate::ui::config::{
    COMPARE_FIELD_IDS, CONNECT_FIELD_IDS, DEFAULT_COMPARE_GAMES, DEFAULT_ENGINES_DIR,
    DEFAULT_LISTEN, SHARED_FIELD_IDS, TUNE_FIELD_IDS,
};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

fn test_dashboard() -> Dashboard {
    Dashboard::new(TuiConfig::default(), None, None)
}

#[cfg(unix)]
fn write_executable(dir: &std::path::Path, name: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, b"engine").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(not(unix))]
fn write_executable(dir: &std::path::Path, name: &str) {
    fs::write(dir.join(name), b"engine").unwrap();
}

fn engines_config(dir: &std::path::Path) -> TuiConfig {
    TuiConfig {
        engines_dir: dir.to_string_lossy().into_owned(),
        ..TuiConfig::default()
    }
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
    assert_eq!(SHARED_FIELDS[0].id, "engines_dir");
    assert_eq!(SHARED_FIELDS[1].id, "engine");
    assert_eq!(
        SHARED_FIELDS[2..]
            .iter()
            .map(|field| field.id)
            .collect::<Vec<_>>(),
        SHARED_FIELD_IDS
    );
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
            assert!(!field.label.is_empty());
            assert!(
                field.label.chars().next().is_some_and(char::is_uppercase),
                "{}",
                field.label
            );
            assert!(!field.hint.is_empty());
            if field.kind == FieldKind::Toggle {
                assert!(text == "Yes" || text == "No");
            }
        }
    }
    assert_eq!(
        field_value(&config, Page::Shared, "engines_dir"),
        DEFAULT_ENGINES_DIR
    );
    assert_eq!(field_value(&config, Page::Tune, "position_start"), "0.3");
    assert_eq!(
        field_value(&config, Page::Connect, "address"),
        DEFAULT_LISTEN
    );
    assert_eq!(
        field_value(&config, Page::Compare, "games"),
        DEFAULT_COMPARE_GAMES.to_string()
    );
    assert_eq!(
        field_value(&config, Page::Shared, "budget"),
        DEFAULT_BUDGET.to_string()
    );
    assert_eq!(
        field_value(&config, Page::Shared, "reserve"),
        default_threads().to_string()
    );
    assert_eq!(
        field_value(&config, Page::Tune, "threads"),
        default_threads().to_string()
    );
    assert_eq!(field_value(&config, Page::Tune, "anchors"), "5");
    assert_eq!(field_value(&config, Page::Tune, "matches_per_anchor"), "2");
    assert_eq!(field_value(&config, Page::Tune, "adaptive"), "Yes");
    assert_eq!(
        field_value(&config, Page::Tune, "max_matches_per_anchor"),
        "4"
    );
    assert_eq!(field_value(&config, Page::Tune, "promote_cap"), "1");
    assert_eq!(
        field_value(&config, Page::Connect, "workers"),
        default_threads().to_string()
    );
    assert_eq!(
        field_value(&config, Page::Connect, "reserve"),
        default_threads().to_string()
    );
    let mut configured = TuiConfig::default();
    configured.connect.workers = Some(4);
    assert_eq!(field_value(&configured, Page::Connect, "reserve"), "4");
    configured.tune.threads = Some(4);
    assert_eq!(field_value(&configured, Page::Shared, "reserve"), "4");
}

#[test]
fn committing_unchanged_optional_field_preserves_unset_value() {
    let mut app = test_dashboard();
    app.switch_page(Page::Shared);
    app.focus = 6;
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.editing.as_ref().unwrap().buffer,
        default_threads().to_string()
    );
    assert_eq!(press(&mut app, KeyCode::Enter), SetupAction::None);
    assert!(app.editing.is_none());
    assert_eq!(app.config.shared.reserve, None);
    assert!(app.config.shared.validate().is_ok());
}

#[test]
fn small_dashboard_preserves_edit_error_over_hint() {
    let mut app = test_dashboard();
    app.focus = 0;
    press(&mut app, KeyCode::Enter);
    press_char(&mut app, 'x');
    press(&mut app, KeyCode::Enter);
    assert!(app.editing.is_some());
    let text = buffer_text(&render_buffer(40, 12, &mut app));
    assert!(text.contains("error: Threads"), "{text}");
}

#[test]
fn save_validation_errors_use_field_labels() {
    let mut app = test_dashboard();
    app.config.compare.games = 0;
    app.save_preferences();
    let status = app.status.as_ref().unwrap();
    assert_eq!(status.kind, StatusKind::Error);
    assert!(status.text.contains("Games:"), "{}", status.text);
    assert!(!status.text.contains("compare.games"), "{}", status.text);
}

#[test]
fn blocked_preferences_refuse_save_and_keep_warning() {
    let mut app = Dashboard::new(
        TuiConfig::default(),
        Some("malformed preferences".to_string()),
        None,
    );
    app.save_blocked = true;
    app.save_preferences();
    let status = app.status.as_ref().unwrap();
    assert_eq!(status.kind, StatusKind::Error);
    assert!(status.text.contains("left unchanged"), "{}", status.text);
    assert_eq!(app.load_warning.as_deref(), Some("malformed preferences"));
    let mut state = OperationState::new("run");
    runner::persist_board_preferences(&app.config, &mut state, true);
    assert!(
        state
            .logs()
            .iter()
            .any(|line| line.contains("left unchanged")),
        "{:?}",
        state.logs().iter().collect::<Vec<_>>()
    );
}

#[test]
fn cli_engine_flag_display_and_cycle_override_fields() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["alpha", "beta"] {
        write_executable(dir.path(), name);
    }
    let mut app = Dashboard::new(
        engines_config(dir.path()),
        None,
        Some(PathBuf::from("/opt/override")),
    );
    assert_eq!(
        app.field_value(Page::Compare, "engine_first"),
        "/opt/override"
    );
    assert_eq!(
        app.field_value(Page::Connect, "engine_second"),
        "/opt/override"
    );
    let flag = PathBuf::from("/opt/override");
    assert!(cycle_engine_field_with(
        &mut app.config,
        Page::Compare,
        "engine_first",
        true,
        Some(&flag)
    ));
    assert_eq!(app.config.compare.engine_first, "alpha");
    assert_eq!(app.field_value(Page::Compare, "engine_first"), "alpha");
    assert!(cycle_engine_field_with(
        &mut app.config,
        Page::Compare,
        "engine_first",
        false,
        Some(&flag)
    ));
    assert_eq!(app.config.compare.engine_first, "");
    assert_eq!(
        app.field_value(Page::Compare, "engine_first"),
        "/opt/override"
    );
}

#[test]
fn stopping_worker_blocks_new_run_until_joined() {
    let mut app = test_dashboard();
    app.stopping = Some(thread::spawn(|| {
        thread::sleep(Duration::from_millis(30));
        Ok(())
    }));
    app.start_run(Page::Tune);
    assert!(app.running.is_none());
    let status = app.status.as_ref().unwrap();
    assert_eq!(status.kind, StatusKind::Error);
    assert!(status.text.contains("still stopping"), "{}", status.text);
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.stopping.is_some() && Instant::now() < deadline {
        app.poll_stopping();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(app.stopping.is_none());
    assert_eq!(
        app.status.as_ref().unwrap().text,
        "previous operation stopped"
    );
}

#[test]
fn wait_for_worker_returns_unfinished_handle() {
    let mut handle = Some(thread::spawn(|| {
        thread::sleep(Duration::from_millis(50));
        Ok(())
    }));
    let leftover = wait_for_worker(&mut handle, Duration::from_millis(1));
    assert!(leftover.is_some());
    leftover.unwrap().join().unwrap().unwrap();
}

#[test]
fn effective_engine_selection_is_materialized() {
    let dir = tempfile::tempdir().unwrap();
    write_executable(dir.path(), "alpha");
    write_executable(dir.path(), "beta");
    let mut app = Dashboard::new(engines_config(dir.path()), None, None);
    app.materialize_engine_selection();
    assert_eq!(app.config.engine, "alpha");
    let mut flagged = Dashboard::new(
        engines_config(dir.path()),
        None,
        Some(PathBuf::from("/opt/flag")),
    );
    flagged.materialize_engine_selection();
    assert!(flagged.config.engine.is_empty());
}

#[cfg(unix)]
#[test]
fn invalid_unrelated_preferences_do_not_block_starting_operation() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let engine = dir.path().join("engine");
    fs::write(&engine, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&engine, fs::Permissions::from_mode(0o755)).unwrap();
    let mut config = engines_config(dir.path());
    config.board.rate = 30.05;
    config.compare.games = 0;
    let mut app = Dashboard::new(config, None, None);
    app.page = Page::Tune;
    app.start_run(Page::Tune);
    assert!(app.running.is_some(), "{:?}", app.status);
    assert!(app
        .load_warning
        .as_ref()
        .is_some_and(|warning| warning.contains("cannot save preferences")));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !app.running.as_ref().is_some_and(|running| running.finished) && Instant::now() < deadline
    {
        app.poll_running();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(app.running.as_ref().is_some_and(|running| running.finished));
}

#[test]
fn page_switching_resets_focus_and_scroll() {
    let mut app = test_dashboard();
    app.move_focus(5);
    app.scroll = 3;
    assert_eq!(app.page, Page::Tune);
    assert_eq!(press_char(&mut app, '2'), SetupAction::None);
    assert_eq!(app.page, Page::Connect);
    assert_eq!(app.focus, 0);
    assert_eq!(app.scroll, 0);
    assert_eq!(press_char(&mut app, '3'), SetupAction::None);
    assert_eq!(app.page, Page::Compare);
    assert_eq!(press_char(&mut app, '4'), SetupAction::None);
    assert_eq!(app.page, Page::Shared);
    assert_eq!(press(&mut app, KeyCode::Tab), SetupAction::None);
    assert_eq!(app.page, Page::Tune);
    assert_eq!(press(&mut app, KeyCode::BackTab), SetupAction::None);
    assert_eq!(app.page, Page::Shared);
    assert_eq!(press_char(&mut app, '1'), SetupAction::None);
    assert_eq!(app.page, Page::Tune);
}

#[test]
fn focus_navigation_wraps_and_keeps_focus_visible() {
    let mut app = test_dashboard();
    app.switch_page(Page::Tune);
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
    assert_eq!(app.focus, 11);
    assert_eq!(app.scroll, 8);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.focus, 0);
    assert_eq!(app.scroll, 0);
}

#[test]
fn editing_text_commits_cancels_and_deletes() {
    let mut app = test_dashboard();
    app.switch_page(Page::Tune);
    app.focus = 1;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "5");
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
    assert!(status.text.contains("Anchors"), "{}", status.text);
    press(&mut app, KeyCode::Esc);
    assert!(app.editing.is_none());
    assert_eq!(app.config.tune.anchors, 16);
}

fn clear_edit(app: &mut Dashboard) {
    let count = app
        .editing
        .as_ref()
        .map(|editing| editing.buffer.chars().count())
        .unwrap_or(0);
    for _ in 0..count {
        press(app, KeyCode::Backspace);
    }
}

#[test]
fn optional_and_float_fields_parse_and_keep_defaults() {
    let mut app = test_dashboard();
    app.switch_page(Page::Tune);
    app.focus = 0;
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.editing.as_ref().unwrap().buffer,
        default_threads().to_string()
    );
    clear_edit(&mut app);
    press_char(&mut app, '4');
    press_char(&mut app, '2');
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.threads, Some(42));
    press(&mut app, KeyCode::Enter);
    clear_edit(&mut app);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.threads, None);
    assert_eq!(
        field_value(&app.config, Page::Tune, "threads"),
        default_threads().to_string()
    );
    app.focus = 5;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "1");
    clear_edit(&mut app);
    press(&mut app, KeyCode::Enter);
    assert!(app.editing.is_none());
    assert_eq!(app.config.tune.promote_cap, None);
    assert!(app.config.tune.validate().is_ok());
    app.focus = 8;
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
fn adaptive_toggle_and_max_matches_field_edit_tune_preferences() {
    let mut app = test_dashboard();
    app.switch_page(Page::Tune);
    app.focus = 3;
    press(&mut app, KeyCode::Enter);
    assert!(!app.config.tune.adaptive);
    assert_eq!(field_value(&app.config, Page::Tune, "adaptive"), "No");
    press_char(&mut app, ' ');
    assert!(app.config.tune.adaptive);
    app.focus = 4;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "4");
    clear_edit(&mut app);
    press_char(&mut app, '8');
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.max_matches_per_anchor, 8);
    assert_eq!(
        field_value(&app.config, Page::Tune, "max_matches_per_anchor"),
        "8"
    );
    assert!(app.config.tune.validate().is_ok());
    app.focus = 2;
    press(&mut app, KeyCode::Enter);
    clear_edit(&mut app);
    press_char(&mut app, '1');
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.matches_per_anchor, 1);
    assert!(app.config.tune.validate().is_err());
}

#[test]
fn q_r_and_question_mark_are_text_while_editing() {
    let mut app = test_dashboard();
    app.switch_page(Page::Tune);
    app.focus = 6;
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
    app.switch_page(Page::Shared);
    app.focus = 2;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.shared.platform, Platform::Botris);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.config.shared.platform, Platform::Io);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.config.shared.platform, Platform::Botris);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.config.shared.platform, Platform::Toj);
    app.focus = 4;
    press(&mut app, KeyCode::Enter);
    assert!(app.config.shared.serve);
    press_char(&mut app, ' ');
    assert!(!app.config.shared.serve);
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
    app.switch_page(Page::Tune);
    app.focus = 0;
    press(&mut app, KeyCode::Enter);
    clear_edit(&mut app);
    press_char(&mut app, '7');
    assert_eq!(app.handle_setup_key(&ctrl('s')), SetupAction::Save);
    assert_eq!(app.config.tune.threads, Some(7));
    assert!(app.editing.is_none());
    press(&mut app, KeyCode::Enter);
    clear_edit(&mut app);
    press_char(&mut app, 'z');
    assert_eq!(app.handle_setup_key(&ctrl('s')), SetupAction::None);
    assert!(app.editing.is_some());
    assert_eq!(app.status.as_ref().unwrap().kind, StatusKind::Error);
}

#[test]
fn run_key_validates_the_active_page_before_starting() {
    let mut app = test_dashboard();
    assert_eq!(app.page, Page::Tune);
    assert_eq!(press_char(&mut app, 'r'), SetupAction::Start(Page::Tune));
    press_char(&mut app, '4');
    assert_eq!(app.page, Page::Shared);
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    assert!(app
        .status
        .as_ref()
        .unwrap()
        .text
        .contains("Shared settings apply"));
    press_char(&mut app, '1');
    assert_eq!(app.page, Page::Tune);
    app.config.tune.anchors = 0;
    app.config.shared.reserve = Some(2);
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    let status = app.status.as_ref().unwrap();
    assert!(status.text.contains("cannot start"), "{}", status.text);
    assert!(
        status.text.contains("Anchors: must be at least 1"),
        "{}",
        status.text
    );
    assert!(
        status.text.contains("Host reserve: requires Serve enabled"),
        "{}",
        status.text
    );
    press_char(&mut app, '2');
    assert_eq!(app.page, Page::Connect);
    app.config.connect.address = "bad".to_string();
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    assert!(app.status.as_ref().unwrap().text.contains("Address"));
    app.config.connect.address = DEFAULT_LISTEN.to_string();
    assert_eq!(press_char(&mut app, 'r'), SetupAction::Start(Page::Connect));
    assert_eq!(
        press(&mut app, KeyCode::F(5)),
        SetupAction::Start(Page::Connect)
    );
    press_char(&mut app, '3');
    assert_eq!(app.page, Page::Compare);
    app.config.compare.games = 0;
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    let status = app.status.as_ref().unwrap();
    assert!(status.text.contains("cannot start"), "{}", status.text);
    assert!(
        status.text.contains("Games: must be at least 1"),
        "{}",
        status.text
    );
    assert!(
        status.text.contains("Host reserve: requires Serve enabled"),
        "{}",
        status.text
    );
    app.config.compare.games = 128;
    app.config.shared.reserve = None;
    assert_eq!(press_char(&mut app, 'r'), SetupAction::Start(Page::Compare));
}

#[test]
fn render_setup_shows_tabs_warning_status_and_help_footer() {
    let dir = tempfile::tempdir().unwrap();
    write_executable(dir.path(), "alpha");
    write_executable(dir.path(), "beta");
    let mut config = engines_config(dir.path());
    config.engine = "beta".to_string();
    let mut app = Dashboard::new(
        config,
        Some("old preferences were migrated".to_string()),
        None,
    );
    app.set_status(
        StatusKind::Error,
        "cannot start: anchors: must be at least 1",
    );
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("haipa-craft"), "{text}");
    assert!(text.contains("[1 Tune]"), "{text}");
    assert!(text.contains("2 Connect"), "{text}");
    assert!(text.contains("3 Compare"), "{text}");
    assert!(text.contains("4 Shared"), "{text}");
    assert!(text.contains("Tune settings"), "{text}");
    assert!(text.contains("Optimize theta parameters"), "{text}");
    assert!(
        text.contains(&format!(
            "engine: {} (engines)",
            dir.path().join("beta").display()
        )),
        "{text}"
    );
    assert!(text.contains("Threads"), "{text}");
    assert!(text.contains("Matches per anchor"), "{text}");
    assert!(text.contains("Adaptive"), "{text}");
    assert!(text.contains("Max matches/anchor"), "{text}");
    assert!(text.contains("Promote cap"), "{text}");
    assert!(text.contains("Center theta"), "{text}");
    assert!(!text.contains("(default)"), "{text}");
    assert!(text.contains("Hint — Worker threads"), "{text}");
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
    app.focus = 6;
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
    app.switch_page(Page::Tune);
    let buffer = render_buffer(80, 12, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("fields 1-"), "{text}");
    assert!(text.contains("Threads"), "{text}");
    assert!(!text.contains("Anchor output"), "{text}");
    for _ in 0..10 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.focus, 10);
    let buffer = render_buffer(80, 12, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("Anchor output"), "{text}");
    assert!(text.contains("State file"), "{text}");
    assert!(text.contains("of 12"), "{text}");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.focus, 11);
    let text = buffer_text(&render_buffer(80, 12, &mut app));
    assert!(text.contains("Score formula"), "{text}");
    assert!(text.contains("winrate + app"), "{text}");
}

#[test]
fn engine_selector_cycles_directory_binaries_and_cli_override_wins() {
    let dir = tempfile::tempdir().unwrap();
    write_executable(dir.path(), "alpha");
    write_executable(dir.path(), "beta");
    write_executable(dir.path(), "gamma");
    let config = engines_config(dir.path());
    let mut app = Dashboard::new(config, None, None);
    press_char(&mut app, '4');
    assert_eq!(app.page, Page::Shared);
    assert_eq!(selected_engine_name(&app.config), "alpha");
    assert_eq!(
        app.engine_choice(),
        Some((dir.path().join("alpha"), EngineSource::Engines))
    );
    app.focus = 1;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.engine, "beta");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.config.engine, "gamma");
    press(&mut app, KeyCode::Left);
    assert_eq!(app.config.engine, "beta");
    let buffer = render_buffer(120, 32, &mut app);
    let text = buffer_text(&buffer);
    assert!(
        text.contains(&format!(
            "engine: {} (engines)",
            dir.path().join("beta").display()
        )),
        "{text}"
    );
    assert!(
        text.contains("Hint — Selected stdio engine binary"),
        "{text}"
    );
    app.cli_engine = Some(PathBuf::from("/opt/override_engine"));
    assert_eq!(
        app.engine_choice(),
        Some((PathBuf::from("/opt/override_engine"), EngineSource::Flag))
    );
    assert_eq!(
        app.effective_engine().unwrap(),
        PathBuf::from("/opt/override_engine")
    );
    let buffer = render_buffer(120, 32, &mut app);
    assert!(
        buffer_text(&buffer).contains("engine: /opt/override_engine (flag)"),
        "{}",
        buffer_text(&buffer)
    );
}

#[test]
fn focused_field_hint_follows_the_selection() {
    let dir = tempfile::tempdir().unwrap();
    write_executable(dir.path(), "alpha");
    let config = engines_config(dir.path());
    let mut app = Dashboard::new(config, None, None);
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Hint — Worker threads"), "{text}");
    assert!(text.contains("Worker threads for local matches"), "{text}");
    press_char(&mut app, '4');
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(
        text.contains("Hint — Directory containing engine binaries"),
        "{text}"
    );
    press(&mut app, KeyCode::Down);
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(
        text.contains("Hint — Selected stdio engine binary"),
        "{text}"
    );
    press(&mut app, KeyCode::Down);
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(
        text.contains("Hint — Game platform for Tune and Compare"),
        "{text}"
    );
    press_char(&mut app, '1');
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Hint — Worker threads"), "{text}");
    press_char(&mut app, '2');
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Hint — Host address to join"), "{text}");
    press_char(&mut app, '3');
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Hint — First theta: defaults"), "{text}");
}

#[test]
fn tabs_show_descriptions_of_their_purpose() {
    let mut app = test_dashboard();
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Optimize theta parameters"), "{text}");
    press_char(&mut app, '2');
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Join a Tune or Compare host"), "{text}");
    press_char(&mut app, '3');
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Pit two theta files"), "{text}");
    press_char(&mut app, '4');
    let text = buffer_text(&render_buffer(120, 35, &mut app));
    assert!(text.contains("Configure settings shared"), "{text}");
}

#[test]
fn changing_engines_directory_clears_stale_selection_and_empty_dir_blocks_run() {
    let first = tempfile::tempdir().unwrap();
    write_executable(first.path(), "alpha");
    let second = tempfile::tempdir().unwrap();
    write_executable(second.path(), "beta");
    write_executable(second.path(), "gamma");
    let mut config = engines_config(first.path());
    config.engine = "alpha".to_string();
    config.compare.engine_first = "alpha".to_string();
    config.compare.engine_second = "beta".to_string();
    config.connect.engine_second = "alpha".to_string();
    assign_text(
        &mut config,
        Page::Shared,
        "engines_dir",
        second.path().to_str().unwrap(),
    )
    .unwrap();
    assert!(config.engine.is_empty());
    assert!(config.compare.engine_first.is_empty());
    assert_eq!(config.compare.engine_second, "beta");
    assert!(config.connect.engine_second.is_empty());
    assert_eq!(selected_engine_name(&config), "beta");
    assign_text(&mut config, Page::Shared, "engines_dir", "  ").unwrap();
    assert_eq!(config.engines_dir, DEFAULT_ENGINES_DIR);
    let empty = tempfile::tempdir().unwrap();
    let config = engines_config(empty.path());
    let mut app = Dashboard::new(config, None, None);
    app.switch_page(Page::Shared);
    assert!(app.engine_choice().is_none());
    let text = buffer_text(&render_buffer(100, 30, &mut app));
    assert!(text.contains("engine: no executables in"), "{text}");
    assert!(text.contains("No engine binaries"), "{text}");
    app.start_run(Page::Tune);
    assert!(app.running.is_none());
    let status = app.status.as_ref().unwrap();
    assert_eq!(status.kind, StatusKind::Error);
    assert!(
        status.text.contains("no executable engine binaries"),
        "{}",
        status.text
    );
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
        app.focus = 5;
        press(&mut app, KeyCode::Enter);
        let _ = render_buffer(width, height, &mut app);
        press(&mut app, KeyCode::Esc);
        app.focus = 0;
    }
}

#[test]
fn config_helpers_build_match_options_theta_and_seeds() {
    let defaults = vec![1.0, 2.0, 3.0];
    assert_eq!(build_match_options(None).unwrap().budget, DEFAULT_BUDGET);
    assert_eq!(build_match_options(Some(250)).unwrap().budget, 250);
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

#[test]
fn score_formula_field_edits_and_validates() {
    let mut app = test_dashboard();
    app.switch_page(Page::Tune);
    app.focus = 11;
    assert_eq!(
        field_value(&app.config, Page::Tune, "score_formula"),
        "winrate + app"
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.editing.as_ref().unwrap().buffer, "winrate + app");
    clear_edit(&mut app);
    for ch in "winrate + apl - b2b_break".chars() {
        press_char(&mut app, ch);
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.config.tune.score_formula, "winrate + apl - b2b_break");
    assert!(app.config.tune.validate().is_ok());
    press(&mut app, KeyCode::Enter);
    clear_edit(&mut app);
    for ch in "winrate + nope".chars() {
        press_char(&mut app, ch);
    }
    press(&mut app, KeyCode::Enter);
    assert!(app.editing.is_none());
    assert_eq!(app.config.tune.score_formula, "winrate + nope");
    assert_eq!(press_char(&mut app, 'r'), SetupAction::None);
    let status = app.status.as_ref().unwrap();
    assert!(status.text.contains("Score formula"), "{}", status.text);
}
