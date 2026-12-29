use std::collections::VecDeque;

use serde_json::{json, Value};

use crate::platform::Platform;
use crate::rules::board::{Board, BOARD_WIDTH, VISIBLE_HEIGHT};
use crate::rules::piece::{Piece, Spin};
use crate::rules::rng::{make_bag as rng_make_bag, uniform_below, Mt19937_64};
use crate::rules::{GarbageMeter, PlatformRules, TurnOutcome};

pub const COMBO_TABLE: [i32; 10] = [0, 0, 0, 1, 1, 2, 2, 3, 3, 4];
pub const TOPOUT_HEIGHT: usize = 20;
const PENDING_LIMIT: u64 = i8::MAX as u64;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TojBattle {
    pub combo: i32,
    pub b2b: bool,
    pub under_attack: i32,
    pub incoming: VecDeque<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TojRules;

pub fn combo_attack(combo: i32) -> i32 {
    let index = combo.max(0) as usize;
    COMBO_TABLE[index.min(COMBO_TABLE.len() - 1)]
}

pub fn attack(battle: &mut TojBattle, clear: usize, spin: Spin, perfect_clear: bool) -> u64 {
    let mut value: u64 = 0;
    if clear == 0 {
        battle.combo = 0;
    } else {
        battle.combo += 1;
        let b2b = battle.b2b as u64;
        let difficult = clear == 4 || spin != Spin::None;
        match clear {
            1 => {
                value = match spin {
                    Spin::Mini => 1 + b2b,
                    Spin::Full => 2 + b2b,
                    Spin::None => 0,
                };
            }
            2 => value = if difficult { 4 + b2b } else { 1 },
            3 => value = if difficult { 6 + b2b * 2 } else { 2 },
            4 => value = 4 + b2b,
            _ => {}
        }
        battle.b2b = difficult;
        value += combo_attack(battle.combo) as u64;
    }
    value + if perfect_clear { 6 } else { 0 }
}

pub fn receive(battle: &mut TojBattle, value: u64) {
    if value > 0 {
        battle.incoming.push_back(value);
        battle.under_attack = pending(&battle.incoming);
    }
}

pub fn cancel(battle: &mut TojBattle, mut value: u64) -> u64 {
    while value > 0 {
        let Some(front) = battle.incoming.front_mut() else {
            break;
        };
        let canceled = value.min(*front);
        value -= canceled;
        *front -= canceled;
        let remove = *front == 0;
        if remove {
            battle.incoming.pop_front();
        }
    }
    battle.under_attack = pending(&battle.incoming);
    value
}

pub fn pending(incoming: &VecDeque<u64>) -> i32 {
    let mut total: u64 = 0;
    for &packet in incoming {
        total += packet.min(PENDING_LIMIT - total);
    }
    total as i32
}

pub fn rise_garbage(board: &mut Board, lines: usize, hole: usize) -> bool {
    board.rise_garbage_rows(lines, hole)
}

pub fn apply_garbage(
    battle: &mut TojBattle,
    board: &mut Board,
    clear: usize,
    rng: &mut Mt19937_64,
) -> bool {
    if clear != 0 {
        return true;
    }
    while let Some(packet) = battle.incoming.pop_front() {
        let hole = uniform_below(rng, BOARD_WIDTH as u64) as usize;
        if !rise_garbage(board, packet as usize, hole) {
            battle.under_attack = pending(&battle.incoming);
            return false;
        }
    }
    battle.under_attack = 0;
    true
}

pub fn resolve_turn(
    battle: &mut TojBattle,
    board: &mut Board,
    clear: usize,
    spin: Spin,
    perfect_clear: bool,
    garbage_rng: &mut Mt19937_64,
) -> TurnOutcome {
    let was_b2b = battle.b2b;
    let b2b_clear = clear > 0 && (clear == 4 || spin != Spin::None);
    let attack = attack(battle, clear, spin, perfect_clear);
    let raw_attack = attack;
    let outgoing = cancel(battle, attack);
    let dead = !apply_garbage(battle, board, clear, garbage_rng);
    TurnOutcome {
        b2b_clear,
        b2b_break: was_b2b && clear > 0 && !b2b_clear,
        ..TurnOutcome::single(attack, raw_attack, outgoing, dead)
    }
}

pub fn engine_state(battle: &TojBattle) -> Value {
    json!({
        "combo": battle.combo,
        "b2b": battle.b2b,
        "under_attack": pending(&battle.incoming),
    })
}

pub fn display_counters(battle: &TojBattle) -> (i32, i32, i32) {
    (
        battle.combo,
        if battle.b2b { 1 } else { 0 },
        pending(&battle.incoming),
    )
}

pub fn garbage_meter(battle: &TojBattle) -> GarbageMeter {
    GarbageMeter {
        active: pending(&battle.incoming),
        pending: 0,
    }
}

pub fn topout(cells: &[[i32; 2]]) -> bool {
    cells.iter().any(|cell| cell[1] >= TOPOUT_HEIGHT as i32)
}

impl PlatformRules for TojRules {
    type Battle = TojBattle;
    const PLATFORM: Platform = Platform::Toj;
    const VISIBLE_HEIGHT: usize = VISIBLE_HEIGHT;
    const TOPOUT_HEIGHT: Option<usize> = Some(TOPOUT_HEIGHT);
    const QUEUE_LENGTH: usize = 6;
    const DELIVER_IMMEDIATELY: bool = false;
    const SPAWN_HEIGHT: usize = 20;

    fn make_bag(rng: &mut Mt19937_64) -> [Piece; 7] {
        rng_make_bag(rng)
    }

    fn spawn_y(_board: &Board, _piece: Piece, _previous_clear: usize) -> usize {
        Self::SPAWN_HEIGHT
    }

    fn topout(cells: &[[i32; 2]]) -> bool {
        topout(cells)
    }

    fn resolve_turn(
        battle: &mut Self::Battle,
        board: &mut Board,
        clear: usize,
        _cleared_rows: u64,
        spin: Spin,
        perfect_clear: bool,
        garbage_rng: &mut Mt19937_64,
    ) -> TurnOutcome {
        resolve_turn(battle, board, clear, spin, perfect_clear, garbage_rng)
    }

    fn receive(battle: &mut Self::Battle, attack: u64) {
        receive(battle, attack)
    }

    fn banked_attack(_battle: &Self::Battle) -> u64 {
        0
    }

    fn engine_state(battle: &Self::Battle) -> Value {
        engine_state(battle)
    }

    fn display_counters(battle: &Self::Battle) -> (i32, i32, i32) {
        display_counters(battle)
    }

    fn garbage_meter(battle: &Self::Battle) -> GarbageMeter {
        garbage_meter(battle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::board::{BOARD_HEIGHT, CELL_EMPTY, CELL_GARBAGE};
    use crate::rules::rng;

    fn rows_with_hole(hole: usize) -> u16 {
        ((1u16 << BOARD_WIDTH) - 1) & !(1u16 << hole)
    }

    #[test]
    fn attack_sequence_matches_cpp() {
        let cases: [(usize, Spin, bool, u64, i32, bool); 14] = [
            (1, Spin::None, false, 0, 1, false),
            (1, Spin::Mini, false, 1, 2, true),
            (1, Spin::Full, false, 4, 3, true),
            (2, Spin::None, false, 2, 4, false),
            (2, Spin::Full, false, 6, 5, true),
            (3, Spin::None, false, 4, 6, false),
            (3, Spin::Full, false, 9, 7, true),
            (4, Spin::None, false, 8, 8, true),
            (4, Spin::None, false, 9, 9, true),
            (1, Spin::Full, false, 7, 10, true),
            (1, Spin::Mini, false, 6, 11, true),
            (0, Spin::None, true, 6, 0, true),
            (0, Spin::None, false, 0, 0, true),
            (2, Spin::None, true, 7, 1, false),
        ];
        let mut battle = TojBattle::default();
        for (clear, spin, perfect_clear, expected, combo, b2b) in cases {
            assert_eq!(attack(&mut battle, clear, spin, perfect_clear), expected);
            assert_eq!(battle.combo, combo);
            assert_eq!(battle.b2b, b2b);
        }
    }

    #[test]
    fn combo_table_clamps() {
        assert_eq!(combo_attack(-5), 0);
        assert_eq!(combo_attack(0), 0);
        assert_eq!(combo_attack(3), 1);
        assert_eq!(combo_attack(9), 4);
        assert_eq!(combo_attack(100), 4);
    }

    #[test]
    fn pending_caps_at_int8_max() {
        let mut incoming = VecDeque::new();
        incoming.push_back(200);
        incoming.push_back(127);
        incoming.push_back(5);
        assert_eq!(pending(&incoming), 127);
        let mut incoming = VecDeque::new();
        incoming.push_back(15);
        incoming.push_back(20);
        incoming.push_back(30);
        assert_eq!(pending(&incoming), 65);
    }

    #[test]
    fn receive_and_cancel_packets() {
        let mut battle = TojBattle::default();
        receive(&mut battle, 0);
        assert!(battle.incoming.is_empty());
        assert_eq!(battle.under_attack, 0);
        receive(&mut battle, 100);
        assert_eq!(battle.under_attack, 100);
        receive(&mut battle, 100);
        assert_eq!(battle.under_attack, 127);
        assert_eq!(battle.incoming, VecDeque::from([100, 100]));
        assert_eq!(cancel(&mut battle, 0), 0);
        assert_eq!(battle.under_attack, 127);
        assert_eq!(cancel(&mut battle, 50), 0);
        assert_eq!(battle.incoming, VecDeque::from([50, 100]));
        assert_eq!(battle.under_attack, 127);
        assert_eq!(cancel(&mut battle, 60), 0);
        assert_eq!(battle.incoming, VecDeque::from([90]));
        assert_eq!(battle.under_attack, 90);
        assert_eq!(cancel(&mut battle, 95), 5);
        assert!(battle.incoming.is_empty());
        assert_eq!(battle.under_attack, 0);
    }

    #[test]
    fn apply_garbage_with_clear_keeps_packets_and_rng() {
        let mut battle = TojBattle::default();
        receive(&mut battle, 2);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 1, &mut rng));
        assert!(board.is_empty());
        assert_eq!(battle.incoming, VecDeque::from([2]));
        assert_eq!(battle.under_attack, 2);
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_rises_each_packet_with_own_hole() {
        let mut battle = TojBattle::default();
        receive(&mut battle, 2);
        receive(&mut battle, 3);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert!(battle.incoming.is_empty());
        assert_eq!(battle.under_attack, 0);
        let rows = board.rows();
        for row in &rows[0..3] {
            assert_eq!(*row, rows_with_hole(8));
        }
        for row in &rows[3..5] {
            assert_eq!(*row, rows_with_hole(6));
        }
        for row in &rows[5..BOARD_HEIGHT] {
            assert_eq!(*row, 0);
        }
        assert_eq!(board.cell(8, 0), CELL_EMPTY);
        assert_eq!(board.cell(0, 0), CELL_GARBAGE);
        let _ = rng::uniform_below(&mut reference, BOARD_WIDTH as u64);
        let _ = rng::uniform_below(&mut reference, BOARD_WIDTH as u64);
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_empty_incoming_draws_no_rng() {
        let mut battle = TojBattle {
            under_attack: 9,
            ..TojBattle::default()
        };
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(9);
        let mut reference = rng::Mt19937_64::new(9);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack, 0);
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_failure_keeps_remaining_packets() {
        let mut battle = TojBattle::default();
        receive(&mut battle, BOARD_HEIGHT as u64);
        receive(&mut battle, 5);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(!apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.incoming, VecDeque::from([5]));
        assert_eq!(battle.under_attack, 5);
        assert!(board.is_empty());
        let _ = rng::uniform_below(&mut reference, BOARD_WIDTH as u64);
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_failure_after_success_keeps_risen_rows() {
        let mut battle = TojBattle::default();
        receive(&mut battle, 2);
        receive(&mut battle, BOARD_HEIGHT as u64 + 1);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        assert!(!apply_garbage(&mut battle, &mut board, 0, &mut rng));
        let rows = board.rows();
        for row in &rows[0..2] {
            assert_eq!(*row, rows_with_hole(6));
        }
        for row in &rows[2..BOARD_HEIGHT] {
            assert_eq!(*row, 0);
        }
        assert_eq!(battle.under_attack, 0);
        assert!(battle.incoming.is_empty());
    }

    #[test]
    fn rise_garbage_zero_and_bounds() {
        let mut board = Board::new();
        assert!(rise_garbage(&mut board, 0, 3));
        assert!(board.is_empty());
        assert!(!rise_garbage(&mut board, BOARD_HEIGHT, 3));
        assert!(!rise_garbage(&mut board, 1, 10));
        assert!(rise_garbage(&mut board, 1, 3));
        assert_eq!(board.rows()[0], rows_with_hole(3));
    }

    #[test]
    fn resolve_turn_cancels_then_applies_garbage() {
        let mut battle = TojBattle::default();
        receive(&mut battle, 3);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 4, Spin::None, false, &mut rng);
        assert_eq!(outcome.attack, 4);
        assert_eq!(outcome.raw_attack, 4);
        assert_eq!(outcome.outgoing, 1);
        assert!(!outcome.dead);
        assert_eq!(battle.under_attack, 0);
        assert!(battle.incoming.is_empty());
        assert!(board.is_empty());
    }

    #[test]
    fn resolve_turn_rises_pending_when_no_clear() {
        let mut battle = TojBattle::default();
        receive(&mut battle, 2);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 0, Spin::None, false, &mut rng);
        assert_eq!(outcome.attack, 0);
        assert_eq!(outcome.raw_attack, 0);
        assert_eq!(outcome.outgoing, 0);
        assert!(!outcome.dead);
        assert_eq!(board.rows()[0], rows_with_hole(6));
        assert_eq!(board.rows()[1], rows_with_hole(6));
        assert_eq!(battle.combo, 0);
    }

    #[test]
    fn resolve_turn_dead_on_oversized_packet() {
        let mut battle = TojBattle::default();
        receive(&mut battle, BOARD_HEIGHT as u64 + 1);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 0, Spin::None, false, &mut rng);
        assert!(outcome.dead);
        assert_eq!(battle.under_attack, 0);
        assert!(board.is_empty());
    }

    #[test]
    fn engine_state_and_display_counters() {
        let mut battle = TojBattle::default();
        assert_eq!(
            engine_state(&battle),
            json!({"combo": 0, "b2b": false, "under_attack": 0})
        );
        assert_eq!(display_counters(&battle), (0, 0, 0));
        attack(&mut battle, 4, Spin::None, false);
        receive(&mut battle, 200);
        assert_eq!(
            engine_state(&battle),
            json!({"combo": 1, "b2b": true, "under_attack": 127})
        );
        assert_eq!(display_counters(&battle), (1, 1, 127));
        assert!(engine_state(&battle)["b2b"].is_boolean());
    }

    #[test]
    fn topout_checks_visible_height() {
        assert!(!topout(&[[0, 0], [1, 19], [2, 19], [3, 19]]));
        assert!(topout(&[[0, 0], [1, 20], [2, 19], [3, 19]]));
        assert!(topout(&[[0, 23]]));
        assert!(!TojRules::topout(&[[0, 19]]));
        assert!(TojRules::topout(&[[0, 20]]));
    }

    #[test]
    fn trait_constants() {
        assert_eq!(TojRules::PLATFORM, Platform::Toj);
        assert_eq!(TojRules::VISIBLE_HEIGHT, 20);
        assert_eq!(TojRules::TOPOUT_HEIGHT, Some(20));
        assert_eq!(TojRules::QUEUE_LENGTH, 6);
        const {
            assert!(!TojRules::DELIVER_IMMEDIATELY);
        }
    }

    #[test]
    fn trait_make_bag_matches_rng() {
        let mut a = rng::Mt19937_64::new(42);
        let mut b = rng::Mt19937_64::new(42);
        for _ in 0..3 {
            assert_eq!(TojRules::make_bag(&mut a), rng::make_bag(&mut b));
        }
    }

    #[test]
    fn resolve_turn_tracks_b2b_clears_and_breaks() {
        let mut battle = TojBattle::default();
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let quad = resolve_turn(&mut battle, &mut board, 4, Spin::None, false, &mut rng);
        assert!(quad.b2b_clear);
        assert!(!quad.b2b_break);
        assert!(battle.b2b);
        let quiet = resolve_turn(&mut battle, &mut board, 0, Spin::None, false, &mut rng);
        assert!(!quiet.b2b_clear);
        assert!(!quiet.b2b_break);
        assert!(battle.b2b);
        let single = resolve_turn(&mut battle, &mut board, 1, Spin::None, false, &mut rng);
        assert!(!single.b2b_clear);
        assert!(single.b2b_break);
        assert!(!battle.b2b);
        let plain = resolve_turn(&mut battle, &mut board, 2, Spin::None, false, &mut rng);
        assert!(!plain.b2b_clear);
        assert!(!plain.b2b_break);
        let spin = resolve_turn(&mut battle, &mut board, 1, Spin::Mini, false, &mut rng);
        assert!(spin.b2b_clear);
        assert!(!spin.b2b_break);
    }
}
