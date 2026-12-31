use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::Context;

use crate::engine::EngineClient;
use crate::live::{MatchSnapshot, PlayerSnapshot};
use crate::platform::Platform;
use crate::protocol::{ConfigureParams, MoveParams, MoveResponse, OpponentParams, BOARD_WIDTH};
use crate::rules::{
    mixed_seed, spawn_x, Board, BotrisRules, IoRules, Mt19937_64, Piece, PlacementClear,
    PlatformRules, TojRules, TurnOutcome,
};
use crate::theta::validate_theta;

use super::{
    MatchComposition, MatchError, MatchJob, MatchOptions, MatchResult, PlayerResult, Seat,
    SideComposition,
};

pub type SnapshotObserver<'a> = &'a (dyn Fn(MatchSnapshot) + Send + Sync);

fn match_key(platform: Platform, label: &str, seed_first: u64, seed_second: u64) -> u64 {
    let mut key = 0xcbf2_9ce4_8422_2325u64;
    let parts = [platform.as_str().as_bytes(), label.as_bytes()];
    for part in parts {
        for byte in part {
            key ^= u64::from(*byte);
            key = key.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    for byte in seed_first
        .to_le_bytes()
        .into_iter()
        .chain(seed_second.to_le_bytes())
    {
        key ^= u64::from(byte);
        key = key.wrapping_mul(0x0000_0100_0000_01b3);
    }
    key
}

struct PieceStream {
    rng: Mt19937_64,
    next: Vec<Piece>,
    hold: Option<Piece>,
}

impl PieceStream {
    fn new(seed: u64) -> Self {
        Self {
            rng: Mt19937_64::new(mixed_seed(seed, 0)),
            next: Vec::new(),
            hold: None,
        }
    }

    fn fill<R: PlatformRules>(&mut self, preview: usize) {
        while self.next.len() <= preview {
            self.next.extend(R::make_bag(&mut self.rng));
        }
    }

    fn consume(&mut self, change_hold: bool) {
        let count = if change_hold && self.hold.is_none() {
            2
        } else {
            1
        };
        if change_hold {
            self.hold = self.next.first().copied();
        }
        self.next.drain(..count);
    }
}

enum MoveAttempt {
    Placed(TurnOutcome),
    Stalled,
}

struct PlayerRuntime<R: PlatformRules> {
    lookahead: usize,
    board: Board,
    stream: PieceStream,
    garbage_rng: Mt19937_64,
    battle: R::Battle,
    stats: PlayerResult,
    composition: SideComposition,
    raw_released: u64,
    last_clear: usize,
}

fn turn_start_b2b<R: PlatformRules>(
    first: &PlayerRuntime<R>,
    second: &PlayerRuntime<R>,
) -> [i32; 2] {
    if R::PLATFORM == Platform::Io {
        [
            R::display_counters(&first.battle).1,
            R::display_counters(&second.battle).1,
        ]
    } else {
        [0, 0]
    }
}

impl<R: PlatformRules> PlayerRuntime<R> {
    fn new(seed: u64) -> Self {
        let lookahead = R::QUEUE_LENGTH;
        Self {
            lookahead,
            board: Board::new(),
            stream: PieceStream::new(seed),
            garbage_rng: Mt19937_64::new(mixed_seed(seed, 1)),
            battle: R::Battle::default(),
            stats: PlayerResult::default(),
            composition: SideComposition::default(),
            raw_released: 0,
            last_clear: 0,
        }
    }

    fn sync_raw_attack(&mut self) {
        self.stats.raw_attack = self.raw_released + R::banked_attack(&self.battle);
    }

    fn spawn_position(&self, piece: Piece) -> [i32; 2] {
        [
            spawn_x(piece, BOARD_WIDTH),
            R::spawn_y(&self.board, piece, self.last_clear) as i32,
        ]
    }

    fn opponent_params(&self) -> OpponentParams {
        let current = self.stream.next.first().copied().unwrap_or(Piece::T);
        let queue = self
            .stream
            .next
            .iter()
            .skip(1)
            .take(self.lookahead)
            .copied()
            .collect();
        OpponentParams {
            board: self.board.rows().to_vec(),
            current,
            position: self.spawn_position(current),
            rotation: 0,
            start_y: R::SPAWN_HEIGHT,
            queue,
            hold: self.stream.hold,
            can_hold: true,
            state: R::engine_state(&self.battle),
        }
    }

    fn take_move(
        &mut self,
        engine: &mut EngineClient,
        opponent: Option<&PlayerRuntime<R>>,
        opponent_b2b_before: i32,
        allow_stall: bool,
        cancel: &AtomicBool,
        log: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Result<MoveAttempt, MatchError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(MatchError::Canceled);
        }
        self.stream.fill::<R>(self.lookahead);
        let current = self.stream.next[0];
        let queue = self.stream.next[1..=self.lookahead].to_vec();
        let params = MoveParams {
            board: self.board.rows().to_vec(),
            current,
            position: self.spawn_position(current),
            rotation: 0,
            start_y: R::SPAWN_HEIGHT,
            queue,
            hold: self.stream.hold,
            can_hold: true,
            state: R::engine_state(&self.battle),
            allow_stall,
            burst_max: 1.0,
            burst_credit: 0.0,
            opponent: opponent.map(PlayerRuntime::opponent_params),
        };
        let movement = match engine.move_piece(&params).map_err(MatchError::Engine)? {
            MoveResponse::Stall { .. } => return Ok(MoveAttempt::Stalled),
            MoveResponse::Move { movement, .. } => movement,
        };
        let Some(movement) = movement else {
            self.stats.dead = true;
            return Ok(MoveAttempt::Placed(TurnOutcome::default()));
        };
        let expected = if movement.hold {
            match self.stream.hold {
                Some(held) => held,
                None => self.stream.next[1],
            }
        } else {
            current
        };
        if movement.piece != expected {
            return Err(MatchError::Invalid(format!(
                "engine placed {} but the piece stream expected {}",
                movement.piece.name(),
                expected.name()
            )));
        }
        if R::topout(&movement.cells) {
            self.stats.dead = true;
            return Ok(MoveAttempt::Placed(TurnOutcome::default()));
        }
        let Some(cleared) = self.apply_placement(movement.piece, &movement.cells, log) else {
            return Ok(MoveAttempt::Placed(TurnOutcome::default()));
        };
        let clear = cleared.lines;
        self.last_clear = clear;
        self.stream.consume(movement.hold);
        let perfect_clear = self.board.is_empty();
        let own_b2b_before = if R::PLATFORM == Platform::Io {
            R::display_counters(&self.battle).1
        } else {
            0
        };
        let outcome = R::resolve_turn(
            &mut self.battle,
            &mut self.board,
            clear,
            cleared.cleared_rows,
            movement.spin,
            perfect_clear,
            &mut self.garbage_rng,
        );
        self.stats.moves += 1;
        self.stats.attack += outcome.attack;
        self.raw_released += outcome.raw_attack;
        self.sync_raw_attack();
        self.stats.clear += clear as u64;
        self.stats.b2b += u64::from(outcome.b2b_clear);
        self.stats.b2b_break += u64::from(outcome.b2b_break);
        self.record_outcome(
            movement.piece,
            &outcome,
            own_b2b_before,
            opponent_b2b_before,
        );
        if outcome.dead {
            self.stats.dead = true;
        }
        Ok(MoveAttempt::Placed(outcome))
    }

    fn record_outcome(
        &mut self,
        piece: Piece,
        outcome: &TurnOutcome,
        own_b2b_before: i32,
        opponent_b2b_before: i32,
    ) {
        if let Some(event) = outcome.clear {
            self.composition.record(event, piece);
            if R::PLATFORM == Platform::Io {
                self.composition.record_long_chain(
                    own_b2b_before,
                    opponent_b2b_before,
                    outcome.b2b_clear,
                    outcome.b2b_break,
                );
            }
        }
    }

    fn apply_placement(
        &mut self,
        piece: Piece,
        cells: &[[i32; 2]],
        log: Option<&(dyn Fn(&str) + Send + Sync)>,
    ) -> Option<PlacementClear> {
        match self.board.place_cells_with_clear(piece, cells) {
            Ok(clear) => Some(clear),
            Err(reason) => {
                if let Some(log) = log {
                    log(&format!(
                        "warning: engine returned an invalid {} placement {cells:?}: {reason}; marking player dead",
                        piece.name()
                    ));
                }
                self.stats.dead = true;
                None
            }
        }
    }

    fn receive(&mut self, attack: u64) {
        R::receive(&mut self.battle, attack);
    }

    fn receive_outcome(&mut self, outcome: &TurnOutcome) {
        if outcome.outgoing_count == 0 {
            self.receive(0);
            return;
        }
        for &packet in outcome.outgoing_packets.iter().take(outcome.outgoing_count) {
            self.receive(packet);
        }
    }

    fn snapshot(&self) -> PlayerSnapshot {
        let (combo, b2b, under_attack) = R::display_counters(&self.battle);
        let garbage = R::garbage_meter(&self.battle);
        let current = self.stream.next.first().copied().unwrap_or(Piece::T);
        let next = self.stream.next.iter().skip(1).take(5).copied().collect();
        PlayerSnapshot {
            board: self.board,
            hold: self.stream.hold,
            next,
            current,
            combo,
            b2b,
            under_attack,
            garbage,
            attack: self.stats.attack,
            raw_attack: self.stats.raw_attack,
            clear: self.stats.clear,
            moves: self.stats.moves,
            dead: self.stats.dead,
        }
    }
}

pub fn execute_job(
    first_engine: &mut EngineClient,
    second_engine: &mut EngineClient,
    job: &MatchJob,
    cancel: &AtomicBool,
    observer: Option<SnapshotObserver<'_>>,
    log: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Result<MatchResult, MatchError> {
    match job.platform {
        Platform::Toj => {
            play_match::<TojRules>(first_engine, second_engine, job, cancel, observer, log)
        }
        Platform::Botris => {
            play_match::<BotrisRules>(first_engine, second_engine, job, cancel, observer, log)
        }
        Platform::Io => {
            play_match::<IoRules>(first_engine, second_engine, job, cancel, observer, log)
        }
    }
}

fn play_match<R: PlatformRules>(
    first_engine: &mut EngineClient,
    second_engine: &mut EngineClient,
    job: &MatchJob,
    cancel: &AtomicBool,
    observer: Option<SnapshotObserver<'_>>,
    log: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Result<MatchResult, MatchError> {
    if job.platform != R::PLATFORM {
        return Err(MatchError::Invalid(format!(
            "job platform {} does not match rules platform {}",
            job.platform,
            R::PLATFORM
        )));
    }
    job.options.validate().map_err(MatchError::Invalid)?;
    let first_info = first_engine
        .platform_info(job.platform)
        .map_err(MatchError::Engine)?
        .clone();
    let second_info = second_engine
        .platform_info(job.platform)
        .map_err(MatchError::Engine)?
        .clone();
    validate_theta(&job.theta_first, first_info.theta_dim)
        .map_err(|error| MatchError::Invalid(error.to_string()))?;
    validate_theta(&job.theta_second, second_info.theta_dim)
        .map_err(|error| MatchError::Invalid(error.to_string()))?;
    let first_options = job
        .options
        .seat_options(Seat::First)
        .map_err(MatchError::Invalid)?;
    let second_options = job
        .options
        .seat_options(Seat::Second)
        .map_err(MatchError::Invalid)?;
    first_engine
        .configure(&ConfigureParams {
            platform: job.platform,
            theta: job.theta_first.clone(),
            spawn_height: R::SPAWN_HEIGHT,
            options: first_options.clone(),
        })
        .with_context(|| format!("configuring first {} seat", job.platform))
        .map_err(MatchError::Engine)?;
    second_engine
        .configure(&ConfigureParams {
            platform: job.platform,
            theta: job.theta_second.clone(),
            spawn_height: R::SPAWN_HEIGHT,
            options: second_options.clone(),
        })
        .with_context(|| format!("configuring second {} seat", job.platform))
        .map_err(MatchError::Engine)?;
    play_turns::<R>(first_engine, second_engine, job, cancel, observer, log)
}

fn play_turns<R: PlatformRules>(
    first_engine: &mut EngineClient,
    second_engine: &mut EngineClient,
    job: &MatchJob,
    cancel: &AtomicBool,
    observer: Option<SnapshotObserver<'_>>,
    log: Option<&(dyn Fn(&str) + Send + Sync)>,
) -> Result<MatchResult, MatchError> {
    let mut first = PlayerRuntime::<R>::new(job.seed_first);
    let mut second = PlayerRuntime::<R>::new(job.seed_second);
    let options: &MatchOptions = &job.options;
    let key = match_key(job.platform, &job.label, job.seed_first, job.seed_second);
    'turns: for turn in 0..options.moves {
        if cancel.load(Ordering::Relaxed) {
            return Err(MatchError::Canceled);
        }
        let turn_b2b = turn_start_b2b(&first, &second);
        let mut first_outcome: Option<TurnOutcome> = None;
        let mut second_outcome: Option<TurnOutcome> = None;
        let mut first_done = false;
        let mut second_done = false;
        let mut force_first = false;
        let mut force_second = false;
        let mut stall_round = 0usize;
        while !(first_done && second_done) {
            if cancel.load(Ordering::Relaxed) {
                return Err(MatchError::Canceled);
            }
            let mut first_stalled_now = false;
            let mut second_stalled_now = false;
            if !first_done {
                first.stream.fill::<R>(first.lookahead);
                second.stream.fill::<R>(second.lookahead);
                match first.take_move(
                    first_engine,
                    Some(&second),
                    turn_b2b[1],
                    !force_first,
                    cancel,
                    log,
                )? {
                    MoveAttempt::Placed(outcome) => {
                        first_done = true;
                        force_first = false;
                        first_outcome = Some(outcome);
                        if R::DELIVER_IMMEDIATELY {
                            if let Some(outcome) = &first_outcome {
                                second.receive_outcome(outcome);
                            }
                        }
                        if second_done {
                            if !R::DELIVER_IMMEDIATELY {
                                exchange_outcomes(
                                    &mut first,
                                    &mut second,
                                    &mut first_outcome,
                                    &mut second_outcome,
                                );
                            }
                            let finished =
                                first.stats.dead || second.stats.dead || turn + 1 == options.moves;
                            emit_snapshot::<R>(
                                observer,
                                key,
                                job,
                                turn + 1,
                                finished,
                                &first,
                                &second,
                            );
                            if finished {
                                break 'turns;
                            }
                        } else {
                            emit_snapshot::<R>(
                                observer,
                                key,
                                job,
                                turn + 1,
                                false,
                                &first,
                                &second,
                            );
                        }
                    }
                    MoveAttempt::Stalled => {
                        first_stalled_now = true;
                        if second_done {
                            force_first = true;
                        }
                    }
                }
            }
            if !second_done {
                first.stream.fill::<R>(first.lookahead);
                second.stream.fill::<R>(second.lookahead);
                match second.take_move(
                    second_engine,
                    Some(&first),
                    turn_b2b[0],
                    !force_second,
                    cancel,
                    log,
                )? {
                    MoveAttempt::Placed(outcome) => {
                        second_done = true;
                        force_second = false;
                        second_outcome = Some(outcome);
                        if R::DELIVER_IMMEDIATELY {
                            if let Some(outcome) = &second_outcome {
                                first.receive_outcome(outcome);
                            }
                        } else if first_done {
                            exchange_outcomes(
                                &mut first,
                                &mut second,
                                &mut first_outcome,
                                &mut second_outcome,
                            );
                        }
                        let finished =
                            first.stats.dead || second.stats.dead || turn + 1 == options.moves;
                        emit_snapshot::<R>(observer, key, job, turn + 1, finished, &first, &second);
                        if finished {
                            break 'turns;
                        }
                    }
                    MoveAttempt::Stalled => {
                        second_stalled_now = true;
                        if first_done {
                            force_second = true;
                        }
                    }
                }
            }
            if !first_done && !second_done && first_stalled_now && second_stalled_now {
                if stall_round.is_multiple_of(2) {
                    force_first = true;
                    force_second = false;
                } else {
                    force_first = false;
                    force_second = true;
                }
                stall_round += 1;
            }
        }
    }
    let composition = if R::PLATFORM == Platform::Io {
        Some(Box::new(MatchComposition {
            first: first.composition,
            second: second.composition,
        }))
    } else {
        None
    };
    Ok(MatchResult {
        first: first.stats,
        second: second.stats,
        composition,
    })
}

fn exchange_outcomes<R: PlatformRules>(
    first: &mut PlayerRuntime<R>,
    second: &mut PlayerRuntime<R>,
    first_outcome: &mut Option<TurnOutcome>,
    second_outcome: &mut Option<TurnOutcome>,
) {
    let (Some(mut first_move), Some(mut second_move)) =
        (first_outcome.take(), second_outcome.take())
    else {
        return;
    };
    TurnOutcome::neutralize(&mut first_move, &mut second_move);
    first.receive_outcome(&second_move);
    second.receive_outcome(&first_move);
}

#[allow(clippy::too_many_arguments)]
fn emit_snapshot<R: PlatformRules>(
    observer: Option<SnapshotObserver<'_>>,
    key: u64,
    job: &MatchJob,
    turn: u64,
    finished: bool,
    first: &PlayerRuntime<R>,
    second: &PlayerRuntime<R>,
) {
    if let Some(observer) = observer {
        observer(MatchSnapshot {
            platform: R::PLATFORM,
            label: job.label.clone(),
            match_key: key,
            turn,
            finished,
            first: first.snapshot(),
            second: second.snapshot(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::LongChainComposition;
    use crate::rules::piece::Piece;
    use crate::rules::{B2bEvent, ClearEvent, IoBattle, Spin};

    #[test]
    fn piece_stream_matches_cpp_hold_consumption() {
        let mut stream = PieceStream::new(1);
        stream.fill::<TojRules>(6);
        assert!(stream.next.len() > 6);
        let initial: Vec<Piece> = stream.next.iter().take(5).copied().collect();
        stream.consume(false);
        assert_eq!(stream.next[0], initial[1]);
        assert_eq!(stream.hold, None);
        stream.consume(true);
        assert_eq!(stream.hold, Some(initial[1]));
        assert_eq!(stream.next[0], initial[3]);
        stream.consume(true);
        assert_eq!(stream.hold, Some(initial[3]));
        assert_eq!(stream.next[0], initial[4]);
    }

    #[test]
    fn invalid_placement_warns_and_marks_player_dead() {
        let warnings = std::sync::Mutex::new(Vec::new());
        let log = |line: &str| {
            warnings
                .lock()
                .expect("warnings poisoned")
                .push(line.to_string())
        };
        let mut player = PlayerRuntime::<TojRules>::new(3);
        let invalid = [[0, 0], [1, 0], [2, 0], [3, 0]];
        assert_eq!(player.apply_placement(Piece::T, &invalid, Some(&log)), None);
        assert!(player.stats.dead);
        assert!(player.board.is_empty());
        {
            let warnings = warnings.lock().expect("warnings poisoned");
            assert_eq!(warnings.len(), 1);
            assert!(
                warnings[0].contains("invalid T placement"),
                "{}",
                warnings[0]
            );
        }

        let mut player = PlayerRuntime::<TojRules>::new(3);
        let cells = [[0, 0], [1, 0], [2, 0], [1, 1]];
        assert_eq!(
            player.apply_placement(Piece::T, &cells, Some(&log)),
            Some(PlacementClear::default())
        );
        assert!(!player.stats.dead);
        assert_eq!(player.apply_placement(Piece::T, &cells, Some(&log)), None);
        assert!(player.stats.dead);
        assert_eq!(player.board.highest_y(), Some(1));
        assert_eq!(warnings.lock().expect("warnings poisoned").len(), 2);
    }

    #[test]
    fn spawn_position_applies_io_clutch_after_a_clear() {
        let mut player = PlayerRuntime::<IoRules>::new(7);
        let mut rows = player.board.rows();
        rows[21] = 1 << 3;
        player.board = Board::from_rows(&rows);
        assert_eq!(player.spawn_position(Piece::T), [3, 21]);
        player.last_clear = 1;
        assert_eq!(player.spawn_position(Piece::T), [3, 22]);
        let mut toj = PlayerRuntime::<TojRules>::new(7);
        let mut rows = toj.board.rows();
        rows[20] = 1 << 3;
        toj.board = Board::from_rows(&rows);
        toj.last_clear = 1;
        assert_eq!(toj.spawn_position(Piece::T), [3, 20]);
    }

    #[test]
    fn snapshot_keeps_hold_and_preview() {
        let mut player = PlayerRuntime::<IoRules>::new(7);
        player.stream.fill::<IoRules>(5);
        player.stream.consume(true);
        let snapshot = player.snapshot();
        assert!(snapshot.hold.is_some());
        assert!(snapshot.next.len() >= 4);
        assert_eq!(snapshot.moves, 0);
    }

    #[test]
    fn io_raw_attack_credits_banked_surge() {
        let mut player = PlayerRuntime::<IoRules>::new(7);
        player.battle.b2b = 9;
        player.raw_released = 30;
        player.sync_raw_attack();
        assert_eq!(player.stats.raw_attack, 38);
        player.battle.b2b = 0;
        player.raw_released = 68;
        player.sync_raw_attack();
        assert_eq!(player.stats.raw_attack, 68);
        let mut toj = PlayerRuntime::<TojRules>::new(7);
        toj.raw_released = 12;
        toj.sync_raw_attack();
        assert_eq!(toj.stats.raw_attack, 12);
    }

    #[test]
    fn exchange_outcomes_neutralizes_simultaneous_toj_attacks() {
        let mut first = PlayerRuntime::<TojRules>::new(1);
        let mut second = PlayerRuntime::<TojRules>::new(2);
        let mut first_outcome = Some(TurnOutcome::single(5, 5, 5, false));
        let mut second_outcome = Some(TurnOutcome::single(3, 3, 3, false));
        exchange_outcomes(
            &mut first,
            &mut second,
            &mut first_outcome,
            &mut second_outcome,
        );
        assert_eq!(TojRules::garbage_meter(&first.battle).active, 0);
        assert_eq!(TojRules::garbage_meter(&second.battle).active, 2);

        let mut first = PlayerRuntime::<TojRules>::new(1);
        let mut second = PlayerRuntime::<TojRules>::new(2);
        let mut first_outcome = Some(TurnOutcome::single(3, 3, 3, false));
        let mut second_outcome = Some(TurnOutcome::single(5, 5, 5, false));
        exchange_outcomes(
            &mut first,
            &mut second,
            &mut first_outcome,
            &mut second_outcome,
        );
        assert_eq!(TojRules::garbage_meter(&first.battle).active, 2);
        assert_eq!(TojRules::garbage_meter(&second.battle).active, 0);
    }

    #[test]
    fn exchange_outcomes_neutralizes_simultaneous_botris_attacks() {
        let mut first = PlayerRuntime::<BotrisRules>::new(1);
        let mut second = PlayerRuntime::<BotrisRules>::new(2);
        let mut first_outcome = Some(TurnOutcome::single(5, 5, 5, false));
        let mut second_outcome = Some(TurnOutcome::single(3, 3, 3, false));
        exchange_outcomes(
            &mut first,
            &mut second,
            &mut first_outcome,
            &mut second_outcome,
        );
        assert_eq!(BotrisRules::garbage_meter(&first.battle).pending, 0);
        assert_eq!(BotrisRules::garbage_meter(&second.battle).pending, 2);
    }

    #[test]
    fn snapshot_carries_garbage_meter() {
        use crate::rules::GarbageMeter;

        let mut player = PlayerRuntime::<IoRules>::new(7);
        player.receive(3);
        assert_eq!(
            player.snapshot().garbage,
            GarbageMeter {
                active: 0,
                pending: 3
            }
        );
        player.battle.under_attack.tick();
        assert_eq!(
            player.snapshot().garbage,
            GarbageMeter {
                active: 3,
                pending: 0
            }
        );
    }

    fn clear_outcome(b2b_clear: bool) -> TurnOutcome {
        TurnOutcome {
            clear: Some(ClearEvent {
                lines: 1,
                spin: Spin::None,
                garbage_rows: 0,
                stack_rows: 1,
                perfect_clear: false,
                b2b: if b2b_clear {
                    B2bEvent::Extend
                } else {
                    B2bEvent::NoChain
                },
            }),
            b2b_clear,
            ..TurnOutcome::default()
        }
    }

    #[test]
    fn long_chain_uses_turn_start_b2b_snapshot() {
        let mut first = PlayerRuntime::<IoRules>::new(1);
        let mut second = PlayerRuntime::<IoRules>::new(2);
        first.battle.b2b = 29;
        second.battle.b2b = 30;
        let turn_b2b = turn_start_b2b(&first, &second);
        assert_eq!(turn_b2b, [29, 30]);

        first.battle.b2b = 30;
        first.record_outcome(Piece::T, &clear_outcome(true), turn_b2b[0], turn_b2b[1]);
        assert_eq!(first.composition.long_chain.own.eligible, 0);
        assert_eq!(first.composition.long_chain.both.eligible, 0);
        assert_eq!(turn_b2b, [29, 30]);
        assert_eq!(turn_start_b2b(&first, &second), [30, 30]);

        second.record_outcome(Piece::T, &clear_outcome(true), turn_b2b[1], turn_b2b[0]);
        assert_eq!(second.composition.long_chain.own.eligible, 1);
        assert_eq!(second.composition.long_chain.own.extends, 1);
        assert_eq!(second.composition.long_chain.both.eligible, 0);
        assert_eq!(second.composition.long_chain.both.extends, 0);
    }

    #[test]
    fn long_chain_record_outcome_covers_zero_line_extend_and_break() {
        let mut player = PlayerRuntime::<IoRules>::new(1);
        player.record_outcome(Piece::T, &clear_outcome(true), 30, 30);
        let zero_line = TurnOutcome {
            clear: Some(ClearEvent {
                lines: 0,
                spin: Spin::None,
                garbage_rows: 0,
                stack_rows: 0,
                perfect_clear: false,
                b2b: B2bEvent::Maintain,
            }),
            ..TurnOutcome::default()
        };
        player.record_outcome(Piece::T, &zero_line, 30, 30);
        let broken = TurnOutcome {
            clear: Some(ClearEvent {
                lines: 1,
                spin: Spin::None,
                garbage_rows: 0,
                stack_rows: 1,
                perfect_clear: false,
                b2b: B2bEvent::Break,
            }),
            b2b_break: true,
            ..TurnOutcome::default()
        };
        player.record_outcome(Piece::Z, &broken, 30, 30);
        assert_eq!(player.composition.placements, 3);
        assert_eq!(player.composition.clear_events, 2);
        assert_eq!(player.composition.long_chain.own.eligible, 3);
        assert_eq!(player.composition.long_chain.own.extends, 1);
        assert_eq!(player.composition.long_chain.own.breaks, 1);
        assert_eq!(player.composition.long_chain.own.no_break_eligible, 2);
        assert_eq!(player.composition.long_chain.own.no_break_extends, 1);
        assert_eq!(
            player.composition.long_chain.own,
            player.composition.long_chain.both
        );
    }

    #[test]
    fn long_chain_record_outcome_is_io_only() {
        let outcome = clear_outcome(true);
        let mut toj = PlayerRuntime::<TojRules>::new(1);
        toj.record_outcome(Piece::T, &outcome, 30, 30);
        assert_eq!(toj.composition.placements, 1);
        assert_eq!(toj.composition.long_chain, LongChainComposition::default());
        let mut botris = PlayerRuntime::<BotrisRules>::new(1);
        botris.record_outcome(Piece::T, &outcome, 30, 30);
        assert_eq!(botris.composition.placements, 1);
        assert_eq!(
            botris.composition.long_chain,
            LongChainComposition::default()
        );
        let mut io = PlayerRuntime::<IoRules>::new(1);
        io.record_outcome(Piece::T, &outcome, 30, 30);
        assert_eq!(io.composition.long_chain.own.eligible, 1);
        assert_eq!(io.composition.long_chain.both.eligible, 1);
    }

    #[test]
    fn long_chain_perfect_clear_counts_once() {
        let mut battle = IoBattle {
            b2b: 30,
            ..IoBattle::default()
        };
        let mut board = Board::new();
        let mut rng = Mt19937_64::new(7);
        let outcome =
            IoRules::resolve_turn(&mut battle, &mut board, 1, 0, Spin::Full, true, &mut rng);
        assert!(outcome.b2b_clear);
        assert_eq!(battle.b2b, 32);
        let mut player = PlayerRuntime::<IoRules>::new(1);
        player.record_outcome(Piece::T, &outcome, 30, 30);
        assert_eq!(player.composition.long_chain.both.eligible, 1);
        assert_eq!(player.composition.long_chain.both.extends, 1);
        assert_eq!(player.composition.long_chain.both.no_break_extends, 1);
        assert_eq!(player.composition.long_chain.own.extends, 1);
    }
}
