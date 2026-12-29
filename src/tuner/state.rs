use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use rand_chacha::ChaCha8Rng;
use serde::{Deserialize, Serialize};

use crate::cmaes;
use crate::game::MatchOptions;
use crate::platform::Platform;
use crate::theta::validate_theta;

use super::formula::{ScoreFormula, DEFAULT_SCORE_FORMULA};
use super::logic::{generation_anchors, history_match_total, Anchor, Outcome};
use super::{METHOD_CMAES, STATE_VERSION};

fn default_score_formula() -> String {
    DEFAULT_SCORE_FORMULA.to_string()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct TunerState {
    pub(crate) version: u32,
    pub(crate) method: String,
    pub(crate) platform: Platform,
    pub(crate) population: usize,
    pub(crate) anchors: usize,
    pub(crate) matches_per_anchor: usize,
    #[serde(default)]
    pub(crate) adaptive: bool,
    #[serde(default)]
    pub(crate) max_matches_per_anchor: usize,
    pub(crate) promote_cap: usize,
    pub(crate) position_start: f64,
    pub(crate) match_options: MatchOptions,
    #[serde(default = "default_score_formula")]
    pub(crate) score_formula: String,
    pub(crate) center: Vec<f64>,
    pub(crate) anchor: Vec<f64>,
    pub(crate) scales: Vec<f64>,
    pub(crate) evaluations: usize,
    pub(crate) training_rng: ChaCha8Rng,
    pub(crate) run: RunState,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RunState {
    pub(crate) optimizer: cmaes::State,
    pub(crate) offset: Vec<f64>,
    pub(crate) anchors: Vec<Anchor>,
    pub(crate) generation: usize,
    #[serde(default)]
    pub(crate) next_matches_per_anchor: usize,
    #[serde(default)]
    pub(crate) matches_per_anchor_history: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending: Option<Pending>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Pending {
    pub(crate) generation: usize,
    pub(crate) points: Vec<Vec<f64>>,
    pub(crate) anchors: Vec<Anchor>,
    pub(crate) seeds: Vec<[u64; 2]>,
    pub(crate) outcomes: Vec<Outcome>,
    #[serde(default)]
    pub(crate) matches_per_anchor: usize,
}

pub(crate) struct ExpectedState<'a> {
    pub(crate) platform: Platform,
    pub(crate) variant: cmaes::Variant,
    pub(crate) population: usize,
    pub(crate) anchors: usize,
    pub(crate) matches_per_anchor: usize,
    pub(crate) adaptive: bool,
    pub(crate) max_matches_per_anchor: usize,
    pub(crate) promote_cap: usize,
    pub(crate) position_start: f64,
    pub(crate) center: &'a [f64],
    pub(crate) match_options: &'a MatchOptions,
    pub(crate) score_formula: &'a str,
    pub(crate) dim: usize,
    pub(crate) generations: Option<usize>,
}

pub(crate) struct CheckpointContext {
    pub(crate) state_path: PathBuf,
    pub(crate) platform: Platform,
    pub(crate) population: usize,
    pub(crate) anchors: usize,
    pub(crate) matches_per_anchor: usize,
    pub(crate) adaptive: bool,
    pub(crate) max_matches_per_anchor: usize,
    pub(crate) generation_matches_per_anchor: usize,
    pub(crate) promote_cap: usize,
    pub(crate) position_start: f64,
    pub(crate) match_options: MatchOptions,
    pub(crate) score_formula: String,
    pub(crate) center: Vec<f64>,
    pub(crate) anchor: Vec<f64>,
    pub(crate) scales: Vec<f64>,
    pub(crate) optimizer: cmaes::State,
    pub(crate) training_rng: ChaCha8Rng,
    pub(crate) offset: Vec<f64>,
    pub(crate) pool: Vec<Anchor>,
    pub(crate) generation: usize,
    pub(crate) base_evaluations: usize,
    pub(crate) points: Vec<Vec<f64>>,
    pub(crate) seeds: Vec<[u64; 2]>,
    pub(crate) history: Vec<usize>,
}

impl CheckpointContext {
    pub(crate) fn build(&self, outcomes: &[Outcome], done_matches: usize) -> Result<TunerState> {
        let evaluations = self
            .base_evaluations
            .checked_add(done_matches)
            .context("tuner evaluations overflowed")?;
        let pending = Pending {
            generation: self.generation,
            points: self.points.clone(),
            anchors: self.pool.clone(),
            seeds: self.seeds.clone(),
            outcomes: outcomes.to_vec(),
            matches_per_anchor: self.generation_matches_per_anchor,
        };
        Ok(TunerState {
            version: STATE_VERSION,
            method: METHOD_CMAES.to_string(),
            platform: self.platform,
            population: self.population,
            anchors: self.anchors,
            matches_per_anchor: self.matches_per_anchor,
            adaptive: self.adaptive,
            max_matches_per_anchor: self.max_matches_per_anchor,
            promote_cap: self.promote_cap,
            position_start: self.position_start,
            match_options: self.match_options.clone(),
            score_formula: self.score_formula.clone(),
            center: self.center.clone(),
            anchor: self.anchor.clone(),
            scales: self.scales.clone(),
            evaluations,
            training_rng: self.training_rng.clone(),
            run: RunState {
                optimizer: self.optimizer.clone(),
                offset: self.offset.clone(),
                anchors: self.pool.clone(),
                generation: self.generation - 1,
                next_matches_per_anchor: self.generation_matches_per_anchor,
                matches_per_anchor_history: self.history.clone(),
                pending: Some(pending),
            },
        })
    }

    pub(crate) fn save(&self, outcomes: &[Outcome], done_matches: usize) -> Result<()> {
        let state = self.build(outcomes, done_matches)?;
        write_state(&self.state_path, &state)
    }
}

fn temporary_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".tmp");
    PathBuf::from(name)
}

