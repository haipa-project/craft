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
        stdout.contains("--promote-cap <PROMOTE_CAP>\n          [default: 1]"),
        "{stdout}"
    );
    assert!(!stdout.contains("--anchors"), "{stdout}");
    assert!(!stdout.contains("--matches-per-anchor"), "{stdout}");
    assert!(!stdout.contains("--max-matches-per-anchor"), "{stdout}");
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
fn tune_rejects_removed_anchor_and_match_flags() {
    let cases: Vec<&[&str]> = vec![
        &["--anchors", "5"],
        &["--matches-per-anchor", "2"],
        &["--max-matches-per-anchor", "4"],
    ];
    for flags in cases {
        let mut args = vec!["tune"];
        args.extend_from_slice(flags);
        args.extend_from_slice(&["--engine", "/nonexistent/haipa_engine"]);
        let output = Command::new(binary())
            .args(&args)
            .output()
            .expect("run tune with removed flag");
        assert_eq!(output.status.code(), Some(2));
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("unexpected argument"),
            "unexpected stderr: {error}"
        );
    }
}

#[test]
fn tune_rejects_conflicting_adaptive_flags_before_starting_engine() {
    let output = Command::new(binary())
        .args([
            "tune",
            "--adaptive",
            "--no-adaptive",
            "--engine",
            "/nonexistent/haipa_engine",
        ])
        .output()
        .expect("run tune with conflicting adaptive flags");
    assert_eq!(output.status.code(), Some(2));
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("cannot be used with"),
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

fn report_json(path: &std::path::Path) -> serde_json::Value {
    let contents = std::fs::read_to_string(path).expect("read JSON report");
    serde_json::from_str(&contents).expect("parse JSON report")
}

#[test]
fn compare_json_records_engines_and_options() {
    let Some(engine) = engine_binary() else {
        eprintln!("skipping CLI compare JSON test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let report_path = directory.path().join("report.json");
    let output = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "1",
            "7",
            "--moves",
            "8",
            "--budget",
            "10",
            "--threads",
            "3",
        ])
        .arg("--engine")
        .arg(&engine)
        .arg("--json")
        .arg(&report_path)
        .output()
        .expect("run compare with JSON report");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = report_json(&report_path);
    assert_eq!(report["platform"].as_str(), Some("toj"));
    assert_eq!(report["games"].as_u64(), Some(1));
    assert_eq!(report["seeds"], serde_json::json!([7]));
    assert_eq!(report["engines"]["first"].as_str(), engine.to_str());
    assert_eq!(report["engines"]["second"].as_str(), engine.to_str());
    assert_eq!(report["options"]["moves"].as_u64(), Some(8));
    assert_eq!(report["options"]["budget"].as_u64(), Some(10));
    assert!(report["options"]["budget_first"].is_null());
    assert!(report["options"]["budget_second"].is_null());
    assert_eq!(report["options"]["threads"].as_u64(), Some(3));

    let first = directory.path().join("engine_a");
    let second = directory.path().join("engine_b");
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
    let pair_path = directory.path().join("pair.json");
    let output = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "1",
            "7",
            "--moves",
            "8",
            "--budget",
            "10",
            "--threads",
            "3",
        ])
        .arg("--engine-first")
        .arg(&first)
        .arg("--engine-second")
        .arg(&second)
        .args(["--budget-first", "5", "--budget-second", "7"])
        .arg("--json")
        .arg(&pair_path)
        .output()
        .expect("run compare with per-player engines and JSON report");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = report_json(&pair_path);
    assert_eq!(report["engines"]["first"].as_str(), first.to_str());
    assert_eq!(report["engines"]["second"].as_str(), second.to_str());
    assert_eq!(report["options"]["budget_first"].as_u64(), Some(5));
    assert_eq!(report["options"]["budget_second"].as_u64(), Some(7));
    assert_eq!(report["options"]["threads"].as_u64(), Some(3));

    let first_only_path = directory.path().join("first_only.json");
    let output = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "1",
            "7",
            "--moves",
            "8",
            "--budget",
            "10",
            "--threads",
            "3",
        ])
        .arg("--engine")
        .arg(&second)
        .arg("--engine-first")
        .arg(&first)
        .arg("--json")
        .arg(&first_only_path)
        .output()
        .expect("run compare with only first engine override");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = report_json(&first_only_path);
    assert_eq!(report["engines"]["first"].as_str(), first.to_str());
    assert_eq!(report["engines"]["second"].as_str(), second.to_str());

    let default_threads_path = directory.path().join("default_threads.json");
    let output = Command::new(binary())
        .args([
            "--plain", "compare", "defaults", "defaults", "1", "7", "--moves", "8", "--budget",
            "10",
        ])
        .arg("--engine")
        .arg(&engine)
        .arg("--json")
        .arg(&default_threads_path)
        .output()
        .expect("run compare with default threads and JSON report");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report = report_json(&default_threads_path);
    let default_threads = std::thread::available_parallelism()
        .map(|count| count.get().saturating_sub(1).max(1))
        .unwrap_or(1);
    assert_eq!(
        report["options"]["threads"].as_u64(),
        Some(default_threads as u64)
    );
}

