use std::fs;

use super::*;
use crate::progress::DiscardReporter;
use ratatui::backend::TestBackend;
use ratatui::Terminal;

fn dummy_reporter() -> Arc<dyn Reporter> {
    Arc::new(DiscardReporter)
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn ctrl(ch: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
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
fn tuner_compare_and_connect_configs_build_from_prefs() {
    let defaults = vec![1.0, 2.0];
    let reporter = dummy_reporter();
    let cancel = Arc::new(AtomicBool::new(false));
    let engine = PathBuf::from("/engine");
    let shared = SharedPrefs::default();
    let prefs = TunePrefs::default();
    let config = build_tuner_config(
        &shared,
        &prefs,
        engine.clone(),
        &defaults,
        reporter.clone(),
        cancel.clone(),
    )
    .unwrap();
    assert_eq!(config.platform, Platform::Toj);
    assert_eq!(config.engine_binary, engine);
    assert_eq!(config.threads, 0);
    assert_eq!(config.state_path, PathBuf::from("cmaes_state.json"));
    assert!(config.anchor_output.is_none());
    assert_eq!(config.match_options.iters, 100);
    assert_eq!(config.anchors, 8);
    assert_eq!(config.matches_per_anchor, 8);
    assert_eq!(config.promote_cap, 0);
    assert_eq!(config.position_start, 0.3);
    assert_eq!(config.seed, 1);
    assert!(config.center.is_none());
    assert!(config.anchor.is_none());
    assert!(config.generations.is_none());
    assert!(config.listen.is_none());
    assert!(config.reserve.is_none());
    assert!(Arc::ptr_eq(&config.cancel, &cancel));
    let dir = tempfile::tempdir().unwrap();
    let theta_path = dir.path().join("anchor.bin");
    crate::theta::write_theta(&theta_path, &[7.0, 8.0]).unwrap();
    let shared = SharedPrefs {
        platform: Platform::Io,
        iters: Some(250),
        serve: true,
        listen: "127.0.0.1:5000".to_string(),
        reserve: Some(3),
        log: "run.log".to_string(),
    };
    let tune = TunePrefs {
        threads: Some(4),
        anchors: 3,
        matches_per_anchor: 2,
        promote_cap: Some(1),
        center: "zero".to_string(),
        anchor: theta_path.to_str().unwrap().to_string(),
        position_start: 0.5,
        state: "state.json".to_string(),
        anchor_output: "out.bin".to_string(),
    };
    let config = build_tuner_config(
        &shared,
        &tune,
        engine.clone(),
        &defaults,
        reporter.clone(),
        cancel.clone(),
    )
    .unwrap();
    assert_eq!(config.platform, Platform::Io);
    assert_eq!(config.threads, 4);
    assert_eq!(config.match_options.iters, 250);
    assert_eq!(config.anchors, 3);
    assert_eq!(config.matches_per_anchor, 2);
    assert_eq!(config.promote_cap, 1);
    assert_eq!(config.center, Some(vec![0.0, 0.0]));
    assert_eq!(config.anchor, Some(vec![7.0, 8.0]));
    assert_eq!(config.position_start, 0.5);
    assert_eq!(config.state_path, PathBuf::from("state.json"));
    assert_eq!(config.anchor_output, Some(PathBuf::from("out.bin")));
    assert_eq!(config.listen, Some("127.0.0.1:5000".to_string()));
    assert_eq!(config.reserve, Some(3));
    let broken = TunePrefs {
        anchors: 0,
        ..TunePrefs::default()
    };
    assert!(build_tuner_config(
        &SharedPrefs::default(),
        &broken,
        engine.clone(),
        &defaults,
        reporter.clone(),
        cancel.clone()
    )
    .is_err());
    let compare = ComparePrefs::default();
    let config = build_compare_config(
        &SharedPrefs::default(),
        &compare,
        engine.clone(),
        &defaults,
        reporter.clone(),
        cancel.clone(),
    )
    .unwrap();
    assert_eq!(config.games, 128);
    assert_eq!(config.first_theta, defaults);
    assert_eq!(config.second_theta, defaults);
    assert!(config.seeds.is_none());
    assert_eq!(config.match_options.iters, 100);
    assert_eq!(config.threads, 0);
    assert!(config.listen.is_none());
    let shared = SharedPrefs {
        platform: Platform::Botris,
        iters: Some(300),
        serve: true,
        listen: "0.0.0.0:4400".to_string(),
        reserve: Some(2),
        log: String::new(),
    };
    let compare = ComparePrefs {
        theta_first: "zero".to_string(),
        theta_second: theta_path.to_str().unwrap().to_string(),
        games: 64,
        seeds: "11,12".to_string(),
    };
    let config = build_compare_config(
        &shared,
        &compare,
        engine.clone(),
        &defaults,
        reporter.clone(),
        cancel.clone(),
    )
    .unwrap();
    assert_eq!(config.platform, Platform::Botris);
    assert_eq!(config.first_theta, vec![0.0, 0.0]);
    assert_eq!(config.second_theta, vec![7.0, 8.0]);
    assert_eq!(config.games, 64);
    assert_eq!(config.seeds, Some(vec![11, 12]));
    assert_eq!(config.match_options.iters, 300);
    assert_eq!(config.listen, Some("0.0.0.0:4400".to_string()));
    assert_eq!(config.reserve, Some(2));
    let connect = ConnectPrefs {
        address: "10.0.0.2:4321".to_string(),
        workers: Some(4),
        reserve: Some(2),
        retries: 3,
    };
    let config =
        build_client_config(&connect, engine.clone(), reporter.clone(), cancel.clone()).unwrap();
    assert_eq!(config.address, "10.0.0.2:4321");
    assert_eq!(config.workers, 4);
    assert_eq!(config.reserve, 2);
    assert_eq!(config.max_retries, 3);
    assert_eq!(config.engine_binary, engine);
    let broken = ConnectPrefs {
        address: "bad".to_string(),
        ..ConnectPrefs::default()
    };
    assert!(
        build_client_config(&broken, engine.clone(), reporter.clone(), cancel.clone()).is_err()
    );
    let broken = ConnectPrefs {
        workers: Some(0),
        ..ConnectPrefs::default()
    };
    assert!(build_client_config(&broken, engine, reporter, cancel).is_err());
}

#[test]
fn log_file_reporter_tees_lines_and_forwards_to_channel() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.log");
    let (reporter, receiver) = runner::channel_reporter();
    let reporter = reporter_with_log_file(path.to_str().unwrap(), reporter).unwrap();
    reporter.log("first line");
    reporter.log("second line");
    reporter.update(Snapshot::new("tune"));
    drop(reporter);
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "first line\nsecond line\n"
    );
    let mut logs = Vec::new();
    let mut snapshot_modes = Vec::new();
    while let Ok(message) = receiver.try_recv() {
        match message {
            UiMessage::Log(line) => logs.push(line),
            UiMessage::Snapshot(snapshot) => snapshot_modes.push(snapshot.mode),
            UiMessage::Board(_) => {}
        }
    }
    assert_eq!(logs, vec!["first line", "second line"]);
    assert_eq!(snapshot_modes, vec!["tune"]);
    let passthrough = reporter_with_log_file("", dummy_reporter()).unwrap();
    passthrough.log("ignored");
}

