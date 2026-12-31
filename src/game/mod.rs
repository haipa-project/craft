pub mod runner;
pub mod simulation;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::live::MatchSnapshot;
use crate::platform::Platform;
use crate::protocol::SeatOptions;
use crate::rules::{B2bEvent, ClearEvent, Piece, Spin};

pub const DEFAULT_MOVES: u64 = 3600;
pub const DEFAULT_BUDGET: u64 = 100;
pub const LONG_CHAIN_B2B_MIN: i32 = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seat {
    First,
    Second,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchOptions {
    pub moves: u64,
    pub budget: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_first: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_second: Option<u64>,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self {
            moves: DEFAULT_MOVES,
            budget: DEFAULT_BUDGET,
            budget_first: None,
            budget_second: None,
        }
    }
}

impl MatchOptions {
    pub fn validate(&self) -> Result<(), String> {
        if self.moves == 0 || self.moves > 10_000 {
            return Err("moves must be between 1 and 10000".to_string());
        }
        if self.budget == 0 || self.budget > 100_000 {
            return Err("budget must be between 1 and 100000".to_string());
        }
        for (name, value) in [
            ("budget_first", self.budget_first),
            ("budget_second", self.budget_second),
        ] {
            if matches!(value, Some(0)) || value.is_some_and(|value| value > 100_000) {
                return Err(format!("{name} must be between 1 and 100000"));
            }
        }
        Ok(())
    }

