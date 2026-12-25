use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;

use crate::live::MatchSnapshot;
use crate::progress::{BoardControl, Reporter, Snapshot};
use crate::ui::config::TuiConfig;
use crate::ui::operation::{render_operation, OperationState};

const TICK: Duration = Duration::from_millis(33);
const SYNC_POLL: Duration = Duration::from_millis(4);

pub(crate) enum UiMessage {
    Snapshot(Box<Snapshot>),
    Log(String),
    Board(Box<MatchSnapshot>),
}

struct ChannelReporter {
    sender: Sender<UiMessage>,
    board_control: Arc<BoardControl>,
}

impl ChannelReporter {
    fn new(sender: Sender<UiMessage>, board_control: Arc<BoardControl>) -> Self {
        Self {
            sender,
            board_control,
        }
    }

    fn send(&self, message: UiMessage) {
        let _ = self.sender.send(message);
    }
}

#[cfg(test)]
pub(crate) fn channel_reporter() -> (Arc<dyn Reporter>, Receiver<UiMessage>) {
    channel_reporter_with_control(Arc::new(BoardControl::default()))
}

pub(crate) fn channel_reporter_with_control(
    board_control: Arc<BoardControl>,
) -> (Arc<dyn Reporter>, Receiver<UiMessage>) {
    let (sender, receiver) = mpsc::channel();
    let reporter: Arc<dyn Reporter> = Arc::new(ChannelReporter::new(sender, board_control));
    (reporter, receiver)
}

impl Reporter for ChannelReporter {
    fn update(&self, snapshot: Snapshot) {
        self.send(UiMessage::Snapshot(Box::new(snapshot)));
    }

    fn log(&self, line: &str) {
        self.send(UiMessage::Log(line.to_string()));
    }

    fn board(&self, snapshot: MatchSnapshot) {
        self.send(UiMessage::Board(Box::new(snapshot)));
    }

    fn board_control(&self) -> Option<Arc<BoardControl>> {
        Some(Arc::clone(&self.board_control))
    }
}

