//! The seat baseline resolves the first seat's effective options and applies them to both
//! seats.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use rand::{Rng, SeedableRng};
use rand_chacha::ChaCha8Rng;
use serde::Serialize;

use crate::connect::{Server, ServerConfig, MAX_RESERVE};
use crate::engine::probe_engine;
use crate::game::runner::{default_threads, run_batch_engines};
use crate::game::{
    score_result, BatchCallback, BatchUpdate, EngineBinaries, EngineSlot, MatchError, MatchJob,
    MatchOptions, MatchResult, Observer, Seat, SideComposition,
};
use crate::platform::Platform;
use crate::progress::{pieces_per_second, reporter_log_sink, Metric, Reporter, Snapshot};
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
    pub b2b: [u64; 2],
    pub b2b_break: [u64; 2],
    pub pieces: [u64; 2],
    pub composition: Option<[SideComposition; 2]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompareReport {
    pub platform: Platform,
    pub options: MatchOptions,
    pub engines: EngineBinaries,
    pub first_theta: Vec<f64>,
    pub second_theta: Vec<f64>,
    pub threads: usize,
    pub seeds: Vec<u64>,
    pub games: usize,
    pub per_seed: Vec<SeedReport>,
    pub duel: Vec<f64>,
    pub seat: Vec<f64>,
    pub attack: [u64; 2],
    pub b2b: [u64; 2],
    pub b2b_break: [u64; 2],
    pub pieces: [u64; 2],
    pub composition: Option<[SideComposition; 2]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReportMeta {
    pub platform: Platform,
    pub options: MatchOptions,
    pub engines: EngineBinaries,
    pub first_theta: Vec<f64>,
    pub second_theta: Vec<f64>,
    pub threads: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SideCounts {
    pub raw_attack: u64,
    pub b2b_clears: u64,
    pub b2b_breaks: u64,
    pub pieces: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SideRatios {
    pub app: f64,
    pub bpp: f64,
    pub b2b_break: f64,
}

impl SideCounts {
    pub fn ratios(&self) -> SideRatios {
        if self.pieces == 0 {
            return SideRatios {
                app: 0.0,
                bpp: 0.0,
                b2b_break: 0.0,
            };
        }
        let pieces = self.pieces as f64;
        SideRatios {
            app: self.raw_attack as f64 / pieces,
            bpp: self.b2b_clears as f64 / pieces,
            b2b_break: self.b2b_breaks as f64 / pieces,
        }
    }
}

impl SeedReport {
    pub fn counts(&self, side: usize) -> SideCounts {
        SideCounts {
            raw_attack: self.attack[side],
            b2b_clears: self.b2b[side],
            b2b_breaks: self.b2b_break[side],
            pieces: self.pieces[side],
        }
    }
}

impl CompareReport {
    pub fn counts(&self, side: usize) -> SideCounts {
        SideCounts {
            raw_attack: self.attack[side],
            b2b_clears: self.b2b[side],
            b2b_breaks: self.b2b_break[side],
            pieces: self.pieces[side],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Classification {
    Met,
    Missed,
    NotEvaluable,
}

impl Classification {
    pub fn token(self) -> &'static str {
        match self {
            Self::Met => "met",
            Self::Missed => "missed",
            Self::NotEvaluable => "not evaluable",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FloorEvaluation {
    pub met: bool,
    pub classification: Classification,
    pub seeds_ok: bool,
    pub games_ok: bool,
    pub pooled_score_ok: bool,
    pub min_seed_seat_adjusted_z: Option<f64>,
    pub reasons: Vec<&'static str>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AdoptionBarEvaluation {
    pub met: bool,
    pub seeds_ok: bool,
    pub games_ok: bool,
    pub pooled_guards_ok: bool,
    pub per_seed_seat_adjusted_z: Vec<Option<f64>>,
}

fn defined_z(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite())
}

fn minimum_defined(values: &[Option<f64>]) -> Option<f64> {
    let mut minimum: Option<f64> = None;
    for value in values {
        let value = defined_z(*value)?;
        minimum = Some(minimum.map_or(value, |current| current.min(value)));
    }
    minimum
}

fn duel_z(summary: &Summary) -> Option<f64> {
    if summary.se == 0.0 {
        return None;
    }
    defined_z(Some((summary.mean - 0.5) / summary.se))
}

pub fn evaluate_floor(
    seed_count: usize,
    games: usize,
    pooled_duel_mean: f64,
    per_seed_seat_adjusted_z: &[Option<f64>],
) -> FloorEvaluation {
    let seeds_ok = seed_count >= 2;
    let games_ok = games >= 128;
    let pooled_score_ok = pooled_duel_mean >= 0.5;
    let min_z = minimum_defined(per_seed_seat_adjusted_z);
    let z_ok = min_z.is_some_and(|value| value >= -2.0);
    let met = seeds_ok && games_ok && pooled_score_ok && z_ok;
    let any_undefined = per_seed_seat_adjusted_z
        .iter()
        .any(|value| defined_z(*value).is_none());
    let classification = if !seeds_ok || !games_ok || any_undefined {
        Classification::NotEvaluable
    } else if met {
        Classification::Met
    } else {
        Classification::Missed
    };
    let mut reasons = Vec::new();
    if !seeds_ok {
        reasons.push("seeds");
    }
    if !games_ok {
        reasons.push("games");
    }
    if !pooled_score_ok {
        reasons.push("pooled_score");
    }
    if !z_ok {
        reasons.push("per_seed_seat_adjusted_z");
    }
    FloorEvaluation {
        met,
        classification,
        seeds_ok,
        games_ok,
        pooled_score_ok,
        min_seed_seat_adjusted_z: min_z,
        reasons,
    }
}

pub fn evaluate_adoption_bar(
    seed_count: usize,
    games: usize,
    pooled_duel_se: f64,
    pooled_seat_adjusted_z: Option<f64>,
    per_seed_seat_adjusted_z: &[Option<f64>],
) -> AdoptionBarEvaluation {
    let seeds_ok = seed_count > 1;
    let games_ok = games >= 128;
    let pooled_guards_ok = pooled_duel_se > 0.0 && defined_z(pooled_seat_adjusted_z).is_some();
    let z: Vec<Option<f64>> = per_seed_seat_adjusted_z
        .iter()
        .map(|value| defined_z(*value))
        .collect();
    let seeds_met = z
        .iter()
        .all(|value| value.is_some_and(|value| value >= 3.0));
    AdoptionBarEvaluation {
        met: seeds_ok && games_ok && pooled_guards_ok && seeds_met,
        seeds_ok,
        games_ok,
        pooled_guards_ok,
        per_seed_seat_adjusted_z: z,
    }
}

pub fn metrics_pooled_line(report: &CompareReport) -> String {
    let first = report.counts(0);
    let second = report.counts(1);
    let first_ratios = first.ratios();
    let second_ratios = second.ratios();
    format!(
        "metrics pooled: first app={:.4} bpp={:.4} b2b_break={:.4} [raw_attack={} b2b_clears={} b2b_breaks={} pieces={}] | second app={:.4} bpp={:.4} b2b_break={:.4} [raw_attack={} b2b_clears={} b2b_breaks={} pieces={}]",
        first_ratios.app,
        first_ratios.bpp,
        first_ratios.b2b_break,
        first.raw_attack,
        first.b2b_clears,
        first.b2b_breaks,
        first.pieces,
        second_ratios.app,
        second_ratios.bpp,
        second_ratios.b2b_break,
        second.raw_attack,
        second.b2b_clears,
        second.b2b_breaks,
        second.pieces
    )
}

pub fn non_inferiority_line(evaluation: &FloorEvaluation, pooled_score: f64) -> String {
    let detail = match evaluation.min_seed_seat_adjusted_z {
        Some(z) => format!("pooled_score={pooled_score:.4}; min_seed_seat_adjusted_z={z:+.2}"),
        None => format!("pooled_score={pooled_score:.4}; per_seed_seat_adjusted_z undefined"),
    };
    format!(
        "non-inferiority: {} ({detail})",
        evaluation.classification.token()
    )
}

#[derive(Serialize)]
struct JsonReport {
    platform: Platform,
    games: usize,
    seeds: Vec<u64>,
    options: JsonOptions,
    engines: JsonEngines,
    thetas: JsonThetas,
    per_seed: Vec<JsonSeed>,
    pooled: JsonPooled,
    adoption_bar: JsonAdoptionBar,
    non_inferiority: JsonNonInferiority,
}

#[derive(Serialize)]
struct JsonOptions {
    moves: u64,
    budget: u64,
    budget_first: Option<u64>,
    budget_second: Option<u64>,
    threads: usize,
}

#[derive(Serialize)]
struct JsonEngines {
    first: String,
    second: String,
}

#[derive(Serialize)]
struct JsonThetas {
    first: Vec<f64>,
    second: Vec<f64>,
}

#[derive(Serialize)]
struct JsonCounts {
    raw_attack: u64,
    b2b_clears: u64,
    b2b_breaks: u64,
    pieces: u64,
}

#[derive(Serialize)]
struct JsonRatios {
    app: f64,
    bpp: f64,
    b2b_break: f64,
}

#[derive(Serialize)]
struct JsonSide {
    counts: JsonCounts,
    ratios: JsonRatios,
    #[serde(skip_serializing_if = "Option::is_none")]
    composition: Option<SideComposition>,
}

#[derive(Serialize)]
struct JsonSummary {
    mean: f64,
    se: f64,
    wins: usize,
    ties: usize,
    losses: usize,
}

#[derive(Serialize)]
struct JsonDuelSummary {
    #[serde(flatten)]
    summary: JsonSummary,
    z: Option<f64>,
}

#[derive(Serialize)]
struct JsonSeed {
    seed: u64,
    duel: JsonDuelSummary,
    seat: JsonSummary,
    seat_adjusted_z: Option<f64>,
    first: JsonSide,
    second: JsonSide,
}

#[derive(Serialize)]
struct JsonPooled {
    duel: JsonDuelSummary,
    seat: JsonSummary,
    seat_adjusted_z: Option<f64>,
    min_seed_seat_adjusted_z: Option<f64>,
    first: JsonSide,
    second: JsonSide,
}

#[derive(Serialize)]
struct JsonAdoptionBar {
    met: bool,
    seeds_ok: bool,
    games_ok: bool,
    pooled_guards_ok: bool,
    per_seed_seat_adjusted_z: Vec<Option<f64>>,
}

#[derive(Serialize)]
struct JsonNonInferiority {
    met: bool,
    classification: &'static str,
    seeds_ok: bool,
    games_ok: bool,
    pooled_score_ok: bool,
    min_seed_seat_adjusted_z: Option<f64>,
    reasons: Vec<&'static str>,
}

fn ensure_finite(value: f64, field: &str) -> Result<()> {
    if value.is_finite() {
        Ok(())
    } else {
        bail!("non-finite value for {field}")
    }
}

fn json_summary(summary: &Summary, field: &str) -> Result<JsonSummary> {
    ensure_finite(summary.mean, field)?;
    ensure_finite(summary.se, field)?;
    Ok(JsonSummary {
        mean: summary.mean,
        se: summary.se,
        wins: summary.wins,
        ties: summary.ties,
        losses: summary.losses,
    })
}

fn json_duel_summary(summary: &Summary, field: &str) -> Result<JsonDuelSummary> {
    Ok(JsonDuelSummary {
        summary: json_summary(summary, field)?,
        z: duel_z(summary),
    })
}

fn json_side(counts: SideCounts, composition: Option<&SideComposition>) -> JsonSide {
    let ratios = counts.ratios();
    JsonSide {
        counts: JsonCounts {
            raw_attack: counts.raw_attack,
            b2b_clears: counts.b2b_clears,
            b2b_breaks: counts.b2b_breaks,
            pieces: counts.pieces,
        },
        ratios: JsonRatios {
            app: ratios.app,
            bpp: ratios.bpp,
            b2b_break: ratios.b2b_break,
        },
        composition: composition.cloned(),
    }
}

fn json_path(path: &Path, field: &str) -> Result<String> {
    match path.to_str() {
        Some(value) => Ok(value.to_owned()),
        None => bail!("{field} engine path is not valid UTF-8"),
    }
}

fn per_seed_seat_adjusted_z(report: &CompareReport) -> Result<Vec<Option<f64>>> {
    report
        .per_seed
        .iter()
        .map(|seed_report| {
            let duel = summarize(&seed_report.duel)?;
            let seat = summarize(&seed_report.seat)?;
            Ok(defined_z(seat_adjusted_z(
                duel.mean, seat.mean, duel.se, seat.se,
            )))
        })
        .collect()
}

pub fn report_json(report: &CompareReport) -> Result<String> {
    for (side, theta) in [
        ("first", &report.first_theta),
        ("second", &report.second_theta),
    ] {
        if theta.iter().any(|value| !value.is_finite()) {
            bail!("non-finite value for thetas.{side}");
        }
    }
    let pooled_duel = summarize(&report.duel)?;
    let pooled_seat = summarize(&report.seat)?;
    let mut per_seed = Vec::with_capacity(report.per_seed.len());
    let mut per_seed_z = Vec::with_capacity(report.per_seed.len());
    for seed_report in &report.per_seed {
        let duel = summarize(&seed_report.duel)?;
        let seat = summarize(&seed_report.seat)?;
        let adjusted = defined_z(seat_adjusted_z(duel.mean, seat.mean, duel.se, seat.se));
        per_seed_z.push(adjusted);
        per_seed.push(JsonSeed {
            seed: seed_report.seed,
            duel: json_duel_summary(&duel, "per_seed.duel")?,
            seat: json_summary(&seat, "per_seed.seat")?,
            seat_adjusted_z: adjusted,
            first: json_side(
                seed_report.counts(0),
                seed_report
                    .composition
                    .as_ref()
                    .map(|composition| &composition[0]),
            ),
            second: json_side(
                seed_report.counts(1),
                seed_report
                    .composition
                    .as_ref()
                    .map(|composition| &composition[1]),
            ),
        });
    }
    let pooled_adjusted = defined_z(seat_adjusted_z(
        pooled_duel.mean,
        pooled_seat.mean,
        pooled_duel.se,
        pooled_seat.se,
    ));
    let floor = evaluate_floor(
        report.seeds.len(),
        report.games,
        pooled_duel.mean,
        &per_seed_z,
    );
    let adoption_bar = evaluate_adoption_bar(
        report.seeds.len(),
        report.games,
        pooled_duel.se,
        pooled_adjusted,
        &per_seed_z,
    );
    let dto = JsonReport {
        platform: report.platform,
        games: report.games,
        seeds: report.seeds.clone(),
        options: JsonOptions {
            moves: report.options.moves,
            budget: report.options.budget,
            budget_first: report.options.budget_first,
            budget_second: report.options.budget_second,
            threads: report.threads,
        },
        engines: JsonEngines {
            first: json_path(&report.engines.first, "first")?,
            second: json_path(report.engines.second_or_first(), "second")?,
        },
        thetas: JsonThetas {
            first: report.first_theta.clone(),
            second: report.second_theta.clone(),
        },
        per_seed,
        pooled: JsonPooled {
            duel: json_duel_summary(&pooled_duel, "pooled.duel")?,
            seat: json_summary(&pooled_seat, "pooled.seat")?,
            seat_adjusted_z: pooled_adjusted,
            min_seed_seat_adjusted_z: minimum_defined(&per_seed_z),
            first: json_side(
                report.counts(0),
                report
                    .composition
                    .as_ref()
                    .map(|composition| &composition[0]),
            ),
            second: json_side(
                report.counts(1),
                report
                    .composition
                    .as_ref()
                    .map(|composition| &composition[1]),
            ),
        },
        adoption_bar: JsonAdoptionBar {
            met: adoption_bar.met,
            seeds_ok: adoption_bar.seeds_ok,
            games_ok: adoption_bar.games_ok,
            pooled_guards_ok: adoption_bar.pooled_guards_ok,
            per_seed_seat_adjusted_z: adoption_bar.per_seed_seat_adjusted_z,
        },
        non_inferiority: JsonNonInferiority {
            met: floor.met,
            classification: floor.classification.token(),
            seeds_ok: floor.seeds_ok,
            games_ok: floor.games_ok,
            pooled_score_ok: floor.pooled_score_ok,
            min_seed_seat_adjusted_z: floor.min_seed_seat_adjusted_z,
            reasons: floor.reasons,
        },
    };
    let mut json = serde_json::to_string_pretty(&dto)?;
    json.push('\n');
    Ok(json)
}

pub fn write_report_json(report: &CompareReport, path: &Path) -> Result<()> {
    let json = report_json(report)?;
    std::fs::write(path, json)
        .with_context(|| format!("cannot write JSON report {}", path.display()))?;
    Ok(())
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

fn seat_match_options(options: &MatchOptions) -> Result<MatchOptions> {
    let first = options
        .seat_options(Seat::First)
        .map_err(anyhow::Error::msg)?;
    Ok(MatchOptions {
        moves: options.moves,
        budget: first.budget,
        budget_first: None,
        budget_second: None,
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
    let log = reporter_log_sink(reporter);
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
            Some(log),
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

fn validate_side_composition(
    counts: SideCounts,
    composition: &SideComposition,
    label: &str,
) -> Result<()> {
    if composition.placements != counts.pieces {
        bail!(
            "{label}: composition placements {} != pieces {}",
            composition.placements,
            counts.pieces
        );
    }
    if composition.b2b.extend != counts.b2b_clears {
        bail!(
            "{label}: composition b2b.extend {} != b2b_clears {}",
            composition.b2b.extend,
            counts.b2b_clears
        );
    }
    if composition.b2b.break_events != counts.b2b_breaks {
        bail!(
            "{label}: composition b2b.break {} != b2b_breaks {}",
            composition.b2b.break_events,
            counts.b2b_breaks
        );
    }
    if composition.clear_events != composition.clear_count_sum() {
        bail!(
            "{label}: clear_events {} != sum of clear counts {}",
            composition.clear_events,
            composition.clear_count_sum()
        );
    }
    if composition.cleared_lines != composition.clear_line_sum() {
        bail!(
            "{label}: cleared_lines {} != sum of clear lines {}",
            composition.cleared_lines,
            composition.clear_line_sum()
        );
    }
    if composition.b2b.total() != composition.placements {
        bail!(
            "{label}: b2b counts {} != placements {}",
            composition.b2b.total(),
            composition.placements
        );
    }
    if composition.clear_events > composition.placements {
        bail!(
            "{label}: clear_events {} > placements {}",
            composition.clear_events,
            composition.placements
        );
    }
    if composition.zero_line_b2b.total() != composition.zero_line_total() {
        bail!(
            "{label}: zero-line b2b counts {} != zero-line placements {}",
            composition.zero_line_b2b.total(),
            composition.zero_line_total()
        );
    }
    if composition.zero_line_b2b.extend != 0 || composition.zero_line_b2b.break_events != 0 {
        bail!("{label}: zero-line placements must not extend or break b2b");
    }
    let both = composition.long_chain.both;
    let own = composition.long_chain.own;
    if both.eligible > own.eligible {
        bail!(
            "{label}: long_chain both.eligible {} > own.eligible {}",
            both.eligible,
            own.eligible
        );
    }
    if own.eligible > composition.placements {
        bail!(
            "{label}: long_chain own.eligible {} > placements {}",
            own.eligible,
            composition.placements
        );
    }
    if both.extends > own.extends {
        bail!(
            "{label}: long_chain both.extends {} > own.extends {}",
            both.extends,
            own.extends
        );
    }
    if own.extends > composition.b2b.extend {
        bail!(
            "{label}: long_chain own.extends {} > b2b.extend {}",
            own.extends,
            composition.b2b.extend
        );
    }
    if both.breaks > own.breaks {
        bail!(
            "{label}: long_chain both.breaks {} > own.breaks {}",
            both.breaks,
            own.breaks
        );
    }
    if own.breaks > composition.b2b.break_events {
        bail!(
            "{label}: long_chain own.breaks {} > b2b.break {}",
            own.breaks,
            composition.b2b.break_events
        );
    }
    if both.no_break_eligible > own.no_break_eligible {
        bail!(
            "{label}: long_chain both.no_break_eligible {} > own.no_break_eligible {}",
            both.no_break_eligible,
            own.no_break_eligible
        );
    }
    if own.no_break_eligible > composition.placements {
        bail!(
            "{label}: long_chain own.no_break_eligible {} > placements {}",
            own.no_break_eligible,
            composition.placements
        );
    }
    if both.no_break_extends > own.no_break_extends {
        bail!(
            "{label}: long_chain both.no_break_extends {} > own.no_break_extends {}",
            both.no_break_extends,
            own.no_break_extends
        );
    }
    if own.no_break_extends > composition.b2b.extend {
        bail!(
            "{label}: long_chain own.no_break_extends {} > b2b.extend {}",
            own.no_break_extends,
            composition.b2b.extend
        );
    }
    for (name, counts) in [("both", both), ("own", own)] {
        if counts.breaks > counts.eligible {
            bail!(
                "{label}: long_chain {name}.breaks {} > eligible {}",
                counts.breaks,
                counts.eligible
            );
        }
        if counts.no_break_eligible != counts.eligible - counts.breaks {
            bail!(
                "{label}: long_chain {name}.no_break_eligible {} != eligible {} - breaks {}",
                counts.no_break_eligible,
                counts.eligible,
                counts.breaks
            );
        }
        if counts.no_break_extends != counts.extends {
            bail!(
                "{label}: long_chain {name}.no_break_extends {} != extends {}",
                counts.no_break_extends,
                counts.extends
            );
        }
        if counts.extends + counts.breaks > counts.eligible {
            bail!(
                "{label}: long_chain {name}.extends {} + breaks {} > eligible {}",
                counts.extends,
                counts.breaks,
                counts.eligible
            );
        }
        if counts.no_break_extends > counts.no_break_eligible {
            bail!(
                "{label}: long_chain {name}.no_break_extends {} > no_break_eligible {}",
                counts.no_break_extends,
                counts.no_break_eligible
            );
        }
    }
    Ok(())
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
        b2b: [0; 2],
        b2b_break: [0; 2],
        pieces: [0; 2],
        composition: None,
    };
    for game in 0..games {
        let duel = &duel_results[game];
        report.duel.push(score_result(duel));
        report.seat.push(score_result(&seat_results[game]));
        report.attack[0] += duel.first.raw_attack;
        report.attack[1] += duel.second.raw_attack;
        report.b2b[0] += duel.first.b2b;
        report.b2b[1] += duel.second.b2b;
        report.b2b_break[0] += duel.first.b2b_break;
        report.b2b_break[1] += duel.second.b2b_break;
        report.pieces[0] += duel.first.moves;
        report.pieces[1] += duel.second.moves;
        if let Some(duel_composition) = &duel.composition {
            let composition = report
                .composition
                .get_or_insert_with(|| [SideComposition::default(), SideComposition::default()]);
            composition[0].add(&duel_composition.first);
            composition[1].add(&duel_composition.second);
        }
    }
    if report.composition.is_some() && duel_results.iter().any(|duel| duel.composition.is_none()) {
        bail!("duel results mix composition presence");
    }
    if let Some(composition) = &report.composition {
        validate_side_composition(report.counts(0), &composition[0], "seed first")?;
        validate_side_composition(report.counts(1), &composition[1], "seed second")?;
    }
    Ok(report)
}

fn assemble_report(
    meta: ReportMeta,
    seeds: Vec<u64>,
    games: usize,
    per_seed: Vec<SeedReport>,
) -> Result<CompareReport> {
    let mut report = CompareReport {
        platform: meta.platform,
        options: meta.options,
        engines: meta.engines,
        first_theta: meta.first_theta,
        second_theta: meta.second_theta,
        threads: meta.threads,
        seeds,
        games,
        per_seed: Vec::with_capacity(per_seed.len()),
        duel: Vec::new(),
        seat: Vec::new(),
        attack: [0; 2],
        b2b: [0; 2],
        b2b_break: [0; 2],
        pieces: [0; 2],
        composition: None,
    };
    let mut any_without_composition = false;
    for seed_report in per_seed {
        report.duel.extend_from_slice(&seed_report.duel);
        report.seat.extend_from_slice(&seed_report.seat);
        report.attack[0] += seed_report.attack[0];
        report.attack[1] += seed_report.attack[1];
        report.b2b[0] += seed_report.b2b[0];
        report.b2b[1] += seed_report.b2b[1];
        report.b2b_break[0] += seed_report.b2b_break[0];
        report.b2b_break[1] += seed_report.b2b_break[1];
        report.pieces[0] += seed_report.pieces[0];
        report.pieces[1] += seed_report.pieces[1];
        if let Some(seed_composition) = &seed_report.composition {
            match &mut report.composition {
                Some(composition) => {
                    composition[0].add(&seed_composition[0]);
                    composition[1].add(&seed_composition[1]);
                }
                None => report.composition = Some(seed_composition.clone()),
            }
        } else {
            any_without_composition = true;
        }
        report.per_seed.push(seed_report);
    }
    if report.composition.is_some() && any_without_composition {
        bail!("per-seed reports mix composition presence");
    }
    Ok(report)
}

fn validate_report_composition(report: &CompareReport) -> Result<()> {
    if report.platform != Platform::Io {
        return Ok(());
    }
    let Some(composition) = &report.composition else {
        bail!("io report is missing composition diagnostics");
    };
    validate_side_composition(report.counts(0), &composition[0], "pooled first")?;
    validate_side_composition(report.counts(1), &composition[1], "pooled second")?;
    for seed_report in &report.per_seed {
        let Some(composition) = &seed_report.composition else {
            bail!(
                "seed {} is missing composition diagnostics",
                seed_report.seed
            );
        };
        validate_side_composition(
            seed_report.counts(0),
            &composition[0],
            &format!("seed {} first", seed_report.seed),
        )?;
        validate_side_composition(
            seed_report.counts(1),
            &composition[1],
            &format!("seed {} second", seed_report.seed),
        )?;
    }
    for (side, label) in [(0usize, "pooled first"), (1usize, "pooled second")] {
        let mut expected = SideComposition::default();
        for seed_report in &report.per_seed {
            let Some(seed_composition) = &seed_report.composition else {
                bail!(
                    "seed {} is missing composition diagnostics",
                    seed_report.seed
                );
            };
            expected.add(&seed_composition[side]);
        }
        if composition[side].long_chain != expected.long_chain {
            bail!("{label}: pooled long_chain does not equal the sum of per-seed long_chain");
        }
        if composition[side] != expected {
            bail!("{label}: pooled composition does not equal the sum of per-seed compositions");
        }
    }
    Ok(())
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
    let seat_options = seat_match_options(&config.match_options)?;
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
    let meta = ReportMeta {
        platform: config.platform,
        options: config.match_options.clone(),
        engines: config.engines.clone(),
        first_theta: config.first_theta.clone(),
        second_theta: config.second_theta.clone(),
        threads: local_threads,
    };
    let report = assemble_report(meta, seeds, config.games, per_seed_reports)?;
    validate_report_composition(&report)?;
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
    let per_seed_z = per_seed_seat_adjusted_z(&report)?;
    let floor = evaluate_floor(
        report.seeds.len(),
        report.games,
        duel_summary.mean,
        &per_seed_z,
    );
    config.reporter.log(&metrics_pooled_line(&report));
    config
        .reporter
        .log(&non_inferiority_line(&floor, duel_summary.mean));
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
    use crate::game::{LongChainCounts, MatchComposition, PlayerResult};
    use crate::progress::DiscardReporter;
    use crate::rules::{B2bEvent, ClearEvent, Piece, Spin};
    use crate::theta::{resolve_theta, write_theta};
    use std::path::PathBuf;

    fn player(attack: u64, raw_attack: u64, clear: u64, moves: u64, dead: bool) -> PlayerResult {
        PlayerResult {
            attack,
            raw_attack,
            clear,
            moves,
            dead,
            ..PlayerResult::default()
        }
    }

    fn match_result(first: PlayerResult, second: PlayerResult) -> MatchResult {
        MatchResult {
            first,
            second,
            composition: None,
        }
    }

    fn player_b2b(
        attack: u64,
        raw_attack: u64,
        clear: u64,
        moves: u64,
        dead: bool,
        b2b: u64,
        b2b_break: u64,
    ) -> PlayerResult {
        PlayerResult {
            attack,
            raw_attack,
            clear,
            moves,
            dead,
            b2b,
            b2b_break,
        }
    }

    fn scores(wins: usize, ties: usize, losses: usize) -> Vec<f64> {
        let mut values = vec![1.0; wins];
        values.extend(vec![0.5; ties]);
        values.extend(vec![0.0; losses]);
        values
    }

    fn seed_report_from_counts(
        seed: u64,
        duel: Vec<f64>,
        seat: Vec<f64>,
        first: SideCounts,
        second: SideCounts,
    ) -> SeedReport {
        SeedReport {
            seed,
            duel,
            seat,
            attack: [first.raw_attack, second.raw_attack],
            b2b: [first.b2b_clears, second.b2b_clears],
            b2b_break: [first.b2b_breaks, second.b2b_breaks],
            pieces: [first.pieces, second.pieces],
            composition: None,
        }
    }

    fn composition_from_counts(counts: SideCounts) -> SideComposition {
        let mut composition = SideComposition::default();
        for _ in 0..counts.b2b_clears {
            composition.record(
                ClearEvent {
                    lines: 4,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 4,
                    perfect_clear: false,
                    b2b: B2bEvent::Extend,
                },
                Piece::T,
            );
        }
        for _ in 0..counts.b2b_breaks {
            composition.record(
                ClearEvent {
                    lines: 1,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 1,
                    perfect_clear: false,
                    b2b: B2bEvent::Break,
                },
                Piece::Z,
            );
        }
        for _ in 0..(counts.pieces - counts.b2b_clears - counts.b2b_breaks) {
            composition.record(
                ClearEvent {
                    lines: 0,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 0,
                    perfect_clear: false,
                    b2b: B2bEvent::Maintain,
                },
                Piece::T,
            );
        }
        composition
    }

    fn sample_report() -> CompareReport {
        let mut meta = report_meta();
        meta.platform = Platform::Io;
        meta.options = MatchOptions {
            moves: 100,
            budget: 200,
            budget_first: Some(150),
            budget_second: None,
        };
        meta.engines = EngineBinaries::pair(
            PathBuf::from("engines/first"),
            PathBuf::from("engines/second"),
        );
        meta.first_theta = vec![0.0, -0.0, f64::MIN_POSITIVE, 1.0 / 3.0, f64::MAX, -1e-300];
        meta.second_theta = vec![-1.0, 2.5, f64::from_bits(1), 123456.789];
        meta.threads = 4;
        let mut seed5 = seed_report_from_counts(
            5,
            scores(32, 64, 32),
            scores(20, 100, 8),
            SideCounts {
                raw_attack: 100,
                b2b_clears: 40,
                b2b_breaks: 5,
                pieces: 80,
            },
            SideCounts {
                raw_attack: 60,
                b2b_clears: 20,
                b2b_breaks: 10,
                pieces: 70,
            },
        );
        let mut seed6 = seed_report_from_counts(
            6,
            scores(42, 64, 22),
            scores(36, 68, 24),
            SideCounts {
                raw_attack: 30,
                b2b_clears: 10,
                b2b_breaks: 0,
                pieces: 20,
            },
            SideCounts {
                raw_attack: 90,
                b2b_clears: 30,
                b2b_breaks: 15,
                pieces: 60,
            },
        );
        seed5.composition = Some([
            composition_from_counts(seed5.counts(0)),
            composition_from_counts(seed5.counts(1)),
        ]);
        seed6.composition = Some([
            composition_from_counts(seed6.counts(0)),
            composition_from_counts(seed6.counts(1)),
        ]);
        assemble_report(meta, vec![5, 6], 128, vec![seed5, seed6]).unwrap()
    }

    fn assert_close(actual: f64, expected: f64, label: &str) {
        let tolerance = 1e-12 * expected.abs().max(1.0);
        assert!(
            (actual - expected).abs() <= tolerance,
            "{label}: {actual} vs {expected}"
        );
    }

    fn assert_keys(value: &serde_json::Value, expected: &[&str], label: &str) {
        let object = value
            .as_object()
            .unwrap_or_else(|| panic!("{label} must be an object, got {value}"));
        let mut actual: Vec<&str> = object.keys().map(String::as_str).collect();
        actual.sort_unstable();
        let mut expected = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(actual, expected, "{label} keys");
    }

    fn assert_side(
        value: &serde_json::Value,
        counts: SideCounts,
        composition: Option<&SideComposition>,
        label: &str,
    ) {
        let mut keys = vec!["counts", "ratios"];
        if composition.is_some() {
            keys.push("composition");
        }
        assert_keys(value, &keys, label);
        let json_counts = &value["counts"];
        assert_keys(
            json_counts,
            &["raw_attack", "b2b_clears", "b2b_breaks", "pieces"],
            label,
        );
        assert_eq!(json_counts["raw_attack"].as_u64(), Some(counts.raw_attack));
        assert_eq!(json_counts["b2b_clears"].as_u64(), Some(counts.b2b_clears));
        assert_eq!(json_counts["b2b_breaks"].as_u64(), Some(counts.b2b_breaks));
        assert_eq!(json_counts["pieces"].as_u64(), Some(counts.pieces));
        let ratios = counts.ratios();
        let json_ratios = &value["ratios"];
        assert_keys(json_ratios, &["app", "bpp", "b2b_break"], label);
        for (key, expected) in [
            ("app", ratios.app),
            ("bpp", ratios.bpp),
            ("b2b_break", ratios.b2b_break),
        ] {
            let actual = json_ratios[key]
                .as_f64()
                .unwrap_or_else(|| panic!("{label}.{key} must be a number"));
            assert!(actual.is_finite(), "{label}.{key} must be finite");
            assert_close(actual, expected, &format!("{label}.{key}"));
        }
        match composition {
            Some(composition) => assert_eq!(
                value["composition"],
                serde_json::to_value(composition).unwrap(),
                "{label}.composition"
            ),
            None => assert!(
                value.get("composition").is_none(),
                "{label}.composition must be omitted"
            ),
        }
    }

    fn assert_summary_values(value: &serde_json::Value, scores: &[f64], label: &str) {
        let expected = summarize(scores).unwrap();
        let mean = value["mean"]
            .as_f64()
            .unwrap_or_else(|| panic!("{label}.mean must be a number"));
        let se = value["se"]
            .as_f64()
            .unwrap_or_else(|| panic!("{label}.se must be a number"));
        assert!(mean.is_finite(), "{label}.mean must be finite");
        assert!(se.is_finite(), "{label}.se must be finite");
        assert_close(mean, expected.mean, &format!("{label}.mean"));
        assert_close(se, expected.se, &format!("{label}.se"));
        assert_eq!(
            value["wins"].as_u64(),
            Some(expected.wins as u64),
            "{label}"
        );
        assert_eq!(
            value["ties"].as_u64(),
            Some(expected.ties as u64),
            "{label}"
        );
        assert_eq!(
            value["losses"].as_u64(),
            Some(expected.losses as u64),
            "{label}"
        );
        assert_eq!(
            expected.wins + expected.ties + expected.losses,
            scores.len(),
            "{label} record must cover games"
        );
    }

    fn assert_summary(value: &serde_json::Value, scores: &[f64], label: &str) {
        assert_keys(value, &["mean", "se", "wins", "ties", "losses"], label);
        assert_summary_values(value, scores, label);
    }

    fn assert_duel(value: &serde_json::Value, scores: &[f64], label: &str) {
        assert_keys(value, &["mean", "se", "wins", "ties", "losses", "z"], label);
        assert_summary_values(value, scores, label);
        let summary = summarize(scores).unwrap();
        let z = &value["z"];
        if summary.se == 0.0 {
            assert!(z.is_null(), "{label}.z must be null when se is zero");
        } else {
            let actual = z
                .as_f64()
                .unwrap_or_else(|| panic!("{label}.z must be a number, got {z}"));
            assert!(actual.is_finite(), "{label}.z must be finite");
            let expected = (summary.mean - 0.5) / summary.se;
            assert_close(actual, expected, &format!("{label}.z"));
        }
    }

    fn expected_adjusted_z(duel: &[f64], seat: &[f64]) -> Option<f64> {
        let duel = summarize(duel).unwrap();
        let seat = summarize(seat).unwrap();
        let combined = (duel.se * duel.se + seat.se * seat.se).sqrt();
        if combined.is_nan() || combined <= 0.0 {
            None
        } else {
            Some((duel.mean - seat.mean) / combined)
        }
    }

    fn assert_optional_z(value: &serde_json::Value, expected: Option<f64>, label: &str) {
        match expected {
            Some(expected) => {
                let actual = value
                    .as_f64()
                    .unwrap_or_else(|| panic!("{label} must be a number, got {value}"));
                assert!(actual.is_finite(), "{label} must be finite");
                assert_close(actual, expected, label);
            }
            None => assert!(value.is_null(), "{label} must be null, got {value}"),
        }
    }

    fn assert_all_numbers_finite(value: &serde_json::Value) {
        match value {
            serde_json::Value::Number(number) => {
                assert!(
                    number.as_f64().is_some_and(|value| value.is_finite()),
                    "non-finite JSON number {number}"
                );
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    assert_all_numbers_finite(value);
                }
            }
            serde_json::Value::Object(values) => {
                for value in values.values() {
                    assert_all_numbers_finite(value);
                }
            }
            _ => {}
        }
    }

    fn assert_json_report(
        report: &CompareReport,
        value: &serde_json::Value,
        reporter_line: Option<&str>,
    ) {
        assert_keys(
            value,
            &[
                "platform",
                "games",
                "seeds",
                "options",
                "engines",
                "thetas",
                "per_seed",
                "pooled",
                "adoption_bar",
                "non_inferiority",
            ],
            "report",
        );
        assert_eq!(
            value["platform"].as_str(),
            Some(report.platform.to_string().as_str())
        );
        assert_eq!(value["games"].as_u64(), Some(report.games as u64));
        let seeds: Vec<u64> = value["seeds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|seed| seed.as_u64().unwrap())
            .collect();
        assert_eq!(seeds, report.seeds);

        let options = &value["options"];
        assert_keys(
            options,
            &[
                "moves",
                "budget",
                "budget_first",
                "budget_second",
                "threads",
            ],
            "options",
        );
        assert_eq!(options["moves"].as_u64(), Some(report.options.moves));
        assert_eq!(options["budget"].as_u64(), Some(report.options.budget));
        assert_eq!(
            options["budget_first"].as_u64(),
            report.options.budget_first
        );
        assert_eq!(
            options["budget_second"].as_u64(),
            report.options.budget_second
        );
        assert_eq!(options["threads"].as_u64(), Some(report.threads as u64));

        let engines = &value["engines"];
        assert_keys(engines, &["first", "second"], "engines");
        assert_eq!(engines["first"].as_str(), report.engines.first.to_str());
        assert_eq!(
            engines["second"].as_str(),
            report.engines.second_or_first().to_str()
        );

        let thetas = &value["thetas"];
        assert_keys(thetas, &["first", "second"], "thetas");
        for (key, expected) in [
            ("first", &report.first_theta),
            ("second", &report.second_theta),
        ] {
            let actual = thetas[key].as_array().unwrap();
            assert_eq!(actual.len(), expected.len(), "thetas.{key}");
            for (actual, expected) in actual.iter().zip(expected) {
                let actual = actual
                    .as_f64()
                    .unwrap_or_else(|| panic!("thetas.{key} must contain numbers"));
                assert_eq!(actual.to_bits(), expected.to_bits(), "thetas.{key}");
            }
        }

        let per_seed = value["per_seed"].as_array().unwrap();
        assert_eq!(per_seed.len(), report.per_seed.len());
        for (json_seed, seed_report) in per_seed.iter().zip(&report.per_seed) {
            let label = format!("per_seed.{}", seed_report.seed);
            assert_keys(
                json_seed,
                &["seed", "duel", "seat", "seat_adjusted_z", "first", "second"],
                &label,
            );
            assert_eq!(json_seed["seed"].as_u64(), Some(seed_report.seed));
            assert_duel(
                &json_seed["duel"],
                &seed_report.duel,
                &format!("{label}.duel"),
            );
            assert_summary(
                &json_seed["seat"],
                &seed_report.seat,
                &format!("{label}.seat"),
            );
            assert_optional_z(
                &json_seed["seat_adjusted_z"],
                expected_adjusted_z(&seed_report.duel, &seed_report.seat),
                &format!("{label}.seat_adjusted_z"),
            );
            assert_side(
                &json_seed["first"],
                seed_report.counts(0),
                seed_report
                    .composition
                    .as_ref()
                    .map(|composition| &composition[0]),
                &format!("{label}.first"),
            );
            assert_side(
                &json_seed["second"],
                seed_report.counts(1),
                seed_report
                    .composition
                    .as_ref()
                    .map(|composition| &composition[1]),
                &format!("{label}.second"),
            );
        }

        let per_seed_z: Vec<Option<f64>> = report
            .per_seed
            .iter()
            .map(|seed_report| expected_adjusted_z(&seed_report.duel, &seed_report.seat))
            .collect();
        let pooled_duel = summarize(&report.duel).unwrap();
        let pooled_z = expected_adjusted_z(&report.duel, &report.seat);
        let pooled = &value["pooled"];
        assert_keys(
            pooled,
            &[
                "duel",
                "seat",
                "seat_adjusted_z",
                "min_seed_seat_adjusted_z",
                "first",
                "second",
            ],
            "pooled",
        );
        assert_duel(&pooled["duel"], &report.duel, "pooled.duel");
        assert_summary(&pooled["seat"], &report.seat, "pooled.seat");
        assert_optional_z(
            &pooled["seat_adjusted_z"],
            pooled_z,
            "pooled.seat_adjusted_z",
        );
        assert_optional_z(
            &pooled["min_seed_seat_adjusted_z"],
            minimum_defined(&per_seed_z),
            "pooled.min_seed_seat_adjusted_z",
        );
        assert_side(
            &pooled["first"],
            report.counts(0),
            report
                .composition
                .as_ref()
                .map(|composition| &composition[0]),
            "pooled.first",
        );
        assert_side(
            &pooled["second"],
            report.counts(1),
            report
                .composition
                .as_ref()
                .map(|composition| &composition[1]),
            "pooled.second",
        );

        let adoption = &value["adoption_bar"];
        assert_keys(
            adoption,
            &[
                "met",
                "seeds_ok",
                "games_ok",
                "pooled_guards_ok",
                "per_seed_seat_adjusted_z",
            ],
            "adoption_bar",
        );
        let expected_adoption = evaluate_adoption_bar(
            report.seeds.len(),
            report.games,
            pooled_duel.se,
            pooled_z,
            &per_seed_z,
        );
        assert_eq!(adoption["met"].as_bool(), Some(expected_adoption.met));
        assert_eq!(
            adoption["seeds_ok"].as_bool(),
            Some(expected_adoption.seeds_ok)
        );
        assert_eq!(
            adoption["games_ok"].as_bool(),
            Some(expected_adoption.games_ok)
        );
        assert_eq!(
            adoption["pooled_guards_ok"].as_bool(),
            Some(expected_adoption.pooled_guards_ok)
        );
        let adoption_z = adoption["per_seed_seat_adjusted_z"].as_array().unwrap();
        assert_eq!(
            adoption_z.len(),
            expected_adoption.per_seed_seat_adjusted_z.len()
        );
        for (actual, expected) in adoption_z
            .iter()
            .zip(&expected_adoption.per_seed_seat_adjusted_z)
        {
            assert_optional_z(actual, *expected, "adoption_bar.per_seed_seat_adjusted_z");
        }

        let non = &value["non_inferiority"];
        assert_keys(
            non,
            &[
                "met",
                "classification",
                "seeds_ok",
                "games_ok",
                "pooled_score_ok",
                "min_seed_seat_adjusted_z",
                "reasons",
            ],
            "non_inferiority",
        );
        let expected_floor = evaluate_floor(
            report.seeds.len(),
            report.games,
            pooled_duel.mean,
            &per_seed_z,
        );
        assert_eq!(non["met"].as_bool(), Some(expected_floor.met));
        assert_eq!(
            non["classification"].as_str(),
            Some(expected_floor.classification.token())
        );
        assert_eq!(non["seeds_ok"].as_bool(), Some(expected_floor.seeds_ok));
        assert_eq!(non["games_ok"].as_bool(), Some(expected_floor.games_ok));
        assert_eq!(
            non["pooled_score_ok"].as_bool(),
            Some(expected_floor.pooled_score_ok)
        );
        assert_optional_z(
            &non["min_seed_seat_adjusted_z"],
            expected_floor.min_seed_seat_adjusted_z,
            "non_inferiority.min_seed_seat_adjusted_z",
        );
        let reasons: Vec<&str> = non["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|reason| reason.as_str().unwrap())
            .collect();
        assert_eq!(reasons, expected_floor.reasons);
        assert_eq!(
            non["met"].as_bool(),
            Some(non["classification"].as_str() == Some("met"))
        );
        if let Some(line) = reporter_line {
            assert_eq!(
                line,
                non_inferiority_line(&expected_floor, pooled_duel.mean)
            );
        }
        assert_all_numbers_finite(value);
    }

    fn report_meta() -> ReportMeta {
        ReportMeta {
            platform: Platform::Toj,
            options: MatchOptions::default(),
            engines: EngineBinaries::single(PathBuf::from("engine")),
            first_theta: Vec::new(),
            second_theta: Vec::new(),
            threads: 1,
        }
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
        None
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
            budget_first: Some(200),
            budget_second: Some(300),
        };
        let baseline = seat_match_options(&options).unwrap();
        assert_eq!(baseline.moves, 50);
        assert_eq!(baseline.budget, 200);
        assert_eq!(baseline.budget_first, None);
        assert_eq!(baseline.budget_second, None);
        let first = baseline.seat_options(Seat::First).unwrap();
        let second = baseline.seat_options(Seat::Second).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.budget, 200);
    }

    #[test]
    fn seat_baseline_defaults_match_resolved_first_seat() {
        let options = MatchOptions::default();
        let expected = options.seat_options(Seat::First).unwrap();
        let baseline = seat_match_options(&options)
            .unwrap()
            .seat_options(Seat::Second)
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
    fn seed_report_composition_uses_only_duel_results() {
        let first_counts = SideCounts {
            raw_attack: 4,
            b2b_clears: 1,
            b2b_breaks: 0,
            pieces: 1,
        };
        let second_counts = SideCounts {
            raw_attack: 0,
            b2b_clears: 0,
            b2b_breaks: 0,
            pieces: 1,
        };
        let duel = vec![MatchResult {
            first: player_b2b(4, 4, 0, 1, false, 1, 0),
            second: player(0, 0, 0, 1, false),
            composition: Some(Box::new(MatchComposition {
                first: composition_from_counts(first_counts),
                second: composition_from_counts(second_counts),
            })),
        }];
        let seat = vec![match_result(
            player(4, 4, 0, 1, false),
            player(0, 0, 0, 1, false),
        )];
        let report = build_seed_report(7, &duel, &seat).unwrap();
        let composition = report.composition.as_ref().unwrap();
        assert_eq!(composition[0].placements, 1);
        assert_eq!(composition[0].clear_events, 1);
        assert_eq!(composition[0].cleared_lines, 4);
        assert_eq!(composition[0].clears[0].lines, 4);
        assert_eq!(composition[0].clears[0].b2b, B2bEvent::Extend);
        assert_eq!(composition[1].placements, 1);
        assert_eq!(composition[1].clear_events, 0);
        assert_eq!(composition[1].zero_line_b2b.maintain, 1);
        assert_eq!(report.attack, [4, 0]);
        assert_eq!(report.b2b, [1, 0]);
        assert_eq!(report.b2b_break, [0, 0]);
        assert_eq!(report.pieces, [1, 1]);
    }

    #[test]
    fn seed_report_rejects_mixed_composition_presence() {
        let mut first = match_result(player(4, 4, 0, 1, false), player(0, 0, 0, 1, false));
        first.composition = Some(Box::new(MatchComposition {
            first: composition_from_counts(SideCounts {
                raw_attack: 4,
                b2b_clears: 1,
                b2b_breaks: 0,
                pieces: 1,
            }),
            second: composition_from_counts(SideCounts {
                raw_attack: 0,
                b2b_clears: 0,
                b2b_breaks: 0,
                pieces: 1,
            }),
        }));
        let second = match_result(player(0, 0, 0, 1, false), player(4, 4, 0, 1, false));
        let seat = vec![
            match_result(player(4, 4, 0, 1, false), player(0, 0, 0, 1, false)),
            match_result(player(0, 0, 0, 1, false), player(4, 4, 0, 1, false)),
        ];
        let error = build_seed_report(7, &[first, second], &seat).unwrap_err();
        assert_eq!(error.to_string(), "duel results mix composition presence");
    }

    #[test]
    fn assemble_report_rejects_mixed_seed_composition_presence() {
        let mut first = seed_report_from_counts(
            5,
            vec![1.0],
            vec![0.5],
            SideCounts {
                raw_attack: 4,
                b2b_clears: 1,
                b2b_breaks: 0,
                pieces: 1,
            },
            SideCounts {
                raw_attack: 0,
                b2b_clears: 0,
                b2b_breaks: 0,
                pieces: 1,
            },
        );
        first.composition = Some([
            composition_from_counts(first.counts(0)),
            composition_from_counts(first.counts(1)),
        ]);
        let second = seed_report_from_counts(
            6,
            vec![0.0],
            vec![0.5],
            SideCounts {
                raw_attack: 0,
                b2b_clears: 0,
                b2b_breaks: 0,
                pieces: 1,
            },
            SideCounts {
                raw_attack: 4,
                b2b_clears: 1,
                b2b_breaks: 0,
                pieces: 1,
            },
        );
        let error = assemble_report(report_meta(), vec![5, 6], 1, vec![first, second]).unwrap_err();
        assert_eq!(
            error.to_string(),
            "per-seed reports mix composition presence"
        );
    }

    fn long_chain_side() -> (SideCounts, SideComposition) {
        let counts = SideCounts {
            raw_attack: 6,
            b2b_clears: 3,
            b2b_breaks: 2,
            pieces: 6,
        };
        let mut composition = SideComposition::default();
        for _ in 0..3 {
            composition.record(
                ClearEvent {
                    lines: 4,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 4,
                    perfect_clear: false,
                    b2b: B2bEvent::Extend,
                },
                Piece::T,
            );
        }
        for _ in 0..2 {
            composition.record(
                ClearEvent {
                    lines: 1,
                    spin: Spin::None,
                    garbage_rows: 0,
                    stack_rows: 1,
                    perfect_clear: false,
                    b2b: B2bEvent::Break,
                },
                Piece::Z,
            );
        }
        composition.record(
            ClearEvent {
                lines: 0,
                spin: Spin::None,
                garbage_rows: 0,
                stack_rows: 0,
                perfect_clear: false,
                b2b: B2bEvent::Maintain,
            },
            Piece::T,
        );
        composition.long_chain.both = LongChainCounts {
            eligible: 4,
            extends: 2,
            breaks: 2,
            no_break_eligible: 2,
            no_break_extends: 2,
        };
        composition.long_chain.own = LongChainCounts {
            eligible: 5,
            extends: 3,
            breaks: 2,
            no_break_eligible: 3,
            no_break_extends: 3,
        };
        (counts, composition)
    }

    fn assert_long_chain_rejected(label: &str, counts: &SideCounts, composition: &SideComposition) {
        let error = validate_side_composition(counts.clone(), composition, "test")
            .unwrap_err()
            .to_string();
        assert!(error.contains("long_chain"), "{label}: {error}");
    }

    #[test]
    fn long_chain_validation_accepts_consistent_side() {
        let (counts, composition) = long_chain_side();
        validate_side_composition(counts, &composition, "test").unwrap();
    }

    #[test]
    fn long_chain_validation_rejects_bounds() {
        let (counts, base) = long_chain_side();
        let mut composition = base.clone();
        composition.long_chain.both.eligible = 6;
        assert_long_chain_rejected("both eligible over own", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.eligible = 7;
        assert_long_chain_rejected("own eligible over placements", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.both.extends = 4;
        assert_long_chain_rejected("both extends over own", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.extends = 4;
        assert_long_chain_rejected("own extends over b2b extend", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.both.breaks = 3;
        assert_long_chain_rejected("both breaks over own", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.breaks = 3;
        assert_long_chain_rejected("own breaks over b2b break", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.both.no_break_eligible = 4;
        assert_long_chain_rejected("both no_break_eligible over own", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.no_break_eligible = 7;
        assert_long_chain_rejected(
            "own no_break_eligible over placements",
            &counts,
            &composition,
        );
        let mut composition = base.clone();
        composition.long_chain.both.no_break_extends = 4;
        assert_long_chain_rejected("both no_break_extends over own", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.no_break_extends = 4;
        assert_long_chain_rejected(
            "own no_break_extends over b2b extend",
            &counts,
            &composition,
        );
    }

    #[test]
    fn long_chain_validation_rejects_internal_inconsistencies() {
        let (counts, base) = long_chain_side();
        let mut composition = base.clone();
        composition.long_chain.both = LongChainCounts {
            eligible: 1,
            extends: 0,
            breaks: 2,
            no_break_eligible: 1,
            no_break_extends: 0,
        };
        assert_long_chain_rejected("both breaks over eligible", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.both = LongChainCounts {
            eligible: 1,
            extends: 0,
            breaks: 0,
            no_break_eligible: 1,
            no_break_extends: 0,
        };
        composition.long_chain.own.eligible = 1;
        assert_long_chain_rejected("own breaks over eligible", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.no_break_eligible = 2;
        assert_long_chain_rejected("no_break_eligible mismatch", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.no_break_extends = 2;
        assert_long_chain_rejected("no_break_extends mismatch", &counts, &composition);
        let mut composition = base.clone();
        composition.long_chain.own.eligible = 4;
        composition.long_chain.own.no_break_eligible = 2;
        assert_long_chain_rejected("extends plus breaks over eligible", &counts, &composition);
    }

    #[test]
    fn long_chain_validation_rejects_pooled_sum_mismatch() {
        let mut report = sample_report();
        let composition = report.per_seed[0].composition.as_mut().unwrap();
        composition[0].long_chain.own = LongChainCounts {
            eligible: 1,
            extends: 0,
            breaks: 0,
            no_break_eligible: 1,
            no_break_extends: 0,
        };
        let error = validate_report_composition(&report)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("pooled long_chain does not equal the sum"),
            "{error}"
        );
    }

    #[test]
    fn assemble_report_pools_per_seed_games() {
        let seed5 = SeedReport {
            seed: 5,
            duel: vec![1.0, 0.5],
            seat: vec![0.5, 0.5],
            attack: [10, 6],
            b2b: [0, 0],
            b2b_break: [0, 0],
            pieces: [8, 4],
            composition: None,
        };
        let seed6 = SeedReport {
            seed: 6,
            duel: vec![0.0, 1.0],
            seat: vec![0.0, 0.5],
            attack: [3, 9],
            b2b: [0, 0],
            b2b_break: [0, 0],
            pieces: [5, 6],
            composition: None,
        };
        let report = assemble_report(report_meta(), vec![5, 6], 2, vec![seed5, seed6]).unwrap();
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
            eprintln!("skipping engine compare test: set HAIPA_ENGINE to a haipa_engine binary");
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
            eprintln!("skipping engine compare per-player test: set HAIPA_ENGINE to a haipa_engine binary");
            return;
        };
        let directory = tempfile::tempdir().unwrap();
        let first_engine = directory.path().join("engine_a");
        let second_engine = directory.path().join("engine_b");
        #[cfg(unix)]
        {
            let target = std::fs::canonicalize(&engine).unwrap();
            std::os::unix::fs::symlink(&target, &first_engine).unwrap();
            std::os::unix::fs::symlink(&target, &second_engine).unwrap();
        }
        #[cfg(not(unix))]
        {
            std::fs::copy(&engine, &first_engine).unwrap();
            std::fs::copy(&engine, &second_engine).unwrap();
        }
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let theta = vec![0.1; dim];
        let options = MatchOptions {
            moves: 8,
            budget: 100,
            budget_first: Some(2),
            budget_second: Some(3),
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
            eprintln!(
                "skipping engine compare listen test: set HAIPA_ENGINE to a haipa_engine binary"
            );
            return;
        };
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let first_theta = vec![0.1; dim];
        let second_theta = vec![0.0; dim];
        let options = MatchOptions {
            moves: 8,
            budget: 1,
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

    #[test]
    fn pooled_ratios_are_ratios_of_sums() {
        let first5 = SideCounts {
            raw_attack: 10,
            b2b_clears: 4,
            b2b_breaks: 2,
            pieces: 8,
        };
        let second5 = SideCounts {
            raw_attack: 3,
            b2b_clears: 1,
            b2b_breaks: 1,
            pieces: 5,
        };
        let first6 = SideCounts {
            raw_attack: 2,
            b2b_clears: 6,
            b2b_breaks: 0,
            pieces: 2,
        };
        let second6 = SideCounts {
            raw_attack: 9,
            b2b_clears: 0,
            b2b_breaks: 4,
            pieces: 6,
        };
        let seed5 =
            seed_report_from_counts(5, vec![0.5], vec![0.5], first5.clone(), second5.clone());
        let seed6 =
            seed_report_from_counts(6, vec![0.5], vec![0.5], first6.clone(), second6.clone());
        let report = assemble_report(report_meta(), vec![5, 6], 1, vec![seed5, seed6]).unwrap();
        let pooled_first = report.counts(0);
        let pooled_second = report.counts(1);
        assert_eq!(
            pooled_first,
            SideCounts {
                raw_attack: 12,
                b2b_clears: 10,
                b2b_breaks: 2,
                pieces: 10,
            }
        );
        assert_eq!(
            pooled_second,
            SideCounts {
                raw_attack: 12,
                b2b_clears: 1,
                b2b_breaks: 5,
                pieces: 11,
            }
        );
        let pooled = pooled_first.ratios();
        assert_close(pooled.app, 1.2, "pooled.app");
        assert_close(pooled.bpp, 1.0, "pooled.bpp");
        assert_close(pooled.b2b_break, 0.2, "pooled.b2b_break");
        let average_app = (first5.ratios().app + first6.ratios().app) / 2.0;
        let average_bpp = (first5.ratios().bpp + first6.ratios().bpp) / 2.0;
        let average_break = (first5.ratios().b2b_break + first6.ratios().b2b_break) / 2.0;
        assert!((pooled.app - average_app).abs() > 1e-9);
        assert!((pooled.bpp - average_bpp).abs() > 1e-9);
        assert!((pooled.b2b_break - average_break).abs() > 1e-9);
        let pooled_second = pooled_second.ratios();
        assert_close(pooled_second.app, 12.0 / 11.0, "pooled.second.app");
        assert_close(pooled_second.bpp, 1.0 / 11.0, "pooled.second.bpp");
        assert_close(
            pooled_second.b2b_break,
            5.0 / 11.0,
            "pooled.second.b2b_break",
        );
    }

    #[test]
    fn seat_games_are_excluded_from_counts() {
        let duel = vec![
            match_result(
                player_b2b(4, 10, 2, 4, false, 2, 1),
                player_b2b(0, 6, 0, 5, false, 0, 2),
            ),
            match_result(
                player_b2b(4, 4, 2, 2, false, 1, 0),
                player_b2b(4, 4, 2, 2, false, 3, 1),
            ),
        ];
        let seat_a = vec![
            match_result(
                player_b2b(0, 99, 1, 3, false, 7, 5),
                player_b2b(4, 88, 2, 6, false, 9, 4),
            ),
            match_result(
                player_b2b(4, 77, 1, 1, false, 8, 3),
                player_b2b(0, 66, 0, 2, false, 6, 2),
            ),
        ];
        let seat_b = vec![
            match_result(
                player_b2b(4, 1, 1, 1, false, 1, 1),
                player_b2b(0, 2, 2, 2, false, 2, 2),
            ),
            match_result(
                player_b2b(0, 3, 1, 3, false, 3, 3),
                player_b2b(4, 4, 0, 4, false, 4, 4),
            ),
        ];
        let base = build_seed_report(7, &duel, &seat_a).unwrap();
        let changed = build_seed_report(7, &duel, &seat_b).unwrap();
        assert_ne!(base.seat, changed.seat);
        assert_eq!(base.duel, changed.duel);
        assert_eq!(base.attack, changed.attack);
        assert_eq!(base.b2b, changed.b2b);
        assert_eq!(base.b2b_break, changed.b2b_break);
        assert_eq!(base.pieces, changed.pieces);
        assert_eq!(base.counts(0), changed.counts(0));
        assert_eq!(base.counts(1), changed.counts(1));
        assert_eq!(base.counts(0).ratios(), changed.counts(0).ratios());
        assert_eq!(base.counts(1).ratios(), changed.counts(1).ratios());
        assert_eq!(base.attack, [14, 10]);
        assert_eq!(base.b2b, [3, 3]);
        assert_eq!(base.b2b_break, [1, 3]);
        assert_eq!(base.pieces, [6, 7]);
        assert_eq!(
            base.counts(0),
            SideCounts {
                raw_attack: 14,
                b2b_clears: 3,
                b2b_breaks: 1,
                pieces: 6,
            }
        );
        assert_eq!(
            base.counts(1),
            SideCounts {
                raw_attack: 10,
                b2b_clears: 3,
                b2b_breaks: 3,
                pieces: 7,
            }
        );
    }

    #[test]
    fn zero_pieces_keeps_counts_and_gives_zero_ratios() {
        let counts = SideCounts {
            raw_attack: 5,
            b2b_clears: 3,
            b2b_breaks: 2,
            pieces: 0,
        };
        assert_eq!(
            counts.ratios(),
            SideRatios {
                app: 0.0,
                bpp: 0.0,
                b2b_break: 0.0,
            }
        );
        let duel = vec![match_result(
            player_b2b(4, 10, 2, 0, false, 2, 1),
            player_b2b(0, 6, 0, 0, false, 0, 2),
        )];
        let seat = duel.clone();
        let report = build_seed_report(5, &duel, &seat).unwrap();
        assert_eq!(report.pieces, [0, 0]);
        assert_eq!(report.attack, [10, 6]);
        assert_eq!(report.b2b, [2, 0]);
        assert_eq!(report.b2b_break, [1, 2]);
        assert_eq!(
            report.counts(0),
            SideCounts {
                raw_attack: 10,
                b2b_clears: 2,
                b2b_breaks: 1,
                pieces: 0,
            }
        );
        for side in 0..2 {
            let ratios = report.counts(side).ratios();
            assert!(ratios.app.is_finite());
            assert!(ratios.bpp.is_finite());
            assert!(ratios.b2b_break.is_finite());
            assert_eq!(ratios.app, 0.0);
            assert_eq!(ratios.bpp, 0.0);
            assert_eq!(ratios.b2b_break, 0.0);
        }
    }

    #[test]
    fn floor_boundaries_and_reasons() {
        let pass = evaluate_floor(2, 128, 0.5, &[Some(-2.0), Some(0.0)]);
        assert!(pass.met);
        assert_eq!(pass.classification, Classification::Met);
        assert!(pass.seeds_ok);
        assert!(pass.games_ok);
        assert!(pass.pooled_score_ok);
        assert_eq!(pass.min_seed_seat_adjusted_z, Some(-2.0));
        assert!(pass.reasons.is_empty());

        let low_score = evaluate_floor(2, 128, 0.4999, &[Some(-2.0), Some(0.0)]);
        assert!(!low_score.met);
        assert_eq!(low_score.classification, Classification::Missed);
        assert_eq!(low_score.reasons, vec!["pooled_score"]);
        assert_eq!(low_score.min_seed_seat_adjusted_z, Some(-2.0));

        let undefined = evaluate_floor(2, 128, 0.5, &[Some(0.0), None]);
        assert!(!undefined.met);
        assert_eq!(undefined.classification, Classification::NotEvaluable);
        assert_eq!(undefined.reasons, vec!["per_seed_seat_adjusted_z"]);
        assert_eq!(undefined.min_seed_seat_adjusted_z, None);

        let nan = evaluate_floor(2, 128, 0.5, &[Some(0.0), Some(f64::NAN)]);
        assert!(!nan.met);
        assert_eq!(nan.classification, Classification::NotEvaluable);
        assert_eq!(nan.reasons, vec!["per_seed_seat_adjusted_z"]);
        assert_eq!(nan.min_seed_seat_adjusted_z, None);

        let one_seed = evaluate_floor(1, 128, 0.5, &[Some(0.0)]);
        assert!(!one_seed.met);
        assert_eq!(one_seed.classification, Classification::NotEvaluable);
        assert_eq!(one_seed.reasons, vec!["seeds"]);
        assert_eq!(one_seed.min_seed_seat_adjusted_z, Some(0.0));

        let few_games = evaluate_floor(2, 127, 0.5, &[Some(0.0), Some(0.0)]);
        assert!(!few_games.met);
        assert_eq!(few_games.classification, Classification::NotEvaluable);
        assert_eq!(few_games.reasons, vec!["games"]);

        let low_z = evaluate_floor(2, 128, 0.5, &[Some(-2.0001), Some(0.0)]);
        assert!(!low_z.met);
        assert_eq!(low_z.classification, Classification::Missed);
        assert_eq!(low_z.reasons, vec!["per_seed_seat_adjusted_z"]);
        assert_eq!(low_z.min_seed_seat_adjusted_z, Some(-2.0001));

        let both = evaluate_floor(1, 127, 0.4, &[Some(-3.0)]);
        assert!(!both.met);
        assert_eq!(both.classification, Classification::NotEvaluable);
        assert_eq!(
            both.reasons,
            vec!["seeds", "games", "pooled_score", "per_seed_seat_adjusted_z"]
        );

        let zero_games = evaluate_floor(0, 0, 0.5, &[]);
        assert!(!zero_games.met);
        assert_eq!(zero_games.classification, Classification::NotEvaluable);
        assert_eq!(
            zero_games.reasons,
            vec!["seeds", "games", "per_seed_seat_adjusted_z"]
        );
    }

    #[test]
    fn adoption_bar_threshold_and_guards() {
        let pass = evaluate_adoption_bar(2, 128, 0.03, Some(0.0), &[Some(3.0), Some(3.0)]);
        assert!(pass.met);
        assert!(pass.seeds_ok);
        assert!(pass.games_ok);
        assert!(pass.pooled_guards_ok);
        assert_eq!(pass.per_seed_seat_adjusted_z, vec![Some(3.0), Some(3.0)]);

        let below = evaluate_adoption_bar(2, 128, 0.03, Some(0.0), &[Some(2.999), Some(3.0)]);
        assert!(!below.met);
        assert!(below.seeds_ok);
        assert!(below.games_ok);
        assert!(below.pooled_guards_ok);

        let undefined = evaluate_adoption_bar(2, 128, 0.03, Some(0.0), &[Some(3.0), None]);
        assert!(!undefined.met);
        assert_eq!(undefined.per_seed_seat_adjusted_z, vec![Some(3.0), None]);

        let one_seed = evaluate_adoption_bar(1, 128, 0.03, Some(0.0), &[Some(3.0)]);
        assert!(!one_seed.met);
        assert!(!one_seed.seeds_ok);

        let few_games = evaluate_adoption_bar(2, 127, 0.03, Some(0.0), &[Some(3.0), Some(3.0)]);
        assert!(!few_games.met);
        assert!(!few_games.games_ok);

        let zero_se = evaluate_adoption_bar(2, 128, 0.0, Some(0.0), &[Some(3.0), Some(3.0)]);
        assert!(!zero_se.met);
        assert!(!zero_se.pooled_guards_ok);

        let no_pooled_z = evaluate_adoption_bar(2, 128, 0.03, None, &[Some(3.0), Some(3.0)]);
        assert!(!no_pooled_z.met);
        assert!(!no_pooled_z.pooled_guards_ok);

        let floor = evaluate_floor(2, 128, 0.4, &[Some(3.0), Some(3.0)]);
        assert!(!floor.met);
        assert_eq!(floor.classification, Classification::Missed);
        let bar = evaluate_adoption_bar(2, 128, 0.03, Some(0.0), &[Some(3.0), Some(3.0)]);
        assert!(bar.met);
    }

    #[test]
    fn report_json_schema_formulas_and_floor() {
        let report = sample_report();
        let json = report_json(&report).unwrap();
        assert!(!json.contains("NaN"));
        assert!(!json.contains("Infinity"));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let per_seed_z: Vec<Option<f64>> = report
            .per_seed
            .iter()
            .map(|seed| expected_adjusted_z(&seed.duel, &seed.seat))
            .collect();
        let pooled_mean = summarize(&report.duel).unwrap().mean;
        let floor = evaluate_floor(report.seeds.len(), report.games, pooled_mean, &per_seed_z);
        let line = non_inferiority_line(&floor, pooled_mean);
        assert_json_report(&report, &value, Some(&line));
        assert!(floor.met);
        assert_eq!(floor.classification, Classification::Met);
        assert_eq!(
            value["non_inferiority"]["classification"].as_str(),
            Some("met")
        );
        assert_eq!(value["adoption_bar"]["met"].as_bool(), Some(false));
        assert_eq!(value["platform"].as_str(), Some("io"));
        assert_eq!(value["games"].as_u64(), Some(128));
        assert_eq!(value["seeds"], serde_json::json!([5, 6]));
        assert_eq!(value["engines"]["first"].as_str(), Some("engines/first"));
        assert_eq!(value["engines"]["second"].as_str(), Some("engines/second"));
        assert_eq!(value["options"]["budget_first"].as_u64(), Some(150));
        assert_eq!(value["options"]["budget_second"], serde_json::Value::Null);
        assert_eq!(
            value["pooled"]["first"]["counts"]["b2b_clears"].as_u64(),
            Some(50)
        );
        assert_eq!(
            value["pooled"]["first"]["counts"]["b2b_breaks"].as_u64(),
            Some(5)
        );
        assert_eq!(
            value["pooled"]["first"]["counts"]["raw_attack"].as_u64(),
            Some(130)
        );
        assert_eq!(
            value["pooled"]["first"]["counts"]["pieces"].as_u64(),
            Some(100)
        );
        assert_eq!(
            value["pooled"]["second"]["counts"]["b2b_clears"].as_u64(),
            Some(50)
        );
        assert_eq!(
            value["pooled"]["second"]["counts"]["b2b_breaks"].as_u64(),
            Some(25)
        );
        assert_eq!(
            value["pooled"]["second"]["counts"]["raw_attack"].as_u64(),
            Some(150)
        );
        assert_eq!(
            value["pooled"]["second"]["counts"]["pieces"].as_u64(),
            Some(130)
        );
        assert_close(
            value["pooled"]["first"]["ratios"]["app"].as_f64().unwrap(),
            1.3,
            "pooled.first.app",
        );
        assert_close(
            value["pooled"]["first"]["ratios"]["bpp"].as_f64().unwrap(),
            0.5,
            "pooled.first.bpp",
        );
        assert_close(
            value["pooled"]["first"]["ratios"]["b2b_break"]
                .as_f64()
                .unwrap(),
            0.05,
            "pooled.first.b2b_break",
        );
    }

    #[test]
    fn report_json_theta_round_trip_is_bit_exact() {
        let first = vec![
            0.0,
            -0.0,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            1.0 / 3.0,
            f64::MAX,
            -1e-300,
        ];
        let second = vec![-1.0, 2.5, 123456789.12345679, -0.0];
        let mut meta = report_meta();
        meta.first_theta = first.clone();
        meta.second_theta = second.clone();
        let seed = seed_report_from_counts(
            5,
            vec![0.5],
            vec![0.5],
            SideCounts::default(),
            SideCounts::default(),
        );
        let report = assemble_report(meta, vec![5], 1, vec![seed]).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&report_json(&report).unwrap()).unwrap();
        for (key, expected) in [("first", &first), ("second", &second)] {
            let actual = value["thetas"][key].as_array().unwrap();
            assert_eq!(actual.len(), expected.len());
            for (actual, expected) in actual.iter().zip(expected) {
                assert_eq!(actual.as_f64().unwrap().to_bits(), expected.to_bits());
            }
        }
    }

    #[test]
    fn report_json_rejects_non_finite_values() {
        let mut report = sample_report();
        report.first_theta[0] = f64::NAN;
        assert!(report_json(&report)
            .unwrap_err()
            .to_string()
            .contains("non-finite"));

        let mut report = sample_report();
        report.second_theta[0] = f64::INFINITY;
        assert!(report_json(&report)
            .unwrap_err()
            .to_string()
            .contains("non-finite"));

        let mut report = sample_report();
        report.duel[0] = f64::NAN;
        assert!(report_json(&report)
            .unwrap_err()
            .to_string()
            .contains("non-finite"));

        let mut report = sample_report();
        report.per_seed[0].seat[0] = f64::INFINITY;
        assert!(report_json(&report)
            .unwrap_err()
            .to_string()
            .contains("non-finite"));
    }

    #[test]
    fn report_json_records_effective_engine_and_options() {
        let mut meta = report_meta();
        meta.engines = EngineBinaries::single(PathBuf::from("engines/only"));
        meta.options = MatchOptions {
            moves: 7,
            budget: 9,
            budget_first: None,
            budget_second: None,
        };
        meta.threads = 7;
        let seed = seed_report_from_counts(
            9,
            vec![0.5],
            vec![0.5],
            SideCounts::default(),
            SideCounts::default(),
        );
        let report = assemble_report(meta, vec![9], 1, vec![seed.clone()]).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&report_json(&report).unwrap()).unwrap();
        assert_json_report(&report, &value, None);
        assert_eq!(value["engines"]["first"].as_str(), Some("engines/only"));
        assert_eq!(value["engines"]["second"].as_str(), Some("engines/only"));
        assert_eq!(value["options"]["budget_first"], serde_json::Value::Null);
        assert_eq!(value["options"]["budget_second"], serde_json::Value::Null);
        assert_eq!(value["options"]["threads"].as_u64(), Some(7));

        let mut meta = report_meta();
        meta.engines = EngineBinaries::pair(
            PathBuf::from("engines/first"),
            PathBuf::from("engines/second"),
        );
        meta.options = MatchOptions {
            moves: 8,
            budget: 10,
            budget_first: Some(5),
            budget_second: Some(6),
        };
        meta.threads = 3;
        let report = assemble_report(meta, vec![9], 1, vec![seed]).unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&report_json(&report).unwrap()).unwrap();
        assert_json_report(&report, &value, None);
        assert_eq!(value["engines"]["first"].as_str(), Some("engines/first"));
        assert_eq!(value["engines"]["second"].as_str(), Some("engines/second"));
        assert_eq!(value["options"]["budget_first"].as_u64(), Some(5));
        assert_eq!(value["options"]["budget_second"].as_u64(), Some(6));
        assert_eq!(value["options"]["threads"].as_u64(), Some(3));
    }

    #[test]
    fn report_json_undefined_z_is_null_and_keeps_valid_json() {
        let mut meta = report_meta();
        meta.platform = Platform::Io;
        meta.options = MatchOptions {
            moves: 10,
            budget: 20,
            ..MatchOptions::default()
        };
        meta.threads = 2;
        let seed5 = seed_report_from_counts(
            5,
            scores(128, 0, 0),
            scores(0, 128, 0),
            SideCounts::default(),
            SideCounts::default(),
        );
        let seed6 = seed_report_from_counts(
            6,
            scores(42, 64, 22),
            scores(36, 68, 24),
            SideCounts::default(),
            SideCounts::default(),
        );
        let report = assemble_report(meta, vec![5, 6], 128, vec![seed5, seed6]).unwrap();
        let json = report_json(&report).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_json_report(&report, &value, None);
        assert!(value["per_seed"][0]["duel"]["z"].is_null());
        assert!(value["per_seed"][0]["seat_adjusted_z"].is_null());
        assert!(value["per_seed"][1]["seat_adjusted_z"].as_f64().is_some());
        assert!(value["pooled"]["min_seed_seat_adjusted_z"].is_null());
        assert!(value["adoption_bar"]["per_seed_seat_adjusted_z"][0].is_null());
        assert!(value["adoption_bar"]["per_seed_seat_adjusted_z"][1]
            .as_f64()
            .is_some());
        assert_eq!(value["adoption_bar"]["met"].as_bool(), Some(false));
        assert_eq!(value["non_inferiority"]["met"].as_bool(), Some(false));
        assert_eq!(
            value["non_inferiority"]["classification"].as_str(),
            Some("not evaluable")
        );
        let reasons: Vec<&str> = value["non_inferiority"]["reasons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|reason| reason.as_str().unwrap())
            .collect();
        assert!(reasons.contains(&"per_seed_seat_adjusted_z"));
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("report.json");
        write_report_json(&report, &path).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let written_value: serde_json::Value = serde_json::from_str(&written).unwrap();
        assert_eq!(written_value, value);
    }

    #[test]
    fn engine_compare_json_round_trips_default_and_file_thetas() {
        let Some(engine) = available_engine() else {
            eprintln!("skipping engine compare test: set HAIPA_ENGINE to a haipa_engine binary");
            return;
        };
        let handshake = probe_engine(&engine).unwrap();
        let defaults = handshake
            .platform(Platform::Toj)
            .unwrap()
            .default_theta
            .clone();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("theta.bin");
        let values: Vec<f64> = (0..defaults.len())
            .map(|index| (index as f64 - 17.0) / 13.0 + 1e-9 * index as f64)
            .collect();
        write_theta(&path, &values).unwrap();
        let loaded = resolve_theta(path.to_str().unwrap(), &defaults).unwrap();
        assert_eq!(loaded, values);
        let cases = [
            ("defaults", defaults.clone(), defaults.clone()),
            ("file-first", loaded.clone(), defaults.clone()),
            ("file-second", defaults.clone(), loaded.clone()),
        ];
        for (label, first_theta, second_theta) in cases {
            let recording = Arc::new(RecordingReporter::default());
            let reporter: Arc<dyn Reporter> = recording.clone();
            let mut config = base_config(engine.clone(), first_theta.clone(), second_theta.clone());
            config.games = 1;
            config.seeds = Some(vec![7]);
            config.match_options.moves = 4;
            config.match_options.budget = 1;
            config.reporter = reporter;
            let report = run(config).unwrap();
            assert_eq!(report.first_theta, first_theta, "{label}");
            assert_eq!(report.second_theta, second_theta, "{label}");
            let json = report_json(&report).unwrap();
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            let logs = recording.logs.lock().unwrap();
            let line = logs
                .iter()
                .find(|line| line.starts_with("non-inferiority: "))
                .unwrap_or_else(|| panic!("{label}: missing non-inferiority line"));
            assert_json_report(&report, &value, Some(line));
            for (key, expected) in [("first", &first_theta), ("second", &second_theta)] {
                let actual = value["thetas"][key].as_array().unwrap();
                assert_eq!(actual.len(), expected.len(), "{label} {key}");
                for (actual, expected) in actual.iter().zip(expected) {
                    assert_eq!(
                        actual.as_f64().unwrap().to_bits(),
                        expected.to_bits(),
                        "{label} {key}"
                    );
                }
            }
        }
    }

    #[cfg(unix)]
    fn mock_engine(directory: &tempfile::TempDir, name: &str, dim: usize) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = directory.path().join(name);
        let defaults = format!("[{}]", vec!["0.0"; dim].join(","));
        let platforms = format!(
            "[{{\"name\":\"toj\",\"theta_dim\":{dim},\"default_theta\":{defaults},\"board_width\":10,\"topout_height\":20}},{{\"name\":\"botris\",\"theta_dim\":{dim},\"default_theta\":{defaults},\"board_width\":10,\"topout_height\":null}},{{\"name\":\"io\",\"theta_dim\":{dim},\"default_theta\":{defaults},\"board_width\":10,\"topout_height\":null}}]"
        );
        let handshake = format!(
            "{{\"data\":{{\"protocol\":\"haipa-engine\",\"version\":4,\"engine\":{{\"name\":\"haipa-engine\",\"version\":\"0.1.0\"}},\"platforms\":{platforms}}}}}"
        );
        std::fs::write(
            &path,
            format!("#!/bin/sh\nread line\nprintf '%s\\n' '{handshake}'\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn theta_dim_validation_uses_each_side_engine() {
        let directory = tempfile::tempdir().unwrap();
        let first = mock_engine(&directory, "first_engine", 2);
        let second = mock_engine(&directory, "second_engine", 3);
        let mut config = base_config(first.clone(), vec![0.0, 0.0, 0.0], vec![0.0, 0.0, 0.0]);
        config.engines = EngineBinaries::pair(first.clone(), second.clone());
        let error = run(config).unwrap_err();
        assert!(
            error.to_string().contains("theta needs 2 values, got 3"),
            "{error}"
        );
        let mut config = base_config(first.clone(), vec![0.0, 0.0], vec![0.0, 0.0]);
        config.engines = EngineBinaries::pair(first, second);
        let error = run(config).unwrap_err();
        assert!(
            error.to_string().contains("theta needs 3 values, got 2"),
            "{error}"
        );
    }

    #[test]
    fn engine_compare_json_matches_report_and_reporter() {
        let Some(engine) = available_engine() else {
            eprintln!("skipping engine compare test: set HAIPA_ENGINE to a haipa_engine binary");
            return;
        };
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let recording = Arc::new(RecordingReporter::default());
        let reporter: Arc<dyn Reporter> = recording.clone();
        let mut config = base_config(engine, vec![0.1; dim], vec![0.0; dim]);
        config.games = 3;
        config.seeds = Some(vec![5, 6]);
        config.reporter = reporter;
        let report = run(config).unwrap();
        let json = report_json(&report).unwrap();
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        let logs = recording.logs.lock().unwrap();
        let line = logs
            .iter()
            .find(|line| line.starts_with("non-inferiority: "))
            .expect("non-inferiority line");
        assert_json_report(&report, &value, Some(line));
        assert_eq!(value["platform"].as_str(), Some("toj"));
        assert_eq!(value["games"].as_u64(), Some(3));
        assert_eq!(value["seeds"], serde_json::json!([5, 6]));
        assert_eq!(value["engines"]["second"], value["engines"]["first"]);
        assert_eq!(value["options"]["threads"].as_u64(), Some(1));
        assert_eq!(value["options"]["budget_first"], serde_json::Value::Null);
        assert_eq!(value["options"]["budget_second"], serde_json::Value::Null);
        assert!(logs.iter().any(|line| line.starts_with("metrics pooled: ")));
        assert!(value["pooled"]["first"]["counts"]
            .get("b2b_clears")
            .is_some());
        assert!(value["pooled"]["second"]["counts"]
            .get("b2b_breaks")
            .is_some());
    }

    #[test]
    fn engine_reporter_appends_new_lines_after_existing_output() {
        let Some(engine) = available_engine() else {
            eprintln!("skipping engine compare test: set HAIPA_ENGINE to a haipa_engine binary");
            return;
        };
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let recording = Arc::new(RecordingReporter::default());
        let reporter: Arc<dyn Reporter> = recording.clone();
        let mut config = base_config(engine, vec![0.1; dim], vec![0.0; dim]);
        config.games = 128;
        config.seeds = Some(vec![5, 6]);
        config.threads = 8;
        config.reporter = reporter;
        run(config).unwrap();
        let logs = recording.logs.lock().unwrap();
        let position = |prefix: &str| {
            logs.iter()
                .position(|line| line.starts_with(prefix))
                .unwrap_or_else(|| panic!("missing {prefix} in {logs:?}"))
        };
        let platform = position("platform=");
        let seed = position("seed 5:");
        let pooled = position("pooled:");
        let attack = position("attack per piece (no multiplier):");
        let verdict = position("verdict:");
        let bar = position("bar:");
        let metrics = position("metrics pooled:");
        let non_inferiority = position("non-inferiority:");
        assert!(platform < seed);
        assert!(seed < pooled);
        assert!(pooled < attack);
        assert!(attack < verdict);
        assert!(verdict < bar);
        assert!(bar < metrics);
        assert!(metrics < non_inferiority);
        assert_eq!(metrics, logs.len() - 2);
        assert_eq!(non_inferiority, logs.len() - 1);
        assert_eq!(
            logs[platform],
            "platform=toj seeds=[5 6] games=128 total=256"
        );
    }

    #[test]
    fn one_seed_still_logs_metrics_pooled_and_non_inferiority() {
        let Some(engine) = available_engine() else {
            eprintln!("skipping engine compare test: set HAIPA_ENGINE to a haipa_engine binary");
            return;
        };
        let handshake = probe_engine(&engine).unwrap();
        let dim = handshake.platform(Platform::Toj).unwrap().theta_dim;
        let recording = Arc::new(RecordingReporter::default());
        let reporter: Arc<dyn Reporter> = recording.clone();
        let mut config = base_config(engine, vec![0.1; dim], vec![0.0; dim]);
        config.reporter = reporter;
        let report = run(config).unwrap();
        let logs = recording.logs.lock().unwrap();
        assert!(logs.iter().any(|line| line.starts_with("metrics pooled: ")));
        assert!(logs
            .iter()
            .any(|line| line.starts_with("non-inferiority: ")));
        assert!(!logs.iter().any(|line| line.starts_with("pooled: ")));
        let value: serde_json::Value =
            serde_json::from_str(&report_json(&report).unwrap()).unwrap();
        assert_eq!(
            value["non_inferiority"]["classification"].as_str(),
            Some("not evaluable")
        );
        assert_eq!(value["non_inferiority"]["met"].as_bool(), Some(false));
    }
}
