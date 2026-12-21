pub mod runner;
pub mod simulation;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::live::MatchSnapshot;
use crate::platform::Platform;
use crate::protocol::{PlatformInfo, SeatOptions};

pub const DEFAULT_MOVES: u64 = 3600;
pub const DEFAULT_BUDGET: u64 = 100;
pub const DEFAULT_MAXDEPTH: u64 = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seat {
    First,
    Second,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchOptions {
    pub moves: u64,
    #[serde(alias = "iters")]
    pub budget: u64,
    pub maxdepth: u64,
    #[serde(alias = "iters_first", skip_serializing_if = "Option::is_none")]
    pub budget_first: Option<u64>,
    #[serde(alias = "iters_second", skip_serializing_if = "Option::is_none")]
    pub budget_second: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maxdepth_first: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maxdepth_second: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sigma_first: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sigma_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_first: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_second: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub halt_first: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub halt_second: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tt_bits_first: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tt_bits_second: Option<u64>,
}

impl Default for MatchOptions {
    fn default() -> Self {
        Self {
            moves: DEFAULT_MOVES,
            budget: DEFAULT_BUDGET,
            maxdepth: DEFAULT_MAXDEPTH,
            budget_first: None,
            budget_second: None,
            maxdepth_first: None,
            maxdepth_second: None,
            sigma_first: None,
            sigma_second: None,
            peak_first: None,
            peak_second: None,
            halt_first: None,
            halt_second: None,
            tt_bits_first: None,
            tt_bits_second: None,
        }
    }
}

fn sigma_valid(value: f64) -> bool {
    value.is_finite() && value > 0.0 && value <= 64.0
}

fn peak_valid(value: f64) -> bool {
    value.is_finite() && value > 0.0 && value <= 2.0
}

impl MatchOptions {
    pub fn validate(&self) -> Result<(), String> {
        if self.moves == 0 || self.moves > 10_000 {
            return Err("moves must be between 1 and 10000".to_string());
        }
        if self.budget == 0 || self.budget > 100_000 {
            return Err("budget must be between 1 and 100000".to_string());
        }
        if self.maxdepth == 0 || self.maxdepth > 12 {
            return Err("maxdepth must be between 1 and 12".to_string());
        }
        for (name, value) in [
            ("budget_first", self.budget_first),
            ("budget_second", self.budget_second),
        ] {
            if matches!(value, Some(0)) || value.is_some_and(|value| value > 100_000) {
                return Err(format!("{name} must be between 1 and 100000"));
            }
        }
        for (name, value) in [
            ("maxdepth_first", self.maxdepth_first),
            ("maxdepth_second", self.maxdepth_second),
        ] {
            if matches!(value, Some(0)) || value.is_some_and(|value| value > 12) {
                return Err(format!("{name} must be between 1 and 12"));
            }
        }
        for (name, value) in [
            ("sigma_first", self.sigma_first),
            ("sigma_second", self.sigma_second),
        ] {
            if value.is_some_and(|value| !sigma_valid(value)) {
                return Err(format!("{name} must be finite and in (0, 64]"));
            }
        }
        for (name, value) in [
            ("peak_first", self.peak_first),
            ("peak_second", self.peak_second),
        ] {
            if value.is_some_and(|value| !peak_valid(value)) {
                return Err(format!("{name} must be finite and in (0, 2]"));
            }
        }
        for (name, value) in [
            ("halt_first", self.halt_first),
            ("halt_second", self.halt_second),
        ] {
            if value.is_some_and(|value| !(51..=100).contains(&value)) {
                return Err(format!("{name} must be between 51 and 100"));
            }
        }
        for (name, value) in [
            ("tt_bits_first", self.tt_bits_first),
            ("tt_bits_second", self.tt_bits_second),
        ] {
            if value.is_some_and(|value| !(8..=20).contains(&value)) {
                return Err(format!("{name} must be between 8 and 20"));
            }
        }
        Ok(())
    }

    pub fn seat_options(&self, info: &PlatformInfo, seat: Seat) -> Result<SeatOptions, String> {
        self.validate()?;
        info.search_defaults.validate()?;
        let (
            budget_override,
            maxdepth_override,
            sigma_override,
            peak_override,
            halt_override,
            tt_bits_override,
        ) = match seat {
            Seat::First => (
                self.budget_first,
                self.maxdepth_first,
                self.sigma_first,
                self.peak_first,
                self.halt_first,
                self.tt_bits_first,
            ),
            Seat::Second => (
                self.budget_second,
                self.maxdepth_second,
                self.sigma_second,
                self.peak_second,
                self.halt_second,
                self.tt_bits_second,
            ),
        };
        let defaults = &info.search_defaults;
        let options = SeatOptions {
            budget: budget_override.unwrap_or(self.budget),
            maxdepth: maxdepth_override.unwrap_or(self.maxdepth),
            sigma: sigma_override.unwrap_or(defaults.sigma),
            peak: peak_override.unwrap_or(defaults.peak),
            halt_percent: halt_override.unwrap_or(defaults.halt_percent),
            tt_bits: tt_bits_override.unwrap_or(defaults.tt_bits),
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
        let info = PlatformInfo {
            name: Platform::Toj,
            theta_dim: 1,
            default_theta: vec![0.0],
            board_width: 10,
            board_height: 24,
            visible_height: 20,
            topout_height: Some(20),
            lookahead_cap: None,
            search_defaults: crate::protocol::SearchDefaults {
                budget: 100,
                maxdepth: 6,
                sigma: 3.0,
                peak: 0.75,
                halt_percent: 95,
                tt_bits: 14,
            },
        };
        let options = MatchOptions::default();
        let first = options.seat_options(&info, Seat::First).unwrap();
        assert_eq!(
            first,
            SeatOptions {
                budget: 100,
                maxdepth: 6,
                sigma: 3.0,
                peak: 0.75,
                halt_percent: 95,
                tt_bits: 14
            }
        );
        let options = MatchOptions {
            budget: 200,
            budget_first: Some(150),
            budget_second: Some(250),
            sigma_first: Some(4.5),
            maxdepth_second: Some(5),
            ..MatchOptions::default()
        };
        let first = options.seat_options(&info, Seat::First).unwrap();
        let second = options.seat_options(&info, Seat::Second).unwrap();
        assert_eq!((first.budget, first.sigma, first.maxdepth), (150, 4.5, 6));
        assert_eq!(
            (second.budget, second.sigma, second.maxdepth),
            (250, 3.0, 5)
        );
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
            maxdepth: 13,
            ..MatchOptions::default()
        }
        .validate()
        .is_err());
        assert!(MatchOptions {
            tt_bits_first: Some(7),
            ..MatchOptions::default()
        }
        .validate()
        .is_err());
        assert!(MatchOptions {
            sigma_second: Some(f64::NAN),
            ..MatchOptions::default()
        }
        .validate()
        .is_err());
    }

    #[test]
    fn options_round_trip_json() {
        let options = MatchOptions {
            budget: 200,
            sigma_first: Some(4.16),
            tt_bits_second: Some(15),
            ..MatchOptions::default()
        };
        let encoded = serde_json::to_value(&options).unwrap();
        assert_eq!(encoded["budget"], 200);
        assert_eq!(encoded["sigma_first"], 4.16);
        assert!(encoded.get("sigma_second").is_none());
        assert!(encoded.get("iters").is_none());
        let decoded: MatchOptions = serde_json::from_value(
            serde_json::json!({"budget": 200, "sigma_first": 4.16, "tt_bits_second": 15}),
        )
        .unwrap();
        assert_eq!(decoded, options);
        let legacy: MatchOptions = serde_json::from_value(serde_json::json!({
            "iters": 180,
            "iters_first": 160,
            "iters_second": 140
        }))
        .unwrap();
        assert_eq!(legacy.budget, 180);
        assert_eq!(legacy.budget_first, Some(160));
        assert_eq!(legacy.budget_second, Some(140));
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
