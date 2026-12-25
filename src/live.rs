use crate::platform::Platform;
use crate::rules::{Board, GarbageMeter, Piece};

#[derive(Clone, Debug)]
pub struct PlayerSnapshot {
    pub board: Board,
    pub hold: Option<Piece>,
    pub next: Vec<Piece>,
    pub current: Piece,
    pub combo: i32,
    pub b2b: i32,
    pub under_attack: i32,
    pub garbage: GarbageMeter,
    pub attack: u64,
    pub raw_attack: u64,
    pub clear: u64,
    pub moves: u64,
    pub dead: bool,
}

#[derive(Clone, Debug)]
pub struct MatchSnapshot {
    pub platform: Platform,
    pub label: String,
    pub match_key: u64,
    pub turn: u64,
    pub finished: bool,
    pub first: PlayerSnapshot,
    pub second: PlayerSnapshot,
}
