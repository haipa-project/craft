mod formula;
mod logic;
mod state;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rand::{RngCore, SeedableRng};
use rand_chacha::ChaCha8Rng;

use crate::cmaes::{DefaultPopulationSize, Optimizer, Solution, Variant};
use crate::connect::{Server, ServerConfig, MAX_RESERVE};
use crate::engine::probe_engine;
use crate::game::runner::{default_threads, run_batch};
use crate::game::{
    BatchCallback, BatchUpdate, EngineBinaries, MatchError, MatchJob, MatchOptions, MatchResult,
};
use crate::platform::Platform;
use crate::progress::{pieces_per_second, reporter_log_sink, Metric, Reporter, Snapshot, Table};
use crate::theta::{validate_theta, write_theta};

use formula::ScoreFormula;
use logic::{
    build_jobs, decode, default_scales, evaluations, format_g, history_match_total,
    make_seed_pairs, next_matches_per_anchor, null_ceiling, outcome_of, promote_anchors,
    record_outcome, reliability, seed_bytes, split_half, table, win_rate_z, Anchor, JobTarget,
    Outcome, Row,
};
use state::{
    read_state, state_exists, validate_state, write_state, CheckpointContext, ExpectedState,
    Pending, RunState, TunerState,
};

pub const DEFAULT_SCORE_FORMULA: &str = formula::DEFAULT_SCORE_FORMULA;
pub const DEFAULT_ANCHORS: usize = 5;
pub const DEFAULT_MATCHES_PER_ANCHOR: usize = 2;
pub const DEFAULT_PROMOTE_CAP: usize = 1;
pub const DEFAULT_MAX_MATCHES_PER_ANCHOR: usize = 4;
pub const DEFAULT_POSITION_START: f64 = 0.3;
pub const ADAPTIVE_MAX_FACTOR: usize = 4;
pub const STATE_VERSION: u32 = 1;
pub const METHOD_CMAES: &str = "cmaes";

const TRAINING_SEED: u64 = 0x9E3779B97F4A7C15;
const BOARD_INTERVAL: Duration = Duration::from_millis(33);

pub fn validate_score_formula(source: &str) -> std::result::Result<(), String> {
    ScoreFormula::parse(source)
        .map(|_| ())
        .map_err(|error| format!("{error:#}"))
}