pub fn run_operation_tui<F>(
    title: impl Into<String>,
    shutdown: Arc<AtomicBool>,
    start: F,
) -> Result<()>
where
    F: FnOnce(Arc<dyn Reporter>, Arc<AtomicBool>) -> Result<()> + Send + 'static,
{
    let title = title.into();
    let (config, config_warning, save_blocked) = match TuiConfig::load() {
        Ok(loaded) => (loaded.config, loaded.warning, loaded.save_blocked),
        Err(error) => (
            TuiConfig::default(),
            Some(format!("cannot load preferences: {error:#}")),
            true,
        ),
    };
    let board_control = Arc::new(BoardControl::default());
    let mut terminal = ratatui::try_init().context("cannot initialize terminal")?;
    let result = run_session(
        &mut terminal,
        &title,
        board_control,
        config,
        config_warning,
        save_blocked,
        shutdown,
        start,
    );
    let restore = ratatui::try_restore();
    match (result, restore) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error).context("cannot restore terminal"),
        (Ok(()), Ok(())) => Ok(()),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_session<F>(
    terminal: &mut DefaultTerminal,
    title: &str,
    board_control: Arc<BoardControl>,
    mut config: TuiConfig,
    config_warning: Option<String>,
    save_blocked: bool,
    shutdown: Arc<AtomicBool>,
    start: F,
) -> Result<()>
where
    F: FnOnce(Arc<dyn Reporter>, Arc<AtomicBool>) -> Result<()> + Send + 'static,
{
    let mut state = OperationState::new(title).with_board_control(Arc::clone(&board_control));
    state.apply_board_prefs(&config.board);
    if let Some(warning) = config_warning {
        state.apply_log(&format!("warning: {warning}"));
    }
    let (reporter, receiver) = channel_reporter_with_control(Arc::clone(&board_control));
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let handle = thread::Builder::new()
        .name("tui-operation".to_string())
        .spawn(move || start(reporter, worker_cancel))
        .context("cannot spawn operation thread")?;
    let mut handle = Some(handle);
    let mut board_prefs_dirty = false;
    let mut outcome: Option<Result<()>> = None;
    let mut running = true;
    let mut redraw = true;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            cancel.store(true, Ordering::SeqCst);
            state.board_control().release();
            if let Some(worker) = handle.take() {
                let _ = join_worker(worker);
            }
            return Err(anyhow!("operation interrupted"));
        }
        let mut changed = drain_messages(&receiver, &mut state);
        if running {
            let finished = handle.as_ref().is_some_and(JoinHandle::is_finished);
            if finished {
                let worker = handle.take().expect("worker handle is present");
                drain_messages(&receiver, &mut state);
                let result = join_worker(worker);
                drain_messages(&receiver, &mut state);
                finalize(&mut state, &result);
                outcome = Some(result);
                running = false;
                changed = true;
            }
        }
        if state.prepare_frame() {
            changed = true;
        }
        if redraw || changed {
            terminal
                .draw(|frame| render_operation(frame, frame.area(), &state))
                .context("cannot draw operation view")?;
            state.finish_frame();
            redraw = false;
        }
        let timeout = operation_poll_timeout(&state, running);
        if !event::poll(timeout).context("cannot poll terminal events")? {
            if board_prefs_dirty {
                persist_board_preferences(&config, &mut state, save_blocked);
                board_prefs_dirty = false;
            }
            continue;
        }
        let event = event::read().context("cannot read terminal event")?;
        redraw = true;
        let Event::Key(key) = event else {
            continue;
        };
        if !is_key_press(&key) {
            continue;
        }
        if !running {
            if handle_board_control(&mut state, &key) {
                if update_board_preferences(&mut config, &state) {
                    board_prefs_dirty = true;
                }
                if board_prefs_dirty && key.kind != KeyEventKind::Repeat {
                    persist_board_preferences(&config, &mut state, save_blocked);
                    board_prefs_dirty = false;
                }
                continue;
            }
            if key.code == KeyCode::Tab {
                state.toggle_pane();
                continue;
            }
            if is_close_key(&key) {
                if board_prefs_dirty {
                    persist_board_preferences(&config, &mut state, save_blocked);
                    board_prefs_dirty = false;
                }
                break;
            }
            continue;
        }
        if is_cancel_key(&key) {
            if board_prefs_dirty {
                persist_board_preferences(&config, &mut state, save_blocked);
            }
            cancel.store(true, Ordering::SeqCst);
            state.board_control().release();
            let mut snapshot = state.snapshot().clone();
            snapshot.state = "stopping".to_string();
            snapshot.message = "stopping operation...".to_string();
            state.apply_snapshot(snapshot);
            let _ = terminal.draw(|frame| render_operation(frame, frame.area(), &state));
            if let Some(worker) = handle.take() {
                let _ = join_worker(worker);
            }
            return Err(anyhow!("operation interrupted"));
        }
        if key.code == KeyCode::Tab {
            state.toggle_pane();
            continue;
        }
        if handle_board_control(&mut state, &key) {
            if update_board_preferences(&mut config, &state) {
                board_prefs_dirty = true;
            }
            if board_prefs_dirty && key.kind != KeyEventKind::Repeat {
                persist_board_preferences(&config, &mut state, save_blocked);
                board_prefs_dirty = false;
            }
        }
    }
    if board_prefs_dirty {
        persist_board_preferences(&config, &mut state, save_blocked);
    }
    outcome.unwrap_or(Ok(()))
}

pub(crate) fn update_board_preferences(config: &mut TuiConfig, state: &OperationState) -> bool {
    let prefs = state.board_prefs();
    if config.board.visible == prefs.visible
        && config.board.sync == prefs.sync
        && config.board.rate_tenths() == prefs.rate_tenths()
    {
        return false;
    }
    config.board = prefs;
    true
}

