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
