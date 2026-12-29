use std::path::PathBuf;
use std::process::Command;

fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_haipa-craft")
}

fn engine_binary() -> Option<PathBuf> {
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

#[test]
fn help_lists_every_command() {
    let output = Command::new(binary())
        .arg("--help")
        .output()
        .expect("run haipa-craft --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for command in ["tune", "compare", "connect", "tui"] {
        assert!(
            stdout.contains(command),
            "missing command {command} in help:\n{stdout}"
        );
    }
}

#[test]
fn invalid_usage_exits_two() {
    let output = Command::new(binary())
        .arg("compare")
        .output()
        .expect("run compare without arguments");
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("required arguments") || error.contains("Usage:"),
        "unexpected stderr: {error}"
    );
}

#[test]
fn tui_rejects_plain_mode() {
    let output = Command::new(binary())
        .args(["--plain", "tui"])
        .output()
        .expect("run plain tui");
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("--plain is not supported"), "{error}");
}

#[test]
fn tune_rejects_invalid_population_before_starting_engine() {
    let output = Command::new(binary())
        .args([
            "tune",
            "--population",
            "1",
            "--engine",
            "/nonexistent/haipa_engine",
        ])
        .output()
        .expect("run tune with invalid population");
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("population must be at least 2"),
        "unexpected stderr: {error}"
    );
}

#[test]
fn tune_help_lists_standard_defaults() {
    let output = Command::new(binary())
        .args(["tune", "--help"])
        .output()
        .expect("run tune --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("--anchors <ANCHORS>\n          [default: 5]"),
        "{stdout}"
    );
    assert!(
        stdout.contains("--matches-per-anchor <MATCHES_PER_ANCHOR>\n          [default: 2]"),
        "{stdout}"
    );
    assert!(
        stdout.contains("--promote-cap <PROMOTE_CAP>\n          [default: 1]"),
        "{stdout}"
    );
    assert!(
        stdout.contains("Maximum matches per anchor with adaptive re-evaluation (default 4)"),
        "{stdout}"
    );
    assert!(stdout.contains("--no-adaptive"), "{stdout}");
    assert!(stdout.contains("--score-formula <FORMULA>"), "{stdout}");
    assert!(stdout.contains("winrate + app"), "{stdout}");
}

#[test]
fn tune_rejects_invalid_score_formula_before_starting_engine() {
    let output = Command::new(binary())
        .args([
            "tune",
            "--score-formula",
            "winrate + nope",
            "--engine",
            "/nonexistent/haipa_engine",
        ])
        .output()
        .expect("run tune with invalid score formula");
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("unknown term"), "unexpected stderr: {error}");
    assert!(error.contains("b2b_break"), "unexpected stderr: {error}");
}

#[test]
fn tune_rejects_invalid_adaptive_flags_before_starting_engine() {
    let cases: Vec<(&[&str], &str)> = vec![
        (
            &["--adaptive", "--matches-per-anchor", "1"],
            "adaptive re-evaluation requires matches-per-anchor at least 2",
        ),
        (
            &["--matches-per-anchor", "1"],
            "adaptive re-evaluation requires matches-per-anchor at least 2",
        ),
        (
            &["--no-adaptive", "--max-matches-per-anchor", "4"],
            "max-matches-per-anchor requires adaptive re-evaluation",
        ),
        (
            &[
                "--adaptive",
                "--matches-per-anchor",
                "4",
                "--max-matches-per-anchor",
                "2",
            ],
            "max-matches-per-anchor must be at least matches-per-anchor",
        ),
    ];
    for (flags, want) in cases {
        let mut args = vec!["tune"];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["--engine", "/nonexistent/haipa_engine"]);
        let output = Command::new(binary())
            .args(&args)
            .output()
            .expect("run tune with invalid adaptive flags");
        assert_eq!(output.status.code(), Some(1));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(want), "unexpected stderr: {error}");
    }
}

#[test]
fn tune_rejects_invalid_anchor_count_before_starting_engine() {
    let output = Command::new(binary())
        .args([
            "tune",
            "--anchors",
            "0",
            "--engine",
            "/nonexistent/haipa_engine",
        ])
        .output()
        .expect("run tune with invalid anchors");
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("anchors must be at least 1"),
        "unexpected stderr: {error}"
    );
}

#[test]
fn missing_engine_reports_a_clear_error() {
    let output = Command::new(binary())
        .args([
            "compare",
            "defaults",
            "defaults",
            "1",
            "1",
            "--engine",
            "/nonexistent/haipa_engine",
        ])
        .output()
        .expect("run compare with missing engine");
    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("cannot start engine service"),
        "unexpected stderr: {error}"
    );
    assert!(
        error.contains("--engine"),
        "missing engine resolution hint: {error}"
    );
}

#[test]
fn compare_accepts_per_player_engine_and_budget_flags() {
    let Some(engine) = engine_binary() else {
        eprintln!(
            "skipping CLI compare per-player test: set HAIPA_ENGINE to a haipa_engine binary"
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("engine_a");
    let second = dir.path().join("engine_b");
    #[cfg(unix)]
    {
        let target = std::fs::canonicalize(&engine).unwrap();
        std::os::unix::fs::symlink(&target, &first).unwrap();
        std::os::unix::fs::symlink(&target, &second).unwrap();
    }
    #[cfg(not(unix))]
    {
        std::fs::copy(&engine, &first).unwrap();
        std::fs::copy(&engine, &second).unwrap();
    }
    let output = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "2",
            "7",
            "--moves",
            "8",
            "--engine-first",
            first.to_str().unwrap(),
            "--engine-second",
            second.to_str().unwrap(),
            "--budget-first",
            "5",
            "--budget-second",
            "7",
        ])
        .output()
        .expect("run compare with per-player engines");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("platform=toj seeds=[7] games=2 total=2"),
        "stdout: {stdout}"
    );
}

#[test]
fn compare_runs_in_plain_mode_with_an_engine() {
    let Some(engine) = engine_binary() else {
        eprintln!("skipping CLI compare test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let output = Command::new(binary())
        .args([
            "compare", "defaults", "defaults", "2", "7", "--budget", "10", "--moves", "12",
        ])
        .arg("--engine")
        .arg(&engine)
        .output()
        .expect("run compare");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("platform=toj seeds=[7] games=2 total=2"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("seed 7:"), "stdout: {stdout}");
    assert!(
        stdout.contains("attack per piece") || stdout.contains("verdict:"),
        "stdout: {stdout}"
    );
}