pub(crate) fn persist_board_preferences(
    config: &TuiConfig,
    state: &mut OperationState,
    save_blocked: bool,
) {
    if save_blocked {
        state.apply_log(
            "error: cannot save preferences: existing TUI preferences file was left unchanged after a load warning",
        );
        return;
    }
    if let Err(error) = config.save() {
        state.apply_log(&format!("error: cannot save preferences: {error:#}"));
    }
}

pub(crate) fn operation_poll_timeout(state: &OperationState, running: bool) -> Duration {
    if let Some(delay) = state.board_frame_delay() {
        return delay.min(TICK);
    }
    if !running {
        return TICK;
    }
    if state.board_sync_active() {
        return SYNC_POLL;
    }
    (state.board_interval() / 2)
        .max(Duration::from_millis(1))
        .min(TICK)
}

pub(crate) fn drain_messages(receiver: &Receiver<UiMessage>, state: &mut OperationState) -> bool {
    let mut changed = false;
    while let Ok(message) = receiver.try_recv() {
        match message {
            UiMessage::Snapshot(snapshot) => state.apply_snapshot(*snapshot),
            UiMessage::Log(line) => state.apply_log(&line),
            UiMessage::Board(snapshot) => state.apply_board(*snapshot),
        }
        changed = true;
    }
    changed
}

fn join_worker(worker: JoinHandle<Result<()>>) -> Result<()> {
    match worker.join() {
        Ok(result) => result,
        Err(_) => Err(anyhow!("operation thread panicked")),
    }
}

pub(crate) fn finalize(state: &mut OperationState, result: &Result<()>) {
    let mut snapshot = state.snapshot().clone();
    match result {
        Ok(()) => {
            if !matches!(snapshot.state.as_str(), "done" | "error") {
                snapshot.state = "done".to_string();
            }
        }
        Err(error) => {
            let message = format!("{error:#}");
            state.apply_log(&format!("error: {message}"));
            snapshot.state = "error".to_string();
            snapshot.message = message;
        }
    }
    state.apply_snapshot(snapshot);
}

fn is_key_press(key: &KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

fn is_ctrl_c(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn is_cancel_key(key: &KeyEvent) -> bool {
    is_ctrl_c(key)
        || matches!(
            key.code,
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q')
        )
}

fn is_close_key(key: &KeyEvent) -> bool {
    is_ctrl_c(key)
        || matches!(
            key.code,
            KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q')
        )
}

fn is_board_key(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('b') | KeyCode::Char('B'))
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
}

fn is_board_sync_key(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S'))
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
}

fn is_board_rate_key(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Left | KeyCode::Right)
        && !key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.contains(KeyModifiers::ALT)
}

