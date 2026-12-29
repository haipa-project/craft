use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use rand::RngCore;

use super::formula::ScoreFormula;
use super::logic::{
    build_jobs, decode, default_scales, evaluations, format_g, generation_anchors,
    history_match_total, make_seed_pairs, next_matches_per_anchor, null_ceiling, outcome_of,
    promote_anchors, record_outcome, reliability, seed_bytes, spearman, split_half, table,
    win_rate_z, Anchor, Half, JobTarget, Outcome, Row,
};
use super::state::{
    read_state, validate_state, write_state, CheckpointContext, ExpectedState, Pending, RunState,
    TunerState,
};
use super::*;
use crate::cmaes::Optimizer;
use crate::engine::probe_engine;
use crate::game::{MatchOptions, MatchResult, PlayerResult};
use crate::progress::DiscardReporter;
use crate::theta::read_theta;

type StateMutation = Box<dyn Fn(&mut TunerState)>;
type ConfigMutation = Box<dyn Fn(&mut TunerConfig)>;

const DIM: usize = 3;
const POP: usize = 4;
const LIMIT: usize = 2;
const MPA: usize = 1;
const CAP: usize = 0;
const SIGMA: f64 = 0.3;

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

fn default_formula() -> ScoreFormula {
    ScoreFormula::parse(DEFAULT_SCORE_FORMULA).unwrap()
}

fn match_result(first: PlayerResult, second: PlayerResult) -> MatchResult {
    MatchResult { first, second }
}

fn sample_center() -> Vec<f64> {
    vec![1.0, 2.0, 3.0]
}

fn sample_state() -> TunerState {
    let center = sample_center();
    let mut rng = make_training_rng(1);
    let optimizer_seed = seed_bytes(rng.next_u64());
    let mut optimizer = Optimizer::new(DIM, SIGMA, POP, optimizer_seed).unwrap();
    let points: Vec<Vec<f64>> = (0..POP).map(|_| optimizer.ask()).collect();
    let anchor = Anchor {
        theta: center.clone(),
        score: -1.0,
        app: 0.0,
    };
    let anchor_pool = vec![anchor.clone()];
    let seeds = make_seed_pairs(&mut rng, anchor_pool.len() * MPA);
    let outcomes = vec![Outcome::default(); POP * anchor_pool.len() * MPA];
    TunerState {
        version: STATE_VERSION,
        method: METHOD_CMAES.to_string(),
        platform: Platform::Toj,
        population: POP,
        anchors: LIMIT,
        matches_per_anchor: MPA,
        adaptive: false,
        max_matches_per_anchor: 0,
        promote_cap: CAP,
        position_start: SIGMA,
        match_options: MatchOptions::default(),
        score_formula: DEFAULT_SCORE_FORMULA.to_string(),
        center: center.clone(),
        anchor: center.clone(),
        scales: default_scales(&center, &center),
        evaluations: 0,
        training_rng: rng,
        run: RunState {
            optimizer: optimizer.save_state(),
            offset: vec![0.0; DIM],
            anchors: anchor_pool.clone(),
            generation: 0,
            next_matches_per_anchor: MPA,
            matches_per_anchor_history: Vec::new(),
            pending: Some(Pending {
                generation: 1,
                points,
                anchors: anchor_pool,
                seeds,
                outcomes,
                matches_per_anchor: MPA,
            }),
        },
    }
}

fn sample_expected<'a>(center: &'a [f64], options: &'a MatchOptions) -> ExpectedState<'a> {
    ExpectedState {
        platform: Platform::Toj,
        variant: crate::cmaes::Variant::Full,
        population: POP,
        anchors: LIMIT,
        matches_per_anchor: MPA,
        adaptive: false,
        max_matches_per_anchor: 0,
        promote_cap: CAP,
        position_start: SIGMA,
        center,
        match_options: options,
        score_formula: DEFAULT_SCORE_FORMULA,
        dim: DIM,
        generations: Some(2),
    }
}

fn half_row(attack_first: u64, attack_second: u64) -> Row {
    Row {
        matches: 2,
        halves: [
            Half {
                matches: 1,
                wins: 1.0,
                raw_attack: attack_first,
                pieces: 1,
                ..Half::default()
            },
            Half {
                matches: 1,
                wins: 1.0,
                raw_attack: attack_second,
                pieces: 1,
                ..Half::default()
            },
        ],
        ..Row::default()
    }
}

#[test]
fn default_scales_uses_center_reference_and_floor() {
    let scales = default_scales(&[2.0, -0.05, 0.0], &[0.0, 0.0, 0.0]);
    assert_eq!(scales, vec![2.0, 0.1, 0.1]);
    let zero = default_scales(&[0.0, 0.0, 0.0], &[5.0, -3.0, 0.0]);
    assert_eq!(zero, vec![5.0, 3.0, 0.1]);
    let short_reference = default_scales(&[0.0, 2.0], &[4.0]);
    assert_eq!(short_reference, vec![4.0, 2.0]);
}

#[test]
fn decode_applies_center_and_scales_and_rejects_nonfinite() {
    let values = decode(&[1.0, -1.0, 2.0], &[2.0, -0.25, 0.25], &[2.0, 0.25, 0.25]).unwrap();
    assert_eq!(values, vec![4.0, -0.5, 0.75]);
    let zero = decode(&[0.0, 0.0, 0.0], &[2.0, -0.25, 0.25], &[2.0, 0.25, 0.25]).unwrap();
    assert_eq!(zero, vec![2.0, -0.25, 0.25]);
    assert!(decode(&[1.0], &[0.0, 0.0], &[1.0, 1.0]).is_err());
    assert!(decode(&[f64::INFINITY], &[0.0], &[1.0]).is_err());
    assert!(decode(&[1.0], &[0.0], &[1.0, 2.0]).is_err());
}