pub(crate) fn state_exists(path: &Path) -> Result<bool> {
    match fs::metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("cannot inspect {}", path.display())),
    }
}

fn migrate_legacy_state(mut state: TunerState) -> TunerState {
    if state.adaptive {
        return state;
    }
    let base = state.matches_per_anchor;
    if state.run.matches_per_anchor_history.is_empty() && state.run.generation > 0 {
        state.run.matches_per_anchor_history = vec![base; state.run.generation];
    }
    if state.run.next_matches_per_anchor == 0 {
        state.run.next_matches_per_anchor = base;
    }
    if let Some(pending) = &mut state.run.pending {
        if pending.matches_per_anchor == 0 {
            pending.matches_per_anchor = base;
        }
    }
    state
}

pub(crate) fn read_state(path: &Path) -> Result<TunerState> {
    let data = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    let state: TunerState = serde_json::from_slice(&data)
        .with_context(|| format!("cannot parse tuner state {}", path.display()))?;
    Ok(migrate_legacy_state(state))
}

pub(crate) fn write_state(path: &Path, state: &TunerState) -> Result<()> {
    let data = serde_json::to_vec(state).context("cannot encode tuner state")?;
    let temporary = temporary_path(path);
    fs::write(&temporary, &data)
        .with_context(|| format!("cannot write {}", temporary.display()))?;
    fs::rename(&temporary, path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

fn check_theta(values: &[f64], dim: usize, label: &str) -> Result<()> {
    if let Err(error) = validate_theta(values, dim) {
        bail!("{label} {error}");
    }
    Ok(())
}

pub(crate) fn validate_state(state: &TunerState, expected: &ExpectedState) -> Result<usize> {
    if state.version != STATE_VERSION {
        bail!("state version {}, want {}", state.version, STATE_VERSION);
    }
    if state.method != METHOD_CMAES {
        bail!("state method {}, want {}", state.method, METHOD_CMAES);
    }
    if state.run.optimizer.variant != expected.variant {
        bail!(
            "state optimizer variant {}, want {}",
            state.run.optimizer.variant,
            expected.variant
        );
    }
    if state.population != expected.population {
        bail!(
            "state population {}, want {}",
            state.population,
            expected.population
        );
    }
    if state.anchors != expected.anchors {
        bail!("state anchors {}, want {}", state.anchors, expected.anchors);
    }
    if state.matches_per_anchor != expected.matches_per_anchor {
        bail!(
            "state matches per anchor {}, want {}",
            state.matches_per_anchor,
            expected.matches_per_anchor
        );
    }
    if state.adaptive != expected.adaptive {
        bail!(
            "state adaptive {}, want {}",
            state.adaptive,
            expected.adaptive
        );
    }
    if state.max_matches_per_anchor != expected.max_matches_per_anchor {
        bail!(
            "state max matches per anchor {}, want {}",
            state.max_matches_per_anchor,
            expected.max_matches_per_anchor
        );
    }
    if state.promote_cap != expected.promote_cap {
        bail!(
            "state promote cap {}, want {}",
            state.promote_cap,
            expected.promote_cap
        );
    }
    if state.platform != expected.platform {
        bail!(
            "state platform {}, want {}",
            state.platform,
            expected.platform
        );
    }
    if state.position_start != expected.position_start {
        bail!(
            "state position start {}, want {}",
            state.position_start,
            expected.position_start
        );
    }
    if state.center.as_slice() != expected.center {
        bail!("state center does not match the configured center");
    }
    if state.match_options != *expected.match_options {
        bail!("state match options do not match the configured match options");
    }
    let state_formula = ScoreFormula::parse(&state.score_formula)
        .with_context(|| format!("state score formula {:?} is invalid", state.score_formula))?;
    let expected_formula = ScoreFormula::parse(expected.score_formula)
        .context("configured score formula is invalid")?;
    if state_formula != expected_formula {
        bail!(
            "state score formula {:?}, want {:?}",
            state.score_formula,
            expected.score_formula
        );
    }
    if state.scales.len() != expected.dim {
        bail!("state scales have the wrong dimension");
    }
    if state
        .scales
        .iter()
        .any(|value| !value.is_finite() || *value <= 0.0)
    {
        bail!("state scales contain non-finite or non-positive values");
    }
    check_theta(&state.anchor, expected.dim, "state anchor")?;
    if state.run.optimizer.mean.len() != expected.dim {
        bail!(
            "state optimizer mean has {} values, want {}",
            state.run.optimizer.mean.len(),
            expected.dim
        );
    }
    if state.run.optimizer.population != expected.population {
        bail!(
            "state optimizer population {}, want {}",
            state.run.optimizer.population,
            expected.population
        );
    }
    if state.run.optimizer.gen < 0 || state.run.optimizer.gen as usize != state.run.generation {
        bail!(
            "state optimizer generation {} does not match run generation {}",
            state.run.optimizer.gen,
            state.run.generation
        );
    }
    if state.run.offset.len() != expected.dim {
        bail!("state offset has the wrong dimension");
    }
    if state.run.offset.iter().any(|value| !value.is_finite()) {
        bail!("state offset contains non-finite values");
    }
    let base_matches_per_anchor = expected.matches_per_anchor;
    let max_matches_per_anchor = expected.max_matches_per_anchor;
    let history = &state.run.matches_per_anchor_history;
    if history.len() != state.run.generation {
        bail!(
            "state matches per anchor history has {} entries, want {}",
            history.len(),
            state.run.generation
        );
    }
    let mut previous_matches_per_anchor = base_matches_per_anchor;
    for (index, &matches_per_anchor) in history.iter().enumerate() {
        if expected.adaptive {
            if matches_per_anchor < base_matches_per_anchor
                || matches_per_anchor > max_matches_per_anchor
            {
                bail!(
                    "state matches per anchor history {index} has {matches_per_anchor}, want {base_matches_per_anchor}..={max_matches_per_anchor}"
                );
            }
            if index == 0 {
                if matches_per_anchor != base_matches_per_anchor {
                    bail!(
                        "state initial matches per anchor {matches_per_anchor}, want {base_matches_per_anchor}"
                    );
                }
            } else if matches_per_anchor != previous_matches_per_anchor
                && matches_per_anchor
                    != previous_matches_per_anchor
                        .saturating_mul(2)
                        .min(max_matches_per_anchor)
            {
                bail!(
                    "state matches per anchor history {index} transitions {previous_matches_per_anchor} to {matches_per_anchor}"
                );
            }
        } else if matches_per_anchor != base_matches_per_anchor {
            bail!(
                "state matches per anchor history {index} has {matches_per_anchor}, want {base_matches_per_anchor}"
            );
        }
        previous_matches_per_anchor = matches_per_anchor;
    }
    let next_matches_per_anchor = state.run.next_matches_per_anchor;
    if expected.adaptive {
        if next_matches_per_anchor < base_matches_per_anchor
            || next_matches_per_anchor > max_matches_per_anchor
        {
            bail!(
                "state next matches per anchor {next_matches_per_anchor}, want {base_matches_per_anchor}..={max_matches_per_anchor}"
            );
        }
        if next_matches_per_anchor != previous_matches_per_anchor
            && next_matches_per_anchor
                != previous_matches_per_anchor
                    .saturating_mul(2)
                    .min(max_matches_per_anchor)
        {
            bail!(
                "state next matches per anchor {next_matches_per_anchor} does not follow {previous_matches_per_anchor}"
            );
        }
    } else if next_matches_per_anchor != base_matches_per_anchor {
        bail!(
            "state next matches per anchor {next_matches_per_anchor}, want {base_matches_per_anchor}"
        );
    }
    let Some(next_generation) = state.run.generation.checked_add(1) else {
        bail!("state generation is too large");
    };
    let expected_pool = generation_anchors(
        next_generation,
        expected.anchors,
        expected.population,
        expected.promote_cap,
    );
    if state.run.anchors.len() != expected_pool {
        bail!(
            "state anchor pool has {} anchors, want {}",
            state.run.anchors.len(),
            expected_pool
        );
    }
    for (index, anchor) in state.run.anchors.iter().enumerate() {
        check_theta(
            &anchor.theta,
            expected.dim,
            &format!("state anchor {index}"),
        )?;
        if !anchor.score.is_finite() || !anchor.app.is_finite() {
            bail!("state anchor {index} has non-finite metrics");
        }
    }
    let mut pending_done = 0usize;
    if let Some(pending) = &state.run.pending {
        if pending.generation != next_generation {
            bail!(
                "state pending generation {}, want {}",
                pending.generation,
                next_generation
            );
        }
        if let Some(limit) = expected.generations {
            if pending.generation > limit {
                bail!("state has an unfinished generation beyond the generation budget");
            }
        }
        if pending.points.len() != expected.population {
            bail!(
                "state pending points {}, want {}",
                pending.points.len(),
                expected.population
            );
        }
        for (index, point) in pending.points.iter().enumerate() {
            if point.len() != expected.dim {
                bail!(
                    "state pending point {index} has {} values, want {}",
                    point.len(),
                    expected.dim
                );
            }
            if point.iter().any(|value| !value.is_finite()) {
                bail!("state pending point {index} contains non-finite values");
            }
        }
        let pending_anchors = generation_anchors(
            pending.generation,
            expected.anchors,
            expected.population,
            expected.promote_cap,
        );
        if pending.anchors.len() != pending_anchors {
            bail!(
                "state pending anchors {}, want {}",
                pending.anchors.len(),
                pending_anchors
            );
        }
        for (index, anchor) in pending.anchors.iter().enumerate() {
            check_theta(
                &anchor.theta,
                expected.dim,
                &format!("state pending anchor {index}"),
            )?;
            if !anchor.score.is_finite() || !anchor.app.is_finite() {
                bail!("state pending anchor {index} has non-finite metrics");
            }
            if index >= state.run.anchors.len() || anchor.theta != state.run.anchors[index].theta {
                bail!("state pending anchor {index} does not match the saved anchor pool");
            }
        }
        if pending.matches_per_anchor != next_matches_per_anchor {
            bail!(
                "state pending matches per anchor {}, want {}",
                pending.matches_per_anchor,
                next_matches_per_anchor
            );
        }
        let expected_seeds = pending_anchors
            .checked_mul(pending.matches_per_anchor)
            .context("state pending seed count is too large")?;
        if pending.seeds.len() != expected_seeds {
            bail!(
                "state pending seeds {}, want {}",
                pending.seeds.len(),
                expected_seeds
            );
        }
        let expected_outcomes = expected
            .population
            .checked_mul(pending_anchors)
            .and_then(|value| value.checked_mul(pending.matches_per_anchor))
            .context("state pending outcome count is too large")?;
        if pending.outcomes.len() != expected_outcomes {
            bail!(
                "state pending outcomes {}, want {}",
                pending.outcomes.len(),
                expected_outcomes
            );
        }
        for (index, outcome) in pending.outcomes.iter().enumerate() {
            if !outcome.score.is_finite() || !(0.0..=1.0).contains(&outcome.score) {
                bail!(
                    "state pending outcome {index} has an invalid score {}",
                    outcome.score
                );
            }
        }
        pending_done = pending
            .outcomes
            .iter()
            .filter(|outcome| outcome.done)
            .count();
        let Some(base) = history_match_total(
            history,
            expected.population,
            expected.anchors,
            expected.promote_cap,
        ) else {
            bail!("state evaluations overflow");
        };
        let Some(want) = base.checked_add(pending_done) else {
            bail!("state evaluations overflow");
        };
        if state.evaluations != want {
            bail!(
                "state evaluations {}, want {} for the unfinished generation",
                state.evaluations,
                want
            );
        }
    } else {
        let Some(want) = history_match_total(
            history,
            expected.population,
            expected.anchors,
            expected.promote_cap,
        ) else {
            bail!("state evaluations overflow");
        };
        if state.evaluations != want {
            bail!("state evaluations {}, want {}", state.evaluations, want);
        }
    }
    Ok(pending_done)
}
