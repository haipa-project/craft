use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::live::MatchSnapshot;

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

pub trait Reporter: Send + Sync {
    fn update(&self, snapshot: Snapshot);
    fn log(&self, line: &str);
    fn board(&self, snapshot: MatchSnapshot) {
        let _ = snapshot;
    }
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
}

pub fn featured_board_observer(
    reporter: Arc<dyn Reporter>,
    interval: Duration,
) -> Arc<dyn Fn(MatchSnapshot) + Send + Sync> {
    let state = Mutex::new(FeaturedBoardState::default());
    Arc::new(move |snapshot: MatchSnapshot| {
        let now = Instant::now();
        let emit = {
            let mut state = state.lock().expect("featured board state poisoned");
            match state.featured {
                Some(featured) if featured != snapshot.match_key => return,
                Some(_) if snapshot.finished => {
                    state.featured = None;
                    state.last_emit = None;
                    true
                }
                Some(_) => {
                    let ready = state
                        .last_emit
                        .is_none_or(|last| now.saturating_duration_since(last) >= interval);
                    if ready {
                        state.last_emit = Some(now);
                    }
                    ready
                }
                None if snapshot.finished => true,
                None => {
                    state.featured = Some(snapshot.match_key);
                    state.last_emit = Some(now);
                    true
                }
            }
        };
        if emit {
            reporter.board(snapshot);
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::PlayerSnapshot;
    use crate::platform::Platform;
    use crate::rules::{Board, Piece};

    struct RecordingReporter {
        snapshots: Mutex<Vec<MatchSnapshot>>,
    }

    impl Reporter for RecordingReporter {
        fn update(&self, _snapshot: Snapshot) {}
        fn log(&self, _line: &str) {}
        fn board(&self, snapshot: MatchSnapshot) {
            self.snapshots.lock().unwrap().push(snapshot);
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
        let reporter = Arc::new(RecordingReporter {
            snapshots: Mutex::new(Vec::new()),
        });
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
        let reporter = Arc::new(RecordingReporter {
            snapshots: Mutex::new(Vec::new()),
        });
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
}