pub struct TunerConfig {
    pub platform: Platform,
    pub variant: Variant,
    pub population: usize,
    pub engine_binary: PathBuf,
    pub threads: usize,
    pub state_path: PathBuf,
    pub anchor_output: Option<PathBuf>,
    pub match_options: MatchOptions,
    pub matches_per_anchor: usize,
    pub adaptive: bool,
    pub max_matches_per_anchor: usize,
    pub anchors: usize,
    pub promote_cap: usize,
    pub position_start: f64,
    pub seed: u64,
    pub center: Option<Vec<f64>>,
    pub anchor: Option<Vec<f64>>,
    pub score_formula: String,
    pub generations: Option<usize>,
    pub listen: Option<String>,
    pub reserve: Option<usize>,
    pub reporter: Arc<dyn Reporter>,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TunerOutcome {
    pub anchor: Vec<f64>,
    pub evaluations: usize,
    pub generations: usize,
    pub stopped_by_cancel: bool,
}

struct PendingProgress {
    rows: Vec<Row>,
    outcomes: Vec<Outcome>,
    done_matches: usize,
    save_error: Option<anyhow::Error>,
}

struct Counters {
    running: AtomicUsize,
    local_pieces: AtomicU64,
    global_pieces: AtomicU64,
    completed: AtomicUsize,
    evaluations: AtomicUsize,
}

struct ServerGuard(Arc<Server>);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn make_training_rng(seed: u64) -> ChaCha8Rng {
    ChaCha8Rng::from_seed(seed_bytes(seed ^ TRAINING_SEED))
}

pub fn run(config: TunerConfig) -> Result<TunerOutcome> {
    let generations = config.generations;
    let thread_count = if config.threads == 0 {
        default_threads()
    } else {
        config.threads
    };
    let anchor_limit = if config.anchors == 0 {
        DEFAULT_ANCHORS
    } else {
        config.anchors
    };
    let matches_per_anchor = if config.matches_per_anchor == 0 {
        DEFAULT_MATCHES_PER_ANCHOR
    } else {
        config.matches_per_anchor
    };
    let adaptive = config.adaptive;
    let max_matches_per_anchor = if adaptive {
        if matches_per_anchor < 2 {
            bail!("adaptive re-evaluation requires matches-per-anchor at least 2");
        }
        let max = if config.max_matches_per_anchor == 0 {
            matches_per_anchor
                .checked_mul(ADAPTIVE_MAX_FACTOR)
                .context("max matches per anchor overflowed")?
        } else {
            config.max_matches_per_anchor
        };
        if max < matches_per_anchor {
            bail!("max-matches-per-anchor must be at least matches-per-anchor");
        }
        max
    } else {
        if config.max_matches_per_anchor != 0 {
            bail!("max-matches-per-anchor requires adaptive re-evaluation");
        }
        0
    };
    let promote_cap = config.promote_cap;
    let sigma0 = if config.position_start == 0.0 {
        DEFAULT_POSITION_START
    } else {
        config.position_start
    };
    if !sigma0.is_finite() || sigma0 <= 0.0 {
        bail!("position start must be positive");
    }
    config
        .match_options
        .validate()
        .map_err(anyhow::Error::msg)?;
    let formula = ScoreFormula::parse(&config.score_formula)
        .with_context(|| format!("invalid score formula {:?}", config.score_formula))?;
    let listen_reserve = if config.listen.is_some() {
        let reserve = config.reserve.unwrap_or(thread_count);
        if reserve == 0 || reserve > MAX_RESERVE {
            bail!("reserve must be between 1 and {MAX_RESERVE}");
        }
        Some(reserve)
    } else {
        None
    };
    let handshake = probe_engine(&config.engine_binary)?;
    let info = handshake
        .platform(config.platform)
        .map_err(anyhow::Error::msg)?;
    let dim = info.theta_dim;
    let reference = info.default_theta.clone();
    let center = match &config.center {
        Some(values) => {
            validate_theta(values, dim).context("invalid center theta")?;
            values.clone()
        }
        None => reference.clone(),
    };
    let mut anchor_theta = match &config.anchor {
        Some(values) => {
            validate_theta(values, dim).context("invalid anchor theta")?;
            values.clone()
        }
        None => reference.clone(),
    };
    let mut scales = default_scales(&center, &reference);
    let population = if config.population == 0 {
        DefaultPopulationSize(dim)
    } else {
        if config.population < 2 {
            bail!("population must be at least 2");
        }
        config.population
    };
    let observer =
        crate::progress::featured_board_observer(config.reporter.clone(), BOARD_INTERVAL);
    let mut server: Option<Arc<Server>> = None;
    let _server_guard = if let Some(address) = &config.listen {
        let reserve = listen_reserve.expect("reserve validated for listen");
        let started = Server::listen(ServerConfig {
            address: address.clone(),
            platform: config.platform,
            engines: EngineBinaries::single(config.engine_binary.clone()),
            local_workers: thread_count,
            reserve,
            reporter: config.reporter.clone(),
        })?;
        config.reporter.log(&format!(
            "connect: listening on {} with {} local workers reserving {} matches (engine {})",
            started.addr(),
            thread_count,
            reserve,
            started.fingerprint()
        ));
        server = Some(started.clone());
        Some(ServerGuard(started))
    } else {
        None
    };
    let mut training_rng = make_training_rng(config.seed);
    let mut offset = vec![0.0; dim];
    let mut anchors = vec![Anchor {
        theta: anchor_theta.clone(),
        score: -1.0,
        app: 0.0,
    }];
    let mut generation = 0usize;
    let mut history: Vec<usize> = Vec::new();
    let mut next_generation_mpa = matches_per_anchor;
    let mut completed_generations = 0usize;
    let mut evaluations_so_far = 0usize;
    let mut pending: Option<Pending> = None;
    let mut pending_recorded = 0usize;
    let mut resumed = false;
    let mut optimizer;
    if state_exists(&config.state_path)? {
        let state = read_state(&config.state_path)?;
        let expected = ExpectedState {
            platform: config.platform,
            variant: config.variant,
            population,
            anchors: anchor_limit,
            matches_per_anchor,
            adaptive,
            max_matches_per_anchor,
            promote_cap,
            position_start: sigma0,
            center: &center,
            match_options: &config.match_options,
            score_formula: &config.score_formula,
            dim,
            generations,
        };
        pending_recorded = validate_state(&state, &expected)?;
        optimizer = Optimizer::restore_state(state.run.optimizer.clone())
            .context("state optimizer is invalid")?;
        training_rng = state.training_rng.clone();
        scales = state.scales.clone();
        anchor_theta = state.anchor.clone();
        offset = state.run.offset.clone();
        generation = state.run.generation;
        completed_generations = generation;
        evaluations_so_far = state.evaluations;
        history = state.run.matches_per_anchor_history.clone();
        next_generation_mpa = state.run.next_matches_per_anchor;
        pending = state.run.pending.clone();
        if let Some(resumed_pending) = &pending {
            anchors = resumed_pending.anchors.clone();
        } else if generation > 0 {
            anchors = state.run.anchors.clone();
        } else {
            anchors = vec![Anchor {
                theta: anchor_theta.clone(),
                score: -1.0,
                app: 0.0,
            }];
        }
        resumed = true;
    } else {
        let optimizer_seed = seed_bytes(training_rng.next_u64());
        optimizer =
            Optimizer::new_with_variant(dim, sigma0, population, optimizer_seed, config.variant)?;
    }
    let mut result_anchor = anchors[0].theta.clone();
    let generations_label = match generations {
        None => "unlimited".to_string(),
        Some(limit) => limit.to_string(),
    };
    config.reporter.log(&format!(
        "platform={} parameters={} method=cmaes variant={} population={} anchors={} threads={} generations={} matches_per_anchor={} adaptive={} max_matches_per_anchor={} score_formula={} state={}",
        config.platform,
        dim,
        config.variant,
        population,
        anchor_limit,
        thread_count,
        generations_label,
        matches_per_anchor,
        adaptive,
        max_matches_per_anchor,
        formula.source(),
        config.state_path.display()
    ));
    config
        .reporter
        .log(&format!("cmaes sigma={}", format_g(sigma0, 6)));
    if resumed {
        config.reporter.log(&format!(
            "resumed generation={} evaluations={} optimizer_generation={}",
            generation,
            evaluations_so_far,
            optimizer.generation()
        ));
    }
    if let Some(active_pending) = &pending {
        config.reporter.log(&format!(
            "resuming unfinished generation={} with {} recorded matches",
            active_pending.generation, pending_recorded
        ));
    }
    let start = Instant::now();
    let total_matches = if adaptive {
        0
    } else {
        match generations {
            Some(limit) => evaluations(
                limit,
                population,
                anchor_limit,
                matches_per_anchor,
                promote_cap,
            ),
            None => 0,
        }
    };
    let counters = Counters {
        running: AtomicUsize::new(0),
        local_pieces: AtomicU64::new(0),
        global_pieces: AtomicU64::new(0),
        completed: AtomicUsize::new(evaluations_so_far),
        evaluations: AtomicUsize::new(evaluations_so_far),
    };
    let platform_name = config.platform.as_str();
    let mut last_table: Option<Table> = None;
    let mut last_anchors: Option<Table> = None;
    let mut stopped_by_cancel = false;
    loop {
        let should_run = pending.is_some() || generations.is_none_or(|limit| generation < limit);
        if !should_run {
            break;
        }
        if config.cancel.load(Ordering::Relaxed) {
            stopped_by_cancel = true;
            break;
        }
        let (points, seeds, initial_outcomes, effective_mpa) =
            if let Some(resumed_pending) = pending.take() {
                generation = resumed_pending.generation;
                anchors = resumed_pending.anchors;
                (
                    resumed_pending.points,
                    resumed_pending.seeds,
                    resumed_pending.outcomes,
                    resumed_pending.matches_per_anchor,
                )
            } else {
                generation += 1;
                let mut points = Vec::with_capacity(population);
                for _ in 0..population {
                    points.push(optimizer.ask());
                }
                let seeds = make_seed_pairs(&mut training_rng, anchors.len() * next_generation_mpa);
                (points, seeds, Vec::new(), next_generation_mpa)
            };
        let gen_now = generation;
        let generation_anchor_count = anchors.len();
        let matches_per_candidate = generation_anchor_count * effective_mpa;
        let anchor_matches = population * effective_mpa;
        let mut candidate_thetas = Vec::with_capacity(population);
        for point in &points {
            let mut absolute = vec![0.0; dim];
            for index in 0..dim {
                absolute[index] = offset[index] + point[index];
            }
            candidate_thetas.push(decode(&absolute, &center, &scales)?);
        }
        let anchor_thetas: Vec<Vec<f64>> =
            anchors.iter().map(|anchor| anchor.theta.clone()).collect();
        let (jobs, targets) = build_jobs(
            config.platform,
            &config.match_options,
            gen_now,
            effective_mpa,
            &candidate_thetas,
            &anchor_thetas,
            &seeds,
        );
        let outcomes = if initial_outcomes.is_empty() {
            vec![Outcome::default(); jobs.len()]
        } else {
            initial_outcomes
        };
        let mut rows = vec![Row::default(); population + generation_anchor_count];
        let mut missing = Vec::new();
        let mut done_matches = 0usize;
        for (index, outcome) in outcomes.iter().enumerate() {
            if outcome.done {
                record_outcome(&mut rows, targets[index], *outcome);
                done_matches += 1;
            } else {
                missing.push(index);
            }
        }
        let base_evaluations = history_match_total(&history, population, anchor_limit, promote_cap)
            .context("tuner evaluations overflowed")?;
        let missing_targets: Vec<(usize, JobTarget)> = missing
            .iter()
            .map(|&index| (index, targets[index]))
            .collect();
        let run_jobs: Vec<MatchJob> = missing.iter().map(|&index| jobs[index].clone()).collect();
        let checkpoint = CheckpointContext {
            state_path: config.state_path.clone(),
            platform: config.platform,
            population,
            anchors: anchor_limit,
            matches_per_anchor,
            adaptive,
            max_matches_per_anchor,
            generation_matches_per_anchor: effective_mpa,
            promote_cap,
            position_start: sigma0,
            match_options: config.match_options.clone(),
            score_formula: config.score_formula.clone(),
            center: center.clone(),
            anchor: anchor_theta.clone(),
            scales: scales.clone(),
            optimizer: optimizer.save_state(),
            training_rng: training_rng.clone(),
            offset: offset.clone(),
            pool: anchors.clone(),
            generation: gen_now,
            base_evaluations,
            points: points.clone(),
            seeds: seeds.clone(),
            history: history.clone(),
        };
        let progress_state = Mutex::new(PendingProgress {
            rows,
            outcomes,
            done_matches,
            save_error: None,
        });
        let sigma_value = optimizer.sigma();
        let axis_ratio_value = optimizer.axis_ratio();
        let pending_jobs = run_jobs.len();
        let batch: Result<Vec<MatchResult>, MatchError> = if run_jobs.is_empty() {
            Ok(Vec::new())
        } else {
            counters.running.store(pending_jobs, Ordering::Relaxed);
            let on_update = |update: BatchUpdate| {
                if update.index >= missing_targets.len() {
                    return;
                }
                let (original, target) = missing_targets[update.index];
                let tables = {
                    let mut progress = progress_state.lock().expect("tuner progress poisoned");
                    let outcome = outcome_of(&update.result);
                    progress.outcomes[original] = outcome;
                    record_outcome(&mut progress.rows, target, outcome);
                    progress.done_matches += 1;
                    let candidate_table = table(
                        &progress.rows[..population],
                        "c",
                        matches_per_candidate,
                        &formula,
                    );
                    let anchor_table =
                        table(&progress.rows[population..], "a", anchor_matches, &formula);
                    let tables = match (candidate_table, anchor_table) {
                        (Ok(candidate_table), Ok(anchor_table)) => {
                            Some((candidate_table, anchor_table))
                        }
                        (Err(error), _) | (_, Err(error)) => {
                            if progress.save_error.is_none() {
                                progress.save_error = Some(error);
                            }
                            None
                        }
                    };
                    if progress.save_error.is_none() {
                        if let Err(error) =
                            checkpoint.save(&progress.outcomes, progress.done_matches)
                        {
                            progress.save_error = Some(error);
                        }
                    }
                    tables
                };
                let pieces = update.result.first.moves + update.result.second.moves;
                counters.global_pieces.fetch_add(pieces, Ordering::Relaxed);
                if update.local {
                    counters.local_pieces.fetch_add(pieces, Ordering::Relaxed);
                }
                counters.completed.fetch_add(1, Ordering::Relaxed);
                let remaining = loop {
                    let previous = counters.running.load(Ordering::Relaxed);
                    let next = previous.saturating_sub(1);
                    if counters
                        .running
                        .compare_exchange_weak(previous, next, Ordering::Relaxed, Ordering::Relaxed)
                        .is_ok()
                    {
                        break next;
                    }
                };
                let elapsed = start.elapsed();
                let elapsed_ms = elapsed.as_millis() as u64;
                let done = counters.completed.load(Ordering::Relaxed);
                let mut snapshot = Snapshot::new("tune");
                snapshot.state = "running".to_string();
                snapshot.phase = "generation".to_string();
                snapshot.generation = gen_now;
                snapshot.generations = generations.unwrap_or(0);
                snapshot.done = done;
                snapshot.total = total_matches;
                snapshot.running = remaining;
                snapshot.workers = thread_count;
                snapshot.elapsed_ms = elapsed_ms;
                snapshot.pps =
                    pieces_per_second(counters.local_pieces.load(Ordering::Relaxed), elapsed_ms);
                snapshot.global_pps =
                    pieces_per_second(counters.global_pieces.load(Ordering::Relaxed), elapsed_ms);
                snapshot.metrics = vec![
                    Metric::new("platform", platform_name),
                    Metric::new("sigma", format_g(sigma_value, 6)),
                    Metric::new("axis ratio", format_g(axis_ratio_value, 6)),
                    Metric::new(
                        "evaluations",
                        counters.evaluations.load(Ordering::Relaxed).to_string(),
                    ),
                ];
                if let Some((candidate_table, anchor_table)) = tables {
                    snapshot.table = Some(candidate_table);
                    snapshot.anchors = Some(anchor_table);
                }
                if done > 0 && done < total_matches {
                    snapshot.eta_ms =
                        (elapsed_ms as u128 * (total_matches - done) as u128 / done as u128) as u64;
                }
                if let Some(server) = &server {
                    server.apply_stats(&mut snapshot, thread_count);
                }
                config.reporter.update(snapshot);
            };
            let callback: &BatchCallback<'_> = &on_update;
            let log = reporter_log_sink(&config.reporter);
            match &server {
                Some(server) => server.run_batch(
                    run_jobs,
                    Some(observer.clone()),
                    Some(callback),
                    config.cancel.clone(),
                ),
                None => run_batch(
                    &config.engine_binary,
                    &run_jobs,
                    thread_count,
                    config.cancel.clone(),
                    Some(observer.clone()),
                    Some(callback),
                    Some(log),
                ),
            }
        };
        counters.running.store(0, Ordering::Relaxed);
        match batch {
            Ok(results) => {
                if results.len() != pending_jobs {
                    bail!("match batch returned an unexpected result count");
                }
            }
            Err(MatchError::Canceled) => {
                let save_error = progress_state
                    .lock()
                    .expect("tuner progress poisoned")
                    .save_error
                    .take();
                if let Some(error) = save_error {
                    return Err(error);
                }
                stopped_by_cancel = true;
                break;
            }
            Err(error) => return Err(error.into()),
        }
        let (rows, outcomes, save_error) = {
            let mut progress = progress_state.lock().expect("tuner progress poisoned");
            (
                std::mem::take(&mut progress.rows),
                std::mem::take(&mut progress.outcomes),
                progress.save_error.take(),
            )
        };
        if let Some(error) = save_error {
            return Err(error);
        }
        for outcome in &outcomes {
            if !outcome.done {
                bail!("generation has unfinished matches");
            }
        }
        let mut win_rates = vec![0.0; rows.len()];
        let mut apps = vec![0.0; rows.len()];
        let mut scores = vec![-1.0; rows.len()];
        for (index, row) in rows.iter().enumerate() {
            if row.matches == 0 {
                continue;
            }
            win_rates[index] = row.metrics().winrate;
            apps[index] = row.app();
            scores[index] = row
                .score(&formula)
                .with_context(|| format!("cannot evaluate score formula for entry {index}"))?;
        }
        let solutions: Vec<Solution> = (0..population)
            .map(|candidate| Solution {
                params: points[candidate].clone(),
                value: -scores[candidate],
            })
            .collect();
        optimizer
            .tell(&solutions)
            .context("cannot update the optimizer")?;
        history.push(effective_mpa);
        let evaluations_now = history_match_total(&history, population, anchor_limit, promote_cap)
            .context("tuner evaluations overflowed")?;
        counters.completed.store(evaluations_now, Ordering::Relaxed);
        counters
            .evaluations
            .store(evaluations_now, Ordering::Relaxed);
        anchors = promote_anchors(
            &anchors,
            &scores[population..],
            &apps[population..],
            &scores[..population],
            &apps[..population],
            &candidate_thetas,
            promote_cap,
            anchor_limit,
        );
        if let Some(path) = &config.anchor_output {
            if !anchors.is_empty() {
                write_theta(path, &anchors[0].theta)?;
            }
        }
        result_anchor = anchors[0].theta.clone();
        let mut top = 0usize;
        for candidate in 1..population {
            if scores[candidate] > scores[top] {
                top = candidate;
            }
        }
        let top_metrics = rows[top].metrics();
        let finished_sigma = optimizer.sigma();
        let finished_axis_ratio = optimizer.axis_ratio();
        let seconds = start.elapsed().as_secs_f64();
        let ceiling = null_ceiling(gen_now.saturating_mul(population), matches_per_candidate);
        let top_z = win_rate_z(win_rates[top], matches_per_candidate);
        let (rank_rho, split, has_split) = split_half(&rows, &formula)?;
        let (rank_label, split_label) = if has_split {
            (format!("{rank_rho:.3}"), format!("{split:.3}"))
        } else {
            ("na".to_string(), "na".to_string())
        };
        let anchor_label = reliability(&rows[population..], &formula)?;
        let (_, candidate_split, candidate_has_split) = split_half(&rows[..population], &formula)?;
        let candidate_label = if candidate_has_split {
            format!("{candidate_split:.3}")
        } else {
            "na".to_string()
        };
        let next_mpa = if adaptive {
            let reliability = candidate_has_split.then_some(candidate_split);
            next_matches_per_anchor(effective_mpa, max_matches_per_anchor, reliability)
        } else {
            effective_mpa
        };
        next_generation_mpa = next_mpa;
        let final_state = TunerState {
            version: STATE_VERSION,
            method: METHOD_CMAES.to_string(),
            platform: config.platform,
            population,
            anchors: anchor_limit,
            matches_per_anchor,
            adaptive,
            max_matches_per_anchor,
            promote_cap,
            position_start: sigma0,
            match_options: config.match_options.clone(),
            score_formula: config.score_formula.clone(),
            center: center.clone(),
            anchor: anchor_theta.clone(),
            scales: scales.clone(),
            evaluations: evaluations_now,
            training_rng: training_rng.clone(),
            run: RunState {
                optimizer: optimizer.save_state(),
                offset: offset.clone(),
                anchors: anchors.clone(),
                generation: gen_now,
                next_matches_per_anchor: next_mpa,
                matches_per_anchor_history: history.clone(),
                pending: None,
            },
        };
        write_state(&config.state_path, &final_state)?;
        config.reporter.log(&format!(
            "generation={} anchors={} top_winrate={:.6} top_app={:.6} top_apl={:.6} top_bpp={:.6} top_b2b_break={:.6} top_score={} sigma={} axis_ratio={} evaluations={} mpa={} next_mpa={} seconds={:.3} null_ceiling={:.6} top_z={:.3} rank_rho={} split_half={} anchor_half={} candidate_half={}",
            gen_now,
            generation_anchor_count,
            win_rates[top],
            apps[top],
            top_metrics.apl,
            top_metrics.bpp,
            top_metrics.b2b_break,
            format_g(scores[top], 6),
            format_g(finished_sigma, 6),
            format_g(finished_axis_ratio, 6),
            evaluations_now,
            effective_mpa,
            next_mpa,
            seconds,
            ceiling,
            top_z,
            rank_label,
            split_label,
            anchor_label,
            candidate_label
        ));
        let metrics = vec![
            Metric::new("anchors", generation_anchor_count.to_string()),
            Metric::new("top win rate", format!("{:.6}", win_rates[top])),
            Metric::new("top app", format!("{:.6}", apps[top])),
            Metric::new("top apl", format!("{:.6}", top_metrics.apl)),
            Metric::new("top bpp", format!("{:.6}", top_metrics.bpp)),
            Metric::new("top b2b break", format!("{:.6}", top_metrics.b2b_break)),
            Metric::new("top score", format_g(scores[top], 6)),
            Metric::new("null ceiling", format!("{:.6}", ceiling)),
            Metric::new("rank rho", rank_label),
            Metric::new("split half", split_label),
            Metric::new("anchor half", anchor_label),
            Metric::new("candidate half", candidate_label),
            Metric::new("sigma", format_g(finished_sigma, 6)),
            Metric::new("axis ratio", format_g(finished_axis_ratio, 6)),
            Metric::new("evaluations", evaluations_now.to_string()),
            Metric::new("mpa", effective_mpa.to_string()),
            Metric::new("seconds", format!("{:.3}", seconds)),
        ];
        let candidate_table = table(&rows[..population], "c", matches_per_candidate, &formula)?;
        let anchor_table = table(&rows[population..], "a", anchor_matches, &formula)?;
        let elapsed_ms = start.elapsed().as_millis() as u64;
        let mut snapshot = Snapshot::new("tune");
        snapshot.state = "running".to_string();
        snapshot.phase = "generation".to_string();
        snapshot.generation = gen_now;
        snapshot.generations = generations.unwrap_or(0);
        snapshot.done = evaluations_now;
        snapshot.total = total_matches;
        snapshot.running = 0;
        snapshot.workers = thread_count;
        snapshot.elapsed_ms = elapsed_ms;
        snapshot.pps = pieces_per_second(counters.local_pieces.load(Ordering::Relaxed), elapsed_ms);
        snapshot.global_pps =
            pieces_per_second(counters.global_pieces.load(Ordering::Relaxed), elapsed_ms);
        snapshot.metrics = metrics;
        last_table = Some(candidate_table.clone());
        last_anchors = Some(anchor_table.clone());
        snapshot.table = Some(candidate_table);
        snapshot.anchors = Some(anchor_table);
        if evaluations_now > 0 && evaluations_now < total_matches {
            snapshot.eta_ms = (elapsed_ms as u128 * (total_matches - evaluations_now) as u128
                / evaluations_now as u128) as u64;
        }
        if let Some(server) = &server {
            server.apply_stats(&mut snapshot, thread_count);
        }
        completed_generations = gen_now;
        config.reporter.update(snapshot);
    }
    let stop = if stopped_by_cancel {
        "interrupted"
    } else if generations.is_some() {
        "generation_budget"
    } else {
        "interrupted"
    };
    let anchor_output_label = config
        .anchor_output
        .as_ref()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let message = format!("stop={stop} anchor={anchor_output_label} doubles={dim}");
    config.reporter.log(&message);
    let final_evaluations = counters.completed.load(Ordering::Relaxed);
    let elapsed_ms = start.elapsed().as_millis() as u64;
    let mut snapshot = Snapshot::new("tune");
    snapshot.state = "done".to_string();
    snapshot.phase = "finished".to_string();
    snapshot.message = message;
    snapshot.generation = completed_generations;
    snapshot.generations = generations.unwrap_or(0);
    snapshot.pps = pieces_per_second(counters.local_pieces.load(Ordering::Relaxed), elapsed_ms);
    snapshot.global_pps =
        pieces_per_second(counters.global_pieces.load(Ordering::Relaxed), elapsed_ms);
    snapshot.elapsed_ms = elapsed_ms;
    snapshot.metrics = vec![
        Metric::new("anchor output", anchor_output_label),
        Metric::new("state", config.state_path.display().to_string()),
        Metric::new("evaluations", final_evaluations.to_string()),
    ];
    snapshot.table = last_table;
    snapshot.anchors = last_anchors;
    if let Some(server) = &server {
        server.apply_stats(&mut snapshot, thread_count);
    }
    config.reporter.update(snapshot);
    Ok(TunerOutcome {
        anchor: result_anchor,
        evaluations: final_evaluations,
        generations: completed_generations,
        stopped_by_cancel,
    })
}
