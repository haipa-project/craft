use std::cmp::Ordering;

use anyhow::{bail, Result};
use rand::RngCore;
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::game::{score_result, MatchJob, MatchOptions, MatchResult};
use crate::platform::Platform;
use crate::progress::Table;

use super::formula::{ScoreFormula, ScoreMetrics};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Outcome {
    pub(crate) done: bool,
    pub(crate) score: f64,
    pub(crate) first_attack: u64,
    pub(crate) first_moves: u64,
    pub(crate) second_attack: u64,
    pub(crate) second_moves: u64,
    #[serde(default)]
    pub(crate) first_clear: u64,
    #[serde(default)]
    pub(crate) second_clear: u64,
    #[serde(default)]
    pub(crate) first_attack_value: u64,
    #[serde(default)]
    pub(crate) second_attack_value: u64,
    #[serde(default)]
    pub(crate) first_b2b: u64,
    #[serde(default)]
    pub(crate) second_b2b: u64,
    #[serde(default)]
    pub(crate) first_b2b_break: u64,
    #[serde(default)]
    pub(crate) second_b2b_break: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Anchor {
    pub(crate) theta: Vec<f64>,
    pub(crate) score: f64,
    pub(crate) app: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct SideStats {
    pub(crate) raw_attack: u64,
    pub(crate) attack: u64,
    pub(crate) moves: u64,
    pub(crate) clear: u64,
    pub(crate) b2b: u64,
    pub(crate) b2b_break: u64,
}

fn ratio(numerator: u64, denominator: u64) -> f64 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f64 / denominator as f64
    }
}

