use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::platform::Platform;
use crate::rules::{Piece, Spin};

pub const PROTOCOL_NAME: &str = "haipa-engine";
pub const PROTOCOL_VERSION: u32 = 1;
pub const BOARD_WIDTH: usize = 10;
pub const BOARD_HEIGHT: usize = 24;

pub const COMMAND_HANDSHAKE: &str = "handshake";
pub const COMMAND_CONFIGURE: &str = "configure";
pub const COMMAND_MOVE: &str = "move";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EngineInfo {
    pub name: String,
    pub version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct HandshakeParams {
    pub protocol: String,
    pub version: u32,
    pub client: ClientInfo,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct PlatformInfo {
    pub name: Platform,
    pub theta_dim: usize,
    pub default_theta: Vec<f64>,
    pub board_width: usize,
    pub board_height: usize,
    pub visible_height: usize,
    pub topout_height: Option<usize>,
    pub lookahead_cap: Option<usize>,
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
    pub options: SeatOptions,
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
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct MoveParams {
    pub board: Vec<u16>,
    pub current: Piece,
    pub queue: Vec<Piece>,
    pub hold: Option<Piece>,
    pub state: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Move {
    pub piece: Piece,
    pub hold: bool,
    pub cells: Vec<[i32; 2]>,
    pub spin: Spin,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MoveResult {
    #[serde(rename = "move")]
    pub movement: Option<Move>,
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
        let movement = MoveResult {
            movement: Some(Move {
                piece: Piece::T,
                hold: true,
                cells: vec![[4, 0], [5, 0], [6, 0], [5, 1]],
                spin: Spin::Mini,
            }),
        };
        let value = serde_json::to_value(&movement).unwrap();
        assert_eq!(value["move"]["piece"], "T");
        assert_eq!(value["move"]["spin"], "mini");
        assert_eq!(value["move"]["hold"], true);
        let decoded: MoveResult = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, movement);
        assert_eq!(
            serde_json::to_value(MoveResult { movement: None }).unwrap()["move"],
            Value::Null
        );
    }

    #[test]
    fn configure_params_serialize_seat_fields() {
        let params = ConfigureParams {
            platform: Platform::Toj,
            theta: vec![1.0, 2.0],
            options: SeatOptions { budget: 100 },
        };
        let value = serde_json::to_value(&params).unwrap();
        assert_eq!(value["platform"], "toj");
        assert_eq!(value["theta"], serde_json::json!([1.0, 2.0]));
        assert_eq!(value["options"], serde_json::json!({"budget": 100}));
        assert!(value.get("session").is_none());
        let decoded: ConfigureParams = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, params);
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
