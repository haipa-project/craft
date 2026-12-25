use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::live::MatchSnapshot;

pub const DEFAULT_BOARD_RATE_TENTHS: u32 = 30;
pub const MIN_BOARD_RATE_TENTHS: u32 = 1;
pub const MAX_BOARD_RATE_TENTHS: u32 = 600;

#[derive(Debug, Default)]
struct SyncRenderState {
    sent: u64,
    rendered: u64,
}

#[derive(Debug)]
pub struct BoardControl {
    sync: AtomicBool,
    rate_tenths: AtomicU32,
    released: AtomicBool,
    sync_state: Mutex<SyncRenderState>,
    sync_cv: Condvar,
}

impl Default for BoardControl {
    fn default() -> Self {
        Self {
            sync: AtomicBool::new(false),
            rate_tenths: AtomicU32::new(DEFAULT_BOARD_RATE_TENTHS),
            released: AtomicBool::new(false),
            sync_state: Mutex::new(SyncRenderState::default()),
            sync_cv: Condvar::new(),
        }
    }
}

impl BoardControl {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn sync_enabled(&self) -> bool {
        self.sync.load(Ordering::SeqCst)
    }

    pub fn set_sync(&self, enabled: bool) {
        let mut state = self.sync_state.lock().expect("board sync state poisoned");
        let previous = self.sync.swap(enabled, Ordering::SeqCst);
        if previous != enabled {
            state.sent = 0;
            state.rendered = 0;
        }
        self.sync_cv.notify_all();
    }

    pub fn toggle_sync(&self) -> bool {
        let enabled = !self.sync_enabled();
        self.set_sync(enabled);
        enabled
    }

    pub fn rate_tenths(&self) -> u32 {
        self.rate_tenths.load(Ordering::SeqCst)
    }

    pub fn rate_per_second(&self) -> f64 {
        self.rate_tenths() as f64 / 10.0
    }

    pub fn interval(&self) -> Duration {
        Duration::from_secs_f64(10.0 / self.rate_tenths().max(1) as f64)
    }

    pub fn set_rate_tenths(&self, tenths: u32) -> u32 {
        let clamped = tenths.clamp(MIN_BOARD_RATE_TENTHS, MAX_BOARD_RATE_TENTHS);
        self.rate_tenths.store(clamped, Ordering::SeqCst);
        clamped
    }

    pub fn adjust_rate(&self, forward: bool) -> u32 {
        let current = self.rate_tenths() as i64;
        let delta = if forward { 1 } else { -1 };
        let next =
            (current + delta).clamp(MIN_BOARD_RATE_TENTHS as i64, MAX_BOARD_RATE_TENTHS as i64);
        self.set_rate_tenths(next as u32)
    }

    pub fn release(&self) {
        let _state = self.sync_state.lock().expect("board sync state poisoned");
        self.released.store(true, Ordering::SeqCst);
        self.sync_cv.notify_all();
    }

    fn begin_sync_frame(&self) -> u64 {
        let mut state = self.sync_state.lock().expect("board sync state poisoned");
        state.sent += 1;
        state.sent
    }

    fn wait_for_render(&self, seq: u64) {
        let mut state = self.sync_state.lock().expect("board sync state poisoned");
        while state.rendered < seq && self.sync_enabled() && !self.released.load(Ordering::SeqCst) {
            let (guard, _) = self
                .sync_cv
                .wait_timeout(state, Duration::from_millis(50))
                .expect("board sync state poisoned");
            state = guard;
        }
    }