#[test]
fn training_rng_and_seed_pairs_are_deterministic() {
    let mut first = make_training_rng(1);
    let mut second = make_training_rng(1);
    let mut other = make_training_rng(2);
    let pairs = make_seed_pairs(&mut first, 3);
    assert_eq!(pairs, make_seed_pairs(&mut second, 3));
    assert_ne!(pairs, make_seed_pairs(&mut other, 3));
    assert_eq!(
        make_seed_pairs(&mut make_training_rng(1), 2),
        pairs[..2].to_vec()
    );
    let bytes = seed_bytes(0x0102030405060708);
    assert_eq!(&bytes[..8], &[8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(&bytes[8..16], &bytes[..8]);
    assert_eq!(&bytes[16..24], &bytes[..8]);
    assert_eq!(&bytes[24..32], &bytes[..8]);
}

#[test]
fn generation_anchors_uses_actual_capped_growth() {
    let cases = [
        (1, 8, 16, 0, 1),
        (2, 8, 16, 0, 8),
        (5, 8, 16, 0, 8),
        (1, 1, 16, 0, 1),
        (2, 1, 16, 0, 1),
        (2, 64, 16, 0, 17),
        (3, 64, 16, 0, 33),
        (4, 64, 16, 0, 49),
        (5, 64, 16, 0, 64),
        (6, 64, 16, 0, 64),
        (2, 32, 16, 0, 17),
        (3, 32, 16, 0, 32),
        (0, 8, 16, 0, 0),
        (1, 8, 16, 2, 1),
        (2, 8, 16, 2, 3),
        (3, 8, 16, 2, 5),
        (4, 8, 16, 2, 7),
        (5, 8, 16, 2, 8),
        (6, 8, 16, 2, 8),
        (2, 64, 16, 1, 2),
        (3, 64, 16, 1, 3),
        (31, 64, 16, 1, 31),
        (32, 64, 16, 1, 32),
        (33, 64, 16, 1, 33),
    ];
    for (generation, limit, population, promote_cap, want) in cases {
        assert_eq!(
            generation_anchors(generation, limit, population, promote_cap),
            want,
            "generation {generation} limit {limit} population {population} cap {promote_cap}"
        );
    }
}

#[test]
fn evaluations_uses_actual_anchor_counts() {
    let cases = [
        (0, 16, 8, 8, 0, 0),
        (1, 16, 8, 8, 0, 128),
        (3, 16, 8, 8, 0, 2176),
        (2, 4, 1, 2, 0, 16),
        (4, 2, 64, 1, 0, 32),
        (3, 16, 64, 1, 2, 144),
        (2, 19, 3, 1, 1, 57),
        (3, 20, 8, 8, 2, 1440),
        (4, 16, 3, 1, 1, 16 * (1 + 2 + 3 + 3)),
    ];
    for (generations, population, limit, mpa, cap, want) in cases {
        assert_eq!(
            evaluations(generations, population, limit, mpa, cap),
            want,
            "{generations} generations of {population} x {limit} x {mpa} cap {cap}"
        );
    }
}

#[test]
fn adaptive_reevaluation_doubles_until_max_and_stays_when_reliable() {
    assert_eq!(next_matches_per_anchor(2, 8, Some(0.9)), 2);
    assert_eq!(next_matches_per_anchor(2, 8, Some(0.5)), 2);
    assert_eq!(next_matches_per_anchor(2, 8, Some(0.49)), 4);
    assert_eq!(next_matches_per_anchor(2, 8, None), 4);
    assert_eq!(next_matches_per_anchor(4, 8, Some(f64::NAN)), 8);
    assert_eq!(next_matches_per_anchor(4, 8, Some(f64::INFINITY)), 8);
    assert_eq!(next_matches_per_anchor(6, 8, Some(0.0)), 8);
    assert_eq!(next_matches_per_anchor(8, 8, Some(-1.0)), 8);
    assert_eq!(next_matches_per_anchor(8, 8, Some(0.9)), 8);
}

#[test]
fn history_match_total_matches_generation_anchor_growth() {
    assert_eq!(history_match_total(&[], 4, 2, 0), Some(0));
    assert_eq!(
        history_match_total(&[1], 4, 2, 0),
        Some(4 * generation_anchors(1, 2, 4, 0))
    );
    assert_eq!(
        history_match_total(&[2, 4, 2], 4, 2, 0),
        Some(
            4 * generation_anchors(1, 2, 4, 0) * 2
                + 4 * generation_anchors(2, 2, 4, 0) * 4
                + 4 * generation_anchors(3, 2, 4, 0) * 2
        )
    );
    assert_eq!(history_match_total(&[1, 1], 2, 3, 1), Some(2 + 4));
    assert_eq!(history_match_total(&[usize::MAX], 2, 2, 0), None);
}

#[test]
fn null_ceiling_matches_reference() {
    let cases = [
        (19, 64, 0.6148),
        (20, 8, 0.8178),
        (152, 64, 0.6644),
        (20, 2, 0.9984),
        (1, 64, 0.5),
        (19, 0, 0.5),
    ];
    for (candidates, games, want) in cases {
        let got = null_ceiling(candidates, games);
        assert!(
            (got - want).abs() <= 1e-4,
            "ceiling({candidates}, {games}) = {got:.6}, want {want:.4}"
        );
    }
}

#[test]
fn win_rate_z_matches_reference() {
    let cases = [
        (0.5, 64, 0.0),
        (0.625, 64, 2.0),
        (0.671, 64, 2.736),
        (0.5, 0, 0.0),
    ];
    for (win_rate, games, want) in cases {
        let got = win_rate_z(win_rate, games);
        assert!(
            (got - want).abs() <= 1e-9,
            "z({win_rate}, {games}) = {got:.6}, want {want:.6}"
        );
    }
}

#[test]
fn spearman_matches_reference_with_ties_and_errors() {
    let cases: [(&[f64], &[f64], f64, bool); 8] = [
        (&[1.0, 2.0, 3.0, 4.0], &[1.0, 2.0, 4.0, 3.0], 0.8, true),
        (&[1.0, 2.0, 3.0, 4.0], &[4.0, 3.0, 2.0, 1.0], -1.0, true),
        (&[1.0, 2.0, 3.0], &[1.0, 2.0, 3.0], 1.0, true),
        (&[1.0, 1.0, 2.0, 3.0], &[1.0, 1.0, 2.0, 3.0], 1.0, true),
        (&[1.0, 1.0, 2.0], &[1.0, 2.0, 2.0], 0.5, true),
        (&[1.0, 2.0], &[1.0, 2.0], 0.0, false),
        (&[1.0, 1.0, 1.0], &[1.0, 2.0, 3.0], 0.0, false),
        (&[1.0, 2.0, 3.0], &[1.0, 2.0], 0.0, false),
    ];
    for (left, right, want, want_ok) in cases {
        let (got, ok) = spearman(left, right);
        assert_eq!(ok, want_ok, "spearman({left:?}, {right:?}) ok");
        if want_ok {
            assert!(
                (got - want).abs() <= 1e-9,
                "spearman({left:?}, {right:?}) = {got:.6}, want {want:.6}"
            );
        }
    }
}

#[test]
fn split_half_matches_reference() {
    let agreeing = vec![
        half_row(0, 0),
        half_row(1, 1),
        half_row(2, 2),
        half_row(3, 3),
    ];
    let (rho, corrected, ok) = split_half(&agreeing, &default_formula()).unwrap();
    assert!(ok && (rho - 1.0).abs() <= 1e-9 && (corrected - 1.0).abs() <= 1e-9);
    let reversed = vec![
        half_row(0, 3),
        half_row(1, 2),
        half_row(2, 1),
        half_row(3, 0),
    ];
    let (rho, corrected, ok) = split_half(&reversed, &default_formula()).unwrap();
    assert!(ok && (rho + 1.0).abs() <= 1e-9 && corrected == 0.0);
    let partial = vec![
        half_row(0, 0),
        half_row(1, 2),
        half_row(2, 3),
        half_row(3, 1),
    ];
    let (rho, corrected, ok) = split_half(&partial, &default_formula()).unwrap();
    assert!(ok && (rho - 0.4).abs() <= 1e-9 && (corrected - 2.0 * 0.4 / 1.4).abs() <= 1e-9);
    let missing = vec![
        half_row(0, 0),
        half_row(1, 1),
        Row {
            matches: 1,
            ..Row::default()
        },
    ];
    assert!(!split_half(&missing, &default_formula()).unwrap().2);
    assert!(
        !split_half(&[half_row(0, 0), half_row(1, 1)], &default_formula())
            .unwrap()
            .2
    );
    assert_eq!(reliability(&agreeing, &default_formula()).unwrap(), "1.000");
    assert_eq!(reliability(&partial, &default_formula()).unwrap(), "0.571");
    assert_eq!(reliability(&missing, &default_formula()).unwrap(), "na");
    assert_eq!(reliability(&reversed, &default_formula()).unwrap(), "0.000");
}

#[test]
fn record_outcome_updates_row_and_mirror_halves() {
    let mut rows = vec![Row::default(); 3];
    let target = JobTarget {
        row: 0,
        flip: false,
        mirror_row: 2,
        half: 1,
    };
    let outcome = Outcome {
        done: true,
        score: 1.0,
        first_attack: 6,
        first_moves: 4,
        second_attack: 2,
        second_moves: 4,
        ..Outcome::default()
    };
    record_outcome(&mut rows, target, outcome);
    assert_eq!(
        (
            rows[0].matches,
            rows[0].wins,
            rows[0].raw_attack,
            rows[0].pieces
        ),
        (1, 1.0, 6, 4)
    );
    assert_eq!(rows[0].halves[0].matches, 0);
    assert_eq!(
        (
            rows[0].halves[1].matches,
            rows[0].halves[1].wins,
            rows[0].halves[1].raw_attack,
            rows[0].halves[1].pieces
        ),
        (1, 1.0, 6, 4)
    );
    assert_eq!(
        (
            rows[2].matches,
            rows[2].wins,
            rows[2].raw_attack,
            rows[2].pieces
        ),
        (1, 0.0, 2, 4)
    );
    assert_eq!(rows[2].halves[1].raw_attack, 2);
    let flipped = JobTarget {
        row: 0,
        flip: true,
        mirror_row: 2,
        half: 0,
    };
    record_outcome(&mut rows, flipped, outcome);
    assert_eq!((rows[0].wins, rows[0].raw_attack), (1.0, 8));
    assert_eq!(
        (rows[0].halves[0].wins, rows[0].halves[0].raw_attack),
        (0.0, 2)
    );
    assert_eq!((rows[2].wins, rows[2].raw_attack), (1.0, 8));
    assert_eq!(
        (rows[2].halves[0].wins, rows[2].halves[0].raw_attack),
        (1.0, 6)
    );
}

#[test]
fn outcome_mirror_and_app_table() {
    let mut rows = vec![Row::default(); 2];
    let short = Outcome {
        done: true,
        score: 1.0,
        first_attack: 102,
        first_moves: 60,
        ..Outcome::default()
    };
    let long = Outcome {
        done: true,
        score: 0.0,
        first_attack: 200,
        first_moves: 400,
        ..Outcome::default()
    };
    let target = JobTarget {
        row: 0,
        flip: false,
        mirror_row: 1,
        half: 0,
    };
    record_outcome(&mut rows, target, short);
    record_outcome(&mut rows, target, long);
    assert_eq!((rows[0].raw_attack, rows[0].pieces), (302, 460));
    let app_table = table(&rows, "c", 2, &default_formula()).unwrap();
    assert_eq!(
        app_table.rows[0],
        vec!["c00", "2/2", "0.5000", "0.6565", "-", "0.0000", "0.0000", "1.156522"]
    );
    let result = match_result(player(20, 10, 4, 5, false), player(8, 4, 1, 2, true));
    let outcome = outcome_of(&result);
    assert!(outcome.done);
    assert_eq!(outcome.score, 1.0);
    assert_eq!(
        (
            outcome.first_attack,
            outcome.first_moves,
            outcome.second_attack,
            outcome.second_moves
        ),
        (10, 5, 4, 2)
    );
    let mut rows = vec![Row::default(); 2];
    let seat_target = JobTarget {
        row: 0,
        flip: false,
        mirror_row: 1,
        half: 0,
    };
    record_outcome(&mut rows, seat_target, outcome);
    record_outcome(
        &mut rows,
        JobTarget {
            flip: true,
            ..seat_target
        },
        outcome,
    );
    assert_eq!(
        (
            rows[0].matches,
            rows[0].wins,
            rows[0].pieces,
            rows[0].raw_attack
        ),
        (2, 1.0, 7, 14)
    );
    let seat_table = table(&rows, "c", 2, &default_formula()).unwrap();
    assert_eq!(
        seat_table.rows[0],
        vec!["c00", "2/2", "0.5000", "2.0000", "5.6000", "0.0000", "0.0000", "2.500000"]
    );
}

#[test]
fn record_anchor_mirror_outcome() {
    let mut rows = vec![Row::default(); 2];
    let outcome = Outcome {
        done: true,
        score: 1.0,
        first_attack: 10,
        first_moves: 5,
        second_attack: 4,
        second_moves: 2,
        ..Outcome::default()
    };
    let target = JobTarget {
        row: 0,
        flip: true,
        mirror_row: 1,
        half: 0,
    };
    record_outcome(&mut rows, target, outcome);
    assert_eq!(
        (
            rows[0].matches,
            rows[0].wins,
            rows[0].raw_attack,
            rows[0].pieces
        ),
        (1, 0.0, 4, 2)
    );
    assert_eq!(
        (
            rows[1].matches,
            rows[1].wins,
            rows[1].raw_attack,
            rows[1].pieces
        ),
        (1, 1.0, 10, 5)
    );
}

#[test]
fn table_formats_rows_and_sorts_by_score_and_app() {
    let rows = vec![
        Row::default(),
        Row {
            matches: 2,
            wins: 1.0,
            raw_attack: 4,
            pieces: 2,
            ..Row::default()
        },
    ];
    let first_table = table(&rows, "c", 2, &default_formula()).unwrap();
    assert_eq!(
        first_table.columns,
        vec![
            "candidate",
            "matches",
            "win rate",
            "app",
            "apl",
            "bpp",
            "b2b break",
            "score"
        ]
    );
    assert_eq!(first_table.rows.len(), 2);
    assert_eq!(
        first_table.rows[0],
        vec!["c01", "2/2", "0.5000", "2.0000", "-", "0.0000", "0.0000", "2.500000"]
    );
    assert_eq!(
        first_table.rows[1],
        vec!["c00", "0/2", "-", "-", "-", "-", "-", "-"]
    );
    let rows = vec![
        Row {
            matches: 2,
            wins: 2.0,
            raw_attack: 2,
            pieces: 2,
            ..Row::default()
        },
        Row {
            matches: 2,
            wins: 1.0,
            raw_attack: 6,
            pieces: 2,
            ..Row::default()
        },
        Row::default(),
        Row {
            matches: 2,
            wins: 1.0,
            raw_attack: 2,
            pieces: 2,
            ..Row::default()
        },
        Row {
            matches: 2,
            wins: 1.0,
            raw_attack: 4,
            pieces: 2,
            ..Row::default()
        },
    ];
    let scored_table = table(&rows, "c", 4, &default_formula()).unwrap();
    let labels: Vec<&str> = scored_table
        .rows
        .iter()
        .map(|row| row[0].as_str())
        .collect();
    assert_eq!(labels, vec!["c01", "c04", "c00", "c03", "c02"]);
    let rows = vec![
        Row {
            matches: 2,
            wins: 0.0,
            raw_attack: 1,
            pieces: 2,
            ..Row::default()
        },
        Row {
            matches: 2,
            wins: 1.0,
            raw_attack: 1,
            pieces: 2,
            ..Row::default()
        },
        Row {
            matches: 2,
            wins: 0.0,
            raw_attack: 4,
            pieces: 2,
            ..Row::default()
        },
    ];
    let zero_win_table = table(&rows, "a", 2, &default_formula()).unwrap();
    let labels: Vec<&str> = zero_win_table
        .rows
        .iter()
        .map(|row| row[0].as_str())
        .collect();
    assert_eq!(labels, vec!["a02", "a01", "a00"]);
}

#[test]
fn jobs_assign_seats_seeds_labels_and_halves() {
    let options = MatchOptions {
        moves: 7,
        budget: 123,
        ..MatchOptions::default()
    };
    let candidates = vec![vec![1.0, 1.5], vec![2.0, 2.5]];
    let anchors = vec![vec![3.0, 3.5], vec![4.0, 4.5]];
    let seeds = vec![
        [10, 11],
        [20, 21],
        [30, 31],
        [40, 41],
        [50, 51],
        [60, 61],
        [70, 71],
        [80, 81],
    ];
    let (jobs, targets) = build_jobs(Platform::Toj, &options, 1, 4, &candidates, &anchors, &seeds);
    assert_eq!(jobs.len(), 2 * 2 * 4);
    assert_eq!(targets.len(), jobs.len());
    let first = &jobs[0];
    assert_eq!(first.platform, Platform::Toj);
    assert_eq!(first.options, options);
    assert_eq!(first.seed_first, 10);
    assert_eq!(first.seed_second, 11);
    assert_eq!(first.theta_first, anchors[0]);
    assert_eq!(first.theta_second, candidates[0]);
    assert_eq!(first.label, "c00 vs a00");
    assert_eq!(
        targets[0],
        JobTarget {
            row: 0,
            flip: true,
            mirror_row: 2,
            half: 0
        }
    );
    assert_eq!(jobs[1].seed_first, 20);
    assert_eq!(jobs[1].theta_first, candidates[0]);
    assert_eq!(jobs[1].theta_second, anchors[0]);
    assert!(!targets[1].flip);
    assert_eq!(targets[2].half, 1);
    assert_eq!(targets[3].half, 1);
    assert_eq!(jobs[4].seed_first, 50);
    assert_eq!(jobs[4].label, "c00 vs a01");
    assert_eq!(targets[4].mirror_row, 3);
    assert_eq!(jobs[8].seed_first, 10);
    assert_eq!(jobs[8].label, "c01 vs a00");
    assert_eq!(targets[8].row, 1);
    assert_eq!(targets[8].mirror_row, 2);
    assert_eq!(jobs[8].theta_first, anchors[0]);
    assert_eq!(jobs[8].theta_second, candidates[1]);
    assert_eq!(jobs[12].label, "c01 vs a01");
    assert_eq!(targets[12].mirror_row, 3);
    let (second_jobs, _) = build_jobs(Platform::Toj, &options, 2, 4, &candidates, &anchors, &seeds);
    assert_eq!(second_jobs[0].theta_first, candidates[0]);
    assert_eq!(second_jobs[0].theta_second, anchors[0]);
    let one_round = build_jobs(
        Platform::Toj,
        &options,
        1,
        1,
        &candidates[..1],
        &anchors[..1],
        &seeds[..1],
    )
    .0;
    assert_eq!(one_round.len(), 1);
}

#[test]
fn promote_anchors_orders_caps_and_clones() {
    let pool = vec![Anchor {
        theta: vec![0.0],
        score: -1.0,
        app: 0.0,
    }];
    let thetas = vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0]];
    let scores = vec![0.5, 0.9, 0.1, 0.9];
    let apps = vec![1.0, 2.0, 3.0, 2.0];
    let anchors = promote_anchors(&pool, &[0.4], &[1.0], &scores, &apps, &thetas, 0, 2);
    assert_eq!(anchors.len(), 2);
    assert_eq!(anchors[0].theta[0], 2.0);
    assert_eq!(anchors[1].theta[0], 4.0);
    let grown = promote_anchors(&pool, &[0.4], &[1.0], &scores, &apps, &thetas, 0, 8);
    assert_eq!(grown.len(), 5);
    let full = promote_anchors(
        &grown,
        &[0.9, 0.9, 0.15, 0.05, 0.1],
        &[2.0, 2.0, 1.0, 1.0, 1.0],
        &[0.2],
        &[1.0],
        &[vec![5.0]],
        0,
        3,
    );
    assert_eq!(full.len(), 3);
    assert_eq!(full[0].theta[0], 2.0);
    assert_eq!(full[1].theta[0], 4.0);
    assert_eq!(full[2].theta[0], 5.0);
    let mut anchors = anchors;
    anchors[0].theta[0] = 99.0;
    assert_eq!(thetas[1][0], 2.0);
    let tie = promote_anchors(
        &pool,
        &[-1.0],
        &[0.0],
        &[0.5, 0.5],
        &[1.0, 3.0],
        &[vec![1.0], vec![2.0]],
        0,
        2,
    );
    assert_eq!(tie[0].theta[0], 2.0);
    assert_eq!(tie[1].theta[0], 1.0);
    let pool = vec![
        Anchor {
            theta: vec![0.0],
            score: -1.0,
            app: 0.0,
        },
        Anchor {
            theta: vec![9.0],
            score: -1.0,
            app: 0.0,
        },
    ];
    let capped = promote_anchors(
        &pool,
        &[0.1, 0.2],
        &[1.0, 1.0],
        &[0.9, 0.8, 0.7],
        &[3.0, 2.0, 2.0],
        &[vec![1.0], vec![2.0], vec![3.0]],
        1,
        3,
    );
    assert_eq!(capped.len(), 3);
    assert_eq!(capped[0].theta[0], 1.0);
    assert_eq!(capped[1].theta[0], 9.0);
    assert_eq!(capped[2].theta[0], 0.0);
    let uncapped = promote_anchors(
        &pool,
        &[0.1, 0.2],
        &[1.0, 1.0],
        &[0.9, 0.8, 0.7],
        &[3.0, 2.0, 2.0],
        &[vec![1.0], vec![2.0], vec![3.0]],
        0,
        3,
    );
    assert_eq!(uncapped.len(), 3);
    assert_eq!(uncapped[0].theta[0], 1.0);
    assert_eq!(uncapped[1].theta[0], 2.0);
    assert_eq!(uncapped[2].theta[0], 3.0);
}