pub(crate) fn handle_board_control(state: &mut OperationState, key: &KeyEvent) -> bool {
    if is_board_key(key) {
        state.toggle_board();
        return true;
    }
    if is_board_sync_key(key) {
        state.toggle_board_sync();
        return true;
    }
    if is_board_rate_key(key) {
        state.adjust_board_rate(key.code == KeyCode::Right);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::PlayerSnapshot;
    use crate::platform::Platform;
    use crate::rules::{Board, Piece};

    fn sample_board() -> MatchSnapshot {
        let player = PlayerSnapshot {
            board: Board::new(),
            hold: None,
            next: vec![Piece::T],
            current: Piece::T,
            combo: 0,
            b2b: 0,
            under_attack: 0,
            garbage: crate::rules::GarbageMeter::default(),
            attack: 0,
            raw_attack: 0,
            clear: 0,
            moves: 0,
            dead: false,
        };
        MatchSnapshot {
            platform: Platform::Toj,
            label: "test".to_string(),
            match_key: 1,
            turn: 1,
            finished: false,
            first: player.clone(),
            second: player,
        }
    }

    #[test]
    fn channel_reporter_forwards_snapshot_log_and_board() {
        let (sender, receiver) = mpsc::channel();
        let reporter = ChannelReporter::new(sender, Arc::new(BoardControl::default()));
        reporter.update(Snapshot::new("tune"));
        reporter.log("hello");
        reporter.board(sample_board());
        match receiver.try_recv().unwrap() {
            UiMessage::Snapshot(snapshot) => assert_eq!(snapshot.mode, "tune"),
            _ => panic!("expected snapshot"),
        }
        match receiver.try_recv().unwrap() {
            UiMessage::Log(line) => assert_eq!(line, "hello"),
            _ => panic!("expected log"),
        }
        match receiver.try_recv().unwrap() {
            UiMessage::Board(snapshot) => assert_eq!(snapshot.label, "test"),
            _ => panic!("expected board"),
        }
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn cancel_and_close_keys_are_recognized() {
        let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let q = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
        let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE);
        let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
        let plain_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE);
        assert!(is_cancel_key(&ctrl_c));
        assert!(is_cancel_key(&q));
        assert!(is_cancel_key(&esc));
        assert!(!is_cancel_key(&enter));
        assert!(!is_cancel_key(&plain_c));
        assert!(is_close_key(&ctrl_c));
        assert!(is_close_key(&q));
        assert!(is_close_key(&esc));
        assert!(is_close_key(&enter));
        assert!(!is_close_key(&plain_c));
        let board = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE);
        let ctrl_b = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::CONTROL);
        assert!(is_board_key(&board));
        assert!(!is_board_key(&ctrl_b));
    }

    #[test]
    fn board_preferences_extract_from_operation_state() {
        let mut config = TuiConfig::default();
        let mut state = OperationState::new("run");
        assert!(!update_board_preferences(&mut config, &state));
        state.toggle_board();
        state.toggle_board_sync();
        state.adjust_board_rate(true);
        assert!(update_board_preferences(&mut config, &state));
        assert!(!config.board.visible);
        assert!(config.board.sync);
        assert_eq!(config.board.rate, 3.1);
        assert!(!update_board_preferences(&mut config, &state));
        state.apply_board_prefs(&config.board);
        assert!(!state.board_enabled());
        assert!(state.board_sync_enabled());
        assert_eq!(state.board_rate_per_second(), 3.1);
    }

    #[test]
    fn board_control_keys_toggle_sync_and_adjust_rate() {
        let mut state = OperationState::new("run");
        let sync = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE);
        let ctrl_s = KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        assert!(handle_board_control(&mut state, &sync));
        assert!(state.board_sync_enabled());
        assert!(!handle_board_control(&mut state, &ctrl_s));
        let right = KeyEvent::new(KeyCode::Right, KeyModifiers::NONE);
        let left = KeyEvent::new(KeyCode::Left, KeyModifiers::NONE);
        assert!(handle_board_control(&mut state, &right));
        assert_eq!(state.board_rate_per_second(), 3.1);
        assert!(handle_board_control(&mut state, &left));
        assert_eq!(state.board_rate_per_second(), 3.0);
        let board = KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE);
        assert!(handle_board_control(&mut state, &board));
        assert!(!state.board_enabled());
    }

    #[test]
    fn finalize_sets_terminal_state_for_success_and_failure() {
        let mut state = OperationState::new("run");
        state.apply_snapshot(Snapshot::new("tune"));
        finalize(&mut state, &Ok(()));
        assert_eq!(state.snapshot().state, "done");
        assert!(state.is_finished());
        let mut failed = OperationState::new("run");
        failed.apply_snapshot(Snapshot::new("connect"));
        finalize(&mut failed, &Err(anyhow!("boom")));
        assert_eq!(failed.snapshot().state, "error");
        assert_eq!(failed.snapshot().message, "boom");
        assert_eq!(failed.logs().last(), Some("error: boom"));
        assert!(failed.is_finished());
    }
}
