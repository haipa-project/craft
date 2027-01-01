use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use haipa_craft::engine::{probe_engine, EngineClient};
use haipa_craft::game::runner::run_batch;
use haipa_craft::game::{MatchJob, MatchOptions, PlayerResult};
use haipa_craft::platform::Platform;
use haipa_craft::protocol::{ConfigureParams, Move, MoveParams, MoveResponse, SeatOptions};
use haipa_craft::rules::Piece;

fn placement(response: MoveResponse) -> Option<Move> {
    match response {
        MoveResponse::Move { movement, .. } => movement,
        MoveResponse::Stall { reason, .. } => panic!("unexpected stall: {reason:?}"),
    }
}

fn engine_binary() -> Option<PathBuf> {
    if let Ok(path) = std::env::var("HAIPA_ENGINE") {
        if !path.is_empty() {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    eprintln!("skipping engine integration test: set HAIPA_ENGINE to a haipa_engine binary");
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
    assert_eq!(handshake.version, 5);
    let toj = client.platform_info(Platform::Toj).unwrap();
    let botris = client.platform_info(Platform::Botris).unwrap();
    let io = client.platform_info(Platform::Io).unwrap();
    assert_eq!(toj.theta_dim, 247);
    assert_eq!(botris.theta_dim, 156);
    assert_eq!(io.theta_dim, 193);
    assert_eq!(toj.topout_height, Some(20));
    assert_eq!(botris.topout_height, None);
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
        board: vec![0; haipa_craft::protocol::BOARD_HEIGHT],
        current: Piece::T,
        position: [3, 20],
        rotation: 0,
        start_y: 20,
        queue: vec![Piece::I, Piece::O, Piece::S, Piece::Z, Piece::J, Piece::L],
        hold: None,
        can_hold: true,
        state: serde_json::json!({"combo": 0, "b2b": false, "under_attack": 0}),
        allow_stall: false,
        burst_max: 1.0,
        burst_credit: 0.0,
        opponent: None,
    };
    let error = client
        .move_piece(&move_params)
        .expect_err("move before configure must fail");
    assert!(format!("{error:#}").contains("not_configured"), "{error:#}");
    client
        .configure(&ConfigureParams {
            platform: Platform::Toj,
            theta: info.default_theta.clone(),
            spawn_height: 20,
            options: SeatOptions { budget: 10 },
        })
        .expect("configure seat");
    assert!(placement(client.move_piece(&move_params).unwrap()).is_some());
    for rows in [1, 24, 48] {
        let mut short = move_params.clone();
        short.board = vec![0; rows];
        assert!(
            placement(client.move_piece(&short).unwrap()).is_some(),
            "board with {rows} rows must be accepted"
        );
    }
    for start_y in [0, 1, 22] {
        let mut params = move_params.clone();
        params.start_y = start_y;
        assert!(
            placement(client.move_piece(&params).unwrap()).is_some(),
            "start_y {start_y} must be accepted"
        );
    }
}

#[test]
fn can_hold_false_forbids_hold() {
    let Some(binary) = engine_binary() else {
        return;
    };
    let handshake = probe_engine(&binary).expect("engine probe");
    let info = handshake.platform(Platform::Io).unwrap();
    let mut client = EngineClient::spawn(&binary).expect("engine handshake");
    client
        .configure(&ConfigureParams {
            platform: Platform::Io,
            theta: info.default_theta.clone(),
            spawn_height: 21,
            options: SeatOptions { budget: 200 },
        })
        .expect("configure seat");
    let params = MoveParams {
        board: vec![0; haipa_craft::protocol::BOARD_HEIGHT],
        current: Piece::T,
        position: [3, 21],
        rotation: 0,
        start_y: 21,
        queue: vec![Piece::I, Piece::O, Piece::S, Piece::Z, Piece::J, Piece::L],
        hold: Some(Piece::L),
        can_hold: true,
        state: serde_json::json!({"combo": 0, "b2b": 0, "garbage": [], "multiplier": 1.0, "opener_remaining": 14}),
        allow_stall: false,
        burst_max: 1.0,
        burst_credit: 0.0,
        opponent: None,
    };
    let allowed =
        placement(client.move_piece(&params).expect("move with can_hold")).expect("placement");
    assert!(allowed.hold, "can_hold=true must allow the engine to hold");
    let locked = placement(
        client
            .move_piece(&MoveParams {
                can_hold: false,
                ..params
            })
            .expect("move without can_hold"),
    )
    .expect("placement");
    assert!(!locked.hold, "can_hold=false must forbid holding");
    assert_eq!(locked.piece, Piece::T);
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
        ..MatchOptions::default()
    };
    let expected = [
        (
            Platform::Toj,
            PlayerResult {
                attack: 4,
                raw_attack: 4,
                clear: 2,
                moves: 8,
                dead: false,
                b2b: 1,
                b2b_break: 0,
            },
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 8,
                dead: false,
                ..PlayerResult::default()
            },
        ),
        (
            Platform::Botris,
            PlayerResult {
                attack: 5,
                raw_attack: 5,
                clear: 2,
                moves: 8,
                dead: false,
                b2b: 2,
                b2b_break: 0,
            },
            PlayerResult {
                attack: 5,
                raw_attack: 5,
                clear: 2,
                moves: 8,
                dead: false,
                b2b: 2,
                b2b_break: 0,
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
                b2b: 1,
                b2b_break: 0,
            },
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 8,
                dead: false,
                ..PlayerResult::default()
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
            None,
        )
        .expect("first batch");
        let second = run_batch(
            &binary,
            std::slice::from_ref(&job),
            1,
            cancel,
            None,
            None,
            None,
        )
        .expect("second batch");
        assert_eq!(
            first, second,
            "{platform} mirror match must be deterministic"
        );
        assert_eq!(
            first[0].first, expected_first,
            "{platform} first seat must match the pinned golden result"
        );
        assert_eq!(
            first[0].second, expected_second,
            "{platform} second seat must match the pinned golden result"
        );
        assert_eq!(
            first[0].composition.is_some(),
            platform == Platform::Io,
            "{platform} composition presence"
        );
    }
}