#[test]
fn format_g_matches_go_style() {
    assert_eq!(format_g(0.3, 6), "0.3");
    assert_eq!(format_g(1.0, 6), "1");
    assert_eq!(format_g(1.156522, 6), "1.15652");
    assert_eq!(format_g(1_000_000.0, 6), "1e+06");
    assert_eq!(format_g(1_234_567.0, 6), "1.23457e+06");
    assert_eq!(format_g(0.0001, 6), "0.0001");
    assert_eq!(format_g(0.00001, 6), "1e-05");
    assert_eq!(format_g(0.0, 6), "0");
    assert_eq!(format_g(-0.0, 6), "-0");
    assert_eq!(format_g(-1_234_567.0, 6), "-1.23457e+06");
}

#[test]
fn pending_state_validates_and_round_trips_bytes() {
    let state = sample_state();
    let center = sample_center();
    let options = MatchOptions::default();
    let expected = sample_expected(&center, &options);
    assert_eq!(validate_state(&state, &expected).unwrap(), 0);
    let bytes = serde_json::to_vec(&state).unwrap();
    let parsed: TunerState = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(validate_state(&parsed, &expected).unwrap(), 0);
    let restored_optimizer = Optimizer::restore_state(parsed.run.optimizer.clone()).unwrap();
    let restored_optimizer_state = restored_optimizer.save_state();
    assert_eq!(
        serde_json::to_vec(&restored_optimizer_state).unwrap(),
        serde_json::to_vec(&parsed.run.optimizer).unwrap()
    );
    let pending = parsed.run.pending.as_ref().unwrap();
    let done = pending
        .outcomes
        .iter()
        .filter(|outcome| outcome.done)
        .count();
    let context = CheckpointContext {
        state_path: PathBuf::from("state.json"),
        platform: parsed.platform,
        population: parsed.population,
        anchors: parsed.anchors,
        matches_per_anchor: parsed.matches_per_anchor,
        adaptive: parsed.adaptive,
        max_matches_per_anchor: parsed.max_matches_per_anchor,
        generation_matches_per_anchor: pending.matches_per_anchor,
        promote_cap: parsed.promote_cap,
        position_start: parsed.position_start,
        match_options: parsed.match_options.clone(),
        score_formula: parsed.score_formula.clone(),
        center: parsed.center.clone(),
        anchor: parsed.anchor.clone(),
        scales: parsed.scales.clone(),
        optimizer: restored_optimizer_state,
        training_rng: parsed.training_rng.clone(),
        offset: parsed.run.offset.clone(),
        pool: pending.anchors.clone(),
        generation: pending.generation,
        base_evaluations: evaluations(
            parsed.run.generation,
            parsed.population,
            parsed.anchors,
            parsed.matches_per_anchor,
            parsed.promote_cap,
        ),
        points: pending.points.clone(),
        seeds: pending.seeds.clone(),
        history: parsed.run.matches_per_anchor_history.clone(),
    };
    let rebuilt = context.build(&pending.outcomes, done).unwrap();
    assert_eq!(serde_json::to_vec(&rebuilt).unwrap(), bytes);
    let parsed_rebuilt: TunerState = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(validate_state(&parsed_rebuilt, &expected).unwrap(), 0);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.json");
    write_state(&path, &rebuilt).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
    assert!(!path.with_file_name("state.json.tmp").exists());
    let read = read_state(&path).unwrap();
    assert_eq!(serde_json::to_vec(&read).unwrap(), bytes);
}