fn test_dashboard() -> Dashboard {
    Dashboard::new(TuiConfig::default(), None, None)
}

fn running_with_worker(
    app: &mut Dashboard,
    worker: impl FnOnce(Arc<AtomicBool>) -> Result<()> + Send + 'static,
) {
    let title = operation_title(app.page);
    let (_reporter, receiver) = runner::channel_reporter();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let handle = thread::spawn(move || worker(worker_cancel));
    app.running = Some(Running {
        state: OperationState::new(title),
        receiver,
        cancel,
        handle: Some(handle),
        finished: false,
    });
}

#[test]
fn running_finishes_final_view_and_returns_to_setup_same_page() {
    let mut app = test_dashboard();
    app.switch_page(Page::Compare);
    running_with_worker(&mut app, |_| Ok(()));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !app.running.as_ref().unwrap().finished && Instant::now() < deadline {
        app.poll_running();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(app.running.as_ref().unwrap().finished);
    assert_eq!(app.running.as_ref().unwrap().state.snapshot().state, "done");
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("haipa-tune compare"), "{text}");
    assert!(text.contains("[done]"), "{text}");
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Enter)),
        RunningControl::ReturnSetup
    );
    assert!(app.running.is_none());
    assert_eq!(app.page, Page::Compare);
    assert_eq!(app.status.as_ref().unwrap().text, "run finished");
}

#[test]
fn running_worker_error_is_shown_and_reported_on_setup() {
    let mut app = test_dashboard();
    running_with_worker(&mut app, |_| Err(anyhow!("engine exploded")));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !app.running.as_ref().is_some_and(|running| running.finished) && Instant::now() < deadline
    {
        app.poll_running();
        thread::sleep(Duration::from_millis(5));
    }
    assert!(app.running.as_ref().unwrap().finished);
    assert_eq!(
        app.running.as_ref().unwrap().state.snapshot().state,
        "error"
    );
    assert_eq!(
        app.running.as_ref().unwrap().state.snapshot().message,
        "engine exploded"
    );
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("engine exploded"), "{text}");
    assert!(text.contains("enter/esc/q close"), "{text}");
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Esc)),
        RunningControl::ReturnSetup
    );
    assert_eq!(app.status.as_ref().unwrap().kind, StatusKind::Error);
    assert!(app
        .status
        .as_ref()
        .unwrap()
        .text
        .contains("run failed: engine exploded"));
}