#[test]
fn zero_theta_top_edge_placements_are_pinned() {
    let Some(binary) = engine_binary() else {
        return;
    };
    let handshake = probe_engine(&binary).expect("engine probe");
    let cases = [
        (
            Platform::Toj,
            50,
            30,
            1,
            1,
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 37,
                dead: true,
                ..PlayerResult::default()
            },
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 0,
                moves: 37,
                dead: true,
                ..PlayerResult::default()
            },
        ),
        (
            Platform::Botris,
            300,
            100,
            2,
            2,
            PlayerResult {
                attack: 4,
                raw_attack: 4,
                clear: 5,
                moves: 52,
                dead: true,
                b2b: 2,
                b2b_break: 1,
            },
            PlayerResult {
                attack: 4,
                raw_attack: 4,
                clear: 5,
                moves: 52,
                dead: true,
                b2b: 2,
                b2b_break: 1,
            },
        ),
        (
            Platform::Io,
            150,
            50,
            2,
            2,
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 6,
                moves: 60,
                dead: true,
                b2b: 2,
                b2b_break: 1,
            },
            PlayerResult {
                attack: 0,
                raw_attack: 0,
                clear: 6,
                moves: 60,
                dead: true,
                b2b: 2,
                b2b_break: 1,
            },
        ),
    ];
    for (platform, moves, budget, seed_first, seed_second, first, second) in cases {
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
                ..MatchOptions::default()
            },
            label: String::new(),
            ..MatchJob::default()
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let results = run_batch(
            &binary,
            std::slice::from_ref(&job),
            1,
            cancel,
            None,
            None,
            None,
        )
        .expect("zero theta batch");
        assert_eq!(
            results[0].first, first,
            "{platform} zero-theta first seat changed"
        );
        assert_eq!(
            results[0].second, second,
            "{platform} zero-theta second seat changed"
        );
        assert_eq!(
            results[0].composition.is_some(),
            platform == Platform::Io,
            "{platform} zero-theta composition presence"
        );
    }
}