#[test]
fn state_validation_rejects_mismatched_config_and_corruption() {
    let center = sample_center();
    let options = MatchOptions::default();
    let check = |state: &TunerState| validate_state(state, &sample_expected(&center, &options));
    assert!(check(&sample_state()).is_ok());
    let cases: Vec<(&str, StateMutation)> = vec![
        ("version", Box::new(|state| state.version = 2)),
        (
            "method",
            Box::new(|state| state.method = "other".to_string()),
        ),
        ("population", Box::new(|state| state.population += 1)),
        ("anchors", Box::new(|state| state.anchors += 1)),
        (
            "matches per anchor",
            Box::new(|state| state.matches_per_anchor += 1),
        ),
        ("promote cap", Box::new(|state| state.promote_cap += 1)),
        (
            "platform",
            Box::new(|state| state.platform = Platform::Botris),
        ),
        (
            "position start",
            Box::new(|state| state.position_start = 0.4),
        ),
        ("center value", Box::new(|state| state.center[0] = 9.0)),
        (
            "center length",
            Box::new(|state| {
                state.center.pop();
            }),
        ),
        (
            "match options",
            Box::new(|state| state.match_options.moves += 1),
        ),
        (
            "score formula mismatch",
            Box::new(|state| state.score_formula = "winrate + 2 * app".to_string()),
        ),
        (
            "score formula invalid",
            Box::new(|state| state.score_formula = "winrate +".to_string()),
        ),
        (
            "scales length",
            Box::new(|state| {
                state.scales.pop();
            }),
        ),
        ("scales zero", Box::new(|state| state.scales[0] = 0.0)),
        (
            "scales nonfinite",
            Box::new(|state| state.scales[0] = f64::NAN),
        ),
        ("anchor theta", Box::new(|state| state.anchor[0] = f64::NAN)),
        (
            "anchor length",
            Box::new(|state| {
                state.anchor.pop();
            }),
        ),
        (
            "offset length",
            Box::new(|state| {
                state.run.offset.pop();
            }),
        ),
        (
            "offset nonfinite",
            Box::new(|state| state.run.offset[0] = f64::INFINITY),
        ),
        (
            "optimizer mean",
            Box::new(|state| {
                state.run.optimizer.mean.pop();
            }),
        ),
        (
            "optimizer population",
            Box::new(|state| state.run.optimizer.population += 1),
        ),
        (
            "optimizer generation",
            Box::new(|state| state.run.optimizer.gen += 1),
        ),
        (
            "optimizer variant",
            Box::new(|state| {
                state.run.optimizer.variant = crate::cmaes::Variant::Sep;
            }),
        ),
        (
            "anchor pool length",
            Box::new(|state| {
                state.run.anchors.pop();
            }),
        ),
        (
            "anchor theta dim",
            Box::new(|state| {
                state.run.anchors[0].theta.pop();
            }),
        ),
        (
            "anchor metrics",
            Box::new(|state| state.run.anchors[0].score = f64::NAN),
        ),
        (
            "pending generation",
            Box::new(|state| state.run.pending.as_mut().unwrap().generation = 2),
        ),
        (
            "pending points count",
            Box::new(|state| {
                state.run.pending.as_mut().unwrap().points.pop();
            }),
        ),
        (
            "pending point dim",
            Box::new(|state| {
                state.run.pending.as_mut().unwrap().points[0].pop();
            }),
        ),
        (
            "pending point nonfinite",
            Box::new(|state| state.run.pending.as_mut().unwrap().points[0][0] = f64::NAN),
        ),
        (
            "pending anchors count",
            Box::new(|state| {
                let pending = state.run.pending.as_mut().unwrap();
                pending.anchors.push(pending.anchors[0].clone());
            }),
        ),
        (
            "pending anchor dim",
            Box::new(|state| {
                state.run.pending.as_mut().unwrap().anchors[0].theta.pop();
            }),
        ),
        (
            "pending anchor mismatch",
            Box::new(|state| state.run.pending.as_mut().unwrap().anchors[0].theta[0] = 7.0),
        ),
        (
            "pending anchor metrics",
            Box::new(|state| state.run.pending.as_mut().unwrap().anchors[0].app = f64::NAN),
        ),
        (
            "pending seeds",
            Box::new(|state| {
                state.run.pending.as_mut().unwrap().seeds.pop();
            }),
        ),
        (
            "pending outcomes",
            Box::new(|state| {
                state.run.pending.as_mut().unwrap().outcomes.pop();
            }),
        ),
        (
            "pending outcome score",
            Box::new(|state| {
                let outcome = &mut state.run.pending.as_mut().unwrap().outcomes[0];
                outcome.done = true;
                outcome.score = 1.5;
            }),
        ),
        (
            "pending outcome nonfinite",
            Box::new(|state| state.run.pending.as_mut().unwrap().outcomes[0].score = f64::NAN),
        ),
        (
            "evaluations mismatch",
            Box::new(|state| state.evaluations = 1),
        ),
        (
            "evaluations recorded mismatch",
            Box::new(|state| {
                let outcome = &mut state.run.pending.as_mut().unwrap().outcomes[0];
                outcome.done = true;
                outcome.score = 1.0;
                state.evaluations = 0;
            }),
        ),
        (
            "pending anchor pool mismatch",
            Box::new(|state| state.run.anchors[0].theta[0] = 8.0),
        ),
    ];
    for (name, mutate) in cases {
        let mut state = sample_state();
        mutate(&mut state);
        assert!(check(&state).is_err(), "{name} accepted");
    }
    let budget_zero = ExpectedState {
        generations: Some(0),
        ..sample_expected(&center, &options)
    };
    assert!(validate_state(&sample_state(), &budget_zero).is_err());
    let unlimited = ExpectedState {
        generations: None,
        ..sample_expected(&center, &options)
    };
    assert!(validate_state(&sample_state(), &unlimited).is_ok());
    let mut recorded = sample_state();
    recorded.run.pending.as_mut().unwrap().outcomes[0] = Outcome {
        done: true,
        score: 1.0,
        ..Outcome::default()
    };
    recorded.evaluations = 1;
    assert_eq!(check(&recorded).unwrap(), 1);
    recorded.evaluations = 2;
    assert!(check(&recorded).is_err());
}

#[test]
fn completed_state_validates_evaluations_and_pool() {
    let center = sample_center();
    let mut rng = make_training_rng(3);
    let optimizer_seed = seed_bytes(rng.next_u64());
    let mut optimizer = Optimizer::new(DIM, SIGMA, POP, optimizer_seed).unwrap();
    let points: Vec<Vec<f64>> = (0..POP).map(|_| optimizer.ask()).collect();
    let solutions: Vec<crate::cmaes::Solution> = points
        .iter()
        .map(|point| crate::cmaes::Solution {
            params: point.clone(),
            value: 0.0,
        })
        .collect();
    optimizer.tell(&solutions).unwrap();
    let scales = default_scales(&center, &center);
    let anchors = vec![
        Anchor {
            theta: center.clone(),
            score: 0.5,
            app: 0.2,
        },
        Anchor {
            theta: vec![1.5, 2.0, 3.0],
            score: 0.4,
            app: 0.1,
        },
    ];
    let mut state = TunerState {
        version: STATE_VERSION,
        method: METHOD_CMAES.to_string(),
        platform: Platform::Toj,
        population: POP,
        anchors: LIMIT,
        matches_per_anchor: MPA,
        adaptive: false,
        max_matches_per_anchor: 0,
        promote_cap: CAP,
        position_start: SIGMA,
        match_options: MatchOptions::default(),
        score_formula: DEFAULT_SCORE_FORMULA.to_string(),
        center: center.clone(),
        anchor: center.clone(),
        scales,
        evaluations: evaluations(1, POP, LIMIT, MPA, CAP),
        training_rng: rng,
        run: RunState {
            optimizer: optimizer.save_state(),
            offset: vec![0.0; DIM],
            anchors,
            generation: 1,
            next_matches_per_anchor: MPA,
            matches_per_anchor_history: vec![MPA],
            pending: None,
        },
    };
    let options = MatchOptions::default();
    let expected = sample_expected(&center, &options);
    assert_eq!(state.evaluations, POP * MPA);
    assert!(validate_state(&state, &expected).is_ok());
    state.evaluations += 1;
    assert!(validate_state(&state, &expected).is_err());
    state.evaluations -= 1;
    state.run.anchors.pop();
    assert!(validate_state(&state, &expected).is_err());
}