#[test]
fn running_escape_stops_worker_and_ctrl_c_exits() {
    let mut app = test_dashboard();
    running_with_worker(&mut app, |cancel| {
        while !cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    });
    let cancel = Arc::clone(&app.running.as_ref().unwrap().cancel);
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Esc)),
        RunningControl::ReturnSetup
    );
    assert!(cancel.load(Ordering::SeqCst));
    assert!(app.running.is_none());
    assert_eq!(app.page, Page::Tune);
    assert_eq!(app.status.as_ref().unwrap().text, "run stopped");
    let buffer = render_buffer(100, 30, &mut app);
    assert!(buffer_text(&buffer).contains("run stopped"));
    running_with_worker(&mut app, |cancel| {
        while !cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    });
    let cancel = Arc::clone(&app.running.as_ref().unwrap().cancel);
    assert_eq!(
        app.handle_running_key(&ctrl('c')),
        RunningControl::ExitDashboard
    );
    assert!(cancel.load(Ordering::SeqCst));
    assert!(app.running.is_none());
}

#[test]
fn running_keys_toggle_board_and_panes() {
    let mut app = test_dashboard();
    running_with_worker(&mut app, |cancel| {
        while !cancel.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    });
    assert!(app.running.as_ref().unwrap().state.board_enabled());
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Char('b'))),
        RunningControl::Continue
    );
    assert!(!app.running.as_ref().unwrap().state.board_enabled());
    assert_eq!(
        app.running.as_ref().unwrap().state.active_pane(),
        crate::ui::operation::OperationPane::Tables
    );
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Tab)),
        RunningControl::Continue
    );
    assert_eq!(
        app.running.as_ref().unwrap().state.active_pane(),
        crate::ui::operation::OperationPane::Logs
    );
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Char('s'))),
        RunningControl::Continue
    );
    assert!(app.running.as_ref().unwrap().state.board_sync_enabled());
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Right)),
        RunningControl::Continue
    );
    assert_eq!(
        app.running.as_ref().unwrap().state.board_rate_per_second(),
        3.1
    );
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Left)),
        RunningControl::Continue
    );
    assert_eq!(
        app.running.as_ref().unwrap().state.board_rate_per_second(),
        3.0
    );
    assert!(!app.config.board.visible);
    assert!(app.config.board.sync);
    assert_eq!(app.config.board.rate, 3.0);
    assert!(app.board_prefs_dirty);
    assert!(!app.running.as_ref().unwrap().state.board_sync_active());
    assert_eq!(
        app.handle_running_key(&key(KeyCode::Esc)),
        RunningControl::ReturnSetup
    );
    assert!(app.running.is_none());
}

#[test]
fn configured_pages_render_compare_and_connect_fields() {
    let mut app = Dashboard::new(TuiConfig::default(), None, None);
    app.switch_page(Page::Connect);
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("Connect settings"), "{text}");
    assert!(text.contains("Address"), "{text}");
    assert!(text.contains("Workers"), "{text}");
    assert!(text.contains("Helper reserve"), "{text}");
    assert!(text.contains("Retries"), "{text}");
    assert!(text.contains("[2 Connect]"), "{text}");
    app.switch_page(Page::Compare);
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("Compare settings"), "{text}");
    assert!(text.contains("Theta 1"), "{text}");
    assert!(text.contains("Theta 2"), "{text}");
    assert!(text.contains("Games"), "{text}");
    assert!(text.contains("Seeds"), "{text}");
    assert!(text.contains("[3 Compare]"), "{text}");
    app.switch_page(Page::Shared);
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("Shared settings"), "{text}");
    assert!(text.contains("Engines directory"), "{text}");
    assert!(text.contains("Engine"), "{text}");
    assert!(text.contains("Iterations"), "{text}");
    assert!(text.contains("Platform"), "{text}");
    assert!(text.contains("Host reserve"), "{text}");
    assert!(text.contains("Log file"), "{text}");
    assert!(text.contains("[4 Shared]"), "{text}");
    app.switch_page(Page::Tune);
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("Tune settings"), "{text}");
    assert!(text.contains("Threads"), "{text}");
    assert!(text.contains("Matches per anchor"), "{text}");
    assert!(text.contains("[1 Tune]"), "{text}");
    app.switch_page(Page::Connect);
    app.focus = 0;
    app.handle_setup_key(&key(KeyCode::Enter));
    let buffer = render_buffer(100, 30, &mut app);
    let text = buffer_text(&buffer);
    assert!(text.contains("127.0.0.1:4321"), "{text}");
}
