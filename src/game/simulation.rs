use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::Context;

use crate::engine::EngineClient;
use crate::live::{MatchSnapshot, PlayerSnapshot};
use crate::platform::Platform;
use crate::protocol::{MoveParams, SeatOptions, SessionOpenParams};
use crate::rules::{
    mixed_seed, Board, BotrisRules, IoRules, Mt19937_64, Piece, PlatformRules, TojRules,
};
use crate::theta::validate_theta;

use super::{EngineSlot, MatchError, MatchJob, MatchOptions, MatchResult, PlayerResult, Seat};

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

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

struct PlayerRuntime<R: PlatformRules> {
    session: u64,
    lookahead: usize,
    board: Board,
    stream: PieceStream,
    garbage_rng: Mt19937_64,
    battle: R::Battle,
    stats: PlayerResult,
}

impl<R: PlatformRules> PlayerRuntime<R> {
    fn new(session: u64, options: &SeatOptions, seed: u64) -> Self {
        let maxdepth = options.maxdepth as usize;
        let lookahead = R::LOOKAHEAD_CAP.map_or(maxdepth, |cap| maxdepth.min(cap));
        Self {
            session,
            lookahead,
            board: Board::new(),
            stream: PieceStream::new(seed),
            garbage_rng: Mt19937_64::new(mixed_seed(seed, 1)),
            battle: R::Battle::default(),
            stats: PlayerResult::default(),
        }
    }

    fn take_move(
        &mut self,
        engine: &mut EngineClient,
        cancel: &AtomicBool,
    ) -> Result<u64, MatchError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(MatchError::Canceled);
        }
        self.stream.fill::<R>(self.lookahead);
        let current = self.stream.next[0];
        let queue = self.stream.next[1..=self.lookahead].to_vec();
        let params = MoveParams {
            session: self.session,
            board: self.board.rows().to_vec(),
            current,
            queue,
            hold: self.stream.hold,
            state: R::engine_state(&self.battle),
        };
        let movement = engine.move_piece(&params).map_err(MatchError::Engine)?;
        let Some(movement) = movement else {
            self.stats.dead = true;
            return Ok(0);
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
            return Ok(0);
        }
        let clear = self
            .board
            .place_cells(movement.piece, &movement.cells)
            .map_err(|reason| {
                MatchError::Invalid(format!(
                    "engine returned an invalid {} placement {:?}: {reason}",
                    movement.piece.name(),
                    movement.cells
                ))
            })?;
        self.stream.consume(movement.hold);
        let perfect_clear = self.board.is_empty();
        let outcome = R::resolve_turn(
            &mut self.battle,
            &mut self.board,
            clear,
            movement.spin,
            perfect_clear,
            &mut self.garbage_rng,
        );
        self.stats.moves += 1;
        self.stats.attack += outcome.attack;
        self.stats.raw_attack += outcome.raw_attack;
        self.stats.clear += clear as u64;
        if outcome.dead {
            self.stats.dead = true;
        }
        Ok(outcome.outgoing)
    }

    fn receive(&mut self, attack: u64) {
        R::receive(&mut self.battle, attack);
    }

    fn snapshot(&self) -> PlayerSnapshot {
        let (combo, b2b, under_attack) = R::display_counters(&self.battle);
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
            attack: self.stats.attack,
            raw_attack: self.stats.raw_attack,
            clear: self.stats.clear,
            moves: self.stats.moves,
            dead: self.stats.dead,
        }
    }
}

enum SeatEngines<'a> {
    Shared(&'a mut EngineClient),
    Split {
        first: &'a mut EngineClient,
        second: &'a mut EngineClient,
    },
}

impl SeatEngines<'_> {
    fn first(&mut self) -> &mut EngineClient {
        match self {
            Self::Shared(engine) => engine,
            Self::Split { first, .. } => first,
        }
    }

    fn second(&mut self) -> &mut EngineClient {
        match self {
            Self::Shared(engine) => engine,
            Self::Split { second, .. } => second,
        }
    }
}

fn seat_engines<'a>(
    first_engine: &'a mut EngineClient,
    second_engine: Option<&'a mut EngineClient>,
    job: &MatchJob,
) -> Result<SeatEngines<'a>, MatchError> {
    let missing = || {
        MatchError::Invalid(format!(
            "match job requires the secondary engine binary for seat slots {:?}/{:?}",
            job.engine_first, job.engine_second
        ))
    };
    match (job.engine_first, job.engine_second) {
        (EngineSlot::Primary, EngineSlot::Primary) => Ok(SeatEngines::Shared(first_engine)),
        (EngineSlot::Secondary, EngineSlot::Secondary) => match second_engine {
            Some(second) => Ok(SeatEngines::Shared(second)),
            None => Err(missing()),
        },
        (EngineSlot::Primary, EngineSlot::Secondary) => match second_engine {
            Some(second) => Ok(SeatEngines::Split {
                first: first_engine,
                second,
            }),
            None => Err(missing()),
        },
        (EngineSlot::Secondary, EngineSlot::Primary) => match second_engine {
            Some(second) => Ok(SeatEngines::Split {
                first: second,
                second: first_engine,
            }),
            None => Err(missing()),
        },
    }
}

