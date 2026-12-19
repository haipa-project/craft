use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;

use crate::live::MatchSnapshot;
use crate::progress::{Reporter, Snapshot};
use crate::ui::operation::{render_operation, OperationState};

const TICK: Duration = Duration::from_millis(33);

pub(crate) enum UiMessage {
    Snapshot(Box<Snapshot>),
    Log(String),
    Board(Box<MatchSnapshot>),
}

struct ChannelReporter {
    sender: Sender<UiMessage>,
}

impl ChannelReporter {
    fn new(sender: Sender<UiMessage>) -> Self {
        Self { sender }
    }

    fn send(&self, message: UiMessage) {
        let _ = self.sender.send(message);
    }
}

pub(crate) fn channel_reporter() -> (Arc<dyn Reporter>, Receiver<UiMessage>) {
    let (sender, receiver) = mpsc::channel();
    let reporter: Arc<dyn Reporter> = Arc::new(ChannelReporter::new(sender));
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
}

pub fn run_operation_tui<F>(title: impl Into<String>, start: F) -> Result<()>
where
    F: FnOnce(Arc<dyn Reporter>, Arc<AtomicBool>) -> Result<()> + Send + 'static,
{
    let title = title.into();
    let mut terminal = ratatui::try_init().context("cannot initialize terminal")?;
    let result = run_session(&mut terminal, &title, start);
    let restore = ratatui::try_restore();
    match (result, restore) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error).context("cannot restore terminal"),
        (Ok(()), Ok(())) => Ok(()),
    }
}

fn run_session<F>(terminal: &mut DefaultTerminal, title: &str, start: F) -> Result<()>
where
    F: FnOnce(Arc<dyn Reporter>, Arc<AtomicBool>) -> Result<()> + Send + 'static,
{
    let (reporter, receiver) = channel_reporter();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = Arc::clone(&cancel);
    let handle = thread::Builder::new()
        .name("tui-operation".to_string())
        .spawn(move || start(reporter, worker_cancel))
        .context("cannot spawn operation thread")?;
    let mut handle = Some(handle);
    let mut state = OperationState::new(title);
    let mut outcome: Option<Result<()>> = None;
    let mut running = true;
    loop {
        drain_messages(&receiver, &mut state);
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
            }
        }
        terminal
            .draw(|frame| render_operation(frame, frame.area(), &state))
            .context("cannot draw operation view")?;
        if !running {
            if event::poll(TICK).context("cannot poll terminal events")? {
                if let Event::Key(key) = event::read().context("cannot read terminal event")? {
                    if is_key_press(&key) {
                        if is_board_key(&key) {
                            state.toggle_board();
                        } else if is_close_key(&key) {
                            break;
                        }
                    }
                }
            }
            continue;
        }
        if event::poll(TICK).context("cannot poll terminal events")? {
            match event::read().context("cannot read terminal event")? {
                Event::Key(key) if is_key_press(&key) => {
                    if is_cancel_key(&key) {
                        cancel.store(true, Ordering::SeqCst);
                        let mut snapshot = state.snapshot().clone();
                        snapshot.state = "stopping".to_string();
                        snapshot.message = "stopping operation...".to_string();
                        state.apply_snapshot(snapshot);
                        let _ =
                            terminal.draw(|frame| render_operation(frame, frame.area(), &state));
                        if let Some(worker) = handle.take() {
                            let _ = join_worker(worker);
                        }
                        return Err(anyhow!("operation interrupted"));
                    }
                    if key.code == KeyCode::Tab {
                        state.toggle_pane();
                    }
                    if is_board_key(&key) {
                        state.toggle_board();
                    }
                }
                Event::Key(_)
                | Event::Resize(_, _)
                | Event::Mouse(_)
                | Event::FocusGained
                | Event::FocusLost
                | Event::Paste(_) => {}
            }
        }
    }
    outcome.unwrap_or(Ok(()))
}

pub(crate) fn drain_messages(receiver: &Receiver<UiMessage>, state: &mut OperationState) {
    while let Ok(message) = receiver.try_recv() {
        match message {
            UiMessage::Snapshot(snapshot) => state.apply_snapshot(*snapshot),
            UiMessage::Log(line) => state.apply_log(&line),
            UiMessage::Board(snapshot) => state.apply_board(*snapshot),
        }
    }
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
        let reporter = ChannelReporter::new(sender);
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