#[test]
fn state_validation_uses_capped_pending_anchor_counts() {
    let center = sample_center();
    let mut optimizer = Optimizer::new(DIM, SIGMA, POP, seed_bytes(9)).unwrap();
    let first_points: Vec<Vec<f64>> = (0..POP).map(|_| optimizer.ask()).collect();
    let solutions: Vec<crate::cmaes::Solution> = first_points
        .iter()
        .map(|point| crate::cmaes::Solution {
            params: point.clone(),
            value: 0.0,
        })
        .collect();
    optimizer.tell(&solutions).unwrap();
    let points: Vec<Vec<f64>> = (0..POP).map(|_| optimizer.ask()).collect();
    let mut rng = make_training_rng(4);
    let pool = vec![
        Anchor {
            theta: center.clone(),
            score: -1.0,
            app: 0.0,
        },
        Anchor {
            theta: vec![1.5, 2.0, 3.0],
            score: 0.5,
            app: 0.2,
        },
    ];
    let anchors_per_generation = generation_anchors(2, 8, POP, 1);
    assert_eq!(anchors_per_generation, 2);
    let seeds = make_seed_pairs(&mut rng, anchors_per_generation * MPA);
    let mut outcomes = vec![Outcome::default(); POP * anchors_per_generation * MPA];
    outcomes[0] = Outcome {
        done: true,
        score: 1.0,
        first_attack: 5,
        first_moves: 3,
        second_attack: 2,
        second_moves: 2,
        ..Outcome::default()
    };
    let state = TunerState {
        version: STATE_VERSION,
        method: METHOD_CMAES.to_string(),
        platform: Platform::Toj,
        population: POP,
        anchors: 8,
        matches_per_anchor: MPA,
        adaptive: false,
        max_matches_per_anchor: 0,
        promote_cap: 1,
        position_start: SIGMA,
        match_options: MatchOptions::default(),
        score_formula: DEFAULT_SCORE_FORMULA.to_string(),
        center: center.clone(),
        anchor: center.clone(),
        scales: default_scales(&center, &center),
        evaluations: evaluations(1, POP, 8, MPA, 1) + 1,
        training_rng: rng,
        run: RunState {
            optimizer: optimizer.save_state(),
            offset: vec![0.0; DIM],
            anchors: pool.clone(),
            generation: 1,
            next_matches_per_anchor: MPA,
            matches_per_anchor_history: vec![MPA],
            pending: Some(Pending {
                generation: 2,
                points,
                anchors: pool,
                seeds,
                outcomes,
                matches_per_anchor: MPA,
            }),
        },
    };
    let options = MatchOptions::default();
    let expected = ExpectedState {
        platform: Platform::Toj,
        variant: crate::cmaes::Variant::Full,
        population: POP,
        anchors: 8,
        matches_per_anchor: MPA,
        adaptive: false,
        max_matches_per_anchor: 0,
        promote_cap: 1,
        position_start: SIGMA,
        center: &center,
        match_options: &options,
        score_formula: DEFAULT_SCORE_FORMULA,
        dim: DIM,
        generations: Some(2),
    };
    assert_eq!(validate_state(&state, &expected).unwrap(), 1);
    let mut uncapped_shape = state.clone();
    let pending = uncapped_shape.run.pending.as_mut().unwrap();
    pending.anchors = vec![pending.anchors[0].clone(); 5];
    pending.outcomes = vec![Outcome::default(); POP * 5 * MPA];
    assert!(validate_state(&uncapped_shape, &expected).is_err());
}

#[test]
fn adaptive_state_validation_tracks_history_and_transitions() {
    let center = sample_center();
    let options = MatchOptions::default();
    let expected = ExpectedState {
        platform: Platform::Toj,
        variant: crate::cmaes::Variant::Full,
        population: POP,
        anchors: LIMIT,
        matches_per_anchor: 2,
        adaptive: true,
        max_matches_per_anchor: 8,
        promote_cap: CAP,
        position_start: SIGMA,
        center: &center,
        match_options: &options,
        score_formula: DEFAULT_SCORE_FORMULA,
        dim: DIM,
        generations: Some(3),
    };
    let mut state = sample_state();
    state.matches_per_anchor = 2;
    state.adaptive = true;
    state.max_matches_per_anchor = 8;
    state.run.next_matches_per_anchor = 2;
    state.run.matches_per_anchor_history = Vec::new();
    let pending = state.run.pending.as_mut().unwrap();
    pending.matches_per_anchor = 2;
    let mut rng = make_training_rng(7);
    pending.seeds = make_seed_pairs(&mut rng, 2);
    pending.outcomes = vec![Outcome::default(); POP * 2];
    state.evaluations = 0;
    assert_eq!(validate_state(&state, &expected).unwrap(), 0);

    let failures: Vec<(&str, StateMutation)> = vec![
        (
            "adaptive flag",
            Box::new(|state| {
                state.adaptive = false;
                state.max_matches_per_anchor = 0;
            }),
        ),
        (
            "max matches per anchor",
            Box::new(|state| state.max_matches_per_anchor = 16),
        ),
        (
            "next matches per anchor jump",
            Box::new(|state| state.run.next_matches_per_anchor = 4),
        ),
        (
            "pending matches per anchor mismatch",
            Box::new(|state| state.run.pending.as_mut().unwrap().matches_per_anchor = 4),
        ),
        (
            "pending seeds for adaptive matches",
            Box::new(|state| {
                state.run.pending.as_mut().unwrap().seeds.pop();
            }),
        ),
        (
            "pending outcomes for adaptive matches",
            Box::new(|state| {
                state.run.pending.as_mut().unwrap().outcomes.pop();
            }),
        ),
        (
            "history length",
            Box::new(|state| state.run.matches_per_anchor_history = vec![2]),
        ),
    ];
    for (name, mutate) in failures {
        let mut broken = state.clone();
        mutate(&mut broken);
        assert!(
            validate_state(&broken, &expected).is_err(),
            "{name} accepted"
        );
    }

    let mut optimizer = Optimizer::restore_state(state.run.optimizer.clone()).unwrap();
    let points: Vec<Vec<f64>> = (0..POP).map(|_| optimizer.ask()).collect();
    let solutions: Vec<crate::cmaes::Solution> = points
        .iter()
        .map(|point| crate::cmaes::Solution {
            params: point.clone(),
            value: 0.0,
        })
        .collect();
    optimizer.tell(&solutions).unwrap();
    let mut completed = state.clone();
    completed.run.pending = None;
    completed.run.optimizer = optimizer.save_state();
    completed.run.generation = 1;
    completed.run.matches_per_anchor_history = vec![2];
    completed.run.next_matches_per_anchor = 4;
    let first_anchor = completed.run.anchors[0].clone();
    completed.run.anchors = vec![
        first_anchor,
        Anchor {
            theta: vec![1.5, 2.0, 3.0],
            score: 0.5,
            app: 0.2,
        },
    ];
    completed.evaluations = POP * 2;
    assert!(validate_state(&completed, &expected).is_ok());

    let completed_failures: Vec<(&str, StateMutation)> = vec![
        (
            "initial history mpa",
            Box::new(|state| state.run.matches_per_anchor_history = vec![3]),
        ),
        (
            "next mpa not doubled",
            Box::new(|state| state.run.next_matches_per_anchor = 3),
        ),
        (
            "next mpa over-doubled",
            Box::new(|state| state.run.next_matches_per_anchor = 8),
        ),
        (
            "completed evaluations",
            Box::new(|state| state.evaluations += 1),
        ),
    ];
    for (name, mutate) in completed_failures {
        let mut broken = completed.clone();
        mutate(&mut broken);
        assert!(
            validate_state(&broken, &expected).is_err(),
            "{name} accepted"
        );
    }
    assert!(validate_state(&completed, &sample_expected(&center, &options)).is_err());
}

