pub mod board;
pub mod botris;
pub mod io;
pub mod piece;
pub mod rng;
pub mod toj;

pub use board::{
    Board, Cell, PlacementClear, BOARD_HEIGHT, BOARD_WIDTH, CELL_EMPTY, CELL_GARBAGE,
    VISIBLE_HEIGHT,
};
pub use botris::{BotrisAttack, BotrisBattle, BotrisGarbage, BotrisGarbageQueue, BotrisRules};
pub use io::{IoAttack, IoBattle, IoConfig, IoGarbage, IoGarbageQueue, IoRules, Season};
pub use piece::{piece_cells, piece_shape_valid, spawn_cells, spawn_x, Piece, Spin};
pub use rng::{make_bag, mixed_seed, shuffle, uniform_below, uniform_unit, Mt19937_64};
pub use toj::{TojBattle, TojRules};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::platform::Platform;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum B2bEvent {
    Extend,
    Maintain,
    Break,
    #[default]
    NoChain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearEvent {
    pub lines: u8,
    pub spin: Spin,
    pub garbage_rows: u8,
    pub stack_rows: u8,
    pub perfect_clear: bool,
    pub b2b: B2bEvent,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnOutcome {
    pub attack: u64,
    pub raw_attack: u64,
    pub outgoing: u64,
    pub outgoing_packets: [u64; 4],
    pub outgoing_count: usize,
    pub dead: bool,
    pub b2b_clear: bool,
    pub b2b_break: bool,
    pub clear: Option<ClearEvent>,
}

impl TurnOutcome {
    pub fn single(attack: u64, raw_attack: u64, outgoing: u64, dead: bool) -> Self {
        let mut outgoing_packets = [0u64; 4];
        let outgoing_count = usize::from(outgoing > 0);
        if outgoing > 0 {
            outgoing_packets[0] = outgoing;
        }
        Self {
            attack,
            raw_attack,
            outgoing,
            outgoing_packets,
            outgoing_count,
            dead,
            b2b_clear: false,
            b2b_break: false,
            clear: None,
        }
    }

    pub fn neutralize(first: &mut Self, second: &mut Self) {
        let shared = first.outgoing.min(second.outgoing);
        if shared == 0 {
            return;
        }
        Self::cancel_outgoing(first, shared);
        Self::cancel_outgoing(second, shared);
    }

    fn cancel_outgoing(&mut self, mut amount: u64) {
        self.outgoing -= amount;
        let mut kept = [0u64; 4];
        let mut count = 0usize;
        for &original in self.outgoing_packets.iter().take(self.outgoing_count) {
            let mut packet = original;
            let canceled = packet.min(amount);
            packet -= canceled;
            amount -= canceled;
            if packet > 0 {
                kept[count] = packet;
                count += 1;
            }
        }
        self.outgoing_packets = kept;
        self.outgoing_count = count;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GarbageMeter {
    pub active: i32,
    pub pending: i32,
}

pub trait PlatformRules {
    type Battle: Clone + Default + Send;
    const PLATFORM: Platform;
    const VISIBLE_HEIGHT: usize;
    const TOPOUT_HEIGHT: Option<usize>;
    const QUEUE_LENGTH: usize;
    const DELIVER_IMMEDIATELY: bool;
    const SPAWN_HEIGHT: usize;

    fn make_bag(rng: &mut Mt19937_64) -> [Piece; 7];
    fn spawn_y(board: &Board, piece: Piece, previous_clear: usize) -> usize;
    fn topout(cells: &[[i32; 2]]) -> bool;
    fn resolve_turn(
        battle: &mut Self::Battle,
        board: &mut Board,
        clear: usize,
        cleared_rows: u64,
        spin: Spin,
        perfect_clear: bool,
        garbage_rng: &mut Mt19937_64,
    ) -> TurnOutcome;
    fn receive(battle: &mut Self::Battle, attack: u64);
    fn banked_attack(battle: &Self::Battle) -> u64;
    fn engine_state(battle: &Self::Battle) -> Value;
    fn display_counters(battle: &Self::Battle) -> (i32, i32, i32);
    fn garbage_meter(battle: &Self::Battle) -> GarbageMeter;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assert_rules<R: PlatformRules>()
    where
        R::Battle: Clone + Default + Send,
    {
        let state = R::engine_state(&R::Battle::default());
        assert!(state.is_object());
    }

    #[test]
    fn platform_constants() {
        assert_eq!(TojRules::PLATFORM, Platform::Toj);
        assert_eq!(TojRules::VISIBLE_HEIGHT, 20);
        assert_eq!(TojRules::TOPOUT_HEIGHT, Some(20));
        assert_eq!(TojRules::QUEUE_LENGTH, 6);
        assert_eq!(TojRules::SPAWN_HEIGHT, 20);
        const {
            assert!(!TojRules::DELIVER_IMMEDIATELY);
        }

        assert_eq!(BotrisRules::PLATFORM, Platform::Botris);
        assert_eq!(BotrisRules::VISIBLE_HEIGHT, 20);
        assert_eq!(BotrisRules::TOPOUT_HEIGHT, None);
        assert_eq!(BotrisRules::QUEUE_LENGTH, 6);
        assert_eq!(BotrisRules::SPAWN_HEIGHT, 19);
        const {
            assert!(!BotrisRules::DELIVER_IMMEDIATELY);
        }

        assert_eq!(IoRules::PLATFORM, Platform::Io);
        assert_eq!(IoRules::VISIBLE_HEIGHT, 20);
        assert_eq!(IoRules::TOPOUT_HEIGHT, None);
        assert_eq!(IoRules::QUEUE_LENGTH, 5);
        assert_eq!(IoRules::SPAWN_HEIGHT, 21);
        const {
            assert!(IoRules::DELIVER_IMMEDIATELY);
        }
    }

    #[test]
    fn neutralizing_simultaneous_outgoing_attacks_leaves_only_net_damage() {
        let mut first = TurnOutcome::single(5, 5, 5, false);
        let mut second = TurnOutcome::single(3, 3, 3, false);
        TurnOutcome::neutralize(&mut first, &mut second);
        assert_eq!(first.outgoing, 2);
        assert_eq!(first.outgoing_count, 1);
        assert_eq!(first.outgoing_packets, [2, 0, 0, 0]);
        assert_eq!(second.outgoing, 0);
        assert_eq!(second.outgoing_count, 0);
        assert_eq!(second.outgoing_packets, [0; 4]);
        assert_eq!(first.attack, 5);
        assert_eq!(second.attack, 3);

        let mut first = TurnOutcome::single(3, 3, 3, false);
        let mut second = TurnOutcome::single(5, 5, 5, false);
        TurnOutcome::neutralize(&mut first, &mut second);
        assert_eq!(first.outgoing, 0);
        assert_eq!(second.outgoing, 2);

        let mut first = TurnOutcome::single(4, 4, 4, false);
        let mut second = TurnOutcome::single(4, 4, 4, false);
        TurnOutcome::neutralize(&mut first, &mut second);
        assert_eq!(first.outgoing, 0);
        assert_eq!(second.outgoing, 0);

        let mut first = TurnOutcome::default();
        let mut second = TurnOutcome::single(6, 6, 6, false);
        TurnOutcome::neutralize(&mut first, &mut second);
        assert_eq!(first.outgoing, 0);
        assert_eq!(second.outgoing, 6);

        let mut first = TurnOutcome {
            outgoing: 6,
            outgoing_packets: [2, 2, 2, 0],
            outgoing_count: 3,
            ..TurnOutcome::default()
        };
        let mut second = TurnOutcome::single(0, 0, 3, false);
        TurnOutcome::neutralize(&mut first, &mut second);
        assert_eq!(first.outgoing, 3);
        assert_eq!(first.outgoing_count, 2);
        assert_eq!(first.outgoing_packets, [1, 2, 0, 0]);
        assert_eq!(second.outgoing, 0);
    }

    #[test]
    fn battle_types_satisfy_trait_bounds() {
        assert_rules::<TojRules>();
        assert_rules::<BotrisRules>();
        assert_rules::<IoRules>();
    }

    #[test]
    fn trait_topout_matches_constants() {
        let cells = [[4, 0], [5, 0], [6, 0], [5, 1]];
        assert!(!TojRules::topout(&cells));
        assert!(!BotrisRules::topout(&cells));
        assert!(!IoRules::topout(&cells));
        let high = [[4, 20], [5, 20], [6, 20], [5, 21]];
        assert!(TojRules::topout(&high));
        assert!(!BotrisRules::topout(&high));
        assert!(!IoRules::topout(&high));
    }

    #[test]
    fn trait_spawn_y_defaults_to_platform_height_without_io_clutch() {
        let mut rows = [0u16; BOARD_HEIGHT];
        rows[21] = 1 << 3;
        let board = Board::from_rows(&rows);
        assert_eq!(TojRules::spawn_y(&board, Piece::T, 1), 20);
        assert_eq!(BotrisRules::spawn_y(&board, Piece::T, 1), 19);
        assert_eq!(IoRules::spawn_y(&board, Piece::T, 1), 22);
        assert_eq!(IoRules::spawn_y(&board, Piece::T, 0), 21);
    }

    #[test]
    fn trait_make_bag_matches_shared_sequence() {
        let mut a = Mt19937_64::new(7);
        let mut b = Mt19937_64::new(7);
        let mut c = Mt19937_64::new(7);
        let mut d = Mt19937_64::new(7);
        for _ in 0..4 {
            let expected = make_bag(&mut a);
            assert_eq!(TojRules::make_bag(&mut b), expected);
            assert_eq!(BotrisRules::make_bag(&mut c), expected);
            assert_eq!(IoRules::make_bag(&mut d), expected);
        }
    }

    #[test]
    fn trait_engine_state_defaults_match_protocol() {
        assert_eq!(
            TojRules::engine_state(&TojBattle::default()),
            json!({"combo": 0, "b2b": false, "under_attack": 0})
        );
        assert_eq!(
            BotrisRules::engine_state(&BotrisBattle::default()),
            json!({"combo": 0, "b2b": false, "garbage": [0, 0], "multiplier": 1.0})
        );
        assert_eq!(
            IoRules::engine_state(&IoBattle::default()),
            json!({"combo": 0, "b2b": 0, "garbage": [], "multiplier": 1.0, "garbage_height": 0, "opener_remaining": 14})
        );
    }

    #[test]
    fn trait_receive_and_counters_across_platforms() {
        let mut toj = TojBattle::default();
        TojRules::receive(&mut toj, 128);
        assert_eq!(TojRules::display_counters(&toj), (0, 0, 127));
        let mut botris = BotrisBattle::default();
        BotrisRules::receive(&mut botris, 3);
        assert_eq!(BotrisRules::display_counters(&botris), (0, 0, 3));
        let mut io = IoBattle::default();
        IoRules::receive(&mut io, 0);
        IoRules::receive(&mut io, 3);
        assert_eq!(IoRules::display_counters(&io), (0, 0, 3));
        assert_eq!(
            IoRules::engine_state(&io)["garbage"],
            json!([{"amount": 0, "delay": 1}, {"amount": 3, "delay": 1}])
        );
    }

    #[test]
    fn trait_garbage_meter_distinguishes_active_and_pending() {
        let mut toj = TojBattle::default();
        TojRules::receive(&mut toj, 4);
        assert_eq!(
            TojRules::garbage_meter(&toj),
            GarbageMeter {
                active: 4,
                pending: 0
            }
        );

        let mut botris = BotrisBattle::default();
        botris.under_attack.lines = [2, 5];
        assert_eq!(
            BotrisRules::garbage_meter(&botris),
            GarbageMeter {
                active: 2,
                pending: 5
            }
        );

        let mut io = IoBattle::default();
        IoRules::receive(&mut io, 3);
        assert_eq!(
            IoRules::garbage_meter(&io),
            GarbageMeter {
                active: 0,
                pending: 3
            }
        );
        io.under_attack.tick();
        assert_eq!(
            IoRules::garbage_meter(&io),
            GarbageMeter {
                active: 3,
                pending: 0
            }
        );
    }
}