pub fn execute_job(
    first_engine: &mut EngineClient,
    second_engine: Option<&mut EngineClient>,
    job: &MatchJob,
    cancel: &AtomicBool,
    observer: Option<SnapshotObserver<'_>>,
) -> Result<MatchResult, MatchError> {
    let engines = seat_engines(first_engine, second_engine, job)?;
    match job.platform {
        Platform::Toj => play_match::<TojRules>(engines, job, cancel, observer),
        Platform::Botris => play_match::<BotrisRules>(engines, job, cancel, observer),
        Platform::Io => play_match::<IoRules>(engines, job, cancel, observer),
    }
}

fn play_match<R: PlatformRules>(
    mut engines: SeatEngines<'_>,
    job: &MatchJob,
    cancel: &AtomicBool,
    observer: Option<SnapshotObserver<'_>>,
) -> Result<MatchResult, MatchError> {
    if job.platform != R::PLATFORM {
        return Err(MatchError::Invalid(format!(
            "job platform {} does not match rules platform {}",
            job.platform,
            R::PLATFORM
        )));
    }
    job.options.validate().map_err(MatchError::Invalid)?;
    let first_info = engines
        .first()
        .platform_info(job.platform)
        .map_err(MatchError::Engine)?
        .clone();
    let second_info = engines
        .second()
        .platform_info(job.platform)
        .map_err(MatchError::Engine)?
        .clone();
    validate_theta(&job.theta_first, first_info.theta_dim)
        .map_err(|error| MatchError::Invalid(error.to_string()))?;
    validate_theta(&job.theta_second, second_info.theta_dim)
        .map_err(|error| MatchError::Invalid(error.to_string()))?;
    let first_options = job
        .options
        .seat_options(&first_info, Seat::First)
        .map_err(MatchError::Invalid)?;
    let second_options = job
        .options
        .seat_options(&second_info, Seat::Second)
        .map_err(MatchError::Invalid)?;
    let first_session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    let second_session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
    engines
        .first()
        .open_session(&SessionOpenParams {
            session: first_session,
            platform: job.platform,
            theta: job.theta_first.clone(),
            options: first_options.clone(),
        })
        .with_context(|| format!("opening first {} session", job.platform))
        .map_err(MatchError::Engine)?;
    if let Err(error) = engines.second().open_session(&SessionOpenParams {
        session: second_session,
        platform: job.platform,
        theta: job.theta_second.clone(),
        options: second_options.clone(),
    }) {
        let _ = engines.first().close_session(first_session);
        return Err(MatchError::Engine(
            error.context(format!("opening second {} session", job.platform)),
        ));
    }
    let played = play_turns::<R>(
        &mut engines,
        job,
        first_session,
        second_session,
        &first_options,
        &second_options,
        cancel,
        observer,
    );
    let first_close = engines.first().close_session(first_session);
    let second_close = engines.second().close_session(second_session);
    match played {
        Ok(result) => {
            first_close.map_err(MatchError::Engine)?;
            second_close.map_err(MatchError::Engine)?;
            Ok(result)
        }
        Err(error) => Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
fn play_turns<R: PlatformRules>(
    engines: &mut SeatEngines<'_>,
    job: &MatchJob,
    first_session: u64,
    second_session: u64,
    first_options: &SeatOptions,
    second_options: &SeatOptions,
    cancel: &AtomicBool,
    observer: Option<SnapshotObserver<'_>>,
) -> Result<MatchResult, MatchError> {
    let mut first = PlayerRuntime::<R>::new(first_session, first_options, job.seed_first);
    let mut second = PlayerRuntime::<R>::new(second_session, second_options, job.seed_second);
    let options: &MatchOptions = &job.options;
    let key = match_key(job.platform, &job.label, job.seed_first, job.seed_second);
    for turn in 0..options.moves {
        if cancel.load(Ordering::Relaxed) {
            return Err(MatchError::Canceled);
        }
        first.stream.fill::<R>(first.lookahead);
        second.stream.fill::<R>(second.lookahead);
        let first_attack = first.take_move(engines.first(), cancel)?;
        if R::DELIVER_IMMEDIATELY {
            second.receive(first_attack);
        }
        emit_snapshot::<R>(observer, key, job, turn + 1, false, &first, &second);
        if cancel.load(Ordering::Relaxed) {
            return Err(MatchError::Canceled);
        }
        let second_attack = second.take_move(engines.second(), cancel)?;
        first.receive(second_attack);
        if !R::DELIVER_IMMEDIATELY {
            second.receive(first_attack);
        }
        let finished = first.stats.dead || second.stats.dead || turn + 1 == options.moves;
        emit_snapshot::<R>(observer, key, job, turn + 1, finished, &first, &second);
        if finished {
            break;
        }
    }
    Ok(MatchResult {
        first: first.stats,
        second: second.stats,
    })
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
    use crate::rules::piece::Piece;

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
    fn snapshot_keeps_hold_and_preview() {
        let options = SeatOptions {
            budget: 100,
            maxdepth: 6,
            sigma: 3.0,
            peak: 0.75,
            halt_percent: 95,
            tt_bits: 14,
        };
        let mut player = PlayerRuntime::<IoRules>::new(1, &options, 7);
        player.stream.fill::<IoRules>(5);
        player.stream.consume(true);
        let snapshot = player.snapshot();
        assert!(snapshot.hold.is_some());
        assert!(snapshot.next.len() >= 4);
        assert_eq!(snapshot.moves, 0);
    }
}