pub(crate) fn streak_metrics(matches: usize, wins: f64, stats: SideStats) -> ScoreMetrics {
    ScoreMetrics {
        winrate: if matches == 0 {
            0.0
        } else {
            wins / matches as f64
        },
        app: ratio(stats.raw_attack, stats.moves),
        apl: ratio(stats.attack, stats.clear),
        bpp: ratio(stats.b2b, stats.moves),
        b2b_break: ratio(stats.b2b_break, stats.moves),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Half {
    pub(crate) matches: usize,
    pub(crate) wins: f64,
    pub(crate) raw_attack: u64,
    pub(crate) attack: u64,
    pub(crate) pieces: u64,
    pub(crate) clear: u64,
    pub(crate) b2b: u64,
    pub(crate) b2b_break: u64,
}

impl Half {
    fn record(&mut self, score: f64, stats: SideStats) {
        self.matches += 1;
        self.wins += score;
        self.raw_attack += stats.raw_attack;
        self.attack += stats.attack;
        self.pieces += stats.moves;
        self.clear += stats.clear;
        self.b2b += stats.b2b;
        self.b2b_break += stats.b2b_break;
    }

    fn totals(&self) -> SideStats {
        SideStats {
            raw_attack: self.raw_attack,
            attack: self.attack,
            moves: self.pieces,
            clear: self.clear,
            b2b: self.b2b,
            b2b_break: self.b2b_break,
        }
    }

    pub(crate) fn metrics(&self) -> ScoreMetrics {
        streak_metrics(self.matches, self.wins, self.totals())
    }

    pub(crate) fn score(&self, formula: &ScoreFormula) -> Result<f64> {
        if self.matches == 0 {
            return Ok(0.0);
        }
        formula.evaluate(&self.metrics())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Row {
    pub(crate) matches: usize,
    pub(crate) wins: f64,
    pub(crate) raw_attack: u64,
    pub(crate) attack: u64,
    pub(crate) pieces: u64,
    pub(crate) clear: u64,
    pub(crate) b2b: u64,
    pub(crate) b2b_break: u64,
    pub(crate) halves: [Half; 2],
}

impl Row {
    fn record(&mut self, score: f64, stats: SideStats, half: usize) {
        self.matches += 1;
        self.wins += score;
        self.raw_attack += stats.raw_attack;
        self.attack += stats.attack;
        self.pieces += stats.moves;
        self.clear += stats.clear;
        self.b2b += stats.b2b;
        self.b2b_break += stats.b2b_break;
        self.halves[half].record(score, stats);
    }

    pub(crate) fn app(&self) -> f64 {
        ratio(self.raw_attack, self.pieces)
    }

    fn totals(&self) -> SideStats {
        SideStats {
            raw_attack: self.raw_attack,
            attack: self.attack,
            moves: self.pieces,
            clear: self.clear,
            b2b: self.b2b,
            b2b_break: self.b2b_break,
        }
    }

    pub(crate) fn metrics(&self) -> ScoreMetrics {
        streak_metrics(self.matches, self.wins, self.totals())
    }

    pub(crate) fn score(&self, formula: &ScoreFormula) -> Result<f64> {
        if self.matches == 0 {
            return Ok(0.0);
        }
        formula.evaluate(&self.metrics())
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct JobTarget {
    pub(crate) row: usize,
    pub(crate) flip: bool,
    pub(crate) mirror_row: usize,
    pub(crate) half: usize,
}

pub(crate) fn default_scales(center: &[f64], reference: &[f64]) -> Vec<f64> {
    let mut scales = Vec::with_capacity(center.len());
    for (index, &value) in center.iter().enumerate() {
        let mut scale = value.abs().max(0.1);
        if let Some(&reference_value) = reference.get(index) {
            scale = scale.max(reference_value.abs());
        }
        scales.push(scale);
    }
    scales
}

pub(crate) fn decode(point: &[f64], center: &[f64], scales: &[f64]) -> Result<Vec<f64>> {
    if point.len() != center.len() || scales.len() != center.len() {
        bail!("point, center and scales must have the same length");
    }
    let mut values = Vec::with_capacity(center.len());
    for index in 0..center.len() {
        let value = center[index] + scales[index] * point[index];
        if !value.is_finite() {
            bail!("candidate contains nonfinite parameters");
        }
        values.push(value);
    }
    Ok(values)
}

pub(crate) fn generation_anchors(
    generation: usize,
    anchor_limit: usize,
    population: usize,
    promote_cap: usize,
) -> usize {
    if generation == 0 || anchor_limit == 0 {
        return 0;
    }
    let admitted = if promote_cap == 0 {
        population
    } else {
        population.min(promote_cap)
    };
    let growth = (generation - 1).saturating_mul(admitted);
    anchor_limit.min(1usize.saturating_add(growth))
}

pub(crate) const ADAPTIVE_RELIABILITY_LOW: f64 = 0.5;

pub(crate) fn next_matches_per_anchor(
    current: usize,
    max_matches_per_anchor: usize,
    reliability: Option<f64>,
) -> usize {
    match reliability {
        Some(value) if value.is_finite() && value >= ADAPTIVE_RELIABILITY_LOW => current,
        _ => current.saturating_mul(2).min(max_matches_per_anchor),
    }
}

pub(crate) fn history_match_total(
    history: &[usize],
    population: usize,
    anchor_limit: usize,
    promote_cap: usize,
) -> Option<usize> {
    let mut total = 0usize;
    for (index, &matches_per_anchor) in history.iter().enumerate() {
        let generation = index + 1;
        let anchors = generation_anchors(generation, anchor_limit, population, promote_cap);
        let count = population
            .checked_mul(anchors)?
            .checked_mul(matches_per_anchor)?;
        total = total.checked_add(count)?;
    }
    Some(total)
}

pub(crate) fn evaluations(
    generations: usize,
    population: usize,
    anchor_limit: usize,
    matches_per_anchor: usize,
    promote_cap: usize,
) -> usize {
    if generations == 0 || anchor_limit == 0 {
        return 0;
    }
    let step = if promote_cap == 0 {
        population
    } else {
        population.min(promote_cap)
    };
    let saturating_generation = if step == 0 {
        u128::from(generations as u64)
    } else {
        let limit_minus_one = u128::from((anchor_limit - 1) as u64);
        let step_u128 = u128::from(step as u64);
        let generation_u128 = u128::from(generations as u64);
        let saturated_after = limit_minus_one.div_ceil(step_u128);
        let unsaturated = generation_u128.min(saturated_after);
        let rest = generation_u128 - unsaturated;
        unsaturated
            + step_u128 * unsaturated * unsaturated.saturating_sub(1) / 2
            + rest * u128::from(anchor_limit as u64)
    };
    let per_generation = u128::from(population as u64) * u128::from(matches_per_anchor as u64);
    let total = per_generation.saturating_mul(saturating_generation);
    total.min(usize::MAX as u128) as usize
}

pub(crate) fn seed_bytes(seed: u64) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    for index in (0..32).step_by(8) {
        bytes[index..index + 8].copy_from_slice(&seed.to_le_bytes());
    }
    bytes
}

pub(crate) fn make_seed_pairs(rng: &mut ChaCha8Rng, count: usize) -> Vec<[u64; 2]> {
    (0..count)
        .map(|_| [rng.next_u64(), rng.next_u64()])
        .collect()
}

pub(crate) fn build_jobs(
    platform: Platform,
    options: &MatchOptions,
    generation: usize,
    matches_per_anchor: usize,
    candidate_thetas: &[Vec<f64>],
    anchor_thetas: &[Vec<f64>],
    seeds: &[[u64; 2]],
) -> (Vec<MatchJob>, Vec<JobTarget>) {
    let population = candidate_thetas.len();
    let anchor_count = anchor_thetas.len();
    let matches_per_candidate = anchor_count * matches_per_anchor;
    let mut jobs = Vec::with_capacity(population * matches_per_candidate);
    let mut targets = Vec::with_capacity(population * matches_per_candidate);
    for (candidate, candidate_theta) in candidate_thetas.iter().enumerate() {
        for (anchor, anchor_theta) in anchor_thetas.iter().enumerate() {
            for round in 0..matches_per_anchor {
                let seed = seeds[anchor * matches_per_anchor + round];
                let first = (generation + round).is_multiple_of(2);
                let (theta_first, theta_second) = if first {
                    (candidate_theta.clone(), anchor_theta.clone())
                } else {
                    (anchor_theta.clone(), candidate_theta.clone())
                };
                jobs.push(MatchJob {
                    platform,
                    theta_first,
                    theta_second,
                    seed_first: seed[0],
                    seed_second: seed[1],
                    options: options.clone(),
                    label: format!("c{candidate:02} vs a{anchor:02}"),
                    ..MatchJob::default()
                });
                targets.push(JobTarget {
                    row: candidate,
                    flip: !first,
                    mirror_row: population + anchor,
                    half: if round >= matches_per_anchor / 2 {
                        1
                    } else {
                        0
                    },
                });
            }
        }
    }
    (jobs, targets)
}

impl Outcome {
    fn first_side(&self) -> SideStats {
        SideStats {
            raw_attack: self.first_attack,
            attack: self.first_attack_value,
            moves: self.first_moves,
            clear: self.first_clear,
            b2b: self.first_b2b,
            b2b_break: self.first_b2b_break,
        }
    }

    fn second_side(&self) -> SideStats {
        SideStats {
            raw_attack: self.second_attack,
            attack: self.second_attack_value,
            moves: self.second_moves,
            clear: self.second_clear,
            b2b: self.second_b2b,
            b2b_break: self.second_b2b_break,
        }
    }
}

pub(crate) fn outcome_of(result: &MatchResult) -> Outcome {
    Outcome {
        done: true,
        score: score_result(result),
        first_attack: result.first.raw_attack,
        first_moves: result.first.moves,
        second_attack: result.second.raw_attack,
        second_moves: result.second.moves,
        first_clear: result.first.clear,
        second_clear: result.second.clear,
        first_attack_value: result.first.attack,
        second_attack_value: result.second.attack,
        first_b2b: result.first.b2b,
        second_b2b: result.second.b2b,
        first_b2b_break: result.first.b2b_break,
        second_b2b_break: result.second.b2b_break,
    }
}

pub(crate) fn record_outcome(rows: &mut [Row], target: JobTarget, outcome: Outcome) {
    let (score, stats, mirror_score, mirror_stats) = if target.flip {
        (
            1.0 - outcome.score,
            outcome.second_side(),
            outcome.score,
            outcome.first_side(),
        )
    } else {
        (
            outcome.score,
            outcome.first_side(),
            1.0 - outcome.score,
            outcome.second_side(),
        )
    };
    rows[target.row].record(score, stats, target.half);
    rows[target.mirror_row].record(mirror_score, mirror_stats, target.half);
}

fn log_gamma(value: f64) -> f64 {
    const COEFFICIENTS: [f64; 9] = [
        0.999_999_999_999_809_9,
        676.5203681218851,
        -1259.1392167224028,
        771.323_428_777_653_1,
        -176.615_029_162_140_6,
        12.507343278686905,
        -0.13857109526572012,
        9.984_369_578_019_572e-6,
        1.5056327351493116e-7,
    ];
    let z = value - 1.0;
    let mut sum = COEFFICIENTS[0];
    for (index, &coefficient) in COEFFICIENTS.iter().enumerate().skip(1) {
        sum += coefficient / (z + index as f64);
    }
    let shifted = z + 7.5;
    0.5 * (2.0 * std::f64::consts::PI).ln() + (z + 0.5) * shifted.ln() - shifted + sum.ln()
}

pub(crate) fn null_ceiling(candidates: usize, games: usize) -> f64 {
    if candidates <= 1 || games == 0 {
        return 0.5;
    }
    let half = games / 2;
    let mut lower = vec![0.0; half + 1];
    let log_games = log_gamma(games as f64 + 1.0);
    let log_half = log_gamma(half as f64 + 1.0);
    let log_rest = log_gamma((games - half) as f64 + 1.0);
    let mut pmf = (log_games - games as f64 * std::f64::consts::LN_2 - log_half - log_rest).exp();
    let mut middle = 0.5;
    if games.is_multiple_of(2) {
        middle += 0.5 * pmf;
    }
    lower[half] = middle;
    let mut tail = 0.0;
    let mut wins = half as isize - 1;
    while wins >= 0 {
        tail += pmf;
        lower[wins as usize] = middle - tail;
        pmf *= (wins + 1) as f64 / (games as isize - wins) as f64;
        wins -= 1;
    }
    let mut total = 0.0;
    for wins in 1..=games {
        let position = wins - 1;
        let probability = if position <= half {
            lower[position]
        } else {
            1.0 - lower[games - position - 1]
        };
        total += 1.0 - probability.powf(candidates as f64);
    }
    total / games as f64
}

pub(crate) fn win_rate_z(win_rate: f64, games: usize) -> f64 {
    if games == 0 {
        return 0.0;
    }
    (win_rate - 0.5) / (0.25 / games as f64).sqrt()
}

pub(crate) fn ranks(values: &[f64]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&left, &right| {
        if values[left] < values[right] {
            Ordering::Less
        } else if values[left] > values[right] {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    let mut result = vec![0.0; values.len()];
    let mut position = 0;
    while position < order.len() {
        let mut end = position + 1;
        while end < order.len() && values[order[end]] == values[order[position]] {
            end += 1;
        }
        let average = (position + end + 1) as f64 / 2.0;
        for &index in &order[position..end] {
            result[index] = average;
        }
        position = end;
    }
    result
}

pub(crate) fn spearman(left: &[f64], right: &[f64]) -> (f64, bool) {
    if left.len() != right.len() || left.len() < 3 {
        return (0.0, false);
    }
    let left_ranks = ranks(left);
    let right_ranks = ranks(right);
    let mean = (left.len() + 1) as f64 / 2.0;
    let mut covariance = 0.0;
    let mut left_spread = 0.0;
    let mut right_spread = 0.0;
    for index in 0..left_ranks.len() {
        let left_offset = left_ranks[index] - mean;
        let right_offset = right_ranks[index] - mean;
        covariance += left_offset * right_offset;
        left_spread += left_offset * left_offset;
        right_spread += right_offset * right_offset;
    }
    if left_spread == 0.0 || right_spread == 0.0 {
        return (0.0, false);
    }
    (covariance / (left_spread * right_spread).sqrt(), true)
}

pub(crate) fn split_half(rows: &[Row], formula: &ScoreFormula) -> Result<(f64, f64, bool)> {
    let mut left = Vec::with_capacity(rows.len());
    let mut right = Vec::with_capacity(rows.len());
    for row in rows {
        if row.halves[0].matches == 0 || row.halves[1].matches == 0 {
            continue;
        }
        left.push(row.halves[0].score(formula)?);
        right.push(row.halves[1].score(formula)?);
    }
    let (rho, ok) = spearman(&left, &right);
    if !ok {
        return Ok((0.0, 0.0, false));
    }
    if rho <= -1.0 {
        return Ok((rho, 0.0, true));
    }
    Ok((rho, 2.0 * rho / (1.0 + rho), true))
}

pub(crate) fn reliability(rows: &[Row], formula: &ScoreFormula) -> Result<String> {
    let (_, corrected, ok) = split_half(rows, formula)?;
    Ok(if ok {
        format!("{corrected:.3}")
    } else {
        "na".to_string()
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn promote_anchors(
    pool: &[Anchor],
    pool_scores: &[f64],
    pool_apps: &[f64],
    candidate_scores: &[f64],
    candidate_apps: &[f64],
    candidate_thetas: &[Vec<f64>],
    candidate_limit: usize,
    limit: usize,
) -> Vec<Anchor> {
    struct Merged {
        anchor: Anchor,
        candidate: bool,
    }
    let mut merged: Vec<Merged> = Vec::with_capacity(pool.len() + candidate_scores.len());
    for (index, anchor) in pool.iter().enumerate() {
        merged.push(Merged {
            anchor: Anchor {
                theta: anchor.theta.clone(),
                score: pool_scores[index],
                app: pool_apps[index],
            },
            candidate: false,
        });
    }
    for (index, &score) in candidate_scores.iter().enumerate() {
        merged.push(Merged {
            anchor: Anchor {
                theta: candidate_thetas[index].clone(),
                score,
                app: candidate_apps[index],
            },
            candidate: true,
        });
    }
    merged.sort_by(|left, right| {
        if left.anchor.score > right.anchor.score {
            Ordering::Less
        } else if left.anchor.score < right.anchor.score {
            Ordering::Greater
        } else if left.anchor.app > right.anchor.app {
            Ordering::Less
        } else if left.anchor.app < right.anchor.app {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    let mut kept = Vec::with_capacity(limit.min(merged.len()));
    let mut admitted = 0;
    for entry in merged {
        if kept.len() == limit {
            break;
        }
        if entry.candidate {
            if candidate_limit > 0 && admitted >= candidate_limit {
                continue;
            }
            admitted += 1;
        }
        kept.push(entry.anchor);
    }
    kept
}

pub(crate) fn table(
    rows: &[Row],
    prefix: &str,
    expected: usize,
    formula: &ScoreFormula,
) -> Result<Table> {
    let mut scores: Vec<Option<f64>> = Vec::with_capacity(rows.len());
    for row in rows {
        if row.matches > 0 {
            scores.push(Some(row.score(formula)?));
        } else {
            scores.push(None);
        }
    }
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by(|&left_index, &right_index| {
        let left = &rows[left_index];
        let right = &rows[right_index];
        let left_score = scores[left_index];
        let right_score = scores[right_index];
        if left_score.is_some() != right_score.is_some() {
            return if left_score.is_some() {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        let (Some(left_score), Some(right_score)) = (left_score, right_score) else {
            return Ordering::Equal;
        };
        if left_score > right_score {
            Ordering::Less
        } else if left_score < right_score {
            Ordering::Greater
        } else if left.app() > right.app() {
            Ordering::Less
        } else if left.app() < right.app() {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    let mut out_rows = Vec::with_capacity(rows.len());
    for index in order {
        let row = &rows[index];
        let metrics = row.metrics();
        let metric = |value: Option<f64>, precision: usize| match value {
            Some(value) if value.is_finite() => format!("{value:.precision$}"),
            _ => "-".to_string(),
        };
        let win_rate = if row.matches > 0 {
            format!("{:.4}", metrics.winrate)
        } else {
            "-".to_string()
        };
        let app = metric((row.pieces > 0).then_some(metrics.app), 4);
        let apl = metric((row.clear > 0).then_some(metrics.apl), 4);
        let bpp = metric((row.pieces > 0).then_some(metrics.bpp), 4);
        let b2b_break = metric((row.pieces > 0).then_some(metrics.b2b_break), 4);
        let score = metric(scores[index], 6);
        out_rows.push(vec![
            format!("{prefix}{index:02}"),
            format!("{}/{}", row.matches, expected),
            win_rate,
            app,
            apl,
            bpp,
            b2b_break,
            score,
        ]);
    }
    Ok(Table {
        columns: vec![
            "candidate".to_string(),
            "matches".to_string(),
            "win rate".to_string(),
            "app".to_string(),
            "apl".to_string(),
            "bpp".to_string(),
            "b2b break".to_string(),
            "score".to_string(),
        ],
        rows: out_rows,
    })
}

fn trim_fraction(value: &str) -> String {
    if value.contains('.') {
        let trimmed = value.trim_end_matches('0');
        trimmed.trim_end_matches('.').to_string()
    } else {
        value.to_string()
    }
}

pub(crate) fn format_g(value: f64, precision: usize) -> String {
    if value.is_nan() {
        return "NaN".to_string();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Inf".to_string()
        } else {
            "+Inf".to_string()
        };
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0".to_string()
        } else {
            "0".to_string()
        };
    }
    let precision = precision.max(1);
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let abs = value.abs();
    let scientific = format!("{:.*e}", precision - 1, abs);
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("scientific notation has an exponent");
    let exponent: i32 = exponent.parse().expect("scientific exponent is an integer");
    if exponent < -4 || exponent >= precision as i32 {
        let trimmed = trim_fraction(mantissa);
        let exponent_sign = if exponent >= 0 { '+' } else { '-' };
        format!("{sign}{trimmed}e{exponent_sign}{:02}", exponent.abs())
    } else {
        let decimals = (precision as i32 - 1 - exponent).max(0) as usize;
        let fixed = format!("{:.*}", decimals, abs);
        format!("{sign}{}", trim_fraction(&fixed))
    }
}