#[test]
fn compare_json_lifecycle_completed_and_failed_and_write_failure() {
    let Some(engine) = engine_binary() else {
        eprintln!(
            "skipping CLI compare JSON lifecycle test: set HAIPA_ENGINE to a haipa_engine binary"
        );
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let report_path = directory.path().join("report.json");
    let output = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "1",
            "7",
            "--moves",
            "8",
            "--budget",
            "10",
            "--threads",
            "1",
        ])
        .arg("--engine")
        .arg(&engine)
        .arg("--json")
        .arg(&report_path)
        .output()
        .expect("run compare with JSON report");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 1);
    let report = report_json(&report_path);
    assert_eq!(report["games"].as_u64(), Some(1));

    let failed_directory = tempfile::tempdir().unwrap();
    let failed_path = failed_directory.path().join("failed.json");
    let output = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "1",
            "7",
            "--moves",
            "8",
            "--budget",
            "10",
            "--threads",
            "1",
            "--engine",
            "/nonexistent/haipa_engine",
        ])
        .arg("--json")
        .arg(&failed_path)
        .output()
        .expect("run compare with missing engine");
    assert_eq!(output.status.code(), Some(1));
    assert!(!failed_path.exists());

    let write_directory = tempfile::tempdir().unwrap();
    let write_path = write_directory
        .path()
        .join("missing_parent")
        .join("report.json");
    let output = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "1",
            "7",
            "--moves",
            "8",
            "--budget",
            "10",
            "--threads",
            "1",
        ])
        .arg("--engine")
        .arg(&engine)
        .arg("--json")
        .arg(&write_path)
        .output()
        .expect("run compare with unwritable JSON report");
    assert_eq!(
        output.status.code(),
        Some(1),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    for expected in [
        "platform=toj seeds=[7] games=1 total=1",
        "seed 7:",
        "attack per piece",
        "metrics pooled:",
        "non-inferiority:",
    ] {
        assert!(
            stdout.contains(expected),
            "missing {expected} in stdout: {stdout}"
        );
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("cannot write JSON report"),
        "stderr: {stderr}"
    );
    assert!(!write_path.exists());

    let invalid_directory = tempfile::tempdir().unwrap();
    let invalid_path = invalid_directory.path().join("invalid.json");
    let output = Command::new(binary())
        .args(["--plain", "compare", "defaults", "defaults", "0", "7"])
        .arg("--engine")
        .arg(&engine)
        .arg("--json")
        .arg(&invalid_path)
        .output()
        .expect("run compare with invalid games");
    assert_eq!(output.status.code(), Some(1));
    assert!(!invalid_path.exists());
}

#[cfg(unix)]
#[test]
fn compare_json_cancelled_run_writes_no_report() {
    let Some(engine) = engine_binary() else {
        eprintln!(
            "skipping CLI compare cancellation test: set HAIPA_ENGINE to a haipa_engine binary"
        );
        return;
    };
    let directory = tempfile::tempdir().unwrap();
    let report_path = directory.path().join("report.json");
    let mut child = Command::new(binary())
        .args([
            "--plain",
            "compare",
            "defaults",
            "defaults",
            "128",
            "101,102",
            "--moves",
            "3600",
            "--budget",
            "200",
            "--threads",
            "1",
        ])
        .arg("--engine")
        .arg(&engine)
        .arg("--json")
        .arg(&report_path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn compare");
    std::thread::sleep(std::time::Duration::from_millis(300));
    let signal = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .expect("send SIGINT");
    assert!(signal.success(), "kill failed: {signal}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        match child.try_wait().unwrap() {
            Some(status) => break status,
            None if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                panic!("compare did not exit after SIGINT");
            }
            None => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    };
    assert_eq!(status.code(), Some(130));
    assert!(!report_path.exists());
}
