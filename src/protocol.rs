use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::platform::Platform;
use crate::rules::{Piece, Spin};

pub const PROTOCOL_NAME: &str = "haipa-engine";
pub const PROTOCOL_VERSION: u32 = 5;
pub const BOARD_WIDTH: usize = 10;
pub const BOARD_HEIGHT: usize = 40;
const MAX_SPAWN_Y: usize = 22;

pub const COMMAND_HANDSHAKE: &str = "handshake";
pub const COMMAND_CONFIGURE: &str = "configure";
pub const COMMAND_MOVE: &str = "move";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EngineInfo {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HandshakeParams {
    pub protocol: String,
    pub version: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlatformInfo {
    pub name: Platform,
    pub theta_dim: usize,
    pub default_theta: Vec<f64>,
    pub board_width: usize,
    pub topout_height: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HandshakeResult {
    pub protocol: String,
    pub version: u32,
    pub engine: EngineInfo,
    pub platforms: Vec<PlatformInfo>,
}

impl HandshakeResult {
    pub fn platform(&self, platform: Platform) -> Result<&PlatformInfo, String> {
        self.platforms
            .iter()
            .find(|info| info.name == platform)
            .ok_or_else(|| format!("engine does not offer platform {platform}"))
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SeatOptions {
    pub budget: u64,
}

impl SeatOptions {
    pub fn validate(&self) -> Result<(), String> {
        if self.budget == 0 || self.budget > 100_000 {
            return Err("budget must be between 1 and 100000".to_string());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ConfigureParams {
    pub platform: Platform,
    pub theta: Vec<f64>,
    pub spawn_height: usize,
    pub options: SeatOptions,
}

impl ConfigureParams {
    pub fn validate(&self) -> Result<(), String> {
        self.options.validate()?;
        validate_board_y("spawn_height", self.spawn_height, 2)?;
        Ok(())
    }
}

fn validate_board_y(name: &str, value: usize, minimum: usize) -> Result<(), String> {
    if !(minimum..=MAX_SPAWN_Y).contains(&value) {
        return Err(format!(
            "{name} must be between {minimum} and {MAX_SPAWN_Y}"
        ));
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigureResult {}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TojMoveState {
    pub combo: i32,
    pub b2b: bool,
    pub under_attack: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct BotrisMoveState {
    pub combo: i32,
    pub b2b: bool,
    pub garbage: [i32; 2],
    pub multiplier: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IoGarbage {
    pub amount: u8,
    pub delay: u8,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct IoMoveState {
    pub combo: i32,
    pub b2b: i32,
    pub garbage: Vec<IoGarbage>,
    pub multiplier: f64,
    pub garbage_height: u8,
    pub opener_remaining: u8,
}

fn default_allow_stall() -> bool {
    true
}

fn default_burst_max() -> f64 {
    1.0
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct OpponentParams {
    pub board: Vec<u16>,
    pub current: Piece,
    pub position: [i32; 2],
    pub rotation: u8,
    pub start_y: usize,
    pub queue: Vec<Piece>,
    pub hold: Option<Piece>,
    pub can_hold: bool,
    pub state: Value,
}

impl OpponentParams {
    pub fn validate(&self) -> Result<(), String> {
        validate_player_placement(self.position, self.rotation, self.start_y)
    }
}

fn validate_player_placement(
    position: [i32; 2],
    rotation: u8,
    start_y: usize,
) -> Result<(), String> {
    if position[0] < 0
        || position[0] >= BOARD_WIDTH as i32
        || !(0..=i8::MAX as i32).contains(&position[1])
    {
        return Err(format!(
            "position must be within width {} and a non-negative coordinate",
            BOARD_WIDTH
        ));
    }
    if rotation > 3 {
        return Err("rotation must be between 0 and 3".to_string());
    }
    validate_board_y("start_y", start_y, 0)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MoveParams {
    pub board: Vec<u16>,
    pub current: Piece,
    pub position: [i32; 2],
    pub rotation: u8,
    pub start_y: usize,
    pub queue: Vec<Piece>,
    pub hold: Option<Piece>,
    pub can_hold: bool,
    pub state: Value,
    #[serde(default = "default_allow_stall")]
    pub allow_stall: bool,
    #[serde(default = "default_burst_max")]
    pub burst_max: f64,
    #[serde(default)]
    pub burst_credit: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opponent: Option<OpponentParams>,
}

impl MoveParams {
    pub fn validate(&self) -> Result<(), String> {
        validate_player_placement(self.position, self.rotation, self.start_y)?;
        if !self.burst_max.is_finite() || self.burst_max < 1.0 || self.burst_max > 3.0 {
            return Err("burst_max must be a finite number between 1 and 3".to_string());
        }
        if !self.burst_credit.is_finite() || self.burst_credit < 0.0 {
            return Err("burst_credit must be finite and non-negative".to_string());
        }
        if let Some(opponent) = &self.opponent {
            opponent.validate()?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Move {
    pub piece: Piece,
    pub hold: bool,
    pub cells: Vec<[i32; 2]>,
    pub spin: Spin,
}

#[derive(Clone, Debug, PartialEq)]
pub enum MoveResponse {
    Move {
        movement: Option<Move>,
        burst: f64,
    },
    Stall {
        reason: Option<String>,
        confidence: Option<f64>,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResponseError {
    pub code: String,
    pub message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn move_json_uses_protocol_field_names() {
        let movement = Move {
            piece: Piece::T,
            hold: true,
            cells: vec![[4, 0], [5, 0], [6, 0], [5, 1]],
            spin: Spin::Mini,
        };
        let value = serde_json::to_value(&movement).unwrap();
        assert_eq!(value["piece"], "T");
        assert_eq!(value["spin"], "mini");
        assert_eq!(value["hold"], true);
        let decoded: Move = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, movement);
    }

    #[test]
    fn configure_params_serialize_seat_fields() {
        let params = ConfigureParams {
            platform: Platform::Toj,
            theta: vec![1.0, 2.0],
            spawn_height: 20,
            options: SeatOptions { budget: 100 },
        };
        let value = serde_json::to_value(&params).unwrap();
        assert_eq!(value["platform"], "toj");
        assert_eq!(value["theta"], serde_json::json!([1.0, 2.0]));
        assert_eq!(value["spawn_height"], 20);
        assert!(value.get("start_y").is_none());
        assert_eq!(value["options"], serde_json::json!({"budget": 100}));
        assert!(value.get("session").is_none());
        let decoded: ConfigureParams = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, params);
    }

    #[test]
    fn move_params_serialize_position_and_rotation() {
        let params = MoveParams {
            board: vec![0; BOARD_HEIGHT],
            current: Piece::T,
            position: [3, 20],
            rotation: 1,
            start_y: 20,
            queue: vec![Piece::I],
            hold: Some(Piece::L),
            can_hold: true,
            state: serde_json::json!({"combo": 0, "b2b": false, "under_attack": 0}),
            allow_stall: true,
            burst_max: 1.0,
            burst_credit: 0.0,
            opponent: None,
        };
        let value = serde_json::to_value(&params).unwrap();
        assert_eq!(value["current"], "T");
        assert_eq!(value["position"], serde_json::json!([3, 20]));
        assert_eq!(value["rotation"], 1);
        assert_eq!(value["start_y"], 20);
        assert_eq!(value["can_hold"], true);
        assert_eq!(value["allow_stall"], true);
        assert_eq!(value["burst_max"], 1.0);
        assert_eq!(value["burst_credit"], 0.0);
        assert!(value.get("opponent").is_none());
        let decoded: MoveParams = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, params);
    }

    #[test]
    fn configure_and_move_validation() {
        let valid_configure = ConfigureParams {
            platform: Platform::Toj,
            theta: vec![],
            spawn_height: 20,
            options: SeatOptions { budget: 100 },
        };
        assert!(valid_configure.validate().is_ok());
        assert!(ConfigureParams {
            spawn_height: 1,
            ..valid_configure.clone()
        }
        .validate()
        .is_err());
        assert!(ConfigureParams {
            spawn_height: MAX_SPAWN_Y + 1,
            ..valid_configure
        }
        .validate()
        .is_err());

        let valid_move = MoveParams {
            board: vec![0; BOARD_HEIGHT],
            current: Piece::T,
            position: [3, 20],
            rotation: 0,
            start_y: 20,
            queue: vec![Piece::I],
            hold: None,
            can_hold: true,
            state: Value::Null,
            allow_stall: true,
            burst_max: 1.0,
            burst_credit: 0.0,
            opponent: None,
        };
        assert!(valid_move.validate().is_ok());
        assert!(MoveParams {
            position: [BOARD_WIDTH as i32, 0],
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        assert!(MoveParams {
            rotation: 4,
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        for start_y in [0, 1, MAX_SPAWN_Y] {
            assert!(MoveParams {
                start_y,
                ..valid_move.clone()
            }
            .validate()
            .is_ok());
        }
        assert!(MoveParams {
            start_y: MAX_SPAWN_Y + 1,
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        assert!(MoveParams {
            board: vec![0; 24],
            ..valid_move.clone()
        }
        .validate()
        .is_ok());
        assert!(MoveParams {
            board: vec![0; 48],
            ..valid_move.clone()
        }
        .validate()
        .is_ok());
        assert!(MoveParams {
            burst_max: 1.5,
            ..valid_move.clone()
        }
        .validate()
        .is_ok());
        assert!(MoveParams {
            burst_max: 0.5,
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        assert!(MoveParams {
            burst_max: 4.0,
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        assert!(MoveParams {
            burst_max: f64::NAN,
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        assert!(MoveParams {
            burst_credit: -1.0,
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        assert!(MoveParams {
            burst_credit: f64::NAN,
            ..valid_move.clone()
        }
        .validate()
        .is_err());
        assert!(MoveParams {
            opponent: Some(OpponentParams {
                board: vec![0; BOARD_HEIGHT],
                current: Piece::I,
                position: [3, 20],
                rotation: 0,
                start_y: 20,
                queue: vec![Piece::T],
                hold: None,
                can_hold: true,
                state: Value::Null,
            }),
            ..valid_move
        }
        .validate()
        .is_ok());
    }

    #[test]
    fn seat_options_validate_ranges() {
        let valid = SeatOptions { budget: 100 };
        assert!(valid.validate().is_ok());
        assert!(SeatOptions { budget: 0 }.validate().is_err());
        assert!(SeatOptions { budget: 100_001 }.validate().is_err());
    }

    #[test]
    fn options_use_budget_protocol_field() {
        let options = SeatOptions { budget: 100 };
        let value = serde_json::to_value(&options).unwrap();
        assert_eq!(value, serde_json::json!({"budget": 100}));
        let decoded: SeatOptions =
            serde_json::from_value(serde_json::json!({"budget": 42})).unwrap();
        assert_eq!(decoded.budget, 42);
    }
}