    pub fn seat_options(&self, seat: Seat) -> Result<SeatOptions, String> {
        self.validate()?;
        let budget_override = match seat {
            Seat::First => self.budget_first,
            Seat::Second => self.budget_second,
        };
        let options = SeatOptions {
            budget: budget_override.unwrap_or(self.budget),
        };
        options.validate()?;
        Ok(options)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineBinaries {
    pub first: PathBuf,
    pub second: Option<PathBuf>,
}

impl EngineBinaries {
    pub fn single(binary: impl Into<PathBuf>) -> Self {
        Self {
            first: binary.into(),
            second: None,
        }
    }

    pub fn pair(first: impl Into<PathBuf>, second: impl Into<PathBuf>) -> Self {
        let first = first.into();
        let second = second.into();
        if first == second {
            Self::single(first)
        } else {
            Self {
                first,
                second: Some(second),
            }
        }
    }

    pub fn second_or_first(&self) -> &std::path::Path {
        self.second.as_deref().unwrap_or(&self.first)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineSlot {
    #[default]
    Primary,
    Secondary,
}

impl EngineSlot {
    pub fn is_primary(&self) -> bool {
        matches!(self, Self::Primary)
    }

    pub fn index(self) -> usize {
        match self {
            Self::Primary => 0,
            Self::Secondary => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchJob {
    pub platform: Platform,
    pub theta_first: Vec<f64>,
    pub theta_second: Vec<f64>,
    pub seed_first: u64,
    pub seed_second: u64,
    pub options: MatchOptions,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(skip_serializing_if = "EngineSlot::is_primary")]
    pub engine_first: EngineSlot,
    #[serde(skip_serializing_if = "EngineSlot::is_primary")]
    pub engine_second: EngineSlot,
}

impl Default for MatchJob {
    fn default() -> Self {
        Self {
            platform: Platform::Toj,
            theta_first: Vec::new(),
            theta_second: Vec::new(),
            seed_first: 0,
            seed_second: 0,
            options: MatchOptions::default(),
            label: String::new(),
            engine_first: EngineSlot::Primary,
            engine_second: EngineSlot::Primary,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlayerResult {
    pub attack: u64,
    pub raw_attack: u64,
    pub clear: u64,
    pub moves: u64,
    pub dead: bool,
    #[serde(default)]
    pub b2b: u64,
    #[serde(default)]
    pub b2b_break: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchResult {
    pub first: PlayerResult,
    pub second: PlayerResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composition: Option<Box<MatchComposition>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PieceKind {
    T,
    NonT,
}

impl PieceKind {
    fn from_piece(piece: Piece) -> Self {
        if piece == Piece::T {
            Self::T
        } else {
            Self::NonT
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct B2bCounts {
    pub extend: u64,
    pub maintain: u64,
    #[serde(rename = "break")]
    pub break_events: u64,
    #[serde(rename = "no-chain")]
    pub no_chain: u64,
}

impl B2bCounts {
    fn record(&mut self, event: B2bEvent) {
        match event {
            B2bEvent::Extend => self.extend += 1,
            B2bEvent::Maintain => self.maintain += 1,
            B2bEvent::Break => self.break_events += 1,
            B2bEvent::NoChain => self.no_chain += 1,
        }
    }

    fn add(&mut self, other: Self) {
        self.extend += other.extend;
        self.maintain += other.maintain;
        self.break_events += other.break_events;
        self.no_chain += other.no_chain;
    }

    pub fn total(self) -> u64 {
        self.extend + self.maintain + self.break_events + self.no_chain
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LongChainCounts {
    pub eligible: u64,
    pub extends: u64,
    pub breaks: u64,
    pub no_break_eligible: u64,
    pub no_break_extends: u64,
}

impl LongChainCounts {
    fn record(&mut self, b2b_clear: bool, b2b_break: bool) {
        self.eligible += 1;
        if b2b_clear {
            self.extends += 1;
        }
        if b2b_break {
            self.breaks += 1;
        }
        if !b2b_break {
            self.no_break_eligible += 1;
            if b2b_clear {
                self.no_break_extends += 1;
            }
        }
    }

    fn add(&mut self, other: Self) {
        self.eligible += other.eligible;
        self.extends += other.extends;
        self.breaks += other.breaks;
        self.no_break_eligible += other.no_break_eligible;
        self.no_break_extends += other.no_break_extends;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LongChainComposition {
    pub both: LongChainCounts,
    pub own: LongChainCounts,
}

impl LongChainComposition {
    fn add(&mut self, other: &Self) {
        self.both.add(other.both);
        self.own.add(other.own);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClearCount {
    pub spin: Spin,
    pub lines: u8,
    pub piece: PieceKind,
    pub garbage_rows: u8,
    pub stack_rows: u8,
    pub perfect_clear: bool,
    pub b2b: B2bEvent,
    pub count: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SideComposition {
    pub placements: u64,
    pub clear_events: u64,
    pub cleared_lines: u64,
    pub b2b: B2bCounts,
    pub zero_line_b2b: B2bCounts,
    pub clears: Vec<ClearCount>,
    #[serde(default)]
    pub long_chain: LongChainComposition,
}

impl SideComposition {
    pub fn record(&mut self, event: ClearEvent, piece: Piece) {
        self.placements += 1;
        self.b2b.record(event.b2b);
        if event.lines == 0 {
            self.zero_line_b2b.record(event.b2b);
            return;
        }
        self.clear_events += 1;
        self.cleared_lines += u64::from(event.lines);
        let piece = PieceKind::from_piece(piece);
        if let Some(existing) = self.clears.iter_mut().find(|clear| {
            clear.spin == event.spin
                && clear.lines == event.lines
                && clear.piece == piece
                && clear.garbage_rows == event.garbage_rows
                && clear.stack_rows == event.stack_rows
                && clear.perfect_clear == event.perfect_clear
                && clear.b2b == event.b2b
        }) {
            existing.count += 1;
        } else {
            self.clears.push(ClearCount {
                spin: event.spin,
                lines: event.lines,
                piece,
                garbage_rows: event.garbage_rows,
                stack_rows: event.stack_rows,
                perfect_clear: event.perfect_clear,
                b2b: event.b2b,
                count: 1,
            });
        }
        self.clears.sort_by_key(Self::sort_key);
    }

    pub fn record_long_chain(
        &mut self,
        own_b2b_before: i32,
        opponent_b2b_before: i32,
        b2b_clear: bool,
        b2b_break: bool,
    ) {
        let own_eligible = own_b2b_before >= LONG_CHAIN_B2B_MIN;
        let both_eligible = own_eligible && opponent_b2b_before >= LONG_CHAIN_B2B_MIN;
        if own_eligible {
            self.long_chain.own.record(b2b_clear, b2b_break);
        }
        if both_eligible {
            self.long_chain.both.record(b2b_clear, b2b_break);
        }
    }

    pub fn add(&mut self, other: &Self) {
        self.placements += other.placements;
        self.clear_events += other.clear_events;
        self.cleared_lines += other.cleared_lines;
        self.b2b.add(other.b2b);
        self.zero_line_b2b.add(other.zero_line_b2b);
        self.long_chain.add(&other.long_chain);
        for clear in &other.clears {
            if let Some(existing) = self.clears.iter_mut().find(|existing| {
                existing.spin == clear.spin
                    && existing.lines == clear.lines
                    && existing.piece == clear.piece
                    && existing.garbage_rows == clear.garbage_rows
                    && existing.stack_rows == clear.stack_rows
                    && existing.perfect_clear == clear.perfect_clear
                    && existing.b2b == clear.b2b
            }) {
                existing.count += clear.count;
            } else {
                self.clears.push(*clear);
            }
        }
        self.clears.sort_by_key(Self::sort_key);
    }

    pub fn clear_count_sum(&self) -> u64 {
        self.clears.iter().map(|clear| clear.count).sum()
    }

    pub fn clear_line_sum(&self) -> u64 {
        self.clears
            .iter()
            .map(|clear| u64::from(clear.lines) * clear.count)
            .sum()
    }

    pub fn zero_line_total(&self) -> u64 {
        self.placements - self.clear_events
    }

    fn sort_key(clear: &ClearCount) -> (u8, u8, u8, u8, u8, bool, u8) {
        let spin = match clear.spin {
            Spin::None => 0,
            Spin::Mini => 1,
            Spin::Full => 2,
        };
        let piece = match clear.piece {
            PieceKind::T => 0,
            PieceKind::NonT => 1,
        };
        let b2b = match clear.b2b {
            B2bEvent::Extend => 0,
            B2bEvent::Maintain => 1,
            B2bEvent::Break => 2,
            B2bEvent::NoChain => 3,
        };
        (
            clear.lines,
            spin,
            piece,
            clear.garbage_rows,
            clear.stack_rows,
            clear.perfect_clear,
            b2b,
        )
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchComposition {
    pub first: SideComposition,
    pub second: SideComposition,
}

pub fn score_result(result: &MatchResult) -> f64 {
    fn apl(player: &PlayerResult) -> f64 {
        if player.clear == 0 {
            0.0
        } else {
            player.attack as f64 / player.clear as f64
        }
    }

    let first_apl = apl(&result.first);
    let second_apl = apl(&result.second);
    let first_points = 2 * u64::from(result.second.dead) + u64::from(first_apl > second_apl);
    let second_points = 2 * u64::from(result.first.dead) + u64::from(second_apl > first_apl);
    if first_points == second_points {
        0.5
    } else if first_points > second_points {
        1.0
    } else {
        0.0
    }
}

pub fn attack_per_piece(player: &PlayerResult) -> f64 {
    if player.moves == 0 {
        0.0
    } else {
        player.raw_attack as f64 / player.moves as f64
    }
}

#[derive(Debug, Error)]
pub enum MatchError {
    #[error("match canceled")]
    Canceled,
    #[error("invalid match: {0}")]
    Invalid(String),
    #[error(transparent)]
    Engine(#[from] anyhow::Error),
}

pub type Observer = std::sync::Arc<dyn Fn(MatchSnapshot) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct BatchUpdate {
    pub index: usize,
    pub completed: usize,
    pub running: usize,
    pub total: usize,
    pub result: MatchResult,
    pub local: bool,
}

pub type BatchCallback<'a> = dyn Fn(BatchUpdate) + Send + Sync + 'a;

#[cfg(test)]
mod tests {
    use super::*;

    fn player(attack: u64, raw: u64, clear: u64, moves: u64, dead: bool) -> PlayerResult {
        PlayerResult {
            attack,
            raw_attack: raw,
            clear,
            moves,
            dead,
            ..PlayerResult::default()
        }
    }

    #[test]
    fn score_uses_dead_and_attack_per_line() {
        let win_by_dead = MatchResult {
            first: player(0, 0, 0, 1, false),
            second: player(10, 10, 1, 1, true),
            ..MatchResult::default()
        };
        assert_eq!(score_result(&win_by_dead), 1.0);
        let tie = MatchResult {
            first: player(4, 4, 2, 2, false),
            second: player(0, 0, 0, 1, false),
            ..MatchResult::default()
        };
        assert_eq!(score_result(&tie), 1.0);
        let equal = MatchResult {
            first: player(4, 4, 2, 2, false),
            second: player(4, 4, 2, 2, false),
            ..MatchResult::default()
        };
        assert_eq!(score_result(&equal), 0.5);
        let loss = MatchResult {
            first: player(0, 0, 0, 1, false),
            second: player(4, 4, 2, 2, false),
            ..MatchResult::default()
        };
        assert_eq!(score_result(&loss), 0.0);
    }

    #[test]
    fn options_resolve_defaults_and_overrides() {
        let options = MatchOptions::default();
        let first = options.seat_options(Seat::First).unwrap();
        let second = options.seat_options(Seat::Second).unwrap();
        assert_eq!(first, SeatOptions { budget: 100 });
        assert_eq!(second, SeatOptions { budget: 100 });
        let options = MatchOptions {
            budget: 200,
            budget_first: Some(150),
            budget_second: Some(250),
            ..MatchOptions::default()
        };
        let first = options.seat_options(Seat::First).unwrap();
        let second = options.seat_options(Seat::Second).unwrap();
        assert_eq!(first.budget, 150);
        assert_eq!(second.budget, 250);
        let options = MatchOptions {
            budget: 200,
            budget_first: Some(150),
            ..MatchOptions::default()
        };
        let second = options.seat_options(Seat::Second).unwrap();
        assert_eq!(second.budget, 200);
    }

    #[test]
    fn options_reject_out_of_range_values() {
        assert!(MatchOptions {
            moves: 0,
            ..MatchOptions::default()
        }
        .validate()
        .is_err());
        assert!(MatchOptions {
            budget: 100_001,
            ..MatchOptions::default()
        }
        .validate()
        .is_err());
        assert!(MatchOptions {
            budget_first: Some(0),
            ..MatchOptions::default()
        }
        .validate()
        .is_err());
        assert!(MatchOptions {
            budget_second: Some(100_001),
            ..MatchOptions::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn options_round_trip_json() {
        let options = MatchOptions {
            budget: 200,
            budget_first: Some(150),
            ..MatchOptions::default()
        };
        let encoded = serde_json::to_value(&options).unwrap();
        assert_eq!(encoded["budget"], 200);
        assert_eq!(encoded["budget_first"], 150);
        assert!(encoded.get("budget_second").is_none());
        let decoded: MatchOptions =
            serde_json::from_value(serde_json::json!({"budget": 200, "budget_first": 150}))
                .unwrap();
        assert_eq!(decoded, options);
    }

    fn clear_event(
        lines: u8,
        spin: Spin,
        garbage_rows: u8,
        stack_rows: u8,
        perfect_clear: bool,
        b2b: B2bEvent,
    ) -> ClearEvent {
        ClearEvent {
            lines,
            spin,
            garbage_rows,
            stack_rows,
            perfect_clear,
            b2b,
        }
    }

    #[test]
    fn composition_counts_and_reconciles() {
        let mut composition = SideComposition::default();
        let quad = clear_event(4, Spin::None, 0, 4, false, B2bEvent::Extend);
        composition.record(quad, Piece::T);
        composition.record(quad, Piece::T);
        composition.record(
            clear_event(1, Spin::Mini, 0, 1, false, B2bEvent::Extend),
            Piece::Z,
        );
        composition.record(
            clear_event(0, Spin::None, 0, 0, false, B2bEvent::Maintain),
            Piece::T,
        );
        composition.record(
            clear_event(1, Spin::None, 0, 1, false, B2bEvent::Break),
            Piece::I,
        );

        assert_eq!(composition.placements, 5);
        assert_eq!(composition.clear_events, 4);
        assert_eq!(composition.cleared_lines, 10);
        assert_eq!(composition.b2b.extend, 3);
        assert_eq!(composition.b2b.maintain, 1);
        assert_eq!(composition.b2b.break_events, 1);
        assert_eq!(composition.b2b.no_chain, 0);
        assert_eq!(composition.b2b.total(), 5);
        assert_eq!(composition.zero_line_b2b.total(), 1);
        assert_eq!(composition.zero_line_b2b.maintain, 1);
        assert_eq!(composition.zero_line_b2b.extend, 0);
        assert_eq!(composition.zero_line_b2b.break_events, 0);
        assert_eq!(composition.clear_count_sum(), 4);
        assert_eq!(composition.clear_line_sum(), 10);
        assert_eq!(composition.zero_line_total(), 1);
        assert_eq!(composition.clears[0].lines, 1);
        assert_eq!(composition.clears[0].piece, PieceKind::NonT);
        assert_eq!(composition.clears[0].b2b, B2bEvent::Break);
        assert_eq!(composition.clears[2].lines, 4);
        assert_eq!(composition.clears[2].count, 2);
        assert_eq!(composition.clears[2].piece, PieceKind::T);
    }

    #[test]
    fn composition_pools_counts_and_clear_groups() {
        let quad = clear_event(4, Spin::None, 0, 4, false, B2bEvent::Extend);
        let mut first = SideComposition::default();
        first.record(quad, Piece::T);
        first.record(
            clear_event(0, Spin::None, 0, 0, false, B2bEvent::NoChain),
            Piece::L,
        );
        let mut second = SideComposition::default();
        second.record(quad, Piece::T);
        second.record(quad, Piece::T);
        second.record(
            clear_event(2, Spin::Full, 1, 1, false, B2bEvent::Extend),
            Piece::S,
        );

        let mut pooled = first.clone();
        pooled.add(&second);
        assert_eq!(pooled.placements, 5);
        assert_eq!(pooled.clear_events, 4);
        assert_eq!(pooled.cleared_lines, 14);
        assert_eq!(pooled.b2b.extend, 4);
        assert_eq!(pooled.b2b.no_chain, 1);
        assert_eq!(pooled.b2b.total(), 5);
        assert_eq!(pooled.clears.len(), 2);
        assert_eq!(pooled.clears[0].lines, 2);
        assert_eq!(pooled.clears[0].garbage_rows, 1);
        assert_eq!(pooled.clears[0].stack_rows, 1);
        assert_eq!(pooled.clears[1].lines, 4);
        assert_eq!(pooled.clears[1].count, 3);
        assert_eq!(pooled.clear_count_sum(), 4);
        assert_eq!(pooled.clear_line_sum(), 14);
        assert_eq!(pooled.zero_line_total(), 1);

        let json = serde_json::to_value(&pooled).unwrap();
        assert_eq!(json["placements"], 5);
        assert_eq!(json["b2b"]["extend"], 4);
        assert_eq!(json["b2b"]["maintain"], 0);
        assert_eq!(json["b2b"]["break"], 0);
        assert_eq!(json["b2b"]["no-chain"], 1);
        assert_eq!(json["clears"][1]["piece"], "t");
        assert_eq!(json["clears"][1]["b2b"], "extend");
    }

    #[test]
    fn long_chain_eligibility_thresholds_and_branches() {
        let mut composition = SideComposition::default();
        composition.record_long_chain(29, 30, true, false);
        assert_eq!(composition.long_chain, LongChainComposition::default());
        composition.record_long_chain(29, 29, true, false);
        assert_eq!(composition.long_chain, LongChainComposition::default());

        composition.record_long_chain(30, 29, true, false);
        assert_eq!(composition.long_chain.own.eligible, 1);
        assert_eq!(composition.long_chain.own.extends, 1);
        assert_eq!(composition.long_chain.own.breaks, 0);
        assert_eq!(composition.long_chain.own.no_break_eligible, 1);
        assert_eq!(composition.long_chain.own.no_break_extends, 1);
        assert_eq!(composition.long_chain.both, LongChainCounts::default());

        composition.record_long_chain(30, 30, false, false);
        assert_eq!(composition.long_chain.both.eligible, 1);
        assert_eq!(composition.long_chain.both.extends, 0);
        assert_eq!(composition.long_chain.both.no_break_eligible, 1);
        assert_eq!(composition.long_chain.both.no_break_extends, 0);
        assert_eq!(composition.long_chain.own.eligible, 2);

        composition.record_long_chain(31, 31, true, false);
        assert_eq!(composition.long_chain.both.eligible, 2);
        assert_eq!(composition.long_chain.both.extends, 1);
        assert_eq!(composition.long_chain.both.no_break_eligible, 2);
        assert_eq!(composition.long_chain.both.no_break_extends, 1);
        assert_eq!(composition.long_chain.own.eligible, 3);

        composition.record_long_chain(31, 31, false, true);
        assert_eq!(composition.long_chain.both.eligible, 3);
        assert_eq!(composition.long_chain.both.extends, 1);
        assert_eq!(composition.long_chain.both.breaks, 1);
        assert_eq!(composition.long_chain.both.no_break_eligible, 2);
        assert_eq!(composition.long_chain.both.no_break_extends, 1);
        assert_eq!(composition.long_chain.own.eligible, 4);
        assert_eq!(composition.long_chain.own.extends, 2);
        assert_eq!(composition.long_chain.own.breaks, 1);
        assert_eq!(composition.long_chain.own.no_break_eligible, 3);
        assert_eq!(composition.long_chain.own.no_break_extends, 2);

        composition.record_long_chain(30, 31, false, false);
        assert_eq!(composition.long_chain.own.eligible, 5);
        assert_eq!(composition.long_chain.own.no_break_eligible, 4);
        assert_eq!(composition.long_chain.both.eligible, 4);
        assert_eq!(composition.long_chain.both.no_break_eligible, 3);
    }

    #[test]
    fn long_chain_pools_counts_and_ratios_of_sums() {
        let empty = SideComposition::default();
        assert_eq!(empty.long_chain, LongChainComposition::default());

        let mut first = SideComposition::default();
        first.record_long_chain(30, 30, true, false);
        first.record_long_chain(31, 29, false, false);
        assert_eq!(first.long_chain.own.eligible, 2);
        assert_eq!(first.long_chain.own.extends, 1);
        assert_eq!(first.long_chain.both.eligible, 1);
        assert_eq!(first.long_chain.both.extends, 1);

        let mut second = SideComposition::default();
        second.record_long_chain(30, 30, true, false);
        second.record_long_chain(30, 30, false, false);
        second.record_long_chain(30, 30, false, true);
        assert_eq!(second.long_chain.own.eligible, 3);
        assert_eq!(second.long_chain.own.extends, 1);
        assert_eq!(second.long_chain.own.breaks, 1);
        assert_eq!(second.long_chain.own.no_break_eligible, 2);
        assert_eq!(second.long_chain.both.eligible, 3);
        assert_eq!(second.long_chain.both.extends, 1);
        assert_eq!(second.long_chain.both.breaks, 1);
        assert_eq!(second.long_chain.both.no_break_eligible, 2);
        assert_eq!(second.long_chain.both.no_break_extends, 1);

        let mut pooled = first.clone();
        pooled.add(&second);
        assert_eq!(pooled.long_chain.own.eligible, 5);
        assert_eq!(pooled.long_chain.own.extends, 2);
        assert_eq!(pooled.long_chain.own.breaks, 1);
        assert_eq!(pooled.long_chain.own.no_break_eligible, 4);
        assert_eq!(pooled.long_chain.own.no_break_extends, 2);
        assert_eq!(pooled.long_chain.both.eligible, 4);
        assert_eq!(pooled.long_chain.both.extends, 2);
        assert_eq!(pooled.long_chain.both.breaks, 1);
        assert_eq!(pooled.long_chain.both.no_break_eligible, 3);
        assert_eq!(pooled.long_chain.both.no_break_extends, 2);

        let own_ratio =
            pooled.long_chain.own.extends as f64 / pooled.long_chain.own.eligible as f64;
        let averaged = (first.long_chain.own.extends as f64 / first.long_chain.own.eligible as f64
            + second.long_chain.own.extends as f64 / second.long_chain.own.eligible as f64)
            / 2.0;
        assert!((own_ratio - 0.4).abs() < 1e-12);
        assert!((averaged - own_ratio).abs() > 1e-3);
    }

    #[test]
    fn long_chain_json_round_trip_and_backward_defaults() {
        let mut composition = SideComposition::default();
        composition.record_long_chain(30, 30, true, false);
        composition.record_long_chain(31, 29, false, false);
        composition.record_long_chain(30, 30, false, true);
        let json = serde_json::to_value(&composition).unwrap();
        assert_eq!(json["long_chain"]["both"]["eligible"], 2);
        assert_eq!(json["long_chain"]["both"]["extends"], 1);
        assert_eq!(json["long_chain"]["both"]["breaks"], 1);
        assert_eq!(json["long_chain"]["both"]["no_break_eligible"], 1);
        assert_eq!(json["long_chain"]["both"]["no_break_extends"], 1);
        assert_eq!(json["long_chain"]["own"]["eligible"], 3);
        assert_eq!(json["long_chain"]["own"]["extends"], 1);
        assert_eq!(json["long_chain"]["own"]["breaks"], 1);
        assert_eq!(json["long_chain"]["own"]["no_break_eligible"], 2);
        assert_eq!(json["long_chain"]["own"]["no_break_extends"], 1);

        let round_trip: SideComposition = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(round_trip, composition);

        let mut old = json.clone();
        old.as_object_mut().unwrap().remove("long_chain");
        let old_decoded: SideComposition = serde_json::from_value(old).unwrap();
        assert_eq!(old_decoded.long_chain, LongChainComposition::default());
        assert_eq!(old_decoded.placements, composition.placements);
        assert_eq!(old_decoded.clears, composition.clears);

        let mut partial = json.clone();
        partial["long_chain"] = serde_json::json!({"both": {"eligible": 7}});
        let partial_decoded: SideComposition = serde_json::from_value(partial).unwrap();
        assert_eq!(partial_decoded.long_chain.both.eligible, 7);
        assert_eq!(
            partial_decoded.long_chain.both,
            LongChainCounts {
                eligible: 7,
                ..LongChainCounts::default()
            }
        );
        assert_eq!(partial_decoded.long_chain.own, LongChainCounts::default());
    }

    #[test]
    fn match_job_serializes_engine_slots_only_when_secondary() {
        let job = MatchJob {
            engine_second: EngineSlot::Secondary,
            ..MatchJob::default()
        };
        let value = serde_json::to_value(&job).unwrap();
        assert!(value.get("engine_first").is_none());
        assert_eq!(value["engine_second"], "secondary");
        let decoded: MatchJob = serde_json::from_value(value).unwrap();
        assert_eq!(decoded.engine_second, EngineSlot::Secondary);
        let decoded: MatchJob = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(decoded.engine_first, EngineSlot::Primary);
        assert_eq!(decoded.engine_second, EngineSlot::Primary);
    }
}
