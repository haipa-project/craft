use serde_json::{json, Value};

use crate::platform::Platform;
use crate::rules::board::{Board, BOARD_WIDTH, VISIBLE_HEIGHT};
use crate::rules::piece::{Piece, Spin};
use crate::rules::rng::{make_bag as rng_make_bag, uniform_below, uniform_unit, Mt19937_64};
use crate::rules::{GarbageMeter, PlatformRules, TurnOutcome};

pub const COMBO_TABLE: [i32; 10] = [0, 0, 1, 1, 1, 2, 2, 3, 3, 4];
pub const ATTACK_TABLE: [i32; 9] = [0, 1, 2, 4, 4, 2, 6, 10, 1];
pub const ATTACK_SINGLE: usize = 0;
pub const ATTACK_DOUBLE: usize = 1;
pub const ATTACK_TRIPLE: usize = 2;
pub const ATTACK_QUAD: usize = 3;
pub const ATTACK_ASD: usize = 4;
pub const ATTACK_ASS: usize = 5;
pub const ATTACK_AST: usize = 6;
pub const ATTACK_PC: usize = 7;
pub const ATTACK_B2B: usize = 8;
pub const MULTIPLIER_PIECES: usize = 225;
pub const MULTIPLIER_SPAN: f64 = 12.5;
pub const MULTIPLIER_STEP: f64 = 0.1;
pub const GARBAGE_MESSINESS: f64 = 0.05;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BotrisGarbage {
    pub lines: u8,
    pub steps: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BotrisGarbageQueue {
    pub lines: [i32; 2],
}

impl BotrisGarbageQueue {
    pub fn push(&mut self, garbage: BotrisGarbage) {
        let slot = if garbage.steps > 0 { 1 } else { 0 };
        self.lines[slot] += garbage.lines as i32;
    }

    pub fn reduce(&mut self, mut attack: i32) -> i32 {
        for slot in &mut self.lines {
            let taken = attack.min(*slot);
            *slot -= taken;
            attack -= taken;
        }
        attack
    }

    pub fn tick(&mut self) {
        self.lines[0] += self.lines[1];
        self.lines[1] = 0;
    }

    pub fn take_damage(&mut self, cap: i32) -> i32 {
        let damage = cap.min(self.lines[0]);
        self.lines[0] -= damage;
        damage
    }

    pub fn clear(&mut self) {
        self.lines = [0, 0];
    }

    pub fn empty(&self) -> bool {
        self.lines[0] == 0 && self.lines[1] == 0
    }

    pub fn sum(&self) -> i32 {
        self.lines[0] + self.lines[1]
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BotrisBattle {
    pub combo: i32,
    pub b2b: bool,
    pub under_attack: BotrisGarbageQueue,
    pub pieces: usize,
    pub raw_attack: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BotrisAttack {
    pub raw: u64,
    pub value: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BotrisRules;

pub fn multiplier(pieces: usize) -> f64 {
    if pieces <= MULTIPLIER_PIECES {
        return 1.0;
    }
    let steps = ((pieces - MULTIPLIER_PIECES) as f64 / MULTIPLIER_SPAN).round();
    1.0 + MULTIPLIER_STEP * steps
}

pub fn combo_attack(combo: i32) -> i32 {
    let index = (combo - 1).max(0) as usize;
    COMBO_TABLE[index.min(COMBO_TABLE.len() - 1)]
}

pub fn rule_attack(
    battle: &mut BotrisBattle,
    clear: usize,
    allspin: bool,
    perfect_clear: bool,
    multiplier: f64,
) -> BotrisAttack {
    if clear == 0 {
        battle.combo = 0;
        return BotrisAttack::default();
    }
    let mut raw: i32 = 0;
    let mut b2b_clear = false;
    battle.combo += 1;
    if allspin {
        b2b_clear = true;
        match clear {
            1 => raw += ATTACK_TABLE[ATTACK_ASS],
            2 => raw += ATTACK_TABLE[ATTACK_ASD],
            3 => raw += ATTACK_TABLE[ATTACK_AST],
            _ => {}
        }
    } else {
        match clear {
            1 => raw += ATTACK_TABLE[ATTACK_SINGLE],
            2 => raw += ATTACK_TABLE[ATTACK_DOUBLE],
            3 => raw += ATTACK_TABLE[ATTACK_TRIPLE],
            4 => {
                raw += ATTACK_TABLE[ATTACK_QUAD];
                b2b_clear = true;
            }
            _ => {}
        }
    }
    if battle.b2b && b2b_clear {
        raw += ATTACK_TABLE[ATTACK_B2B];
    }
    raw += combo_attack(battle.combo);
    if perfect_clear {
        raw = ATTACK_TABLE[ATTACK_PC];
    }
    battle.b2b = b2b_clear;
    let value = raw.max(0) as u64;
    let multiplied = (value as f64 * multiplier).floor();
    let value_multiplied = if multiplied > 0.0 {
        multiplied as u64
    } else {
        0
    };
    BotrisAttack {
        raw: value,
        value: value_multiplied,
    }
}

pub fn attack(
    battle: &mut BotrisBattle,
    clear: usize,
    allspin: bool,
    perfect_clear: bool,
) -> BotrisAttack {
    let multiplier = multiplier(battle.pieces);
    battle.pieces += 1;
    let result = rule_attack(battle, clear, allspin, perfect_clear, multiplier);
    battle.raw_attack = result.raw;
    result
}

pub fn receive(battle: &mut BotrisBattle, value: u64) {
    if value == 0 {
        return;
    }
    let lines = value.min(255) as u8;
    battle.under_attack.push(BotrisGarbage { lines, steps: 1 });
}

pub fn cancel(battle: &mut BotrisBattle, value: u64) -> u64 {
    battle.under_attack.reduce(value as i32) as u64
}

pub fn rise(battle: &mut BotrisBattle) -> i32 {
    let due = battle.under_attack.lines[0];
    battle.under_attack.lines[0] = 0;
    battle.under_attack.tick();
    due
}

pub fn rise_garbage(board: &mut Board, hole: usize) -> bool {
    board.rise_garbage_line(hole)
}

pub fn apply_garbage(
    battle: &mut BotrisBattle,
    board: &mut Board,
    clear: usize,
    rng: &mut Mt19937_64,
) -> bool {
    if clear != 0 {
        return true;
    }
    let lines = rise(battle) as usize;
    let mut hole = uniform_below(rng, BOARD_WIDTH as u64) as usize;
    for line in 0..lines {
        if line > 0 && uniform_unit(rng) < GARBAGE_MESSINESS {
            hole = uniform_below(rng, BOARD_WIDTH as u64) as usize;
        }
        if !rise_garbage(board, hole) {
            return false;
        }
    }
    true
}

pub fn resolve_turn(
    battle: &mut BotrisBattle,
    board: &mut Board,
    clear: usize,
    spin: Spin,
    perfect_clear: bool,
    garbage_rng: &mut Mt19937_64,
) -> TurnOutcome {
    let allspin = spin != Spin::None;
    let was_b2b = battle.b2b;
    let result = attack(battle, clear, allspin, perfect_clear);
    let b2b_clear = clear > 0 && (allspin || clear == 4);
    let outgoing = cancel(battle, result.value);
    let dead = !apply_garbage(battle, board, clear, garbage_rng);
    TurnOutcome {
        b2b_clear,
        b2b_break: was_b2b && clear > 0 && !b2b_clear,
        ..TurnOutcome::single(result.value, result.raw, outgoing, dead)
    }
}

pub fn engine_state(battle: &BotrisBattle) -> Value {
    json!({
        "combo": battle.combo,
        "b2b": battle.b2b,
        "garbage": [battle.under_attack.lines[0], battle.under_attack.lines[1]],
        "multiplier": multiplier(battle.pieces),
    })
}

pub fn display_counters(battle: &BotrisBattle) -> (i32, i32, i32) {
    (
        battle.combo,
        if battle.b2b { 1 } else { 0 },
        battle.under_attack.sum(),
    )
}

pub fn garbage_meter(battle: &BotrisBattle) -> GarbageMeter {
    GarbageMeter {
        active: battle.under_attack.lines[0],
        pending: battle.under_attack.lines[1],
    }
}

pub fn topout(_cells: &[[i32; 2]]) -> bool {
    false
}

impl PlatformRules for BotrisRules {
    type Battle = BotrisBattle;
    const PLATFORM: Platform = Platform::Botris;
    const VISIBLE_HEIGHT: usize = VISIBLE_HEIGHT;
    const TOPOUT_HEIGHT: Option<usize> = None;
    const QUEUE_LENGTH: usize = 6;
    const DELIVER_IMMEDIATELY: bool = false;
    const SPAWN_HEIGHT: usize = 19;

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
    use crate::rules::board::BOARD_HEIGHT;
    use crate::rules::rng;

    fn rows_with_hole(hole: usize) -> u16 {
        ((1u16 << BOARD_WIDTH) - 1) & !(1u16 << hole)
    }

    #[test]
    fn attack_sequence_matches_cpp() {
        let cases: [(usize, bool, bool, u64, u64, i32, bool); 13] = [
            (1, false, false, 0, 0, 1, false),
            (2, false, false, 1, 1, 2, false),
            (3, false, false, 3, 3, 3, false),
            (4, false, false, 5, 5, 4, true),
            (4, false, false, 6, 6, 5, true),
            (1, false, false, 2, 2, 6, false),
            (1, true, false, 4, 4, 7, true),
            (2, true, false, 8, 8, 8, true),
            (3, true, false, 10, 10, 9, true),
            (4, true, false, 5, 5, 10, true),
            (3, true, false, 11, 11, 11, true),
            (2, false, true, 10, 10, 12, false),
            (0, false, false, 0, 0, 0, false),
        ];
        let mut battle = BotrisBattle::default();
        for (clear, allspin, perfect_clear, raw, value, combo, b2b) in cases {
            let result = attack(&mut battle, clear, allspin, perfect_clear);
            assert_eq!(result.raw, raw);
            assert_eq!(result.value, value);
            assert_eq!(battle.raw_attack, raw);
            assert_eq!(battle.combo, combo);
            assert_eq!(battle.b2b, b2b);
        }
        assert_eq!(battle.pieces, 13);
    }

    #[test]
    fn clear_zero_resets_combo_but_not_b2b() {
        let mut battle = BotrisBattle {
            combo: 5,
            b2b: true,
            ..BotrisBattle::default()
        };
        let result = attack(&mut battle, 0, false, false);
        assert_eq!(result, BotrisAttack { raw: 0, value: 0 });
        assert_eq!(battle.combo, 0);
        assert!(battle.b2b);
        assert_eq!(battle.pieces, 1);
        assert_eq!(battle.raw_attack, 0);
    }

    #[test]
    fn allspin_quad_has_no_quad_base() {
        let mut battle = BotrisBattle::default();
        let result = attack(&mut battle, 4, true, false);
        assert_eq!(result, BotrisAttack { raw: 0, value: 0 });
        assert_eq!(battle.combo, 1);
        assert!(battle.b2b);
        let result = attack(&mut battle, 4, true, false);
        assert_eq!(result, BotrisAttack { raw: 1, value: 1 });
        assert_eq!(battle.combo, 2);
        assert!(battle.b2b);
    }

    #[test]
    fn perfect_clear_overrides_raw_and_sets_b2b_clear() {
        let mut battle = BotrisBattle {
            b2b: true,
            ..BotrisBattle::default()
        };
        let result = attack(&mut battle, 2, true, true);
        assert_eq!(result, BotrisAttack { raw: 10, value: 10 });
        assert!(battle.b2b);
        assert_eq!(battle.combo, 1);
        let result = attack(&mut battle, 1, false, true);
        assert_eq!(result, BotrisAttack { raw: 10, value: 10 });
        assert!(!battle.b2b);
        assert_eq!(battle.combo, 2);
    }

    #[test]
    fn multiplier_matches_cpp_thresholds() {
        let cases = [
            (0, 1.0),
            (225, 1.0),
            (226, 1.0),
            (231, 1.0),
            (232, 1.1),
            (238, 1.1),
            (239, 1.1),
            (240, 1.1),
            (243, 1.1),
            (244, 1.2),
            (300, 1.6),
            (350, 2.0),
        ];
        for (pieces, expected) in cases {
            assert_eq!(multiplier(pieces), expected, "pieces {pieces}");
        }
    }

    #[test]
    fn piece_multiplier_uses_count_before_increment() {
        let mut battle = BotrisBattle {
            pieces: 232,
            ..BotrisBattle::default()
        };
        let result = attack(&mut battle, 2, false, true);
        assert_eq!(result, BotrisAttack { raw: 10, value: 11 });
        assert_eq!(battle.pieces, 233);
        assert_eq!(
            attack(&mut battle, 4, false, false),
            BotrisAttack { raw: 4, value: 4 }
        );
        assert_eq!(battle.pieces, 234);
    }

    #[test]
    fn combo_attack_table() {
        assert_eq!(combo_attack(0), 0);
        assert_eq!(combo_attack(1), 0);
        assert_eq!(combo_attack(2), 0);
        assert_eq!(combo_attack(3), 1);
        assert_eq!(combo_attack(10), 4);
        assert_eq!(combo_attack(100), 4);
    }

    #[test]
    fn garbage_queue_push_reduce_tick_and_damage() {
        let mut queue = BotrisGarbageQueue::default();
        assert!(queue.empty());
        queue.push(BotrisGarbage { lines: 2, steps: 0 });
        queue.push(BotrisGarbage { lines: 3, steps: 1 });
        assert_eq!(queue.lines, [2, 3]);
        assert_eq!(queue.sum(), 5);
        assert!(!queue.empty());
        assert_eq!(queue.reduce(1), 0);
        assert_eq!(queue.lines, [1, 3]);
        assert_eq!(queue.reduce(2), 0);
        assert_eq!(queue.lines, [0, 2]);
        assert_eq!(queue.reduce(5), 3);
        assert_eq!(queue.lines, [0, 0]);
        assert!(queue.empty());
        queue.lines = [2, 3];
        assert_eq!(queue.take_damage(1), 1);
        assert_eq!(queue.lines, [1, 3]);
        assert_eq!(queue.take_damage(5), 1);
        assert_eq!(queue.lines, [0, 3]);
        queue.tick();
        assert_eq!(queue.lines, [3, 0]);
        queue.clear();
        assert_eq!(queue.lines, [0, 0]);
    }

    #[test]
    fn receive_ignores_zero_and_clamps_to_255() {
        let mut battle = BotrisBattle::default();
        receive(&mut battle, 0);
        assert_eq!(battle.under_attack.lines, [0, 0]);
        receive(&mut battle, 5);
        assert_eq!(battle.under_attack.lines, [0, 5]);
        receive(&mut battle, 300);
        assert_eq!(battle.under_attack.lines, [0, 260]);
    }

    #[test]
    fn cancel_takes_slot0_then_slot1() {
        let mut battle = BotrisBattle::default();
        battle.under_attack.lines = [2, 3];
        assert_eq!(cancel(&mut battle, 1), 0);
        assert_eq!(battle.under_attack.lines, [1, 3]);
        assert_eq!(cancel(&mut battle, 3), 0);
        assert_eq!(battle.under_attack.lines, [0, 1]);
        assert_eq!(cancel(&mut battle, 4), 3);
        assert_eq!(battle.under_attack.lines, [0, 0]);
    }

    #[test]
    fn rise_returns_due_and_promotes_pending() {
        let mut battle = BotrisBattle::default();
        battle.under_attack.lines = [2, 3];
        assert_eq!(rise(&mut battle), 2);
        assert_eq!(battle.under_attack.lines, [3, 0]);
        assert_eq!(rise(&mut battle), 3);
        assert_eq!(battle.under_attack.lines, [0, 0]);
    }

    #[test]
    fn apply_garbage_with_clear_does_not_tick_or_draw_rng() {
        let mut battle = BotrisBattle::default();
        receive(&mut battle, 2);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 1, &mut rng));
        assert_eq!(battle.under_attack.lines, [0, 2]);
        assert!(board.is_empty());
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_draws_hole_when_due_is_zero_and_ticks() {
        let mut battle = BotrisBattle::default();
        receive(&mut battle, 2);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack.lines, [2, 0]);
        assert!(board.is_empty());
        let _ = rng::uniform_below(&mut reference, BOARD_WIDTH as u64);
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_rises_due_lines_with_same_hole() {
        let mut battle = BotrisBattle::default();
        receive(&mut battle, 2);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack.lines, [0, 0]);
        let rows = board.rows();
        assert_eq!(rows[0], rows_with_hole(8));
        assert_eq!(rows[1], rows_with_hole(8));
        for row in &rows[2..BOARD_HEIGHT] {
            assert_eq!(*row, 0);
        }
        assert_eq!(rng.next_u64(), 2513787319205155662);
    }

    #[test]
    fn apply_garbage_messiness_rerolls_hole() {
        let mut battle = BotrisBattle::default();
        battle.under_attack.lines = [2, 0];
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(5);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        let rows = board.rows();
        assert_eq!(rows[0], rows_with_hole(8));
        assert_eq!(rows[1], rows_with_hole(6));
        assert_eq!(rng.next_u64(), 12468748035862044898);
    }

    #[test]
    fn apply_garbage_fails_on_occupied_top_row() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[BOARD_HEIGHT - 1] = 1;
        let mut board = Board::from_rows(&rows);
        let mut battle = BotrisBattle::default();
        battle.under_attack.lines = [2, 0];
        let mut rng = rng::Mt19937_64::new(42);
        assert!(!apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack.lines, [0, 0]);
        assert_eq!(board.rows(), rows);
    }

    #[test]
    fn apply_garbage_partial_rise_failure_keeps_earlier_line() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[BOARD_HEIGHT - 2] = 0b101;
        let mut board = Board::from_rows(&rows);
        let mut battle = BotrisBattle::default();
        battle.under_attack.lines = [2, 0];
        let mut rng = rng::Mt19937_64::new(42);
        assert!(!apply_garbage(&mut battle, &mut board, 0, &mut rng));
        let result = board.rows();
        assert_eq!(result[0], rows_with_hole(6));
        assert_eq!(result[BOARD_HEIGHT - 1], 0b101);
        assert_eq!(result[BOARD_HEIGHT - 2], 0);
    }

    #[test]
    fn resolve_turn_attack_cancel_and_garbage_order() {
        let mut battle = BotrisBattle::default();
        receive(&mut battle, 5);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 2, Spin::None, true, &mut rng);
        assert_eq!(outcome.attack, 10);
        assert_eq!(outcome.raw_attack, 10);
        assert_eq!(outcome.outgoing, 5);
        assert!(!outcome.dead);
        assert_eq!(battle.under_attack.lines, [0, 0]);
        assert_eq!(battle.pieces, 1);
        assert!(board.is_empty());

        let mut battle = BotrisBattle::default();
        receive(&mut battle, 2);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 0, Spin::None, false, &mut rng);
        assert_eq!(
            outcome,
            TurnOutcome {
                attack: 0,
                raw_attack: 0,
                outgoing: 0,
                outgoing_packets: [0; 4],
                outgoing_count: 0,
                dead: false,
                ..TurnOutcome::default()
            }
        );
        assert_eq!(battle.under_attack.lines, [2, 0]);
        assert!(board.is_empty());
        let outcome = resolve_turn(&mut battle, &mut board, 0, Spin::None, false, &mut rng);
        assert_eq!(
            outcome,
            TurnOutcome {
                attack: 0,
                raw_attack: 0,
                outgoing: 0,
                outgoing_packets: [0; 4],
                outgoing_count: 0,
                dead: false,
                ..TurnOutcome::default()
            }
        );
        assert_eq!(board.rows()[0], rows_with_hole(8));
        assert_eq!(board.rows()[1], rows_with_hole(8));
    }

    #[test]
    fn resolve_turn_dies_when_garbage_rise_fails() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[BOARD_HEIGHT - 1] = 1;
        let mut board = Board::from_rows(&rows);
        let mut battle = BotrisBattle::default();
        battle.under_attack.lines = [2, 0];
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 0, Spin::None, false, &mut rng);
        assert!(outcome.dead);
        assert_eq!(outcome.attack, 0);
        assert_eq!(battle.under_attack.lines, [0, 0]);
    }

    #[test]
    fn engine_state_and_display_counters() {
        let mut battle = BotrisBattle::default();
        assert_eq!(
            engine_state(&battle),
            json!({"combo": 0, "b2b": false, "garbage": [0, 0], "multiplier": 1.0})
        );
        assert_eq!(display_counters(&battle), (0, 0, 0));
        attack(&mut battle, 4, false, false);
        receive(&mut battle, 3);
        battle.pieces = 232;
        assert_eq!(
            engine_state(&battle),
            json!({"combo": 1, "b2b": true, "garbage": [0, 3], "multiplier": 1.1})
        );
        assert_eq!(display_counters(&battle), (1, 1, 3));
        assert!(engine_state(&battle)["b2b"].is_boolean());
    }

    #[test]
    fn topout_is_always_false() {
        assert!(!topout(&[[0, 23], [5, 100]]));
        assert!(!BotrisRules::topout(&[[0, 23]]));
    }

    #[test]
    fn trait_constants() {
        assert_eq!(BotrisRules::PLATFORM, Platform::Botris);
        assert_eq!(BotrisRules::VISIBLE_HEIGHT, 20);
        assert_eq!(BotrisRules::TOPOUT_HEIGHT, None);
        assert_eq!(BotrisRules::QUEUE_LENGTH, 6);
        const {
            assert!(!BotrisRules::DELIVER_IMMEDIATELY);
        }
    }

    #[test]
    fn trait_make_bag_matches_rng() {
        let mut a = rng::Mt19937_64::new(42);
        let mut b = rng::Mt19937_64::new(42);
        for _ in 0..3 {
            assert_eq!(BotrisRules::make_bag(&mut a), rng::make_bag(&mut b));
        }
    }

    #[test]
    fn resolve_turn_tracks_b2b_clears_and_breaks() {
        let mut battle = BotrisBattle::default();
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
        let spin = resolve_turn(&mut battle, &mut board, 1, Spin::Full, false, &mut rng);
        assert!(spin.b2b_clear);
        assert!(!spin.b2b_break);
    }
}
