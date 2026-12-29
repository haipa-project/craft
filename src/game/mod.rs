pub mod runner;
pub mod simulation;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::live::MatchSnapshot;
use crate::platform::Platform;
use crate::protocol::SeatOptions;

pub const DEFAULT_MOVES: u64 = 3600;
pub const DEFAULT_BUDGET: u64 = 100;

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
        };
        assert_eq!(score_result(&win_by_dead), 1.0);
        let tie = MatchResult {
            first: player(4, 4, 2, 2, false),
            second: player(0, 0, 0, 1, false),
        };
        assert_eq!(score_result(&tie), 1.0);
        let equal = MatchResult {
            first: player(4, 4, 2, 2, false),
            second: player(4, 4, 2, 2, false),
        };
        assert_eq!(score_result(&equal), 0.5);
        let loss = MatchResult {
            first: player(0, 0, 0, 1, false),
            second: player(4, 4, 2, 2, false),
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
