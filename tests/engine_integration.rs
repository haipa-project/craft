use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use haipa_craft::engine::{probe_engine, EngineClient};
use haipa_craft::game::runner::run_batch;
use haipa_craft::game::{MatchJob, MatchOptions, MatchResult, PlayerResult};
use haipa_craft::platform::Platform;
use haipa_craft::protocol::{ConfigureParams, MoveParams, SeatOptions};
use haipa_craft::rules::Piece;

fn engine_binary() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("HAIPA_ENGINE") {
        if !path.is_empty() {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    let default = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../haipa/build/haipa_engine");
    if default.is_file() {
        return Some(default);
    }
    eprintln!(
        "skipping engine integration test: set HAIPA_ENGINE or build ../haipa/build/haipa_engine"
    );
    None
}

#[test]
fn handshake_reports_all_platforms() {
    let Some(binary) = engine_binary() else {
        return;
    };
    let client = EngineClient::spawn(&binary).expect("engine handshake");
    let handshake = client.handshake();
    assert_eq!(handshake.protocol, "haipa-engine");
    assert_eq!(handshake.version, 1);
    let toj = client.platform_info(Platform::Toj).unwrap();
    let botris = client.platform_info(Platform::Botris).unwrap();
    let io = client.platform_info(Platform::Io).unwrap();
    assert_eq!(toj.theta_dim, 247);
    assert_eq!(botris.theta_dim, 156);
    assert_eq!(io.theta_dim, 193);
    assert_eq!(toj.topout_height, Some(20));
    assert_eq!(botris.topout_height, None);
    assert_eq!(io.lookahead_cap, Some(5));
    assert_eq!(toj.search_defaults.sigma, 3.0);
    assert_eq!(io.search_defaults.peak, 0.95);
}

#[test]
fn move_requires_configure_on_connection() {
    let Some(binary) = engine_binary() else {
        return;
    };
    let handshake = probe_engine(&binary).expect("engine probe");
    let info = handshake.platform(Platform::Toj).unwrap();
    let mut client = EngineClient::spawn(&binary).expect("engine handshake");
    let move_params = MoveParams {
        board: vec![0; 24],
        current: Piece::T,
        queue: vec![Piece::I, Piece::O, Piece::S, Piece::Z, Piece::J, Piece::L],
        hold: None,
        state: serde_json::json!({"combo": 0, "b2b": false, "under_attack": 0}),
    };
    let error = client
        .move_piece(&move_params)
        .expect_err("move before configure must fail");
    assert!(error.to_string().contains("not_configured"), "{error}");
    client
        .configure(&ConfigureParams {
            platform: Platform::Toj,
            theta: info.default_theta.clone(),
            options: SeatOptions {
                budget: 10,
                maxdepth: 2,
                sigma: 3.0,
                peak: 0.75,
                halt_percent: 95,
                tt_bits: 14,
            },
        })
        .expect("configure seat");
    assert!(client.move_piece(&move_params).unwrap().is_some());
}

#[test]
fn mirror_matches_run_and_are_deterministic_on_all_platforms() {
    let Some(binary) = engine_binary() else {
        return;
    };
    let handshake = probe_engine(&binary).expect("engine probe");
    let options = MatchOptions {
        moves: 8,
        budget: 20,
        maxdepth: 4,
        ..MatchOptions::default()
    };
    let expected = [
        (
            Platform::Toj,
            PlayerResult {
                attack: 2,
                raw_attack: 2,
                clear: 1,
                moves: 8,
                dead: false,
            },
            PlayerResult {
                attack: 4,
                raw_attack: 4,
                clear: 2,
                moves: 8,
                dead: false,
            },
        ),
        (
            Platform::Botris,
            PlayerResult {
                attack: 2,
                raw_attack: 2,
                clear: 1,
                moves: 8,
                dead: false,
            },
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 8,
                dead: false,
            },
        ),
        (
            Platform::Io,
            PlayerResult {
                attack: 4,
                raw_attack: 4,
                clear: 2,
                moves: 8,
                dead: false,
            },
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 8,
                dead: false,
            },
        ),
    ];
    for (platform, expected_first, expected_second) in expected {
        let theta = handshake.platform(platform).unwrap().default_theta.clone();
        let job = MatchJob {
            platform,
            theta_first: theta.clone(),
            theta_second: theta,
            seed_first: 3,
            seed_second: 7,
            options: options.clone(),
            label: format!("mirror-{platform}"),
            ..MatchJob::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let first = run_batch(
            &binary,
            std::slice::from_ref(&job),
            1,
            cancel.clone(),
            None,
            None,
        )
        .expect("first batch");
        let second = run_batch(&binary, std::slice::from_ref(&job), 1, cancel, None, None)
            .expect("second batch");
        assert_eq!(
            first, second,
            "{platform} mirror match must be deterministic"
        );
        assert_eq!(
            first[0],
            MatchResult {
                first: expected_first,
                second: expected_second
            },
            "{platform} match result must match the validated C++ MatchSim parity result"
        );
    }
}

#[test]
fn zero_theta_top_edge_placements_match_cpp() {
    let Some(binary) = engine_binary() else {
        return;
    };
    let handshake = probe_engine(&binary).expect("engine probe");
    let cases = [
        (
            Platform::Toj,
            50,
            30,
            4,
            1,
            1,
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 37,
                dead: true,
            },
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 37,
                dead: true,
            },
        ),
        (
            Platform::Botris,
            300,
            100,
            6,
            2,
            2,
            PlayerResult {
                attack: 2,
                raw_attack: 2,
                clear: 7,
                moves: 58,
                dead: true,
            },
            PlayerResult {
                attack: 2,
                raw_attack: 2,
                clear: 7,
                moves: 58,
                dead: true,
            },
        ),
        (
            Platform::Io,
            150,
            50,
            6,
            2,
            2,
            PlayerResult {
                attack: 3,
                raw_attack: 3,
                clear: 10,
                moves: 73,
                dead: true,
            },
            PlayerResult {
                attack: 3,
                raw_attack: 3,
                clear: 10,
                moves: 73,
                dead: true,
            },
        ),
    ];
    for (platform, moves, budget, maxdepth, seed_first, seed_second, first, second) in cases {
        let dim = handshake.platform(platform).unwrap().theta_dim;
        let theta = vec![0.0; dim];
        let job = MatchJob {
            platform,
            theta_first: theta.clone(),
            theta_second: theta,
            seed_first,
            seed_second,
            options: MatchOptions {
                moves,
                budget,
                maxdepth,
                ..MatchOptions::default()
            },
            label: String::new(),
            ..MatchJob::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let results = run_batch(&binary, std::slice::from_ref(&job), 1, cancel, None, None)
            .expect("zero theta batch");
        assert_eq!(
            results[0],
            MatchResult { first, second },
            "{platform} zero-theta top-edge placement must match the validated C++ MatchSim result"
        );
    }
}
