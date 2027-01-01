use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::platform::Platform;
use crate::rules::board::{Board, BOARD_HEIGHT, BOARD_WIDTH, CELL_EMPTY, VISIBLE_HEIGHT};
use crate::rules::piece::{spawn_cells, spawn_x, Piece, Spin};
use crate::rules::rng::{make_bag as rng_make_bag, uniform_below, Mt19937_64};
use crate::rules::{B2bEvent, ClearEvent, GarbageMeter, PlatformRules, TurnOutcome};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Season {
    Season1,
    #[default]
    Season2,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IoConfig {
    pub season: Season,
    pub multiplier: f64,
    pub garbage_cap: i32,
    pub garbage_speed: i32,
}

impl Default for IoConfig {
    fn default() -> Self {
        Self {
            season: Season::Season2,
            multiplier: 1.0,
            garbage_cap: 8,
            garbage_speed: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IoGarbage {
    pub amount: u8,
    pub delay: u8,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IoGarbageQueue {
    queue: Vec<IoGarbage>,
}

impl IoGarbageQueue {
    pub const QUEUE_MAX: usize = 16;

    pub fn push(&mut self, garbage: IoGarbage) {
        if self.queue.len() < Self::QUEUE_MAX {
            self.queue.push(garbage);
            return;
        }
        let last = &mut self.queue[Self::QUEUE_MAX - 1];
        let total = last.amount as u16 + garbage.amount as u16;
        last.amount = total.min(255) as u8;
    }

    pub fn pop_front(&mut self, count: usize) {
        if count >= self.queue.len() {
            self.queue.clear();
        } else {
            self.queue.drain(0..count);
        }
    }

    pub fn reduce(&mut self, mut attack: i32) -> i32 {
        let mut access = 0usize;
        while attack != 0 && access < self.queue.len() {
            let entry = &mut self.queue[access];
            if entry.amount as i32 > attack {
                entry.amount = (entry.amount as i32 - attack) as u8;
                attack = 0;
            } else {
                attack -= entry.amount as i32;
                access += 1;
            }
        }
        self.pop_front(access);
        attack
    }

    pub fn tick(&mut self) {
        for entry in &mut self.queue {
            if entry.delay > 0 {
                entry.delay -= 1;
            }
        }
    }

    pub fn take_damage_packets(&mut self, mut cap: i32) -> ([u8; Self::QUEUE_MAX], usize) {
        let mut packets = [0u8; Self::QUEUE_MAX];
        let mut count = 0usize;
        let mut access = 0usize;
        while access < self.queue.len() && self.queue[access].delay == 0 && cap > 0 {
            let amount = self.queue[access].amount as i32;
            let take = amount.min(cap);
            if take > 0 {
                packets[count] = take as u8;
                count += 1;
                cap -= take;
            }
            if amount > take {
                self.queue[access].amount = (amount - take) as u8;
            } else {
                access += 1;
            }
        }
        self.pop_front(access);
        (packets, count)
    }

    pub fn take_damage(&mut self, cap: i32) -> i32 {
        let (packets, count) = self.take_damage_packets(cap);
        packets[..count].iter().map(|&amount| amount as i32).sum()
    }

    pub fn clear(&mut self) {
        self.queue.clear();
    }

    pub fn empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.empty()
    }

    pub fn len(&self) -> usize {
        self.queue.len()
    }

    pub fn sum(&self) -> i32 {
        self.queue.iter().map(|entry| entry.amount as i32).sum()
    }

    pub fn as_slice(&self) -> &[IoGarbage] {
        &self.queue
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct IoBattle {
    pub combo: i32,
    pub b2b: i32,
    pub under_attack: IoGarbageQueue,
    pub rules: IoConfig,
    pub pieces: usize,
    pub raw_attack: u64,
    pub garbage_height: i32,
    pub opener_remaining: u8,
    pub garbage_sent: u64,
}

impl Default for IoBattle {
    fn default() -> Self {
        Self {
            combo: 0,
            b2b: 0,
            under_attack: IoGarbageQueue::default(),
            rules: IoConfig::default(),
            pieces: 0,
            raw_attack: 0,
            garbage_height: 0,
            opener_remaining: 14,
            garbage_sent: 0,
        }
    }
}

pub const MARGIN_TIME_PIECES: usize = 720;
pub const MARGIN_TIME_INCREASE: f64 = 0.002;

pub fn attack_multiplier(base: f64, pieces: usize) -> f64 {
    base + pieces.saturating_sub(MARGIN_TIME_PIECES) as f64 * MARGIN_TIME_INCREASE
}

pub fn banked_surge(battle: &IoBattle) -> u64 {
    if battle.rules.season != Season::Season2 || battle.b2b <= 4 {
        return 0;
    }
    let multiplier = attack_multiplier(battle.rules.multiplier, battle.pieces.saturating_add(1));
    (((battle.b2b - 1) as f64) * multiplier).floor().max(0.0) as u64
}

pub fn clears_garbage(cleared_rows: u64, garbage_height: i32) -> bool {
    if garbage_height <= 0 || cleared_rows == 0 {
        return false;
    }
    let limit = (garbage_height as usize).min(BOARD_HEIGHT);
    (0..limit).any(|y| cleared_rows & (1u64 << y) != 0)
}

pub fn cleared_garbage_rows(cleared_rows: u64, garbage_height: i32) -> i32 {
    if garbage_height <= 0 || cleared_rows == 0 {
        return 0;
    }
    let limit = (garbage_height as usize).min(BOARD_HEIGHT);
    (0..limit)
        .filter(|y| cleared_rows & (1u64 << y) != 0)
        .count() as i32
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoAttack {
    pub raw: u64,
    pub value: u64,
    pub packets: [u64; 4],
    pub packet_count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IoRules;

pub fn base_attack(lines: usize, spin: Spin) -> i32 {
    match lines {
        1 => {
            if spin == Spin::Full {
                2
            } else {
                0
            }
        }
        2 => {
            if spin == Spin::Full {
                4
            } else {
                1
            }
        }
        3 => {
            if spin == Spin::Full {
                6
            } else {
                2
            }
        }
        4 => 4,
        _ => 0,
    }
}

pub fn combo_attack(combo: i32) -> i32 {
    (combo - 1).max(0)
}

pub fn resolve_attack(
    config: &IoConfig,
    lines: usize,
    spin: Spin,
    combo: &mut i32,
    b2b: &mut i32,
    perfect_clear: bool,
    garbage_clear: bool,
) -> IoAttack {
    let mut result = IoAttack::default();
    if lines == 0 {
        *combo = 0;
        return result;
    }
    *combo += 1;
    let mut atk = base_attack(lines, spin) as f64;
    let mut surge: i32 = 0;
    let mut b2b_gain = i32::from(lines == 4 || spin != Spin::None);
    if config.season == Season::Season2 && perfect_clear {
        b2b_gain += 1;
    }
    if b2b_gain > 0 {
        *b2b += b2b_gain;
    } else {
        if config.season == Season::Season2 && *b2b > 4 {
            surge += *b2b - 1;
        }
        *b2b = 0;
    }
    if config.season == Season::Season2 {
        if *b2b > 1 {
            atk += 1.0;
        }
    } else if *b2b > 1 {
        let b2b_count = *b2b - 1;
        let b2b_log = (b2b_count as f64 * 0.8).ln_1p();
        let mut b2b_fraction = b2b_log;
        while b2b_fraction > 1.0 {
            b2b_fraction -= 1.0;
        }
        atk += (1.0 + b2b_log).floor()
            + if b2b_count == 1 {
                0.0
            } else {
                (1.0 + b2b_fraction) / 3.0
            };
    }
    let combo_count = *combo - 1;
    atk *= 1.0 + 0.25 * combo_count as f64;
    if combo_count > 1 {
        atk = atk.max((1.25 * combo_count as f64).ln_1p());
    }
    if perfect_clear && config.season == Season::Season1 {
        atk += 10.0;
    }
    let mut normal = (atk * config.multiplier).floor().max(0.0) as u64;
    if config.season == Season::Season2 && garbage_clear && (lines == 4 || spin != Spin::None) {
        normal += 1;
    }
    let surge_lines = (surge as f64 * config.multiplier).floor().max(0.0) as u64;
    if surge_lines > 0 {
        let split = (surge_lines + 1) / 3;
        for segment in [split, split, surge_lines - 2 * split] {
            if segment > 0 {
                result.packets[result.packet_count] = segment;
                result.packet_count += 1;
            }
        }
    }
    if normal > 0 {
        result.packets[result.packet_count] = normal;
        result.packet_count += 1;
    }
    if config.season == Season::Season2 && perfect_clear {
        let allclear = (5.0 * config.multiplier).floor().max(0.0) as u64;
        if allclear > 0 {
            result.packets[result.packet_count] = allclear;
            result.packet_count += 1;
        }
    }
    for index in 0..result.packet_count {
        result.value += result.packets[index];
    }
    result.raw = result.value;
    result
}

pub fn attack(battle: &mut IoBattle, clear: usize, spin: Spin, perfect_clear: bool) -> IoAttack {
    attack_with_garbage(battle, clear, spin, perfect_clear, false)
}

pub fn attack_with_garbage(
    battle: &mut IoBattle,
    clear: usize,
    spin: Spin,
    perfect_clear: bool,
    garbage_clear: bool,
) -> IoAttack {
    battle.pieces += 1;
    let mut config = battle.rules;
    config.multiplier = attack_multiplier(battle.rules.multiplier, battle.pieces);
    let result = resolve_attack(
        &config,
        clear,
        spin,
        &mut battle.combo,
        &mut battle.b2b,
        perfect_clear,
        garbage_clear,
    );
    battle.raw_attack = result.raw;
    result
}

pub fn cancel(battle: &mut IoBattle, value: u64) -> u64 {
    let net = battle.under_attack.reduce(value as i32);
    if net > 0 {
        net as u64
    } else {
        0
    }
}

pub fn exchange_packet(battle: &mut IoBattle, value: u64) -> u64 {
    let pending = battle.under_attack.sum();
    let gate = battle.opener_remaining > 0 && pending as u64 >= battle.garbage_sent;
    let bonus = if gate { value } else { 0 };
    let rows = (pending as u64).min(value.saturating_add(bonus));
    battle.under_attack.reduce(rows as i32);
    let sent = value.saturating_sub(rows);
    battle.garbage_sent = battle.garbage_sent.saturating_add(sent);
    sent
}

pub fn rise(battle: &mut IoBattle) -> i32 {
    let cap = battle.rules.garbage_cap;
    battle.under_attack.take_damage(cap)
}

pub fn receive(battle: &mut IoBattle, value: u64) {
    let amount = value.min(255) as u8;
    let delay = battle.rules.garbage_speed as u8;
    battle.under_attack.push(IoGarbage { amount, delay });
}

pub fn rise_garbage(board: &mut Board, hole: usize) -> bool {
    board.rise_garbage_line(hole)
}

pub fn apply_garbage(
    battle: &mut IoBattle,
    board: &mut Board,
    clear: usize,
    rng: &mut Mt19937_64,
) -> bool {
    let mut ok = true;
    let mut risen = 0i32;
    if clear == 0 {
        let (packets, count) = battle
            .under_attack
            .take_damage_packets(battle.rules.garbage_cap);
        for &amount in &packets[..count] {
            let hole = uniform_below(rng, BOARD_WIDTH as u64) as usize;
            for _ in 0..amount {
                if !rise_garbage(board, hole) {
                    ok = false;
                    break;
                }
                risen += 1;
            }
            if !ok {
                break;
            }
        }
    }
    battle.garbage_height += risen;
    battle.under_attack.tick();
    ok
}

pub fn resolve_turn(
    battle: &mut IoBattle,
    board: &mut Board,
    clear: usize,
    cleared_rows: u64,
    spin: Spin,
    perfect_clear: bool,
    garbage_rng: &mut Mt19937_64,
) -> TurnOutcome {
    let garbage_clear = clears_garbage(cleared_rows, battle.garbage_height);
    let was_b2b = battle.b2b;
    let result = attack_with_garbage(battle, clear, spin, perfect_clear, garbage_clear);
    let b2b_clear = battle.b2b > was_b2b;
    let b2b_break = clear > 0 && was_b2b > 0 && battle.b2b == 0;
    let cleared_garbage = cleared_garbage_rows(cleared_rows, battle.garbage_height);
    let garbage_rows = cleared_garbage as usize;
    let stack_rows = clear - garbage_rows;
    let b2b = if b2b_clear {
        B2bEvent::Extend
    } else if b2b_break {
        B2bEvent::Break
    } else if was_b2b > 0 {
        B2bEvent::Maintain
    } else {
        B2bEvent::NoChain
    };
    battle.garbage_height = (battle.garbage_height - cleared_garbage).max(0);
    let mut outgoing_packets = [0u64; 4];
    let mut outgoing_count = 0usize;
    let mut outgoing = 0u64;
    let mut stopped = false;
    for &packet in result.packets.iter().take(result.packet_count) {
        let net = if stopped {
            packet
        } else {
            let sent = exchange_packet(battle, packet);
            if sent > 0 {
                stopped = true;
            }
            sent
        };
        if net > 0 {
            outgoing_packets[outgoing_count] = net;
            outgoing_count += 1;
            outgoing += net;
        }
    }
    battle.opener_remaining = battle.opener_remaining.saturating_sub(1);
    let dead = !apply_garbage(battle, board, clear, garbage_rng);
    TurnOutcome {
        attack: result.value,
        raw_attack: result.raw,
        outgoing,
        outgoing_packets,
        outgoing_count,
        dead,
        b2b_clear,
        b2b_break,
        clear: Some(ClearEvent {
            lines: clear as u8,
            spin,
            garbage_rows: garbage_rows as u8,
            stack_rows: stack_rows as u8,
            perfect_clear,
            b2b,
        }),
    }
}

pub fn engine_state(battle: &IoBattle) -> Value {
    json!({
        "combo": battle.combo,
        "b2b": battle.b2b,
        "garbage": battle.under_attack.as_slice(),
        "multiplier": attack_multiplier(battle.rules.multiplier, battle.pieces.saturating_add(1)),
        "garbage_height": battle.garbage_height.clamp(0, 24),
        "opener_remaining": battle.opener_remaining,
    })
}

pub fn display_counters(battle: &IoBattle) -> (i32, i32, i32) {
    (battle.combo, battle.b2b, battle.under_attack.sum())
}

pub fn garbage_meter(battle: &IoBattle) -> GarbageMeter {
    let mut active = 0;
    let mut pending = 0;
    let mut delayed = false;
    for entry in battle.under_attack.as_slice() {
        if !delayed && entry.delay == 0 {
            active += entry.amount as i32;
        } else {
            delayed = true;
            pending += entry.amount as i32;
        }
    }
    GarbageMeter { active, pending }
}

pub fn topout(_cells: &[[i32; 2]]) -> bool {
    false
}

const FIELD_HEIGHT: usize = 24;

fn spawn_collides(board: &Board, piece: Piece, x: i32, y: usize) -> bool {
    spawn_cells(piece).iter().any(|&(dx, dy)| {
        let cell_x = x + dx;
        let cell_y = y as i32 + dy;
        cell_x < 0
            || cell_x >= BOARD_WIDTH as i32
            || cell_y < 0
            || cell_y >= FIELD_HEIGHT as i32
            || board.cell(cell_x as usize, cell_y as usize) != CELL_EMPTY
    })
}

pub fn spawn_y(board: &Board, piece: Piece, previous_clear: usize) -> usize {
    let mut y = IoRules::SPAWN_HEIGHT;
    if previous_clear == 0 {
        return y;
    }
    let x = spawn_x(piece, BOARD_WIDTH);
    while y < FIELD_HEIGHT && spawn_collides(board, piece, x, y) {
        y += 1;
    }
    y
}

impl PlatformRules for IoRules {
    type Battle = IoBattle;
    const PLATFORM: Platform = Platform::Io;
    const VISIBLE_HEIGHT: usize = VISIBLE_HEIGHT;
    const TOPOUT_HEIGHT: Option<usize> = None;
    const QUEUE_LENGTH: usize = 5;
    const DELIVER_IMMEDIATELY: bool = true;
    const SPAWN_HEIGHT: usize = 21;

    fn make_bag(rng: &mut Mt19937_64) -> [Piece; 7] {
        rng_make_bag(rng)
    }

    fn spawn_y(board: &Board, piece: Piece, previous_clear: usize) -> usize {
        spawn_y(board, piece, previous_clear)
    }

    fn topout(cells: &[[i32; 2]]) -> bool {
        topout(cells)
    }

    fn resolve_turn(
        battle: &mut Self::Battle,
        board: &mut Board,
        clear: usize,
        cleared_rows: u64,
        spin: Spin,
        perfect_clear: bool,
        garbage_rng: &mut Mt19937_64,
    ) -> TurnOutcome {
        resolve_turn(
            battle,
            board,
            clear,
            cleared_rows,
            spin,
            perfect_clear,
            garbage_rng,
        )
    }

    fn receive(battle: &mut Self::Battle, attack: u64) {
        receive(battle, attack)
    }

    fn banked_attack(battle: &Self::Battle) -> u64 {
        banked_surge(battle)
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

    fn garbage(amount: u8, delay: u8) -> IoGarbage {
        IoGarbage { amount, delay }
    }

    #[test]
    fn clutch_spawn_y_raises_only_after_a_clear() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[21] = 1 << 3;
        let board = Board::from_rows(&rows);
        assert_eq!(spawn_y(&board, Piece::T, 0), 21);
        assert_eq!(spawn_y(&board, Piece::T, 1), 22);
        assert_eq!(spawn_y(&Board::new(), Piece::T, 1), 21);
    }

    #[test]
    fn clutch_spawn_y_caps_at_the_engine_field_height() {
        let mut rows = [0u16; BOARD_HEIGHT];
        for row in &mut rows[16..24] {
            *row = 1 << 3;
        }
        let board = Board::from_rows(&rows);
        assert_eq!(spawn_y(&board, Piece::T, 1), 24);
    }

    #[test]
    fn queue_push_caps_at_16_and_merges_into_last() {
        let mut queue = IoGarbageQueue::default();
        for i in 0..16u8 {
            queue.push(garbage(i + 1, i % 5));
        }
        assert_eq!(queue.len(), 16);
        assert_eq!(queue.as_slice()[0], garbage(1, 0));
        assert_eq!(queue.as_slice()[15], garbage(16, 0));
        queue.push(garbage(10, 9));
        assert_eq!(queue.len(), 16);
        assert_eq!(queue.as_slice()[15], garbage(26, 0));
        let mut full = IoGarbageQueue::default();
        for _ in 0..15 {
            full.push(garbage(1, 4));
        }
        full.push(garbage(254, 3));
        full.push(garbage(10, 7));
        assert_eq!(full.len(), 16);
        assert_eq!(full.as_slice()[15], garbage(255, 3));
    }

    #[test]
    fn queue_preserves_zero_amount_entries() {
        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(0, 1));
        queue.push(garbage(2, 1));
        queue.push(garbage(0, 0));
        assert_eq!(queue.len(), 3);
        assert_eq!(
            queue.as_slice(),
            &[garbage(0, 1), garbage(2, 1), garbage(0, 0)]
        );
        assert_eq!(queue.sum(), 2);
        assert!(!queue.empty());
    }

    #[test]
    fn queue_reduce_order_and_partial() {
        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(5, 1));
        queue.push(garbage(2, 0));
        queue.push(garbage(0, 1));
        queue.push(garbage(3, 0));
        assert_eq!(queue.reduce(0), 0);
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.reduce(2), 0);
        assert_eq!(queue.as_slice()[0], garbage(3, 1));
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.reduce(3), 0);
        assert_eq!(
            queue.as_slice(),
            &[garbage(2, 0), garbage(0, 1), garbage(3, 0)]
        );
        assert_eq!(queue.reduce(100), 95);
        assert!(queue.empty());

        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(0, 1));
        queue.push(garbage(2, 0));
        assert_eq!(queue.reduce(1), 0);
        assert_eq!(queue.as_slice(), &[garbage(1, 0)]);

        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(2, 1));
        assert_eq!(queue.reduce(3), 1);
        assert!(queue.empty());
    }

    #[test]
    fn queue_tick_decrements_positive_delays() {
        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(1, 0));
        queue.push(garbage(2, 1));
        queue.push(garbage(3, 2));
        queue.tick();
        assert_eq!(
            queue.as_slice(),
            &[garbage(1, 0), garbage(2, 0), garbage(3, 1)]
        );
        queue.tick();
        assert_eq!(
            queue.as_slice(),
            &[garbage(1, 0), garbage(2, 0), garbage(3, 0)]
        );
        queue.tick();
        assert_eq!(
            queue.as_slice(),
            &[garbage(1, 0), garbage(2, 0), garbage(3, 0)]
        );
    }

    #[test]
    fn queue_take_damage_stops_at_first_delayed_entry() {
        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(2, 0));
        queue.push(garbage(3, 0));
        queue.push(garbage(4, 1));
        queue.push(garbage(5, 0));
        assert_eq!(queue.take_damage(0), 0);
        assert_eq!(queue.len(), 4);
        assert_eq!(queue.take_damage(8), 5);
        assert_eq!(queue.as_slice(), &[garbage(4, 1), garbage(5, 0)]);
        queue.tick();
        assert_eq!(queue.take_damage(8), 8);
        assert_eq!(queue.as_slice(), &[garbage(1, 0)]);
        assert_eq!(queue.take_damage(8), 1);
        assert!(queue.empty());
    }

    #[test]
    fn queue_take_damage_removes_leading_zero_entries() {
        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(0, 0));
        queue.push(garbage(3, 0));
        assert_eq!(queue.take_damage(2), 2);
        assert_eq!(queue.as_slice(), &[garbage(1, 0)]);
    }

    #[test]
    fn queue_pop_front_and_clear() {
        let mut queue = IoGarbageQueue::default();
        queue.push(garbage(1, 0));
        queue.push(garbage(2, 0));
        queue.push(garbage(3, 0));
        queue.pop_front(2);
        assert_eq!(queue.as_slice(), &[garbage(3, 0)]);
        queue.pop_front(0);
        assert_eq!(queue.as_slice(), &[garbage(3, 0)]);
        queue.pop_front(5);
        assert!(queue.empty());
        queue.push(garbage(4, 1));
        queue.clear();
        assert!(queue.empty());
        assert_eq!(queue.sum(), 0);
    }

    #[test]
    fn base_attack_table() {
        assert_eq!(base_attack(0, Spin::None), 0);
        assert_eq!(base_attack(1, Spin::None), 0);
        assert_eq!(base_attack(1, Spin::Mini), 0);
        assert_eq!(base_attack(1, Spin::Full), 2);
        assert_eq!(base_attack(2, Spin::None), 1);
        assert_eq!(base_attack(2, Spin::Mini), 1);
        assert_eq!(base_attack(2, Spin::Full), 4);
        assert_eq!(base_attack(3, Spin::None), 2);
        assert_eq!(base_attack(3, Spin::Mini), 2);
        assert_eq!(base_attack(3, Spin::Full), 6);
        assert_eq!(base_attack(4, Spin::None), 4);
        assert_eq!(base_attack(4, Spin::Full), 4);
        assert_eq!(base_attack(5, Spin::None), 0);
        assert_eq!(combo_attack(0), 0);
        assert_eq!(combo_attack(1), 0);
        assert_eq!(combo_attack(2), 1);
        assert_eq!(combo_attack(7), 6);
    }

    #[test]
    fn season2_attack_sequence_matches_cpp() {
        let cases: [(usize, Spin, bool, u64, i32, i32); 16] = [
            (1, Spin::None, false, 0, 1, 0),
            (1, Spin::Mini, false, 0, 2, 1),
            (1, Spin::Full, false, 4, 3, 2),
            (2, Spin::None, false, 1, 4, 0),
            (2, Spin::Full, false, 8, 5, 1),
            (3, Spin::None, false, 4, 6, 0),
            (3, Spin::Full, false, 15, 7, 1),
            (4, Spin::None, false, 13, 8, 2),
            (2, Spin::Full, false, 15, 9, 3),
            (4, Spin::None, false, 16, 10, 4),
            (1, Spin::None, false, 2, 11, 0),
            (1, Spin::None, false, 2, 12, 0),
            (2, Spin::None, false, 4, 13, 0),
            (1, Spin::None, false, 2, 14, 0),
            (1, Spin::None, true, 7, 15, 1),
            (0, Spin::None, false, 0, 0, 1),
        ];
        let mut battle = IoBattle::default();
        for (clear, spin, perfect_clear, expected, combo, b2b) in cases {
            let result = attack(&mut battle, clear, spin, perfect_clear);
            assert_eq!(result.value, expected);
            assert_eq!(result.raw, expected);
            assert_eq!(battle.raw_attack, expected);
            assert_eq!(battle.combo, combo);
            assert_eq!(battle.b2b, b2b);
        }
        assert_eq!(battle.pieces, 16);
    }

    #[test]
    fn season1_attack_sequence_matches_cpp() {
        let mut battle = IoBattle::default();
        battle.rules.season = Season::Season1;
        let cases: [(usize, Spin, bool, u64, i32, i32); 7] = [
            (1, Spin::None, false, 0, 1, 0),
            (2, Spin::None, false, 1, 2, 0),
            (4, Spin::None, false, 6, 3, 1),
            (4, Spin::None, false, 8, 4, 2),
            (1, Spin::None, false, 1, 5, 0),
            (1, Spin::Full, false, 4, 6, 1),
            (2, Spin::None, true, 12, 7, 0),
        ];
        for (clear, spin, perfect_clear, expected, combo, b2b) in cases {
            let result = attack(&mut battle, clear, spin, perfect_clear);
            assert_eq!(result.value, expected);
            assert_eq!(battle.combo, combo);
            assert_eq!(battle.b2b, b2b);
        }
    }

    #[test]
    fn season2_b2b_surge_on_break() {
        let mut battle = IoBattle::default();
        let mut values = Vec::new();
        for _ in 0..6 {
            values.push(attack(&mut battle, 4, Spin::None, false).value);
        }
        assert_eq!(values, vec![4, 6, 7, 8, 10, 11]);
        let brk = attack(&mut battle, 1, Spin::None, false);
        assert_eq!(brk.value, 7);
        assert_eq!(battle.combo, 7);
        assert_eq!(battle.b2b, 0);

        let mut battle = IoBattle::default();
        for _ in 0..4 {
            attack(&mut battle, 4, Spin::None, false);
        }
        let brk = attack(&mut battle, 1, Spin::None, false);
        assert_eq!(brk.value, 1);
        assert_eq!(battle.combo, 5);
        assert_eq!(battle.b2b, 0);
    }

    #[test]
    fn season2_surge_packets_split_with_normal_attack() {
        let mut battle = IoBattle::default();
        for _ in 0..9 {
            attack(&mut battle, 4, Spin::None, false);
        }
        let brk = attack(&mut battle, 3, Spin::None, false);
        assert_eq!(brk.packet_count, 4);
        assert_eq!(&brk.packets[..4], &[3, 3, 2, 6]);
        assert_eq!(brk.value, 14);
        assert_eq!(brk.raw, 14);

        let mut battle = IoBattle::default();
        for _ in 0..5 {
            attack(&mut battle, 4, Spin::None, false);
        }
        let brk = attack(&mut battle, 1, Spin::None, false);
        assert_eq!(brk.packet_count, 4);
        assert_eq!(&brk.packets[..4], &[1, 1, 2, 1]);
        assert_eq!(brk.value, 5);
    }

    #[test]
    fn banked_surge_matches_broken_surge() {
        let battle = IoBattle::default();
        assert_eq!(banked_surge(&battle), 0);
        let battle = IoBattle {
            b2b: 4,
            ..Default::default()
        };
        assert_eq!(banked_surge(&battle), 0);
        let battle = IoBattle {
            b2b: 5,
            ..Default::default()
        };
        assert_eq!(banked_surge(&battle), 4);
        let battle = IoBattle {
            rules: IoConfig {
                season: Season::Season1,
                ..Default::default()
            },
            b2b: 9,
            ..Default::default()
        };
        assert_eq!(banked_surge(&battle), 0);
        let battle = IoBattle {
            b2b: 9,
            pieces: 999,
            ..Default::default()
        };
        assert_eq!(banked_surge(&battle), 12);

        let mut battle = IoBattle::default();
        for _ in 0..9 {
            attack(&mut battle, 4, Spin::None, false);
        }
        assert_eq!(banked_surge(&battle), 8);
        let brk = attack(&mut battle, 3, Spin::None, false);
        assert_eq!(&brk.packets[..3], &[3, 3, 2]);
        assert_eq!(banked_surge(&battle), 0);
    }

    #[test]
    fn opener_remaining_defaults_and_decrements() {
        let mut battle = IoBattle::default();
        assert_eq!(battle.opener_remaining, 14);
        assert_eq!(battle.garbage_sent, 0);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        for expected in (0..14).rev() {
            assert_eq!(battle.opener_remaining, expected + 1);
            resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        }
        assert_eq!(battle.opener_remaining, 0);
        resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        assert_eq!(battle.opener_remaining, 0);
    }

    #[test]
    fn opener_exchange_matches_official_probes() {
        let mut battle = IoBattle::default();
        receive(&mut battle, 4);
        assert_eq!(exchange_packet(&mut battle, 3), 0);
        assert_eq!(exchange_packet(&mut battle, 5), 5);
        assert_eq!(battle.garbage_sent, 5);
        assert!(battle.under_attack.empty());

        let mut battle = IoBattle::default();
        receive(&mut battle, 4);
        battle.garbage_sent = 10;
        assert_eq!(exchange_packet(&mut battle, 3), 0);
        assert_eq!(exchange_packet(&mut battle, 5), 4);
        assert_eq!(battle.garbage_sent, 14);
        assert!(battle.under_attack.empty());

        let mut battle = IoBattle::default();
        receive(&mut battle, 4);
        assert_eq!(exchange_packet(&mut battle, 5), 1);
        assert_eq!(battle.garbage_sent, 1);
        assert!(battle.under_attack.empty());

        let mut battle = IoBattle::default();
        receive(&mut battle, 1);
        assert_eq!(exchange_packet(&mut battle, 2), 1);
        assert_eq!(battle.garbage_sent, 1);

        let mut battle = IoBattle::default();
        assert_eq!(exchange_packet(&mut battle, 1), 1);
        assert_eq!(battle.garbage_sent, 1);
    }

    #[test]
    fn resolve_turn_stops_packets_after_opener_leftover() {
        let mut battle = IoBattle {
            b2b: 9,
            ..Default::default()
        };
        receive(&mut battle, 4);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 3, 0, Spin::None, false, &mut rng);
        assert_eq!(outcome.attack, 10);
        assert_eq!(outcome.outgoing, 7);
        assert_eq!(outcome.outgoing_count, 3);
        assert_eq!(&outcome.outgoing_packets[..3], &[3, 2, 2]);
        assert_eq!(battle.garbage_sent, 3);
        assert_eq!(battle.opener_remaining, 13);
        assert!(battle.under_attack.empty());
    }

    #[test]
    fn resolve_turn_cancels_surge_packets_separately() {
        let mut battle = IoBattle {
            b2b: 9,
            opener_remaining: 0,
            ..Default::default()
        };
        battle.under_attack.push(garbage(4, 0));
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 3, 0, Spin::None, false, &mut rng);
        assert_eq!(outcome.attack, 10);
        assert_eq!(outcome.raw_attack, 10);
        assert_eq!(outcome.outgoing, 6);
        assert_eq!(outcome.outgoing_count, 3);
        assert_eq!(&outcome.outgoing_packets[..3], &[2, 2, 2]);
        assert!(battle.under_attack.empty());
    }

    #[test]
    fn season2_perfect_clear_counts_for_b2b() {
        let mut battle = IoBattle::default();
        let first = attack(&mut battle, 1, Spin::Full, true);
        assert_eq!(first.packet_count, 2);
        assert_eq!(&first.packets[..2], &[3, 5]);
        assert_eq!(first.value, 8);
        assert_eq!(battle.combo, 1);
        assert_eq!(battle.b2b, 2);
        let second = attack(&mut battle, 1, Spin::Full, true);
        assert_eq!(second.packet_count, 2);
        assert_eq!(&second.packets[..2], &[3, 5]);
        assert_eq!(second.value, 8);
        assert_eq!(battle.combo, 2);
        assert_eq!(battle.b2b, 4);

        let mut battle = IoBattle::default();
        let single = attack(&mut battle, 1, Spin::None, true);
        assert_eq!(single.packet_count, 1);
        assert_eq!(single.packets[0], 5);
        assert_eq!(single.value, 5);
        assert_eq!(battle.b2b, 1);

        let mut battle = IoBattle::default();
        let quad = attack(&mut battle, 4, Spin::None, true);
        assert_eq!(quad.packet_count, 2);
        assert_eq!(&quad.packets[..2], &[5, 5]);
        assert_eq!(quad.value, 10);
        assert_eq!(battle.b2b, 2);
    }

    #[test]
    fn season2_garbage_clear_bonus_and_height() {
        assert!(clears_garbage(1u64 << 0, 2));
        assert!(!clears_garbage(1u64 << 2, 2));
        assert_eq!(
            cleared_garbage_rows((1u64 << 0) | (1u64 << 1) | (1u64 << 3), 2),
            2
        );

        let mut battle = IoBattle::default();
        let quad = attack_with_garbage(&mut battle, 4, Spin::None, false, true);
        assert_eq!(quad.packet_count, 1);
        assert_eq!(quad.value, 5);

        let mut battle = IoBattle {
            b2b: 1,
            ..Default::default()
        };
        let spin = attack_with_garbage(&mut battle, 1, Spin::Full, false, true);
        assert_eq!(spin.value, 4);

        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(2, 0));
        let mut board = Board::new();
        let mut rng = Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.garbage_height, 2);

        let mut battle = IoBattle {
            garbage_height: 3,
            ..Default::default()
        };
        let mut board = Board::new();
        let outcome = resolve_turn(
            &mut battle,
            &mut board,
            4,
            0b1111,
            Spin::None,
            false,
            &mut rng,
        );
        assert_eq!(outcome.attack, 5);
        assert_eq!(battle.garbage_height, 0);
    }

    #[test]
    fn combo_log_curve_matches_cpp() {
        let mut battle = IoBattle::default();
        let expected = [0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 2, 2];
        for value in expected {
            assert_eq!(attack(&mut battle, 1, Spin::None, false).value, value);
        }
    }

    #[test]
    fn margin_time_multiplier_after_720_pieces() {
        assert_eq!(attack_multiplier(1.0, 0), 1.0);
        assert_eq!(attack_multiplier(1.0, 720), 1.0);
        assert!((attack_multiplier(1.0, 721) - 1.002).abs() < 1e-12);
        assert!((attack_multiplier(1.0, 1000) - 1.56).abs() < 1e-12);
        assert!((attack_multiplier(1.5, 721) - 1.502).abs() < 1e-12);
    }

    #[test]
    fn margin_time_applies_to_attacks_and_engine_state() {
        let mut battle = IoBattle {
            pieces: 719,
            ..Default::default()
        };
        let normal = attack(&mut battle, 4, Spin::None, false);
        assert_eq!(normal.value, 4);
        assert_eq!(normal.raw, 4);
        assert_eq!(battle.pieces, 720);
        let mut battle = IoBattle {
            pieces: 844,
            ..Default::default()
        };
        let boosted = attack(&mut battle, 4, Spin::None, false);
        assert_eq!(boosted.value, 5);
        assert_eq!(boosted.raw, 5);
        assert_eq!(battle.pieces, 845);
        let mut battle = IoBattle {
            rules: IoConfig {
                multiplier: 1.5,
                ..Default::default()
            },
            pieces: 969,
            ..Default::default()
        };
        let additive = attack(&mut battle, 4, Spin::None, false);
        assert_eq!(additive.value, 8);
        assert_eq!(additive.raw, 8);
        let battle = IoBattle {
            pieces: 720,
            ..Default::default()
        };
        assert!((engine_state(&battle)["multiplier"].as_f64().unwrap() - 1.002).abs() < 1e-12);
        let battle = IoBattle {
            pieces: 719,
            ..Default::default()
        };
        assert_eq!(engine_state(&battle)["multiplier"], json!(1.0));
        let battle = IoBattle {
            rules: IoConfig {
                multiplier: 1.5,
                ..Default::default()
            },
            pieces: 720,
            ..Default::default()
        };
        assert!((engine_state(&battle)["multiplier"].as_f64().unwrap() - 1.502).abs() < 1e-12);
    }

    #[test]
    fn config_multiplier_scales_attack() {
        let mut battle = IoBattle::default();
        battle.rules.multiplier = 1.5;
        let result = attack(&mut battle, 4, Spin::None, false);
        assert_eq!(result.value, 6);
        assert_eq!(battle.raw_attack, 6);
        let mut battle = IoBattle::default();
        battle.rules.multiplier = 1.5;
        let result = attack(&mut battle, 1, Spin::None, true);
        assert_eq!(result.value, 7);
    }

    #[test]
    fn season2_quad_chain_values() {
        let mut battle = IoBattle::default();
        let expected = [4, 6, 7, 8, 10, 11];
        for value in expected {
            assert_eq!(attack(&mut battle, 4, Spin::None, false).value, value);
        }
    }

    #[test]
    fn receive_always_pushes_with_garbage_speed_delay() {
        let mut battle = IoBattle::default();
        receive(&mut battle, 0);
        assert_eq!(battle.under_attack.as_slice(), &[garbage(0, 1)]);
        receive(&mut battle, 300);
        receive(&mut battle, 5);
        assert_eq!(
            battle.under_attack.as_slice(),
            &[garbage(0, 1), garbage(255, 1), garbage(5, 1)]
        );
        assert_eq!(display_counters(&battle), (0, 0, 260));
        let mut battle = IoBattle::default();
        battle.rules.garbage_speed = 3;
        receive(&mut battle, 2);
        assert_eq!(battle.under_attack.as_slice(), &[garbage(2, 3)]);
    }

    #[test]
    fn apply_garbage_with_clear_ticks_but_does_not_rise() {
        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(2, 1));
        battle.under_attack.push(garbage(3, 2));
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 1, &mut rng));
        assert_eq!(
            battle.under_attack.as_slice(),
            &[garbage(2, 0), garbage(3, 1)]
        );
        assert!(board.is_empty());
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_draws_hole_only_for_due_packets() {
        let mut battle = IoBattle::default();
        receive(&mut battle, 2);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack.as_slice(), &[garbage(2, 0)]);
        assert!(board.is_empty());
        assert_eq!(rng.clone().next_u64(), reference.clone().next_u64());
        let hole = uniform_below(&mut reference, BOARD_WIDTH as u64) as usize;
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert!(battle.under_attack.empty());
        let rows = board.rows();
        assert_eq!(rows[0], rows_with_hole(hole));
        assert_eq!(rows[1], rows_with_hole(hole));
        for row in &rows[2..BOARD_HEIGHT] {
            assert_eq!(*row, 0);
        }
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_takes_up_to_cap_and_stops_at_delay() {
        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(2, 0));
        battle.under_attack.push(garbage(3, 0));
        battle.under_attack.push(garbage(4, 1));
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        let first_hole = uniform_below(&mut reference, BOARD_WIDTH as u64) as usize;
        let second_hole = uniform_below(&mut reference, BOARD_WIDTH as u64) as usize;
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack.as_slice(), &[garbage(4, 0)]);
        let rows = board.rows();
        for row in &rows[0..3] {
            assert_eq!(*row, rows_with_hole(second_hole));
        }
        for row in &rows[3..5] {
            assert_eq!(*row, rows_with_hole(first_hole));
        }
        for row in &rows[5..BOARD_HEIGHT] {
            assert_eq!(*row, 0);
        }
        assert_eq!(rng.next_u64(), reference.next_u64());

        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(12, 0));
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        let hole = uniform_below(&mut reference, BOARD_WIDTH as u64) as usize;
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack.as_slice(), &[garbage(4, 0)]);
        for y in 0..8 {
            assert_eq!(board.rows()[y], rows_with_hole(hole));
        }
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_respects_custom_cap() {
        let mut battle = IoBattle::default();
        battle.rules.garbage_cap = 2;
        battle.under_attack.push(garbage(5, 0));
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        assert!(apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert_eq!(battle.under_attack.as_slice(), &[garbage(3, 0)]);
        assert_eq!(board.rows()[0], rows_with_hole(6));
        assert_eq!(board.rows()[1], rows_with_hole(6));
        assert_eq!(board.rows()[2], 0);
    }

    #[test]
    fn apply_garbage_fails_on_occupied_top_row() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[BOARD_HEIGHT - 1] = 1;
        let mut board = Board::from_rows(&rows);
        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(2, 0));
        let mut rng = rng::Mt19937_64::new(42);
        let mut reference = rng::Mt19937_64::new(42);
        assert!(!apply_garbage(&mut battle, &mut board, 0, &mut rng));
        assert!(battle.under_attack.empty());
        assert_eq!(board.rows(), rows);
        let _ = rng::uniform_below(&mut reference, BOARD_WIDTH as u64);
        assert_eq!(rng.next_u64(), reference.next_u64());
    }

    #[test]
    fn apply_garbage_partial_rise_failure_keeps_earlier_lines() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[BOARD_HEIGHT - 2] = 0b101;
        let mut board = Board::from_rows(&rows);
        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(2, 0));
        let mut rng = rng::Mt19937_64::new(42);
        assert!(!apply_garbage(&mut battle, &mut board, 0, &mut rng));
        let result = board.rows();
        assert_eq!(result[0], rows_with_hole(6));
        assert_eq!(result[BOARD_HEIGHT - 1], 0b101);
        assert_eq!(result[BOARD_HEIGHT - 2], 0);
        assert_eq!(board.cell(6, 0), CELL_EMPTY);
        assert_eq!(board.cell(0, 0), CELL_GARBAGE);
    }

    #[test]
    fn resolve_turn_cancels_before_rise_and_ticks() {
        let mut battle = IoBattle::default();
        receive(&mut battle, 2);
        receive(&mut battle, 0);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        assert_eq!(
            outcome,
            TurnOutcome {
                attack: 0,
                raw_attack: 0,
                outgoing: 0,
                outgoing_packets: [0; 4],
                outgoing_count: 0,
                dead: false,
                clear: Some(ClearEvent {
                    lines: 0,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 0,
                    perfect_clear: false,
                    b2b: B2bEvent::NoChain,
                }),
                ..TurnOutcome::default()
            }
        );
        assert_eq!(battle.pieces, 1);
        assert_eq!(
            battle.under_attack.as_slice(),
            &[garbage(2, 0), garbage(0, 0)]
        );
        assert!(board.is_empty());
        let outcome = resolve_turn(&mut battle, &mut board, 1, 0, Spin::None, false, &mut rng);
        assert_eq!(
            outcome,
            TurnOutcome {
                attack: 0,
                raw_attack: 0,
                outgoing: 0,
                outgoing_packets: [0; 4],
                outgoing_count: 0,
                dead: false,
                clear: Some(ClearEvent {
                    lines: 1,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 1,
                    perfect_clear: false,
                    b2b: B2bEvent::NoChain,
                }),
                ..TurnOutcome::default()
            }
        );
        assert_eq!(
            battle.under_attack.as_slice(),
            &[garbage(2, 0), garbage(0, 0)]
        );
        assert!(board.is_empty());
        let outcome = resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        assert_eq!(
            outcome,
            TurnOutcome {
                attack: 0,
                raw_attack: 0,
                outgoing: 0,
                outgoing_packets: [0; 4],
                outgoing_count: 0,
                dead: false,
                clear: Some(ClearEvent {
                    lines: 0,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 0,
                    perfect_clear: false,
                    b2b: B2bEvent::NoChain,
                }),
                ..TurnOutcome::default()
            }
        );
        assert!(battle.under_attack.empty());
        let hole = uniform_below(&mut rng::Mt19937_64::new(42), BOARD_WIDTH as u64) as usize;
        assert_eq!(board.rows()[0], rows_with_hole(hole));
        assert_eq!(board.rows()[1], rows_with_hole(hole));
    }

    #[test]
    fn resolve_turn_quad_cancels_queue_before_rising() {
        let mut battle = IoBattle {
            opener_remaining: 0,
            ..Default::default()
        };
        receive(&mut battle, 2);
        receive(&mut battle, 3);
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 4, 0, Spin::None, false, &mut rng);
        assert_eq!(outcome.attack, 4);
        assert_eq!(outcome.raw_attack, 4);
        assert_eq!(outcome.outgoing, 0);
        assert!(!outcome.dead);
        assert_eq!(battle.under_attack.as_slice(), &[garbage(1, 0)]);
        assert_eq!(battle.b2b, 1);
        assert!(board.is_empty());
    }

    #[test]
    fn resolve_turn_outgoing_leftover_when_attack_exceeds_queue() {
        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(2, 1));
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 4, 0, Spin::None, false, &mut rng);
        assert_eq!(outcome.attack, 4);
        assert_eq!(outcome.raw_attack, 4);
        assert_eq!(outcome.outgoing, 2);
        assert!(!outcome.dead);
        assert!(battle.under_attack.empty());
    }

    #[test]
    fn resolve_turn_dies_when_garbage_rise_fails() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[BOARD_HEIGHT - 1] = 1;
        let mut board = Board::from_rows(&rows);
        let mut battle = IoBattle::default();
        battle.under_attack.push(garbage(2, 0));
        let mut rng = rng::Mt19937_64::new(42);
        let outcome = resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        assert!(outcome.dead);
        assert_eq!(outcome.attack, 0);
        assert!(battle.under_attack.empty());
    }

    #[test]
    fn resolve_turn_records_clear_composition() {
        let mut rng = rng::Mt19937_64::new(42);

        let mut battle = IoBattle::default();
        let mut board = Board::new();
        let outcome = resolve_turn(&mut battle, &mut board, 4, 0, Spin::None, false, &mut rng);
        assert_eq!(
            outcome.clear,
            Some(ClearEvent {
                lines: 4,
                spin: Spin::None,
                garbage_rows: 0,
                stack_rows: 4,
                perfect_clear: false,
                b2b: B2bEvent::Extend,
            })
        );

        let mut battle = IoBattle::default();
        let mut board = Board::new();
        let outcome = resolve_turn(&mut battle, &mut board, 1, 0, Spin::Mini, false, &mut rng);
        assert_eq!(
            outcome.clear,
            Some(ClearEvent {
                lines: 1,
                spin: Spin::Mini,
                garbage_rows: 0,
                stack_rows: 1,
                perfect_clear: false,
                b2b: B2bEvent::Extend,
            })
        );

        let mut battle = IoBattle::default();
        let mut board = Board::new();
        let outcome = resolve_turn(&mut battle, &mut board, 2, 0, Spin::Full, false, &mut rng);
        assert_eq!(
            outcome.clear,
            Some(ClearEvent {
                lines: 2,
                spin: Spin::Full,
                garbage_rows: 0,
                stack_rows: 2,
                perfect_clear: false,
                b2b: B2bEvent::Extend,
            })
        );

        let mut battle = IoBattle::default();
        let mut board = Board::new();
        let outcome = resolve_turn(&mut battle, &mut board, 4, 0, Spin::None, true, &mut rng);
        assert!(outcome.clear.unwrap().perfect_clear);
    }

    #[test]
    fn resolve_turn_separates_garbage_and_stack_rows() {
        let mut rng = rng::Mt19937_64::new(42);

        let mut battle = IoBattle {
            garbage_height: 2,
            ..IoBattle::default()
        };
        let mut board = Board::new();
        let outcome = resolve_turn(
            &mut battle,
            &mut board,
            2,
            0b11,
            Spin::None,
            false,
            &mut rng,
        );
        assert_eq!(
            outcome.clear,
            Some(ClearEvent {
                lines: 2,
                spin: Spin::None,
                garbage_rows: 2,
                stack_rows: 0,
                perfect_clear: false,
                b2b: B2bEvent::NoChain,
            })
        );

        let mut battle = IoBattle {
            garbage_height: 1,
            ..IoBattle::default()
        };
        let mut board = Board::new();
        let outcome = resolve_turn(
            &mut battle,
            &mut board,
            2,
            0b101,
            Spin::None,
            false,
            &mut rng,
        );
        assert_eq!(
            outcome.clear,
            Some(ClearEvent {
                lines: 2,
                spin: Spin::None,
                garbage_rows: 1,
                stack_rows: 1,
                perfect_clear: false,
                b2b: B2bEvent::NoChain,
            })
        );
    }

    #[test]
    fn resolve_turn_records_b2b_break_and_zero_line_maintain() {
        let mut rng = rng::Mt19937_64::new(42);

        let mut battle = IoBattle {
            b2b: 5,
            ..IoBattle::default()
        };
        let mut board = Board::new();
        let outcome = resolve_turn(&mut battle, &mut board, 1, 0, Spin::None, false, &mut rng);
        assert_eq!(
            outcome.clear,
            Some(ClearEvent {
                lines: 1,
                spin: Spin::None,
                garbage_rows: 0,
                stack_rows: 1,
                perfect_clear: false,
                b2b: B2bEvent::Break,
            })
        );
        assert!(outcome.b2b_break);
        assert_eq!(battle.b2b, 0);

        let mut battle = IoBattle {
            b2b: 5,
            ..IoBattle::default()
        };
        let mut board = Board::new();
        let outcome = resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        assert_eq!(outcome.clear.unwrap().b2b, B2bEvent::Maintain);
        assert!(!outcome.b2b_clear);
        assert!(!outcome.b2b_break);
        assert_eq!(battle.b2b, 5);

        let mut battle = IoBattle::default();
        let mut board = Board::new();
        let outcome = resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        assert_eq!(outcome.clear.unwrap().b2b, B2bEvent::NoChain);
    }

    #[test]
    fn engine_state_and_display_counters() {
        let mut battle = IoBattle::default();
        assert_eq!(
            engine_state(&battle),
            json!({"combo": 0, "b2b": 0, "garbage": [], "multiplier": 1.0, "garbage_height": 0, "opener_remaining": 14})
        );
        assert_eq!(display_counters(&battle), (0, 0, 0));
        attack(&mut battle, 4, Spin::None, false);
        receive(&mut battle, 0);
        receive(&mut battle, 2);
        battle.rules.multiplier = 1.5;
        battle.garbage_height = 2;
        assert_eq!(
            engine_state(&battle),
            json!({
                "combo": 1,
                "b2b": 1,
                "garbage": [{"amount": 0, "delay": 1}, {"amount": 2, "delay": 1}],
                "multiplier": 1.5,
                "garbage_height": 2,
                "opener_remaining": 14,
            })
        );
        battle.garbage_height = 40;
        assert_eq!(engine_state(&battle)["garbage_height"], 24);
        assert_eq!(display_counters(&battle), (1, 1, 2));
        assert!(engine_state(&battle)["b2b"].is_i64());
        assert!(engine_state(&battle)["combo"].is_i64());
    }

    #[test]
    fn topout_is_always_false() {
        assert!(!topout(&[[0, 23], [5, 100]]));
        assert!(!IoRules::topout(&[[0, 23]]));
    }

    #[test]
    fn trait_constants() {
        assert_eq!(IoRules::PLATFORM, Platform::Io);
        assert_eq!(IoRules::VISIBLE_HEIGHT, 20);
        assert_eq!(IoRules::TOPOUT_HEIGHT, None);
        assert_eq!(IoRules::QUEUE_LENGTH, 5);
        const {
            assert!(IoRules::DELIVER_IMMEDIATELY);
        }
    }

    #[test]
    fn config_default_is_season2() {
        let config = IoConfig::default();
        assert_eq!(config.season, Season::Season2);
        assert_eq!(config.multiplier, 1.0);
        assert_eq!(config.garbage_cap, 8);
        assert_eq!(config.garbage_speed, 1);
        assert_eq!(IoRules, IoRules);
    }

    #[test]
    fn trait_make_bag_matches_rng() {
        let mut a = rng::Mt19937_64::new(42);
        let mut b = rng::Mt19937_64::new(42);
        for _ in 0..3 {
            assert_eq!(IoRules::make_bag(&mut a), rng::make_bag(&mut b));
        }
    }

    #[test]
    fn resolve_turn_tracks_b2b_clears_and_breaks() {
        let mut battle = IoBattle::default();
        let mut board = Board::new();
        let mut rng = rng::Mt19937_64::new(42);
        let quad = resolve_turn(&mut battle, &mut board, 4, 0, Spin::None, false, &mut rng);
        assert!(quad.b2b_clear);
        assert!(!quad.b2b_break);
        assert_eq!(battle.b2b, 1);
        let quiet = resolve_turn(&mut battle, &mut board, 0, 0, Spin::None, false, &mut rng);
        assert!(!quiet.b2b_clear);
        assert!(!quiet.b2b_break);
        assert_eq!(battle.b2b, 1);
        let quad = resolve_turn(&mut battle, &mut board, 4, 0, Spin::None, false, &mut rng);
        assert!(quad.b2b_clear);
        assert_eq!(battle.b2b, 2);
        let single = resolve_turn(&mut battle, &mut board, 1, 0, Spin::None, false, &mut rng);
        assert!(!single.b2b_clear);
        assert!(single.b2b_break);
        assert_eq!(battle.b2b, 0);
        let plain = resolve_turn(&mut battle, &mut board, 1, 0, Spin::None, false, &mut rng);
        assert!(!plain.b2b_clear);
        assert!(!plain.b2b_break);
        let quad = resolve_turn(&mut battle, &mut board, 4, 0, Spin::None, false, &mut rng);
        assert!(quad.b2b_clear);
        assert!(!quad.b2b_break);
    }
}
