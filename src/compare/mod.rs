//! The seat baseline resolves the first seat's effective options and applies them to both
//! seats, including maxdepth and transposition table size, unlike the legacy Go tool.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;

use crate::connect::{Server, ServerConfig, MAX_RESERVE};
use crate::engine::probe_engine;
use crate::game::runner::{default_threads, run_batch_engines};
use crate::game::{
    score_result, BatchCallback, BatchUpdate, EngineBinaries, EngineSlot, MatchError, MatchJob,
    MatchOptions, MatchResult, Observer, Seat,
};
use crate::platform::Platform;
use crate::progress::{pieces_per_second, Metric, Reporter, Snapshot};
use crate::protocol::PlatformInfo;
use crate::theta::validate_theta;

const BOARD_INTERVAL: Duration = Duration::from_millis(33);

pub struct CompareConfig {
    pub platform: Platform,
    pub engines: EngineBinaries,
    pub first_theta: Vec<f64>,
    pub second_theta: Vec<f64>,
    pub games: usize,
    pub seeds: Option<Vec<u64>>,
    pub match_options: MatchOptions,
    pub threads: usize,
    pub listen: Option<String>,
    pub reserve: Option<usize>,
    pub reporter: Arc<dyn Reporter>,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub mean: f64,
    pub se: f64,
    pub losses: usize,
    pub ties: usize,
    pub wins: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SeedReport {
    pub seed: u64,
    pub duel: Vec<f64>,
    pub seat: Vec<f64>,
    pub attack: [u64; 2],
    pub pieces: [u64; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompareReport {
    pub seeds: Vec<u64>,
    pub games: usize,
    pub per_seed: Vec<SeedReport>,
    pub duel: Vec<f64>,
    pub seat: Vec<f64>,
    pub attack: [u64; 2],
    pub pieces: [u64; 2],
}

pub fn summarize(scores: &[f64]) -> Result<Summary> {
    if scores.is_empty() {
        bail!("no scores to summarize");
    }
    let total: f64 = scores.iter().sum();
    let mean = total / scores.len() as f64;
    let se = if scores.len() > 1 {
        let variance: f64 = scores
            .iter()
            .map(|value| (value - mean) * (value - mean))
            .sum();
        (variance / (scores.len() - 1) as f64).sqrt() / (scores.len() as f64).sqrt()
    } else {
        0.0
    };
    let mut summary = Summary {
        mean,
        se,
        losses: 0,
        ties: 0,
        wins: 0,
    };
    for &value in scores {
        if value == 0.0 {
            summary.losses += 1;
        } else if value == 0.5 {
            summary.ties += 1;
        } else if value == 1.0 {
            summary.wins += 1;
        }
    }
    Ok(summary)
}

pub fn seat_adjusted_z(duel_mean: f64, seat_mean: f64, duel_se: f64, seat_se: f64) -> Option<f64> {
    let combined = (duel_se * duel_se + seat_se * seat_se).sqrt();
    if combined.is_nan() || combined <= 0.0 {
        return None;
    }
    Some((duel_mean - seat_mean) / combined)
}

fn seat_match_options(options: &MatchOptions, info: &PlatformInfo) -> Result<MatchOptions> {
    let first = options
        .seat_options(info, Seat::First)
        .map_err(anyhow::Error::msg)?;
    Ok(MatchOptions {
        moves: options.moves,
        budget: first.budget,
        maxdepth: first.maxdepth,
        budget_first: None,
        budget_second: None,
        maxdepth_first: None,
        maxdepth_second: None,
        sigma_first: Some(first.sigma),
        sigma_second: Some(first.sigma),
        peak_first: Some(first.peak),
        peak_second: Some(first.peak),
        halt_first: Some(first.halt_percent),
        halt_second: Some(first.halt_percent),
        tt_bits_first: Some(first.tt_bits),
        tt_bits_second: Some(first.tt_bits),
    })
}

fn seed_pairs(seed: u64, games: usize) -> Vec<[u64; 2]> {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    (0..games)
        .map(|_| [rng.random::<u64>(), rng.random::<u64>()])
        .collect()
}

struct ServerGuard(Arc<Server>);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn summary_metrics(summary: &Summary) -> Vec<Metric> {
    vec![
        Metric::new("mean", format!("{:.4}", summary.mean)),
        Metric::new("se", format!("{:.4}", summary.se)),
        Metric::new(
            "record",
            format!(
                "{} win {} tie {} loss",
                summary.wins, summary.ties, summary.losses
            ),
        ),
    ]
}

fn progress_metrics(summary: &Summary, label: &str) -> Vec<Metric> {
    let mut metrics = summary_metrics(summary);
    metrics.push(Metric::new("phase", label));
    metrics
}

fn format_seeds(seeds: &[u64]) -> String {
    let values: Vec<String> = seeds.iter().map(u64::to_string).collect();
    format!("[{}]", values.join(" "))
}

struct PhaseOutcome {
    results: Vec<MatchResult>,
    local_pieces: u64,
    global_pieces: u64,
}

struct PhaseStats {
    collected: Vec<f64>,
    local_pieces: u64,
    global_pieces: u64,
}

#[allow(clippy::too_many_arguments)]
fn run_phase(
    phase: &str,
    label: &str,
    jobs: Vec<MatchJob>,
    server: Option<&Arc<Server>>,
    engines: &EngineBinaries,
    threads: usize,
    reporter: &Arc<dyn Reporter>,
    observer: &Observer,
    cancel: &Arc<AtomicBool>,
) -> Result<PhaseOutcome> {
    if cancel.load(Ordering::Relaxed) {
        bail!("interrupted");
    }
    let total = jobs.len();
    let phase_start = Instant::now();
    let mut base = Snapshot::new("compare");
    base.state = "running".to_string();
    base.phase = phase.to_string();
    base.message = label.to_string();
    base.total = total;
    base.workers = threads;
    base.elapsed_ms = phase_start.elapsed().as_millis() as u64;
    base.metrics = vec![Metric::new("phase", label)];
    if let Some(server) = server {
        server.apply_stats(&mut base, threads);
    }
    reporter.update(base.clone());
    let state = Mutex::new(PhaseStats {
        collected: Vec::with_capacity(total),
        local_pieces: 0,
        global_pieces: 0,
    });
    let on_update = |update: BatchUpdate| {
        let score = score_result(&update.result);
        let elapsed = phase_start.elapsed();
        let elapsed_ms = elapsed.as_millis() as u64;
        let (summary, local_pieces, global_pieces) = {
            let mut state = state.lock().expect("compare progress poisoned");
            state.collected.push(score);
            let pieces = update.result.first.moves + update.result.second.moves;
            state.global_pieces += pieces;
            if update.local {
                state.local_pieces += pieces;
            }
            (
                summarize(&state.collected).ok(),
                state.local_pieces,
                state.global_pieces,
            )
        };
        let mut snapshot = base.clone();
        snapshot.done = update.completed;
        snapshot.running = update.running;
        snapshot.elapsed_ms = elapsed_ms;
        snapshot.pps = pieces_per_second(local_pieces, elapsed_ms);
        snapshot.global_pps = pieces_per_second(global_pieces, elapsed_ms);
        if update.completed > 0 && update.total > update.completed {
            let per_match = elapsed.as_nanos() / update.completed as u128;
            let remaining = (update.total - update.completed) as u128;
            snapshot.eta_ms = (per_match * remaining / 1_000_000) as u64;
        }
        if let Some(summary) = summary {
            snapshot.metrics = progress_metrics(&summary, label);
        }
        if let Some(server) = server {
            server.apply_stats(&mut snapshot, threads);
        }
        reporter.update(snapshot);
    };
    let callback: &BatchCallback<'_> = &on_update;
    let batch = match server {
        Some(server) => {
            server.run_batch(jobs, Some(observer.clone()), Some(callback), cancel.clone())
        }
        None => run_batch_engines(
            engines,
            &jobs,
            threads,
            cancel.clone(),
            Some(observer.clone()),
            Some(callback),
        ),
    };
    let results = match batch {
        Ok(results) => results,
        Err(MatchError::Canceled) => bail!("interrupted"),
        Err(error) => return Err(error.into()),
    };
    let (summary, local_pieces, global_pieces) = {
        let state = state.lock().expect("compare progress poisoned");
        (
            summarize(&state.collected)?,
            state.local_pieces,
            state.global_pieces,
        )
    };
    let elapsed_ms = phase_start.elapsed().as_millis() as u64;
    let mut snapshot = base;
    snapshot.done = total;
    snapshot.pps = pieces_per_second(local_pieces, elapsed_ms);
    snapshot.global_pps = pieces_per_second(global_pieces, elapsed_ms);
    snapshot.elapsed_ms = elapsed_ms;
    snapshot.metrics = progress_metrics(&summary, label);
    if let Some(server) = server {
        server.apply_stats(&mut snapshot, threads);
    }
    reporter.update(snapshot);
    Ok(PhaseOutcome {
        results,
        local_pieces,
        global_pieces,
    })
}

fn build_seed_report(
    seed: u64,
    duel_results: &[MatchResult],
    seat_results: &[MatchResult],
) -> Result<SeedReport> {
    if duel_results.len() != seat_results.len() {
        bail!("duel and seat phases returned different game counts");
    }
    let games = duel_results.len();
    let mut report = SeedReport {
        seed,
        duel: Vec::with_capacity(games),
        seat: Vec::with_capacity(games),
        attack: [0; 2],
        pieces: [0; 2],
    };
    for game in 0..games {
        let duel = &duel_results[game];
        report.duel.push(score_result(duel));
        report.seat.push(score_result(&seat_results[game]));
        report.attack[0] += duel.first.raw_attack;
        report.attack[1] += duel.second.raw_attack;
        report.pieces[0] += duel.first.moves;
        report.pieces[1] += duel.second.moves;
    }
    Ok(report)
}

fn assemble_report(seeds: Vec<u64>, games: usize, per_seed: Vec<SeedReport>) -> CompareReport {
    let mut report = CompareReport {
        seeds,
        games,
        per_seed: Vec::with_capacity(per_seed.len()),
        duel: Vec::new(),
        seat: Vec::new(),
        attack: [0; 2],
        pieces: [0; 2],
    };
    for seed_report in per_seed {
        report.duel.extend_from_slice(&seed_report.duel);
        report.seat.extend_from_slice(&seed_report.seat);
        report.attack[0] += seed_report.attack[0];
        report.attack[1] += seed_report.attack[1];
        report.pieces[0] += seed_report.pieces[0];
        report.pieces[1] += seed_report.pieces[1];
        report.per_seed.push(seed_report);
    }
    report
}

pub fn run(config: CompareConfig) -> Result<CompareReport> {
    if config.games == 0 {
        bail!("games must be positive");
    }
    if config.cancel.load(Ordering::Relaxed) {
        bail!("interrupted");
    }
    let start = Instant::now();
    let local_threads = if config.threads == 0 {
        default_threads()
    } else {
        config.threads
    };
    let listen_reserve = if config.listen.is_some() {
        let reserve = config.reserve.unwrap_or(local_threads);
        if reserve == 0 || reserve > MAX_RESERVE {
            bail!("reserve must be between 1 and {MAX_RESERVE}");
        }
        Some(reserve)
    } else {
        None
    };
    let handshake = probe_engine(&config.engines.first)?;
    let first_info = handshake
        .platform(config.platform)
        .map_err(anyhow::Error::msg)?;
    let second_handshake = match &config.engines.second {
        Some(binary) => Some(probe_engine(binary)?),
        None => None,
    };
    let second_info = match &second_handshake {
        Some(handshake) => handshake
            .platform(config.platform)
            .map_err(anyhow::Error::msg)?,
        None => first_info,
    };
    validate_theta(&config.first_theta, first_info.theta_dim)?;
    validate_theta(&config.second_theta, second_info.theta_dim)?;
    config
        .match_options
        .validate()
        .map_err(anyhow::Error::msg)?;
    let seat_options = seat_match_options(&config.match_options, first_info)?;
    let duel_options = config.match_options.clone();
    let duel_engine_second = if config.engines.second.is_some() {
        EngineSlot::Secondary
    } else {
        EngineSlot::Primary
    };
    let seeds = match &config.seeds {
        Some(seeds) if !seeds.is_empty() => seeds.clone(),
        _ => vec![rand::random::<u64>()],
    };
    let observer =
        crate::progress::featured_board_observer(config.reporter.clone(), BOARD_INTERVAL);
    if config.cancel.load(Ordering::Relaxed) {
        bail!("interrupted");
    }
    let mut server: Option<Arc<Server>> = None;
    let _server_guard = if let Some(address) = &config.listen {
        let reserve = listen_reserve.expect("reserve validated for listen");
        let started = Server::listen(ServerConfig {
            address: address.clone(),
            platform: config.platform,
            engines: config.engines.clone(),
            local_workers: local_threads,
            reserve,
            reporter: config.reporter.clone(),
        })?;
        config.reporter.log(&format!(
            "connect: listening on {} with {} local workers reserving {} matches (engine {})",
            started.addr(),
            local_threads,
            reserve,
            started.fingerprint()
        ));
        server = Some(started.clone());
        Some(ServerGuard(started))
    } else {
        None
    };
    let mut per_seed_reports = Vec::with_capacity(seeds.len());
    let mut total_local_pieces = 0u64;
    let mut total_global_pieces = 0u64;
    for &seed in &seeds {
        if config.cancel.load(Ordering::Relaxed) {
            bail!("interrupted");
        }
        let pairs = seed_pairs(seed, config.games);
        let duel_label = format!("first vs second seed {seed}");
        let duel_jobs = pairs
            .iter()
            .map(|&[seed_first, seed_second]| MatchJob {
                platform: config.platform,
                theta_first: config.first_theta.clone(),
                theta_second: config.second_theta.clone(),
                seed_first,
                seed_second,
                options: duel_options.clone(),
                label: format!("duel seed {seed}"),
                engine_first: EngineSlot::Primary,
                engine_second: duel_engine_second,
            })
            .collect();
        let duel = run_phase(
            "duel",
            &duel_label,
            duel_jobs,
            server.as_ref(),
            &config.engines,
            local_threads,
            &config.reporter,
            &observer,
            &config.cancel,
        )?;
        total_local_pieces += duel.local_pieces;
        total_global_pieces += duel.global_pieces;
        if config.cancel.load(Ordering::Relaxed) {
            bail!("interrupted");
        }
        let seat_label = format!("seat self-match seed {seed}");
        let seat_jobs = pairs
            .iter()
            .map(|&[seed_first, seed_second]| MatchJob {
                platform: config.platform,
                theta_first: config.first_theta.clone(),
                theta_second: config.first_theta.clone(),
                seed_first,
                seed_second,
                options: seat_options.clone(),
                label: format!("seat seed {seed}"),
                engine_first: EngineSlot::Primary,
                engine_second: EngineSlot::Primary,
            })
            .collect();
        let seat = run_phase(
            "seat",
            &seat_label,
            seat_jobs,
            server.as_ref(),
            &config.engines,
            local_threads,
            &config.reporter,
            &observer,
            &config.cancel,
        )?;
        total_local_pieces += seat.local_pieces;
        total_global_pieces += seat.global_pieces;
        per_seed_reports.push(build_seed_report(seed, &duel.results, &seat.results)?);
    }
    let report = assemble_report(seeds, config.games, per_seed_reports);
    let duel_summary = summarize(&report.duel)?;
    let seat_summary = summarize(&report.seat)?;
    config.reporter.log(&format!(
        "platform={} seeds={} games={} total={}",
        config.platform,
        format_seeds(&report.seeds),
        report.games,
        report.games * report.seeds.len()
    ));
    for seed_report in &report.per_seed {
        let duel = summarize(&seed_report.duel)?;
        let seat = summarize(&seed_report.seat)?;
        match seat_adjusted_z(duel.mean, seat.mean, duel.se, seat.se) {
            Some(adjusted) => config.reporter.log(&format!(
                "seed {}: {:.4} (+- {:.4}) [{} loss, {} tie, {} win] seat {:.4} (+- {:.4}) z={:+.2} seat-adjusted z={:+.2}",
                seed_report.seed,
                duel.mean,
                duel.se,
                duel.losses,
                duel.ties,
                duel.wins,
                seat.mean,
                seat.se,
                (duel.mean - 0.5) / duel.se,
                adjusted
            )),
            None => config.reporter.log(&format!(
                "seed {}: {:.4} (+- {:.4}) [{} loss, {} tie, {} win] seat {:.4} (+- {:.4})",
                seed_report.seed,
                duel.mean,
                duel.se,
                duel.losses,
                duel.ties,
                duel.wins,
                seat.mean,
                seat.se
            )),
        }
    }
    if report.seeds.len() > 1 {
        config.reporter.log(&format!(
            "pooled: {:.4} (+- {:.4}) [{} loss, {} tie, {} win] seat {:.4} (+- {:.4})",
            duel_summary.mean,
            duel_summary.se,
            duel_summary.losses,
            duel_summary.ties,
            duel_summary.wins,
            seat_summary.mean,
            seat_summary.se
        ));
    }
    let app_first = if report.pieces[0] > 0 {
        report.attack[0] as f64 / report.pieces[0] as f64
    } else {
        0.0
    };
    let app_second = if report.pieces[1] > 0 {
        report.attack[1] as f64 / report.pieces[1] as f64
    } else {
        0.0
    };
    config.reporter.log(&format!(
        "attack per piece (no multiplier): {:.4} vs {:.4} [{}/{} vs {}/{}]",
        app_first,
        app_second,
        report.attack[0],
        report.pieces[0],
        report.attack[1],
        report.pieces[1]
    ));
    let mut metrics = vec![
        Metric::new("duel mean", format!("{:.4}", duel_summary.mean)),
        Metric::new("duel se", format!("{:.4}", duel_summary.se)),
        Metric::new("seat mean", format!("{:.4}", seat_summary.mean)),
        Metric::new(
            "attack per piece",
            format!("{:.4} vs {:.4}", app_first, app_second),
        ),
    ];
    let mut message = format!(
        "first vs second: {:.4} (+- {:.4})",
        duel_summary.mean, duel_summary.se
    );
    if duel_summary.se > 0.0 {
        let z = (duel_summary.mean - 0.5) / duel_summary.se;
        let adjusted = seat_adjusted_z(
            duel_summary.mean,
            seat_summary.mean,
            duel_summary.se,
            seat_summary.se,
        );
        let verdict = if z >= 2.0 {
            "first is better"
        } else if z <= -2.0 {
            "second is better"
        } else {
            "no significant difference"
        };
        match adjusted {
            Some(adjusted) => config.reporter.log(&format!(
                "verdict: {} (z={:+.2}, seat-adjusted z={:+.2})",
                verdict, z, adjusted
            )),
            None => config
                .reporter
                .log(&format!("verdict: {} (z={:+.2})", verdict, z)),
        }
        message = format!("{} (z={:+.2})", verdict, z);
        metrics.push(Metric::new("verdict", verdict));
        metrics.push(Metric::new("z", format!("{:+.2}", z)));
        if let Some(adjusted) = adjusted {
            metrics.push(Metric::new("seat-adjusted z", format!("{:+.2}", adjusted)));
            if report.seeds.len() > 1 && report.games >= 128 {
                let mut met = true;
                let mut signs = Vec::with_capacity(report.per_seed.len());
                for seed_report in &report.per_seed {
                    let seed_duel = summarize(&seed_report.duel)?;
                    let seed_seat = summarize(&seed_report.seat)?;
                    let seed_adjusted =
                        seat_adjusted_z(seed_duel.mean, seed_seat.mean, seed_duel.se, seed_seat.se);
                    if !seed_adjusted.is_some_and(|value| value >= 3.0) {
                        met = false;
                    }
                    signs.push(format!("{:+.2}", seed_adjusted.unwrap_or(0.0)));
                }
                let state = if met { "met" } else { "missed" };
                config.reporter.log(&format!(
                    "bar: {} seeds >= 128 games, seat-adjusted z >= 3 on every seed [{}] {}",
                    report.seeds.len(),
                    signs.join(", "),
                    state
                ));
                metrics.push(Metric::new("bar", state));
            }
        }
    }
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let mut final_snapshot = Snapshot::new("compare");
    final_snapshot.state = "done".to_string();
    final_snapshot.phase = "finished".to_string();
    final_snapshot.message = message;
    final_snapshot.done = config.games;
    final_snapshot.total = config.games;
    final_snapshot.workers = local_threads;
    final_snapshot.pps = pieces_per_second(total_local_pieces, elapsed_ms);
    final_snapshot.global_pps = pieces_per_second(total_global_pieces, elapsed_ms);
    final_snapshot.elapsed_ms = elapsed_ms;
    final_snapshot.metrics = metrics;
    if let Some(server) = &server {
        server.apply_stats(&mut final_snapshot, local_threads);
    }
    config.reporter.update(final_snapshot);
    Ok(report)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::PlayerResult;
    use crate::progress::DiscardReporter;
    use crate::protocol::SearchDefaults;
    use std::path::PathBuf;

    fn info() -> PlatformInfo {
        PlatformInfo {
            name: Platform::Toj,
            theta_dim: 4,
            default_theta: vec![1.0, 2.0, 3.0, 4.0],
            board_width: 10,
            board_height: 24,
            visible_height: 20,
            topout_height: Some(20),
            lookahead_cap: None,
            search_defaults: SearchDefaults {
                budget: 100,
                maxdepth: 6,
                sigma: 3.0,
                peak: 0.75,
                halt_percent: 95,
                tt_bits: 14,
            },
        }
    }

    fn player(attack: u64, raw_attack: u64, clear: u64, moves: u64, dead: bool) -> PlayerResult {
        PlayerResult {
            attack,
            raw_attack,
            clear,
            moves,
            dead,
        }
    }

    fn match_result(first: PlayerResult, second: PlayerResult) -> MatchResult {
        MatchResult { first, second }
    }

    #[derive(Default)]
    struct RecordingReporter {
        logs: Mutex<Vec<String>>,
        snapshots: Mutex<Vec<Snapshot>>,
    }

    impl Reporter for RecordingReporter {
        fn update(&self, snapshot: Snapshot) {
            self.snapshots.lock().unwrap().push(snapshot);
        }

        fn log(&self, line: &str) {
            self.logs.lock().unwrap().push(line.to_string());
        }
    }

    fn available_engine() -> Option<PathBuf> {
        if let Ok(value) = std::env::var("HAIPA_ENGINE") {
            if !value.is_empty() {
                let path = PathBuf::from(value);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        let default = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../haipa/build/haipa_engine");
        default.is_file().then_some(default)
    }

    fn base_config(
        engine: PathBuf,
        first_theta: Vec<f64>,
        second_theta: Vec<f64>,
    ) -> CompareConfig {
        CompareConfig {
            platform: Platform::Toj,
            engines: EngineBinaries::single(engine),
            first_theta,
            second_theta,
            games: 3,
            seeds: Some(vec![5]),
            match_options: MatchOptions {
                moves: 12,
                budget: 1,
                maxdepth: 1,
                ..MatchOptions::default()
            },
            threads: 1,
            listen: None,
            reserve: None,
            reporter: Arc::new(DiscardReporter),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn summarize_rejects_empty() {
        assert!(summarize(&[]).is_err());
    }

    #[test]
    fn summarize_computes_mean_se_and_record() {
        let summary = summarize(&[1.0, 0.0, 0.5]).unwrap();
        assert_eq!(summary.losses, 1);
        assert_eq!(summary.ties, 1);
        assert_eq!(summary.wins, 1);
        assert!((summary.mean - 0.5).abs() < 1e-12);
        let expected_se = (0.5f64 / 2.0).sqrt() / 3f64.sqrt();
        assert!((summary.se - expected_se).abs() < 1e-12);
        let single = summarize(&[1.0]).unwrap();
        assert_eq!(single.mean, 1.0);
        assert_eq!(single.se, 0.0);
        assert_eq!((single.losses, single.ties, single.wins), (0, 0, 1));
        let ties = summarize(&[0.5, 0.5]).unwrap();
        assert_eq!(ties.mean, 0.5);
        assert_eq!(ties.se, 0.0);
        assert_eq!((ties.losses, ties.ties, ties.wins), (0, 2, 0));
        let losses = summarize(&[0.0, 0.0]).unwrap();
        assert_eq!((losses.losses, losses.ties, losses.wins), (2, 0, 0));
        let nonbinary = summarize(&[0.25, 0.75]).unwrap();
        assert!((nonbinary.mean - 0.5).abs() < 1e-12);
        assert_eq!(
            (nonbinary.losses, nonbinary.ties, nonbinary.wins),
            (0, 0, 0)
        );
    }

    #[test]
    fn seat_adjusted_z_combines_standard_errors() {
        let z = seat_adjusted_z(0.3750, 0.3906, 0.0610, 0.0615).unwrap();
        let combined = (0.0610f64 * 0.0610 + 0.0615 * 0.0615).sqrt();
        let want = (0.3750 - 0.3906) / combined;
        assert!((z - want).abs() < 1e-12);
        assert!(z.abs() < 0.2);
        assert!(z.abs() < ((0.3750f64 - 0.3906) / 0.0610).abs());
        assert_eq!(seat_adjusted_z(0.52, 0.48, 0.0, 0.0), None);
        assert_eq!(seat_adjusted_z(0.52, 0.48, f64::NAN, 0.0), None);
    }

    #[test]
    fn seat_baseline_uses_first_seat_options_on_both_seats() {
        let options = MatchOptions {
            moves: 50,
            budget: 100,
            maxdepth: 6,
            budget_first: Some(200),
            budget_second: Some(300),
            maxdepth_first: Some(8),
            maxdepth_second: Some(4),
            sigma_first: Some(4.5),
            sigma_second: Some(3.8),
            peak_first: Some(0.9),
            peak_second: Some(0.6),
            halt_first: Some(80),
            halt_second: Some(70),
            tt_bits_first: Some(16),
            tt_bits_second: Some(12),
        };
        let baseline = seat_match_options(&options, &info()).unwrap();
        assert_eq!(baseline.moves, 50);
        assert_eq!(baseline.budget, 200);
        assert_eq!(baseline.maxdepth, 8);
        assert_eq!(baseline.budget_first, None);
        assert_eq!(baseline.budget_second, None);
        assert_eq!(baseline.maxdepth_first, None);
        assert_eq!(baseline.maxdepth_second, None);
        assert_eq!(baseline.sigma_first, Some(4.5));
        assert_eq!(baseline.sigma_second, Some(4.5));
        assert_eq!(baseline.peak_first, Some(0.9));
        assert_eq!(baseline.peak_second, Some(0.9));
        assert_eq!(baseline.halt_first, Some(80));
        assert_eq!(baseline.halt_second, Some(80));
        assert_eq!(baseline.tt_bits_first, Some(16));
        assert_eq!(baseline.tt_bits_second, Some(16));
        let first = baseline.seat_options(&info(), Seat::First).unwrap();
        let second = baseline.seat_options(&info(), Seat::Second).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.tt_bits, 16);
        assert_eq!(first.maxdepth, 8);
    }

    #[test]
    fn seat_baseline_defaults_match_resolved_first_seat() {
        let options = MatchOptions::default();
        let expected = options.seat_options(&info(), Seat::First).unwrap();
        let baseline = seat_match_options(&options, &info())
            .unwrap()
            .seat_options(&info(), Seat::Second)
            .unwrap();
        assert_eq!(baseline, expected);
    }

    #[test]
    fn seed_pairs_are_deterministic_and_seed_sensitive() {
        let first = seed_pairs(5, 4);
        assert_eq!(first.len(), 4);
        assert_eq!(first, seed_pairs(5, 4));
        assert_ne!(first, seed_pairs(6, 4));
        assert_eq!(seed_pairs(5, 2), first[..2].to_vec());
    }

    #[test]
    fn seed_report_scores_duel_and_seat_and_sums_duel_attack() {
        let duel = vec![
            match_result(player(4, 10, 2, 4, false), player(0, 6, 0, 5, false)),
            match_result(player(4, 4, 2, 2, false), player(4, 4, 2, 2, false)),
            match_result(player(0, 0, 0, 1, false), player(4, 9, 2, 3, false)),
        ];
        let seat = vec![
            match_result(player(4, 10, 2, 4, false), player(0, 6, 0, 5, false)),
            match_result(player(0, 0, 0, 1, false), player(4, 9, 2, 3, false)),
            match_result(player(4, 4, 2, 2, false), player(4, 4, 2, 2, false)),
        ];
        let report = build_seed_report(7, &duel, &seat).unwrap();
        assert_eq!(report.seed, 7);
        assert_eq!(report.duel, vec![1.0, 0.5, 0.0]);
        assert_eq!(report.seat, vec![1.0, 0.0, 0.5]);
        assert_eq!(report.attack, [14, 19]);
        assert_eq!(report.pieces, [7, 10]);
        assert!(build_seed_report(7, &duel, &seat[..2]).is_err());
    }

    #[test]
    fn identical_phases_give_zero_seat_adjusted_z() {
        let results = vec![
            match_result(player(4, 10, 2, 4, false), player(0, 6, 0, 5, false)),
            match_result(player(0, 0, 0, 1, false), player(4, 9, 2, 3, false)),
            match_result(player(4, 4, 2, 2, false), player(4, 4, 2, 2, false)),
        ];
        let report = build_seed_report(5, &results, &results).unwrap();
        assert_eq!(report.duel, report.seat);
        let duel = summarize(&report.duel).unwrap();
        let seat = summarize(&report.seat).unwrap();
        let adjusted = seat_adjusted_z(duel.mean, seat.mean, duel.se, seat.se).unwrap();
        assert!(adjusted.abs() < 1e-12);
    }

    #[test]
    fn assemble_report_pools_per_seed_games() {
        let seed5 = SeedReport {
            seed: 5,
            duel: vec![1.0, 0.5],
            seat: vec![0.5, 0.5],
            attack: [10, 6],
            pieces: [8, 4],
        };
        let seed6 = SeedReport {
            seed: 6,
            duel: vec![0.0, 1.0],
            seat: vec![0.0, 0.5],
            attack: [3, 9],
            pieces: [5, 6],
        };
        let report = assemble_report(vec![5, 6], 2, vec![seed5, seed6]);
        assert_eq!(report.seeds, vec![5, 6]);
        assert_eq!(report.games, 2);
        assert_eq!(report.per_seed.len(), 2);
        assert_eq!(report.duel, vec![1.0, 0.5, 0.0, 1.0]);
        assert_eq!(report.seat, vec![0.5, 0.5, 0.0, 0.5]);
        assert_eq!(report.attack, [13, 15]);
        assert_eq!(report.pieces, [13, 10]);
    }

    #[test]
    fn progress_metrics_include_summary_and_phase() {
        let summary = summarize(&[1.0, 0.0, 0.5]).unwrap();
        let metrics = progress_metrics(&summary, "duel");
        let labels: Vec<&str> = metrics.iter().map(|metric| metric.label.as_str()).collect();
        assert_eq!(labels, ["mean", "se", "record", "phase"]);
        assert_eq!(metrics[0].value, "0.5000");
        assert_eq!(metrics[2].value, "1 win 1 tie 1 loss");
        assert_eq!(metrics[3].value, "duel");
        assert_eq!(format_seeds(&[5, 6]), "[5 6]");
        assert_eq!(format_seeds(&[5]), "[5]");
    }

    #[test]
    fn run_rejects_zero_games_before_spawning_engine() {
        let mut config = base_config(PathBuf::from("/nonexistent/haipa_engine"), vec![], vec![]);
        config.games = 0;
        let error = run(config).unwrap_err();
        assert_eq!(error.to_string(), "games must be positive");
    }

    #[test]
    fn run_rejects_invalid_reserve_with_listen_before_spawning_engine() {
        let mut config = base_config(PathBuf::from("/nonexistent/haipa_engine"), vec![], vec![]);
        config.listen = Some("127.0.0.1:0".to_string());
        config.reserve = Some(0);
        let error = run(config).unwrap_err();
        assert_eq!(error.to_string(), "reserve must be between 1 and 4096");
    }

    #[test]
    fn run_rejects_canceled_before_spawning_engine() {
        let mut config = base_config(PathBuf::from("/nonexistent/haipa_engine"), vec![], vec![]);
        config.cancel = Arc::new(AtomicBool::new(true));
        let error = run(config).unwrap_err();
        assert_eq!(error.to_string(), "interrupted");
    }

    #[test]
    fn engine_compare_properties() {
        let Some(engine) = available_engine() else {
            eprintln!("skipping engine compare test: set HAIPA_ENGINE or build ../haipa/build/haipa_engine");
            return;
        };
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let first_theta = vec![0.1; dim];
        let second_theta = vec![0.0; dim];
        let recording = Arc::new(RecordingReporter::default());
        let reporter: Arc<dyn Reporter> = recording.clone();
        let make = |seeds: Vec<u64>, first: Vec<f64>, second: Vec<f64>| {
            let mut config = base_config(engine.clone(), first, second);
            config.seeds = Some(seeds);
            config.reporter = reporter.clone();
            config
        };
        let first = run(make(vec![5], first_theta.clone(), second_theta.clone())).unwrap();
        let again = run(make(vec![5], first_theta.clone(), second_theta.clone())).unwrap();
        assert_eq!(first, again);
        let other = run(make(vec![6], first_theta.clone(), second_theta.clone())).unwrap();
        assert!(first.duel != other.duel || first.seat != other.seat);
        let identical = run(make(vec![5], first_theta.clone(), first_theta.clone())).unwrap();
        assert_eq!(identical.duel, identical.seat);
        let multi = run(make(vec![5, 6], first_theta.clone(), second_theta.clone())).unwrap();
        assert_eq!(multi.seeds, vec![5, 6]);
        assert_eq!(multi.per_seed.len(), 2);
        assert_eq!(multi.per_seed[0].duel, first.duel);
        assert_eq!(multi.per_seed[1].duel, other.duel);
        assert_eq!(multi.duel.len(), 6);
        let mut pooled_duel = first.duel.clone();
        pooled_duel.extend_from_slice(&other.duel);
        assert_eq!(multi.duel, pooled_duel);
        let mut pooled_seat = first.seat.clone();
        pooled_seat.extend_from_slice(&other.seat);
        assert_eq!(multi.seat, pooled_seat);
        let summary = summarize(&first.duel).unwrap();
        assert_eq!(summary.losses + summary.ties + summary.wins, 3);
        assert!(summary.mean >= 0.0 && summary.mean <= 1.0 && summary.se >= 0.0);
        let logs = recording.logs.lock().unwrap();
        assert!(
            logs.iter()
                .any(|line| line == "platform=toj seeds=[5 6] games=3 total=6"),
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|line| line.starts_with("seed 5: ")),
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|line| line.starts_with("seed 6: ")),
            "{logs:?}"
        );
        assert!(
            logs.iter().any(|line| line.starts_with("pooled: ")),
            "{logs:?}"
        );
        assert!(
            logs.iter()
                .any(|line| line.starts_with("attack per piece (no multiplier): ")),
            "{logs:?}"
        );
        let snapshots = recording.snapshots.lock().unwrap();
        assert!(snapshots.iter().any(|snapshot| snapshot.mode == "compare"
            && snapshot.state == "running"
            && snapshot.phase == "duel"
            && snapshot.message.contains("seed 5")
            && snapshot.done > 0));
        assert!(snapshots.iter().any(|snapshot| snapshot.mode == "compare"
            && snapshot.state == "running"
            && snapshot.phase == "seat"
            && snapshot.message.contains("seed 5")
            && snapshot.done > 0));
        assert!(snapshots.iter().any(|snapshot| snapshot.done > 0
            && snapshot.metrics.iter().any(|metric| metric.label == "mean")
            && snapshot.metrics.iter().any(|metric| metric.label == "se")
            && snapshot
                .metrics
                .iter()
                .any(|metric| metric.label == "record")
            && snapshot
                .metrics
                .iter()
                .any(|metric| metric.label == "phase")));
        let last = snapshots.last().unwrap();
        assert_eq!(last.mode, "compare");
        assert_eq!(last.state, "done");
        assert_eq!(last.phase, "finished");
        assert_eq!(last.done, 3);
        assert_eq!(last.total, 3);
        assert_eq!(last.workers, 1);
        assert!(!last.message.is_empty());
        for label in ["duel mean", "duel se", "seat mean", "attack per piece"] {
            assert!(
                last.metrics.iter().any(|metric| metric.label == label),
                "{label}"
            );
        }
        assert!(!logs.iter().any(|line| line.starts_with("bar: ")));
    }

    #[test]
    fn engine_compare_per_player_engines_and_budgets_match_listen() {
        let Some(engine) = available_engine() else {
            eprintln!("skipping engine compare per-player test: set HAIPA_ENGINE or build ../haipa/build/haipa_engine");
            return;
        };
        let directory = tempfile::tempdir().unwrap();
        let first_engine = directory.path().join("engine_a");
        let second_engine = directory.path().join("engine_b");
        std::fs::copy(&engine, &first_engine).unwrap();
        std::fs::copy(&engine, &second_engine).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&first_engine, std::fs::Permissions::from_mode(0o755))
                .unwrap();
            std::fs::set_permissions(&second_engine, std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let theta = vec![0.1; dim];
        let options = MatchOptions {
            moves: 8,
            budget: 100,
            budget_first: Some(2),
            budget_second: Some(3),
            maxdepth: 1,
            ..MatchOptions::default()
        };
        let configure = |listen: Option<String>| {
            let mut config = base_config(engine.clone(), theta.clone(), theta.clone());
            config.engines = EngineBinaries::pair(first_engine.clone(), second_engine.clone());
            config.games = 1;
            config.seeds = Some(vec![5]);
            config.match_options = options.clone();
            config.listen = listen;
            config
        };
        let local = run(configure(None)).unwrap();
        let served = run(configure(Some("127.0.0.1:0".to_string()))).unwrap();
        assert_eq!(local.duel, served.duel);
        assert_eq!(local.seat, served.seat);
    }

    #[test]
    fn engine_compare_listen_matches_local() {
        let Some(engine) = available_engine() else {
            eprintln!("skipping engine compare listen test: set HAIPA_ENGINE or build ../haipa/build/haipa_engine");
            return;
        };
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let first_theta = vec![0.1; dim];
        let second_theta = vec![0.0; dim];
        let options = MatchOptions {
            moves: 8,
            budget: 1,
            maxdepth: 1,
            ..MatchOptions::default()
        };
        let configure = |listen: Option<String>| {
            let mut config = base_config(engine.clone(), first_theta.clone(), second_theta.clone());
            config.games = 2;
            config.match_options = options.clone();
            config.listen = listen;
            config
        };
        let local = run(configure(None)).unwrap();
        let served = run(configure(Some("127.0.0.1:0".to_string()))).unwrap();
        assert_eq!(local.duel, served.duel);
        assert_eq!(local.seat, served.seat);
    }
}