#[test]
fn read_state_migrates_legacy_fixed_states() {
    let center = sample_center();
    let options = MatchOptions::default();
    let expected = sample_expected(&center, &options);
    let directory = tempfile::tempdir().unwrap();

    let mut pending_value = serde_json::to_value(sample_state()).unwrap();
    let object = pending_value.as_object_mut().unwrap();
    object.remove("adaptive");
    object.remove("max_matches_per_anchor");
    object.remove("score_formula");
    let run = object.get_mut("run").unwrap().as_object_mut().unwrap();
    run.remove("next_matches_per_anchor");
    run.remove("matches_per_anchor_history");
    run.get_mut("pending")
        .unwrap()
        .as_object_mut()
        .unwrap()
        .remove("matches_per_anchor");
    let pending_path = directory.path().join("legacy_pending.json");
    std::fs::write(&pending_path, serde_json::to_vec(&pending_value).unwrap()).unwrap();
    let pending = read_state(&pending_path).unwrap();
    assert!(!pending.adaptive);
    assert_eq!(pending.score_formula, DEFAULT_SCORE_FORMULA);
    assert_eq!(pending.run.next_matches_per_anchor, MPA);
    assert!(pending.run.matches_per_anchor_history.is_empty());
    assert_eq!(
        pending.run.pending.as_ref().unwrap().matches_per_anchor,
        MPA
    );
    assert_eq!(validate_state(&pending, &expected).unwrap(), 0);

    let mut completed = sample_state();
    completed.run.pending = None;
    completed.run.generation = 1;
    completed.run.optimizer.gen = 1;
    let first_anchor = completed.run.anchors[0].clone();
    completed.run.anchors = vec![
        first_anchor,
        Anchor {
            theta: vec![1.5, 2.0, 3.0],
            score: 0.5,
            app: 0.2,
        },
    ];
    completed.evaluations = POP * MPA;
    let mut completed_value = serde_json::to_value(&completed).unwrap();
    let object = completed_value.as_object_mut().unwrap();
    object.remove("adaptive");
    object.remove("max_matches_per_anchor");
    object.remove("score_formula");
    let run = object.get_mut("run").unwrap().as_object_mut().unwrap();
    run.remove("next_matches_per_anchor");
    run.remove("matches_per_anchor_history");
    let completed_path = directory.path().join("legacy_completed.json");
    std::fs::write(
        &completed_path,
        serde_json::to_vec(&completed_value).unwrap(),
    )
    .unwrap();
    let migrated = read_state(&completed_path).unwrap();
    assert_eq!(migrated.score_formula, DEFAULT_SCORE_FORMULA);
    assert_eq!(migrated.run.next_matches_per_anchor, MPA);
    assert_eq!(migrated.run.matches_per_anchor_history, vec![MPA]);
    assert_eq!(validate_state(&migrated, &expected).unwrap(), 0);
}