    pub fn mark_rendered(&self) {
        let mut state = self.sync_state.lock().expect("board sync state poisoned");
        state.rendered = state.rendered.saturating_add(1);
        self.sync_cv.notify_all();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Metric {
    pub label: String,
    pub value: String,
}

impl Metric {
    pub fn new(label: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: value.into(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientInfo {
    pub address: String,
    pub workers: usize,
    pub in_flight: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub mode: String,
    pub state: String,
    pub phase: String,
    pub message: String,
    pub generation: usize,
    pub generations: usize,
    pub done: usize,
    pub total: usize,
    pub running: usize,
    pub queued: usize,
    pub workers: usize,
    pub clients: usize,
    pub client_list: Vec<ClientInfo>,
    pub requeued: usize,
    pub shadowed: usize,
    pub elapsed_ms: u64,
    pub eta_ms: u64,
    pub pps: f64,
    pub global_pps: f64,
    pub metrics: Vec<Metric>,
    pub table: Option<Table>,
    pub anchors: Option<Table>,
}

impl Snapshot {
    pub fn new(mode: impl Into<String>) -> Self {
        Self {
            mode: mode.into(),
            ..Self::default()
        }
    }
}

pub type LogSink = Arc<dyn Fn(&str) + Send + Sync>;

pub trait Reporter: Send + Sync {
    fn update(&self, snapshot: Snapshot);
    fn log(&self, line: &str);
    fn board(&self, snapshot: MatchSnapshot) {
        let _ = snapshot;
    }
    fn board_control(&self) -> Option<Arc<BoardControl>> {
        None
    }
}

pub fn reporter_log_sink(reporter: &Arc<dyn Reporter>) -> LogSink {
    let reporter = Arc::clone(reporter);
    Arc::new(move |line: &str| reporter.log(line))
}

pub struct DiscardReporter;

impl Reporter for DiscardReporter {
    fn update(&self, _snapshot: Snapshot) {}
    fn log(&self, _line: &str) {}
}

pub struct PlainReporter;

impl Reporter for PlainReporter {
    fn update(&self, _snapshot: Snapshot) {}
    fn log(&self, line: &str) {
        println!("{line}");
    }
}

pub fn pieces_per_second(pieces: u64, elapsed_ms: u64) -> f64 {
    if pieces == 0 || elapsed_ms == 0 {
        return 0.0;
    }
    pieces as f64 / (elapsed_ms as f64 / 1000.0)
}

#[derive(Default)]
struct FeaturedBoardState {
    featured: Option<u64>,
    last_emit: Option<Instant>,
    last_turn: Option<u64>,
}

pub fn featured_board_observer(
    reporter: Arc<dyn Reporter>,
    interval: Duration,
) -> Arc<dyn Fn(MatchSnapshot) + Send + Sync> {
    let control = reporter.board_control();
    let state = Mutex::new(FeaturedBoardState::default());
    Arc::new(move |snapshot: MatchSnapshot| {
        let now = Instant::now();
        let sync_enabled = control
            .as_ref()
            .is_some_and(|control| control.sync_enabled());
        let wait_seq = {
            let mut state = state.lock().expect("featured board state poisoned");
            let emit = match state.featured {
                Some(featured) if featured != snapshot.match_key => return,
                Some(_) if snapshot.finished => {
                    state.featured = None;
                    state.last_emit = None;
                    state.last_turn = None;
                    true
                }
                Some(_) => {
                    let same_turn = state.last_turn == Some(snapshot.turn);
                    let current_interval = control
                        .as_ref()
                        .map(|control| control.interval())
                        .unwrap_or(interval);
                    let ready = sync_enabled
                        || same_turn
                        || state.last_emit.is_none_or(|last| {
                            now.saturating_duration_since(last) >= current_interval
                        });
                    if ready && !same_turn {
                        state.last_emit = Some(now);
                        state.last_turn = Some(snapshot.turn);
                    }
                    ready
                }
                None if snapshot.finished => true,
                None => {
                    state.featured = Some(snapshot.match_key);
                    state.last_emit = Some(now);
                    state.last_turn = Some(snapshot.turn);
                    true
                }
            };
            if !emit {
                return;
            }
            let wait_seq = if sync_enabled && !snapshot.finished {
                control.as_ref().map(|control| control.begin_sync_frame())
            } else {
                None
            };
            reporter.board(snapshot);
            wait_seq
        };
        if let (Some(control), Some(seq)) = (&control, wait_seq) {
            control.wait_for_render(seq);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::PlayerSnapshot;
    use crate::platform::Platform;
    use crate::rules::{Board, Piece};
    use std::thread;

    #[derive(Default)]
    struct RecordingReporter {
        snapshots: Mutex<Vec<MatchSnapshot>>,
        control: Option<Arc<BoardControl>>,
    }

    impl Reporter for RecordingReporter {
        fn update(&self, _snapshot: Snapshot) {}
        fn log(&self, _line: &str) {}
        fn board(&self, snapshot: MatchSnapshot) {
            self.snapshots.lock().unwrap().push(snapshot);
        }
        fn board_control(&self) -> Option<Arc<BoardControl>> {
            self.control.clone()
        }
    }

    fn snapshot(key: u64, turn: u64, finished: bool) -> MatchSnapshot {
        let player = PlayerSnapshot {
            board: Board::new(),
            hold: None,
            next: Vec::new(),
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
            label: format!("match {key}"),
            match_key: key,
            turn,
            finished,
            first: player.clone(),
            second: player,
        }
    }

    #[test]
    fn featured_board_sticks_to_one_match_until_finished() {
        let reporter = Arc::new(RecordingReporter::default());
        let observer = featured_board_observer(reporter.clone(), Duration::from_millis(0));
        observer(snapshot(1, 1, false));
        observer(snapshot(2, 1, false));
        observer(snapshot(1, 2, false));
        observer(snapshot(2, 2, false));
        observer(snapshot(1, 3, true));
        observer(snapshot(2, 3, false));
        let turns: Vec<(u64, u64, bool)> = reporter
            .snapshots
            .lock()
            .unwrap()
            .iter()
            .map(|item| (item.match_key, item.turn, item.finished))
            .collect();
        assert_eq!(
            turns,
            vec![(1, 1, false), (1, 2, false), (1, 3, true), (2, 3, false)]
        );
    }

    #[test]
    fn featured_board_throttles_featured_updates() {
        let reporter = Arc::new(RecordingReporter::default());
        let observer = featured_board_observer(reporter.clone(), Duration::from_secs(60));
        observer(snapshot(7, 1, false));
        observer(snapshot(7, 2, false));
        observer(snapshot(7, 3, false));
        observer(snapshot(8, 1, false));
        observer(snapshot(7, 4, true));
        let snapshots = reporter.snapshots.lock().unwrap();
        assert_eq!(snapshots.len(), 2);
        assert_eq!((snapshots[0].turn, snapshots[0].finished), (1, false));
        assert_eq!((snapshots[1].turn, snapshots[1].finished), (4, true));
    }

    #[test]
    fn featured_board_rate_counts_turns_not_player_snapshots() {
        let reporter = Arc::new(RecordingReporter::default());
        let observer = featured_board_observer(reporter.clone(), Duration::from_secs(60));
        observer(snapshot(7, 1, false));
        observer(snapshot(7, 1, false));
        observer(snapshot(7, 2, false));
        observer(snapshot(7, 2, false));
        observer(snapshot(7, 3, true));
        let turns: Vec<u64> = reporter
            .snapshots
            .lock()
            .unwrap()
            .iter()
            .map(|item| item.turn)
            .collect();
        assert_eq!(turns, vec![1, 1, 3]);
    }

    #[test]
    fn board_control_adjusts_rate_in_tenths_and_clamps() {
        let control = BoardControl::new();
        assert!(!control.sync_enabled());
        assert_eq!(control.rate_tenths(), DEFAULT_BOARD_RATE_TENTHS);
        assert_eq!(control.rate_per_second(), 3.0);
        assert_eq!(control.adjust_rate(true), 31);
        assert_eq!(control.rate_per_second(), 3.1);
        assert_eq!(control.adjust_rate(false), 30);
        assert_eq!(control.adjust_rate(false), 29);
        assert_eq!(control.rate_per_second(), 2.9);
        assert_eq!(control.set_rate_tenths(0), MIN_BOARD_RATE_TENTHS);
        assert_eq!(control.rate_per_second(), 0.1);
        assert_eq!(control.adjust_rate(false), MIN_BOARD_RATE_TENTHS);
        assert_eq!(control.set_rate_tenths(u32::MAX), MAX_BOARD_RATE_TENTHS);
        assert_eq!(control.rate_per_second(), 60.0);
        assert_eq!(control.adjust_rate(true), MAX_BOARD_RATE_TENTHS);
        assert!(control.toggle_sync());
        assert!(control.sync_enabled());
        assert!(!control.toggle_sync());
        assert!(!control.sync_enabled());
    }

    #[test]
    fn featured_board_sync_renders_every_turn_and_waits_for_ack() {
        let control = Arc::new(BoardControl::new());
        control.set_sync(true);
        let reporter = Arc::new(RecordingReporter {
            control: Some(Arc::clone(&control)),
            ..RecordingReporter::default()
        });
        let observer = featured_board_observer(reporter.clone(), Duration::from_secs(60));
        let worker_observer = Arc::clone(&observer);
        let handle = thread::spawn(move || {
            worker_observer(snapshot(7, 1, false));
            worker_observer(snapshot(7, 2, false));
            worker_observer(snapshot(7, 3, true));
        });
        let wait_for = |count: usize| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while reporter.snapshots.lock().unwrap().len() < count && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(reporter.snapshots.lock().unwrap().len(), count);
        };
        wait_for(1);
        assert!(!handle.is_finished());
        control.mark_rendered();
        wait_for(2);
        assert!(!handle.is_finished());
        control.mark_rendered();
        handle.join().unwrap();
        let turns: Vec<u64> = reporter
            .snapshots
            .lock()
            .unwrap()
            .iter()
            .map(|item| item.turn)
            .collect();
        assert_eq!(turns, vec![1, 2, 3]);
    }

    #[test]
    fn render_acknowledgement_tracks_each_frame_in_order() {
        let control = Arc::new(BoardControl::new());
        control.set_sync(true);
        let reporter = Arc::new(RecordingReporter {
            control: Some(Arc::clone(&control)),
            ..RecordingReporter::default()
        });
        let observer = featured_board_observer(reporter.clone(), Duration::from_secs(60));
        let first_observer = Arc::clone(&observer);
        let first = thread::spawn(move || first_observer(snapshot(3, 1, false)));
        let deadline = Instant::now() + Duration::from_secs(2);
        while reporter.snapshots.lock().unwrap().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(reporter.snapshots.lock().unwrap().len(), 1);
        assert!(!first.is_finished());
        let second_observer = Arc::clone(&observer);
        let second = thread::spawn(move || second_observer(snapshot(3, 2, false)));
        let deadline = Instant::now() + Duration::from_secs(2);
        while reporter.snapshots.lock().unwrap().len() < 2 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(reporter.snapshots.lock().unwrap().len(), 2);
        control.mark_rendered();
        first.join().unwrap();
        thread::sleep(Duration::from_millis(20));
        assert!(!second.is_finished());
        control.mark_rendered();
        second.join().unwrap();
    }

    #[test]
    fn releasing_sync_mode_unblocks_waiting_observer() {
        let control = Arc::new(BoardControl::new());
        control.set_sync(true);
        let reporter = Arc::new(RecordingReporter {
            control: Some(Arc::clone(&control)),
            ..RecordingReporter::default()
        });
        let observer = featured_board_observer(reporter.clone(), Duration::from_secs(60));
        let worker_observer = Arc::clone(&observer);
        let handle = thread::spawn(move || {
            worker_observer(snapshot(9, 1, false));
            worker_observer(snapshot(9, 2, true));
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        while reporter.snapshots.lock().unwrap().is_empty() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(reporter.snapshots.lock().unwrap().len(), 1);
        assert!(!handle.is_finished());
        control.set_sync(false);
        handle.join().unwrap();
        assert_eq!(reporter.snapshots.lock().unwrap().len(), 2);
    }
}