#[test]
fn run_rejects_invalid_reserve_before_spawning_engine() {
    let config = TunerConfig {
        platform: Platform::Toj,
        variant: crate::cmaes::Variant::Full,
        population: 0,
        adaptive: false,
        max_matches_per_anchor: 0,
        engine_binary: PathBuf::from("/nonexistent/haipa_engine"),
        threads: 1,
        state_path: PathBuf::from("unused.json"),
        anchor_output: None,
        match_options: MatchOptions::default(),
        score_formula: DEFAULT_SCORE_FORMULA.to_string(),
        matches_per_anchor: 1,
        anchors: 1,
        promote_cap: 0,
        position_start: DEFAULT_POSITION_START,
        seed: 1,
        center: None,
        anchor: None,
        generations: Some(1),
        listen: Some("127.0.0.1:0".to_string()),
        reserve: Some(0),
        reporter: Arc::new(DiscardReporter),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let error = run(config).unwrap_err();
    assert_eq!(error.to_string(), "reserve must be between 1 and 4096");
}

#[test]
fn run_rejects_invalid_position_start_before_spawning_engine() {
    let config = TunerConfig {
        platform: Platform::Toj,
        variant: crate::cmaes::Variant::Full,
        population: 0,
        adaptive: false,
        max_matches_per_anchor: 0,
        engine_binary: PathBuf::from("/nonexistent/haipa_engine"),
        threads: 1,
        state_path: PathBuf::from("unused.json"),
        anchor_output: None,
        match_options: MatchOptions::default(),
        score_formula: DEFAULT_SCORE_FORMULA.to_string(),
        matches_per_anchor: 1,
        anchors: 1,
        promote_cap: 0,
        position_start: -1.0,
        seed: 1,
        center: None,
        anchor: None,
        generations: Some(1),
        listen: None,
        reserve: None,
        reporter: Arc::new(DiscardReporter),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let error = run(config).unwrap_err();
    assert_eq!(error.to_string(), "position start must be positive");
}

#[test]
fn run_rejects_invalid_adaptive_configuration_before_spawning_engine() {
    let base = |adaptive: bool, matches_per_anchor: usize, max: usize| TunerConfig {
        platform: Platform::Toj,
        variant: crate::cmaes::Variant::Full,
        population: 0,
        adaptive,
        max_matches_per_anchor: max,
        engine_binary: PathBuf::from("/nonexistent/haipa_engine"),
        threads: 1,
        state_path: PathBuf::from("unused.json"),
        anchor_output: None,
        match_options: MatchOptions::default(),
        score_formula: DEFAULT_SCORE_FORMULA.to_string(),
        matches_per_anchor,
        anchors: 1,
        promote_cap: 0,
        position_start: DEFAULT_POSITION_START,
        seed: 1,
        center: None,
        anchor: None,
        generations: Some(1),
        listen: None,
        reserve: None,
        reporter: Arc::new(DiscardReporter),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let error = run(base(true, 1, 2)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "adaptive re-evaluation requires matches-per-anchor at least 2"
    );
    let error = run(base(false, 2, 4)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "max-matches-per-anchor requires adaptive re-evaluation"
    );
    let error = run(base(true, 4, 2)).unwrap_err();
    assert_eq!(
        error.to_string(),
        "max-matches-per-anchor must be at least matches-per-anchor"
    );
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

struct PauseReporter {
    pause_generation: usize,
    reached_tx: Mutex<Option<mpsc::Sender<()>>>,
    release: Arc<(Mutex<bool>, Condvar)>,
    logs: Mutex<Vec<String>>,
    snapshots: Mutex<Vec<Snapshot>>,
}

impl PauseReporter {
    fn new(
        pause_generation: usize,
        reached_tx: mpsc::Sender<()>,
    ) -> (Self, Arc<(Mutex<bool>, Condvar)>) {
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        (
            Self {
                pause_generation,
                reached_tx: Mutex::new(Some(reached_tx)),
                release: release.clone(),
                logs: Mutex::new(Vec::new()),
                snapshots: Mutex::new(Vec::new()),
            },
            release,
        )
    }
}

impl Reporter for PauseReporter {
    fn update(&self, snapshot: Snapshot) {
        if snapshot.state == "running"
            && snapshot.phase == "generation"
            && snapshot.generation == self.pause_generation
        {
            let sender = self.reached_tx.lock().unwrap().take();
            if let Some(sender) = sender {
                let _ = sender.send(());
                let (lock, condition) = &*self.release;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = condition.wait(released).unwrap();
                }
            }
        }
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

fn engine_expected<'a>(
    default_theta: &'a [f64],
    options: &'a MatchOptions,
    population: usize,
    dim: usize,
    generations: Option<usize>,
) -> ExpectedState<'a> {
    ExpectedState {
        platform: Platform::Botris,
        variant: crate::cmaes::Variant::Full,
        population,
        anchors: 3,
        matches_per_anchor: 1,
        adaptive: false,
        max_matches_per_anchor: 0,
        promote_cap: 1,
        position_start: DEFAULT_POSITION_START,
        center: default_theta,
        match_options: options,
        score_formula: DEFAULT_SCORE_FORMULA,
        dim,
        generations,
    }
}

#[test]
fn engine_tuner_listen_matches_local() {
    let Some(engine) = available_engine() else {
        eprintln!("skipping engine tuner listen test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let options = MatchOptions {
        moves: 8,
        budget: 1,
        ..MatchOptions::default()
    };
    let make_config =
        |state_path: PathBuf, reporter: Arc<dyn Reporter>, listen: Option<String>| -> TunerConfig {
            TunerConfig {
                platform: Platform::Botris,
                variant: crate::cmaes::Variant::Full,
                population: 0,
                adaptive: false,
                max_matches_per_anchor: 0,
                engine_binary: engine.clone(),
                threads: 1,
                state_path,
                anchor_output: None,
                match_options: options.clone(),
                score_formula: DEFAULT_SCORE_FORMULA.to_string(),
                matches_per_anchor: 1,
                anchors: 1,
                promote_cap: 0,
                position_start: DEFAULT_POSITION_START,
                seed: 1,
                center: None,
                anchor: None,
                generations: Some(1),
                listen,
                reserve: Some(1),
                reporter,
                cancel: Arc::new(AtomicBool::new(false)),
            }
        };
    let local_path = directory.path().join("local.json");
    let local = run(make_config(
        local_path.clone(),
        Arc::new(DiscardReporter),
        None,
    ))
    .unwrap();
    let served_path = directory.path().join("served.json");
    let reporter = Arc::new(RecordingReporter::default());
    let served = run(make_config(
        served_path.clone(),
        reporter.clone(),
        Some("127.0.0.1:0".to_string()),
    ))
    .unwrap();
    assert!(!local.stopped_by_cancel);
    assert_eq!(served, local);
    assert_eq!(
        std::fs::read(&served_path).unwrap(),
        std::fs::read(&local_path).unwrap()
    );
    let logs = reporter.logs.lock().unwrap();
    let listening = logs
        .iter()
        .find(|line| line.starts_with("connect: listening on "))
        .expect("listening log");
    assert!(listening.contains("with 1 local workers reserving 1 matches (engine "));
    assert!(logs
        .iter()
        .any(|line| line.starts_with("stop=generation_budget ")));
    let snapshots = reporter.snapshots.lock().unwrap();
    let last = snapshots.last().unwrap();
    assert_eq!(last.state, "done");
    assert_eq!(last.phase, "finished");
}

#[test]
fn engine_tuner_resume_cancel_and_validation() {
    let Some(engine) = available_engine() else {
        eprintln!("skipping engine tuner test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let handshake = probe_engine(&engine).unwrap();
    let info = handshake.platform(Platform::Botris).unwrap();
    let dim = info.theta_dim;
    let default_theta = info.default_theta.clone();
    let population = DefaultPopulationSize(dim);
    let options = MatchOptions {
        moves: 20,
        budget: 20,
        ..MatchOptions::default()
    };
    let directory = tempfile::tempdir().unwrap();
    let make_config = |state_path: PathBuf,
                       anchor_output: Option<PathBuf>,
                       reporter: Arc<dyn Reporter>,
                       cancel: Arc<AtomicBool>,
                       generations: Option<usize>|
     -> TunerConfig {
        TunerConfig {
            platform: Platform::Botris,
            variant: crate::cmaes::Variant::Full,
            population: 0,
            adaptive: false,
            max_matches_per_anchor: 0,
            engine_binary: engine.clone(),
            threads: 1,
            state_path,
            anchor_output,
            match_options: options.clone(),
            score_formula: DEFAULT_SCORE_FORMULA.to_string(),
            matches_per_anchor: 1,
            anchors: 3,
            promote_cap: 1,
            position_start: DEFAULT_POSITION_START,
            seed: 1,
            center: None,
            anchor: None,
            generations,
            listen: None,
            reserve: None,
            reporter,
            cancel,
        }
    };
    let baseline_path = directory.path().join("baseline.json");
    let baseline_anchor_path = directory.path().join("baseline.bin");
    let baseline_reporter = Arc::new(RecordingReporter::default());
    let baseline = run(make_config(
        baseline_path.clone(),
        Some(baseline_anchor_path.clone()),
        baseline_reporter.clone(),
        Arc::new(AtomicBool::new(false)),
        Some(2),
    ))
    .unwrap();
    let expected_total = evaluations(2, population, 3, 1, 1);
    assert_eq!(expected_total, 3 * population);
    assert_eq!(baseline.evaluations, expected_total);
    assert_eq!(baseline.generations, 2);
    assert!(!baseline.stopped_by_cancel);
    assert_eq!(baseline.anchor.len(), dim);
    let baseline_bytes = std::fs::read(&baseline_path).unwrap();
    let baseline_state: TunerState = serde_json::from_slice(&baseline_bytes).unwrap();
    validate_state(
        &baseline_state,
        &engine_expected(&default_theta, &options, population, dim, Some(2)),
    )
    .unwrap();
    assert_eq!(baseline_state.run.generation, 2);
    assert_eq!(baseline_state.evaluations, baseline.evaluations);
    assert!(baseline_state.run.pending.is_none());
    assert_eq!(
        baseline_state.run.anchors.len(),
        generation_anchors(3, 3, population, 1)
    );
    assert_eq!(baseline_state.run.anchors.len(), 3);
    assert_eq!(baseline.anchor, baseline_state.run.anchors[0].theta);
    let anchor_output = read_theta(&baseline_anchor_path).unwrap();
    assert_eq!(anchor_output, baseline.anchor);
    {
        let logs = baseline_reporter.logs.lock().unwrap();
        let startup = logs
            .iter()
            .find(|line| line.starts_with("platform=botris parameters="))
            .expect("startup log");
        assert!(startup.contains("method=cmaes"));
        assert!(startup.contains("generations=2"));
        assert!(logs.iter().any(|line| line == "cmaes sigma=0.3"));
        let generation_lines: Vec<&String> = logs
            .iter()
            .filter(|line| line.starts_with("generation="))
            .collect();
        assert_eq!(generation_lines.len(), 2);
        assert!(generation_lines[1].contains("null_ceiling="));
        assert!(generation_lines[1].contains("top_z="));
        assert!(generation_lines[1].contains("rank_rho="));
        assert!(generation_lines[1].contains("split_half="));
        assert!(generation_lines[1].contains("anchor_half="));
        assert!(generation_lines[1].contains("candidate_half="));
        assert!(generation_lines[1].contains(&format!("evaluations={expected_total}")));
        assert!(logs.iter().any(|line| {
            line.starts_with("stop=generation_budget ") && line.contains(&format!("doubles={dim}"))
        }));
    }
    {
        let snapshots = baseline_reporter.snapshots.lock().unwrap();
        assert!(snapshots.iter().any(|snapshot| {
            snapshot.mode == "tune"
                && snapshot.state == "running"
                && snapshot.phase == "generation"
                && snapshot.generation == 1
                && snapshot.table.is_some()
                && snapshot.anchors.is_some()
                && snapshot
                    .metrics
                    .iter()
                    .any(|metric| metric.label == "null ceiling")
        }));
        assert!(snapshots.iter().any(|snapshot| {
            snapshot.state == "running"
                && snapshot.phase == "generation"
                && snapshot.generation == 2
                && snapshot.done == expected_total
                && snapshot
                    .metrics
                    .iter()
                    .any(|metric| metric.label == "null ceiling")
                && snapshot
                    .metrics
                    .iter()
                    .any(|metric| metric.label == "split half")
        }));
        let last = snapshots.last().unwrap();
        assert_eq!(last.mode, "tune");
        assert_eq!(last.state, "done");
        assert_eq!(last.phase, "finished");
        assert_eq!(last.generation, 2);
        assert_eq!(last.generations, 2);
        assert_eq!(last.table.as_ref().unwrap().rows.len(), population);
        assert_eq!(
            last.anchors.as_ref().unwrap().rows.len(),
            generation_anchors(2, 3, population, 1)
        );
        let anchor_expected = format!("{population}/{population}");
        assert!(last
            .anchors
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .all(|row| row[1] == anchor_expected));
        assert!(last
            .table
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .all(|row| row[1] == "2/2"));
    }
    let interrupt_path = directory.path().join("interrupt.json");
    let (reached_tx, reached_rx) = mpsc::channel();
    let (pause_reporter, release) = PauseReporter::new(2, reached_tx);
    let pause_reporter = Arc::new(pause_reporter);
    let interrupt_cancel = Arc::new(AtomicBool::new(false));
    let interrupt_config = make_config(
        interrupt_path.clone(),
        None,
        pause_reporter.clone(),
        interrupt_cancel.clone(),
        Some(2),
    );
    let handle = thread::spawn(move || run(interrupt_config));
    reached_rx
        .recv_timeout(Duration::from_secs(120))
        .expect("first tuner match did not finish");
    let checkpoint_bytes = std::fs::read(&interrupt_path).unwrap();
    let checkpoint: TunerState = serde_json::from_slice(&checkpoint_bytes).unwrap();
    let pending = checkpoint.run.pending.as_ref().expect("checkpoint pending");
    assert_eq!(pending.generation, 2);
    assert_eq!(checkpoint.run.generation, 1);
    assert_eq!(pending.anchors.len(), 2);
    let recorded = pending
        .outcomes
        .iter()
        .filter(|outcome| outcome.done)
        .count();
    assert_eq!(recorded, 1);
    assert_eq!(
        checkpoint.evaluations,
        evaluations(1, population, 3, 1, 1) + 1
    );
    validate_state(
        &checkpoint,
        &engine_expected(&default_theta, &options, population, dim, Some(2)),
    )
    .unwrap();
    interrupt_cancel.store(true, Ordering::SeqCst);
    {
        let (lock, condition) = &*release;
        *lock.lock().unwrap() = true;
        condition.notify_all();
    }
    let interrupt_outcome = handle.join().unwrap().unwrap();
    assert!(interrupt_outcome.stopped_by_cancel);
    assert_eq!(interrupt_outcome.generations, 1);
    assert_eq!(interrupt_outcome.evaluations, checkpoint.evaluations);
    assert_eq!(interrupt_outcome.anchor, checkpoint.run.anchors[0].theta);
    assert_eq!(interrupt_outcome.anchor, pending.anchors[0].theta);
    assert_eq!(std::fs::read(&interrupt_path).unwrap(), checkpoint_bytes);
    assert!(pause_reporter
        .logs
        .lock()
        .unwrap()
        .iter()
        .any(|line| line.starts_with("stop=interrupted ")));
    let resume_reporter = Arc::new(RecordingReporter::default());
    let resumed = run(make_config(
        interrupt_path.clone(),
        Some(directory.path().join("resumed.bin")),
        resume_reporter.clone(),
        Arc::new(AtomicBool::new(false)),
        Some(2),
    ))
    .unwrap();
    assert!(!resumed.stopped_by_cancel);
    assert_eq!(resumed.generations, 2);
    assert_eq!(resumed.evaluations, expected_total);
    assert_eq!(resumed.anchor, baseline.anchor);
    assert_eq!(std::fs::read(&interrupt_path).unwrap(), baseline_bytes);
    {
        let logs = resume_reporter.logs.lock().unwrap();
        assert!(logs
            .iter()
            .any(|line| line == "resuming unfinished generation=2 with 1 recorded matches"));
        assert!(logs
            .iter()
            .any(|line| line.starts_with("stop=generation_budget ")));
    }
    {
        let snapshots = resume_reporter.snapshots.lock().unwrap();
        let running: Vec<&Snapshot> = snapshots
            .iter()
            .filter(|snapshot| snapshot.state == "running")
            .collect();
        assert!(!running.is_empty());
        assert_eq!(
            running.first().unwrap().done,
            checkpoint.evaluations + recorded
        );
        assert_eq!(running.last().unwrap().done, expected_total);
    }
    let already = run(make_config(
        baseline_path.clone(),
        None,
        Arc::new(DiscardReporter),
        Arc::new(AtomicBool::new(false)),
        Some(2),
    ))
    .unwrap();
    assert_eq!(already.evaluations, expected_total);
    assert_eq!(already.generations, 2);
    assert_eq!(already.anchor, baseline.anchor);
    assert_eq!(std::fs::read(&baseline_path).unwrap(), baseline_bytes);
    let center_len = default_theta.len();
    let mismatch_cases: Vec<(&str, ConfigMutation)> = vec![
        (
            "platform",
            Box::new(|config| config.platform = Platform::Toj),
        ),
        (
            "center",
            Box::new(move |config| config.center = Some(vec![0.0; center_len])),
        ),
        (
            "matches per anchor",
            Box::new(|config| config.matches_per_anchor = 2),
        ),
        ("anchors", Box::new(|config| config.anchors = 4)),
        ("promote cap", Box::new(|config| config.promote_cap = 0)),
        (
            "position start",
            Box::new(|config| config.position_start = 0.4),
        ),
        (
            "match options",
            Box::new(|config| config.match_options.moves += 1),
        ),
    ];
    for (name, mutate) in mismatch_cases {
        let mut config = make_config(
            baseline_path.clone(),
            None,
            Arc::new(DiscardReporter),
            Arc::new(AtomicBool::new(false)),
            Some(2),
        );
        mutate(&mut config);
        assert!(run(config).is_err(), "state mismatch {name} accepted");
    }
}

#[test]
fn engine_tuner_adaptive_reevaluation_records_history_and_resumes() {
    let Some(engine) = available_engine() else {
        eprintln!("skipping engine tuner test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let handshake = probe_engine(&engine).unwrap();
    let info = handshake.platform(Platform::Botris).unwrap();
    let dim = info.theta_dim;
    let default_theta = info.default_theta.clone();
    let population = 4;
    let options = MatchOptions {
        moves: 8,
        budget: 2,
        ..MatchOptions::default()
    };
    let directory = tempfile::tempdir().unwrap();
    let state_path = directory.path().join("adaptive.json");
    let make_config = |state_path: PathBuf,
                       adaptive: bool,
                       max_matches_per_anchor: usize,
                       reporter: Arc<dyn Reporter>|
     -> TunerConfig {
        TunerConfig {
            platform: Platform::Botris,
            variant: crate::cmaes::Variant::Full,
            population,
            adaptive,
            max_matches_per_anchor,
            engine_binary: engine.clone(),
            threads: 1,
            state_path,
            anchor_output: None,
            match_options: options.clone(),
            score_formula: DEFAULT_SCORE_FORMULA.to_string(),
            matches_per_anchor: 2,
            anchors: 2,
            promote_cap: 0,
            position_start: DEFAULT_POSITION_START,
            seed: 1,
            center: None,
            anchor: None,
            generations: Some(3),
            listen: None,
            reserve: None,
            reporter,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    };
    let reporter = Arc::new(RecordingReporter::default());
    let outcome = run(make_config(state_path.clone(), true, 4, reporter.clone())).unwrap();
    assert_eq!(outcome.generations, 3);
    let state = read_state(&state_path).unwrap();
    assert!(state.adaptive);
    assert_eq!(state.max_matches_per_anchor, 4);
    assert_eq!(state.run.generation, 3);
    assert_eq!(state.run.matches_per_anchor_history.len(), 3);
    assert_eq!(state.run.matches_per_anchor_history[0], 2);
    for pair in state.run.matches_per_anchor_history.windows(2) {
        assert!(pair[1] == pair[0] || pair[1] == (pair[0] * 2).min(4));
    }
    let last = *state.run.matches_per_anchor_history.last().unwrap();
    let next = state.run.next_matches_per_anchor;
    assert!(next == last || next == (last * 2).min(4));
    let total =
        history_match_total(&state.run.matches_per_anchor_history, population, 2, 0).unwrap();
    assert_eq!(state.evaluations, total);
    assert_eq!(outcome.evaluations, total);
    let expected = ExpectedState {
        platform: Platform::Botris,
        variant: crate::cmaes::Variant::Full,
        population,
        anchors: 2,
        matches_per_anchor: 2,
        adaptive: true,
        max_matches_per_anchor: 4,
        promote_cap: 0,
        position_start: DEFAULT_POSITION_START,
        center: &default_theta,
        match_options: &options,
        score_formula: DEFAULT_SCORE_FORMULA,
        dim,
        generations: Some(3),
    };
    validate_state(&state, &expected).unwrap();
    {
        let logs = reporter.logs.lock().unwrap();
        let generations: Vec<&String> = logs
            .iter()
            .filter(|line| line.starts_with("generation="))
            .collect();
        assert_eq!(generations.len(), 3);
        assert!(generations.iter().all(|line| line.contains(" mpa=")));
        assert!(generations.iter().all(|line| line.contains(" next_mpa=")));
    }
    let state_bytes = std::fs::read(&state_path).unwrap();
    let already = run(make_config(
        state_path.clone(),
        true,
        4,
        Arc::new(DiscardReporter),
    ))
    .unwrap();
    assert_eq!(already.evaluations, total);
    assert_eq!(already.generations, 3);
    assert_eq!(already.anchor, outcome.anchor);
    assert_eq!(std::fs::read(&state_path).unwrap(), state_bytes);
    assert!(run(make_config(
        state_path.clone(),
        false,
        0,
        Arc::new(DiscardReporter),
    ))
    .is_err());
    assert!(run(make_config(
        state_path.clone(),
        true,
        6,
        Arc::new(DiscardReporter),
    ))
    .is_err());
}

#[test]
fn outcome_records_apl_bpp_and_b2b_break_metrics_and_custom_formula() {
    let formula =
        ScoreFormula::parse("winrate + 0.5 * apl + 2 * bpp - 3 * b2b_break + 0.25 * app").unwrap();
    let first = PlayerResult {
        attack: 20,
        raw_attack: 12,
        clear: 4,
        moves: 10,
        dead: false,
        b2b: 3,
        b2b_break: 1,
    };
    let second = PlayerResult {
        attack: 8,
        raw_attack: 4,
        clear: 2,
        moves: 5,
        dead: true,
        b2b: 1,
        b2b_break: 2,
    };
    let outcome = outcome_of(&match_result(first, second));
    assert_eq!(outcome.score, 1.0);
    let mut rows = vec![Row::default(); 2];
    let target = JobTarget {
        row: 0,
        flip: false,
        mirror_row: 1,
        half: 1,
    };
    record_outcome(&mut rows, target, outcome);
    let metrics = rows[0].metrics();
    assert!((metrics.winrate - 1.0).abs() < 1e-12);
    assert!((metrics.app - 1.2).abs() < 1e-12);
    assert!((metrics.apl - 5.0).abs() < 1e-12);
    assert!((metrics.bpp - 0.3).abs() < 1e-12);
    assert!((metrics.b2b_break - 0.1).abs() < 1e-12);
    let want = 1.0 + 2.5 + 0.6 - 0.3 + 0.3;
    assert!((rows[0].score(&formula).unwrap() - want).abs() < 1e-12);
    assert_eq!(rows[0].halves[1].metrics(), metrics);
    assert_eq!(
        (
            rows[0].attack,
            rows[0].clear,
            rows[0].b2b,
            rows[0].b2b_break
        ),
        (20, 4, 3, 1)
    );
    let mirror = rows[1].metrics();
    assert!((mirror.winrate - 0.0).abs() < 1e-12);
    assert!((mirror.app - 0.8).abs() < 1e-12);
    assert!((mirror.apl - 4.0).abs() < 1e-12);
    assert!((mirror.bpp - 0.2).abs() < 1e-12);
    assert!((mirror.b2b_break - 0.4).abs() < 1e-12);
    let scored = table(&rows, "c", 1, &formula).unwrap();
    assert_eq!(scored.rows[0][0], "c00");
    assert_eq!(scored.rows[0][4], "5.0000");
    assert_eq!(scored.rows[0][5], "0.3000");
    assert_eq!(scored.rows[0][6], "0.1000");
    assert_eq!(scored.rows[0][7], "4.100000");
    assert_eq!(scored.rows[1][7], "1.400000");
}

#[test]
fn custom_formula_changes_table_order_and_rejects_runtime_division_by_zero() {
    let rows = vec![
        Row {
            matches: 2,
            wins: 1.0,
            raw_attack: 4,
            pieces: 2,
            b2b_break: 4,
            ..Row::default()
        },
        Row {
            matches: 2,
            wins: 1.0,
            raw_attack: 4,
            pieces: 2,
            b2b: 4,
            ..Row::default()
        },
    ];
    let default_table = table(&rows, "c", 2, &default_formula()).unwrap();
    assert_eq!(default_table.rows[0][0], "c00");
    let bpp_table = table(&rows, "c", 2, &ScoreFormula::parse("bpp").unwrap()).unwrap();
    assert_eq!(bpp_table.rows[0][0], "c01");
    let zero_metric = table(&rows, "c", 2, &ScoreFormula::parse("app / apl").unwrap());
    let error = zero_metric.unwrap_err().to_string();
    assert!(error.contains("divides by zero"), "{error}");
}

#[test]
fn run_rejects_invalid_score_formula_before_spawning_engine() {
    let config = TunerConfig {
        platform: Platform::Toj,
        variant: crate::cmaes::Variant::Full,
        population: 0,
        adaptive: false,
        max_matches_per_anchor: 0,
        engine_binary: PathBuf::from("/nonexistent/haipa_engine"),
        threads: 1,
        state_path: PathBuf::from("unused.json"),
        anchor_output: None,
        match_options: MatchOptions::default(),
        matches_per_anchor: 1,
        anchors: 1,
        promote_cap: 0,
        position_start: DEFAULT_POSITION_START,
        seed: 1,
        center: None,
        anchor: None,
        score_formula: "winrate + nope".to_string(),
        generations: Some(1),
        listen: None,
        reserve: None,
        reporter: Arc::new(DiscardReporter),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let error = run(config).unwrap_err();
    assert!(format!("{error:#}").contains("unknown term"), "{error:#}");
}
