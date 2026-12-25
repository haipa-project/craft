use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::engine::probe_engine;
use crate::game::runner::{run_batch as run_local_batch, run_batch_engines};
use crate::game::{
    BatchCallback, BatchUpdate, EngineBinaries, EngineSlot, MatchError, MatchJob, MatchOptions,
};
use crate::platform::Platform;
use crate::progress::{Reporter, Snapshot};

use super::{run_client, test_engine_binary, ClientConfig, Server, ServerConfig, MAX_RESERVE};

#[derive(Default)]
struct RecordingReporter {
    logs: Mutex<Vec<String>>,
    snapshots: Mutex<Vec<Snapshot>>,
}

impl Reporter for RecordingReporter {
    fn update(&self, snapshot: Snapshot) {
        self.snapshots
            .lock()
            .expect("snapshots poisoned")
            .push(snapshot);
    }

    fn log(&self, line: &str) {
        self.logs
            .lock()
            .expect("logs poisoned")
            .push(line.to_string());
    }
}

impl RecordingReporter {
    fn contains(&self, text: &str) -> bool {
        self.logs
            .lock()
            .expect("logs poisoned")
            .iter()
            .any(|line| line.contains(text))
    }

    fn last_state(&self) -> String {
        self.snapshots
            .lock()
            .expect("snapshots poisoned")
            .last()
            .map(|snapshot| snapshot.state.clone())
            .unwrap_or_default()
    }
}

struct RawClient {
    writer: TcpStream,
    reader: BufReader<TcpStream>,
}

impl RawClient {
    fn connect(addr: SocketAddr) -> Self {
        let stream = TcpStream::connect(addr).expect("raw connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let reader = BufReader::new(stream.try_clone().unwrap());
        Self {
            writer: stream,
            reader,
        }
    }

    fn raw(&mut self, line: &str) -> Value {
        self.writer.write_all(line.as_bytes()).unwrap();
        self.writer.write_all(b"\n").unwrap();
        self.writer.flush().unwrap();
        let mut response = String::new();
        let read = self.reader.read_line(&mut response).unwrap();
        assert!(read > 0, "host closed connection");
        serde_json::from_str(response.trim_end()).expect("host sent invalid JSON")
    }

    fn request(&mut self, command: &str, data: Value) -> Value {
        let frame = json!({"command": command, "data": data});
        self.raw(&frame.to_string())
    }
}

fn fixture(engine: &Path, platform: Platform, moves: u64, budget: u64) -> Vec<MatchJob> {
    let handshake = probe_engine(engine).expect("engine handshake");
    let info = handshake.platform(platform).expect("platform info");
    let first = info.default_theta.clone();
    let mut second = first.clone();
    second[0] += 0.1;
    let options = MatchOptions {
        moves,
        budget,
        ..MatchOptions::default()
    };
    vec![
        MatchJob {
            platform,
            theta_first: first.clone(),
            theta_second: second.clone(),
            seed_first: 11,
            seed_second: 12,
            options: options.clone(),
            label: "first".to_string(),
            ..MatchJob::default()
        },
        MatchJob {
            platform,
            theta_first: second,
            theta_second: first.clone(),
            seed_first: 13,
            seed_second: 14,
            options: options.clone(),
            label: "second".to_string(),
            ..MatchJob::default()
        },
        MatchJob {
            platform,
            theta_first: first.clone(),
            theta_second: first,
            seed_first: 15,
            seed_second: 16,
            options,
            label: "third".to_string(),
            ..MatchJob::default()
        },
    ]
}

fn wait_for(mut condition: impl FnMut() -> bool, message: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if condition() {
            return;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("{message}");
}

fn wait_work(raw: &mut RawClient, count: usize) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let response = raw.request("work", json!({"count": count}));
        assert!(response.get("error").is_none(), "work error: {response}");
        if !response["data"]["jobs"].as_array().unwrap().is_empty() {
            return response;
        }
        assert_eq!(response["data"]["stop"], false);
        assert!(Instant::now() < deadline, "host never offered work");
        thread::sleep(Duration::from_millis(10));
    }
}

fn reporter_pair() -> (Arc<RecordingReporter>, Arc<dyn Reporter>) {
    let recorder = Arc::new(RecordingReporter::default());
    let reporter: Arc<dyn Reporter> = recorder.clone();
    (recorder, reporter)
}

#[test]
fn remote_dispatch_matches_local_results() {
    let Some(engine) = test_engine_binary() else {
        println!("skipping remote dispatch test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let (recorder, reporter) = reporter_pair();
    let server = Server::listen(ServerConfig {
        address: "127.0.0.1:0".to_string(),
        platform: Platform::Toj,
        engines: EngineBinaries::single(engine.clone()),
        local_workers: 0,
        reserve: 2,
        reporter,
    })
    .unwrap();
    let (helper_recorder, helper_reporter) = reporter_pair();
    let helper_cancel = Arc::new(AtomicBool::new(false));
    let helper_cancel_flag = helper_cancel.clone();
    let (helper_tx, helper_rx) = mpsc::channel();
    let helper_addr = server.addr().to_string();
    let helper_engine = engine.clone();
    thread::spawn(move || {
        let result = run_client(ClientConfig {
            address: helper_addr,
            workers: 2,
            reserve: 2,
            max_retries: 0,
            engines: EngineBinaries::single(helper_engine),
            reporter: helper_reporter,
            cancel: helper_cancel_flag,
        });
        let _ = helper_tx.send(result);
    });
    wait_for(
        || server.stats().workers == 2 && server.stats().clients == 2,
        "helper did not join",
    );
    let stats = server.stats();
    assert_eq!(stats.capacity, 2);
    assert_eq!(stats.client_list.len(), 2);
    assert!(stats
        .client_list
        .iter()
        .all(|client| client.workers == 1 && !client.address.is_empty()));
    let mut snapshot = Snapshot::new("compare");
    server.apply_stats(&mut snapshot, 4);
    assert_eq!(snapshot.clients, 2);
    assert_eq!(snapshot.workers, 6);
    assert_eq!(snapshot.queued, 0);
    assert_eq!(snapshot.requeued, 0);
    assert_eq!(snapshot.client_list.len(), 2);
    let jobs = fixture(&engine, Platform::Toj, 20, 20);
    let expected = run_local_batch(
        &engine,
        &jobs,
        1,
        Arc::new(AtomicBool::new(false)),
        None,
        None,
        None,
    )
    .unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let update_sink = updates.clone();
    let on_update = move |update: BatchUpdate| {
        update_sink.lock().expect("updates poisoned").push(update);
    };
    let callback: &BatchCallback = &on_update;
    let results = server
        .run_batch(jobs, None, Some(callback), Arc::new(AtomicBool::new(false)))
        .unwrap();
    assert_eq!(results, expected);
    {
        let updates = updates.lock().expect("updates poisoned");
        assert_eq!(updates.len(), 3);
        for update in updates.iter() {
            assert!(!update.local);
            assert!(
                update.running <= 2,
                "running {} exceeded helper capacity",
                update.running
            );
            assert_eq!(update.total, 3);
        }
        assert_eq!(updates.last().unwrap().completed, 3);
    }
    assert_eq!(server.stats().completed, 3);
    assert_eq!(server.stats().requeued, 0);
    wait_for(
        || helper_recorder.contains("reported match"),
        "helper did not report matches",
    );
    wait_for(
        || recorder.contains("match 1 result from"),
        "host did not log helper result",
    );
    assert!(helper_recorder.contains("engine fingerprint"));
    assert_eq!(helper_recorder.last_state(), "connected");
    let helper_snapshots = helper_recorder
        .snapshots
        .lock()
        .expect("snapshots poisoned")
        .clone();
    let labels: Vec<String> = helper_snapshots
        .last()
        .unwrap()
        .metrics
        .iter()
        .map(|metric| metric.label.clone())
        .collect();
    assert_eq!(
        labels,
        [
            "address",
            "workers",
            "reserve",
            "reserved",
            "completed",
            "in-flight",
            "retries"
        ]
    );
    server.close();
    thread::sleep(Duration::from_millis(300));
    assert!(
        helper_rx.try_recv().is_err(),
        "helper exited after host close"
    );
    helper_cancel.store(true, Ordering::SeqCst);
    helper_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("helper did not stop")
        .expect("helper failed on cancel");
}

#[test]
fn raw_protocol_requeue_and_stop_probe() {
    let Some(engine) = test_engine_binary() else {
        println!("skipping raw protocol test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let (recorder, reporter) = reporter_pair();
    let server = Server::listen(ServerConfig {
        address: "127.0.0.1:0".to_string(),
        platform: Platform::Toj,
        engines: EngineBinaries::single(engine.clone()),
        local_workers: 0,
        reserve: 1,
        reporter,
    })
    .unwrap();
    let fingerprint = server.fingerprint().to_string();
    assert_eq!(fingerprint.len(), 16);
    assert!(fingerprint
        .chars()
        .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase()));
    let mut raw = RawClient::connect(server.addr());
    let missing_data = raw.raw(r#"{"command":"probe"}"#);
    assert_eq!(missing_data["error"]["code"], "invalid_request");
    assert!(missing_data["error"]["message"]
        .as_str()
        .unwrap()
        .contains("data"));
    let non_object_data = raw.request("probe", json!(123));
    assert_eq!(non_object_data["error"]["code"], "invalid_request");
    assert!(non_object_data["error"]["message"]
        .as_str()
        .unwrap()
        .contains("object"));
    let probe = raw.request("probe", json!({}));
    assert_eq!(probe["data"]["version"], 1);
    assert_eq!(probe["data"]["platform"], "toj");
    assert_eq!(probe["data"]["fingerprint"], fingerprint);
    assert_eq!(probe["data"]["stopped"], false);
    let work_before_hello = raw.request("work", json!({"count": 1}));
    assert_eq!(work_before_hello["error"]["code"], "handshake_required");
    let submit_before_hello = raw.request(
        "submit",
        json!({"outcome": {"id": 1, "local": false, "result": null, "error": null}}),
    );
    assert_eq!(submit_before_hello["error"]["code"], "handshake_required");

    let wrong_version = raw.request(
        "hello",
        json!({"version": 2, "workers": 1, "platform": "toj", "fingerprint": fingerprint}),
    );
    assert_eq!(wrong_version["error"]["code"], "unsupported_version");
    let message = wrong_version["error"]["message"].as_str().unwrap();
    assert!(
        message.contains("protocol version") && message.contains('2') && message.contains('1'),
        "{message}"
    );
    let future_version_without_fields = raw.request("hello", json!({"version": 2}));
    assert_eq!(
        future_version_without_fields["error"]["code"],
        "unsupported_version"
    );
    let zero_workers = raw.request(
        "hello",
        json!({"version": 1, "workers": 0, "platform": "toj", "fingerprint": fingerprint}),
    );
    assert_eq!(zero_workers["error"]["code"], "invalid_request");
    assert!(zero_workers["error"]["message"]
        .as_str()
        .unwrap()
        .contains("workers"));
    let wrong_platform = raw.request(
        "hello",
        json!({"version": 1, "workers": 1, "platform": "botris", "fingerprint": fingerprint}),
    );
    assert_eq!(wrong_platform["error"]["code"], "platform_mismatch");
    assert!(wrong_platform["error"]["message"]
        .as_str()
        .unwrap()
        .contains("platform"));
    let wrong_fingerprint = raw.request(
        "hello",
        json!({"version": 1, "workers": 1, "platform": "toj", "fingerprint": "0000000000000000"}),
    );
    assert_eq!(wrong_fingerprint["error"]["code"], "fingerprint_mismatch");
    assert!(wrong_fingerprint["error"]["message"]
        .as_str()
        .unwrap()
        .contains("fingerprint"));
    assert_eq!(server.stats().clients, 0);

    let hello = raw.request(
        "hello",
        json!({"version": 1, "workers": 1, "platform": "toj", "fingerprint": fingerprint}),
    );
    assert_eq!(hello["data"]["version"], 1);
    assert_eq!(hello["data"]["platform"], "toj");
    assert_eq!(hello["data"]["fingerprint"], fingerprint);
    assert_eq!(hello["data"]["stopped"], false);
    let stats = server.stats();
    assert_eq!(stats.clients, 1);
    assert_eq!(stats.workers, 1);
    assert_eq!(stats.capacity, 1);
    assert_eq!(stats.client_list.len(), 1);
    assert_eq!(stats.client_list[0].workers, 1);

    let malformed = raw.raw("{not json");
    assert_eq!(malformed["error"]["code"], "invalid_json");
    let zero_count = raw.request("work", json!({"count": 0}));
    assert_eq!(zero_count["error"]["code"], "invalid_request");
    assert!(zero_count["error"]["message"]
        .as_str()
        .unwrap()
        .contains("count"));
    let big_count = raw.request("work", json!({"count": MAX_RESERVE + 1}));
    assert_eq!(big_count["error"]["code"], "invalid_request");
    let empty_work = raw.request("work", json!({"count": 1}));
    assert_eq!(
        empty_work["data"],
        json!({"stop": false, "wait": true, "jobs": []})
    );

    let jobs = fixture(&engine, Platform::Toj, 20, 20);
    let theta_dim = probe_engine(&engine)
        .unwrap()
        .platform(Platform::Toj)
        .unwrap()
        .theta_dim;
    let batch_jobs = jobs[..1].to_vec();
    let server_clone = server.clone();
    let batch = thread::spawn(move || {
        server_clone.run_batch(batch_jobs, None, None, Arc::new(AtomicBool::new(false)))
    });
    let reply = wait_work(&mut raw, 1);
    assert_eq!(reply["data"]["stop"], false);
    assert_eq!(reply["data"]["wait"], false);
    let job = &reply["data"]["jobs"][0];
    assert_eq!(job["id"], 1);
    assert_eq!(job["platform"], "toj");
    assert_eq!(job["theta_first"].as_array().unwrap().len(), theta_dim);
    assert_eq!(job["seed_first"], 11);
    assert_eq!(job["seed_second"], 12);
    assert_eq!(job["options"]["moves"], 20);
    assert_eq!(job["options"]["budget"], 20);
    assert!(recorder.contains("delegated match 1"));
    let error_submit = raw.request(
        "submit",
        json!({"outcome": {"id": 1, "local": false, "result": null, "error": "probe failure"}}),
    );
    assert_eq!(error_submit["data"]["stop"], false);
    let error = batch.join().unwrap().unwrap_err();
    assert!(error.to_string().contains("probe failure"), "{error}");
    assert_eq!(server.stats().completed, 1);
    assert!(recorder.contains("match 1 result from"));
    let duplicate = raw.request(
        "submit",
        json!({"outcome": {"id": 1, "local": false, "result": null, "error": "late"}}),
    );
    assert_eq!(duplicate["data"]["stop"], false);
    assert_eq!(server.stats().completed, 1);

    let batch_jobs = jobs[..1].to_vec();
    let server_clone = server.clone();
    let batch = thread::spawn(move || {
        server_clone.run_batch(batch_jobs, None, None, Arc::new(AtomicBool::new(false)))
    });
    let reply = wait_work(&mut raw, 1);
    assert_eq!(reply["data"]["jobs"][0]["id"], 2);
    drop(raw);
    wait_for(
        || {
            server.stats().requeued == 1
                && server.stats().queued == 1
                && server.stats().clients == 0
        },
        "requeue was not observed",
    );
    assert!(recorder.contains("requeued 1 in-flight matches"));

    let (helper_recorder, helper_reporter) = reporter_pair();
    let helper_cancel = Arc::new(AtomicBool::new(false));
    let helper_cancel_flag = helper_cancel.clone();
    let (helper_tx, helper_rx) = mpsc::channel();
    let helper_addr = server.addr().to_string();
    let helper_engine = engine.clone();
    thread::spawn(move || {
        let result = run_client(ClientConfig {
            address: helper_addr,
            workers: 1,
            reserve: 1,
            max_retries: 0,
            engines: EngineBinaries::single(helper_engine),
            reporter: helper_reporter,
            cancel: helper_cancel_flag,
        });
        let _ = helper_tx.send(result);
    });
    wait_for(
        || server.stats().workers == 1,
        "helper did not join for requeued work",
    );
    let got = batch.join().unwrap().unwrap();
    let expected = run_local_batch(
        &engine,
        &jobs[..1],
        1,
        Arc::new(AtomicBool::new(false)),
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(got, expected);
    wait_for(
        || helper_recorder.contains("reported match 2"),
        "helper did not report requeued match",
    );

    let mut raw2 = RawClient::connect(server.addr());
    let hello2 = raw2.request(
        "hello",
        json!({"version": 1, "workers": 1, "platform": "toj", "fingerprint": fingerprint}),
    );
    assert_eq!(hello2["data"]["stopped"], false);
    let close_server = server.clone();
    let (close_tx, close_rx) = mpsc::channel();
    thread::spawn(move || {
        close_server.close();
        let _ = close_tx.send(());
    });
    let mut stopped_seen = false;
    for _ in 0..100 {
        let probe = raw2.request("probe", json!({}));
        if probe["data"]["stopped"] == true {
            stopped_seen = true;
            assert_eq!(probe["data"]["version"], 1);
            assert_eq!(probe["data"]["platform"], "toj");
            assert_eq!(probe["data"]["fingerprint"], fingerprint);
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert!(stopped_seen, "probe did not report stopped");
    let work_stop = raw2.request("work", json!({"count": 1}));
    assert_eq!(
        work_stop["data"],
        json!({"stop": true, "wait": false, "jobs": []})
    );
    drop(raw2);
    close_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("host close did not finish");
    thread::sleep(Duration::from_millis(300));
    assert!(
        helper_rx.try_recv().is_err(),
        "helper exited after host close"
    );
    helper_cancel.store(true, Ordering::SeqCst);
    helper_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("helper did not stop")
        .expect("helper failed after host close");
}

#[test]
fn local_batch_matches_runner_and_cancel_removes_jobs() {
    let Some(engine) = test_engine_binary() else {
        println!("skipping local batch test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let (_recorder, reporter) = reporter_pair();
    let server = Server::listen(ServerConfig {
        address: "127.0.0.1:0".to_string(),
        platform: Platform::Toj,
        engines: EngineBinaries::single(engine.clone()),
        local_workers: 2,
        reserve: 2,
        reporter,
    })
    .unwrap();
    let jobs = fixture(&engine, Platform::Toj, 20, 20);
    let expected = run_local_batch(
        &engine,
        &jobs,
        1,
        Arc::new(AtomicBool::new(false)),
        None,
        None,
        None,
    )
    .unwrap();
    let updates = Arc::new(Mutex::new(Vec::new()));
    let update_sink = updates.clone();
    let on_update = move |update: BatchUpdate| {
        update_sink.lock().expect("updates poisoned").push(update);
    };
    let callback: &BatchCallback = &on_update;
    let results = server
        .run_batch(
            jobs.clone(),
            None,
            Some(callback),
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    assert_eq!(results, expected);
    {
        let updates = updates.lock().expect("updates poisoned");
        assert_eq!(updates.len(), 3);
        let mut indices: Vec<usize> = updates.iter().map(|update| update.index).collect();
        indices.sort_unstable();
        assert_eq!(indices, vec![0, 1, 2]);
        for (position, update) in updates.iter().enumerate() {
            assert!(update.local);
            assert_eq!(update.completed, position + 1);
            assert!(
                update.running <= 2,
                "running {} exceeded reserve",
                update.running
            );
            assert_eq!(update.total, 3);
        }
    }
    assert_eq!(server.stats().completed, 3);
    assert_eq!(server.stats().in_flight, 0);

    let mut long_job = jobs[0].clone();
    long_job.options.moves = 400;
    long_job.options.budget = 100;
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_flag = cancel.clone();
    let server_clone = server.clone();
    let batch =
        thread::spawn(move || server_clone.run_batch(vec![long_job], None, None, cancel_flag));
    wait_for(
        || server.stats().in_flight >= 1,
        "long job was not enqueued",
    );
    thread::sleep(Duration::from_millis(20));
    cancel.store(true, Ordering::SeqCst);
    let outcome = batch.join().unwrap();
    assert!(
        matches!(outcome, Err(MatchError::Canceled)),
        "canceled batch returned {outcome:?}"
    );
    assert_eq!(server.stats().completed, 3);
    assert_eq!(server.stats().queued, 0);
    assert_eq!(server.stats().in_flight, 0);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(server.stats().completed, 3);
    let small = server
        .run_batch(
            jobs[..1].to_vec(),
            None,
            None,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    let expected_small = run_local_batch(
        &engine,
        &jobs[..1],
        1,
        Arc::new(AtomicBool::new(false)),
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(small, expected_small);
    assert_eq!(server.stats().completed, 4);
    server.close();
}

#[test]
fn remote_dispatch_uses_secondary_engine_and_budget() {
    let Some(engine) = test_engine_binary() else {
        println!(
            "skipping secondary engine dispatch test: set HAIPA_ENGINE to a haipa_engine binary"
        );
        return;
    };
    let directory = tempfile::tempdir().unwrap();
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
    let engines = EngineBinaries::pair(first.clone(), second.clone());
    let (recorder, reporter) = reporter_pair();
    let server = Server::listen(ServerConfig {
        address: "127.0.0.1:0".to_string(),
        platform: Platform::Toj,
        engines: engines.clone(),
        local_workers: 0,
        reserve: 2,
        reporter,
    })
    .unwrap();
    let (helper_recorder, helper_reporter) = reporter_pair();
    let helper_cancel = Arc::new(AtomicBool::new(false));
    let helper_cancel_flag = helper_cancel.clone();
    let (helper_tx, helper_rx) = mpsc::channel();
    let helper_addr = server.addr().to_string();
    let helper_engines = engines.clone();
    thread::spawn(move || {
        let result = run_client(ClientConfig {
            address: helper_addr,
            workers: 1,
            reserve: 1,
            max_retries: 0,
            engines: helper_engines,
            reporter: helper_reporter,
            cancel: helper_cancel_flag,
        });
        let _ = helper_tx.send(result);
    });
    wait_for(
        || server.stats().workers == 1 && server.stats().clients == 1,
        "helper did not join two-engine host",
    );
    let handshake = probe_engine(&first).unwrap();
    let theta = handshake
        .platform(Platform::Toj)
        .unwrap()
        .default_theta
        .clone();
    let job = MatchJob {
        platform: Platform::Toj,
        theta_first: theta.clone(),
        theta_second: theta,
        seed_first: 11,
        seed_second: 12,
        options: MatchOptions {
            moves: 8,
            budget: 10,
            budget_first: Some(2),
            budget_second: Some(3),
        },
        label: "pair".to_string(),
        engine_first: EngineSlot::Primary,
        engine_second: EngineSlot::Secondary,
    };
    let expected = run_batch_engines(
        &engines,
        std::slice::from_ref(&job),
        1,
        Arc::new(AtomicBool::new(false)),
        None,
        None,
        None,
    )
    .unwrap();
    let results = server
        .run_batch(vec![job], None, None, Arc::new(AtomicBool::new(false)))
        .unwrap();
    assert_eq!(results, expected);
    wait_for(
        || helper_recorder.contains("reported match 1"),
        "helper did not report secondary-engine match",
    );
    assert!(recorder.contains("match 1 result from"));
    server.close();
    helper_cancel.store(true, Ordering::SeqCst);
    helper_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("helper did not stop")
        .expect("helper failed on cancel");
}

#[test]
fn helper_rejects_fingerprint_mismatch() {
    let Some(engine) = test_engine_binary() else {
        println!("skipping helper fingerprint test: set HAIPA_ENGINE to a haipa_engine binary");
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut writer = stream;
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let request: Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(request["command"], "probe");
        let response = json!({
            "data": {"version": 1, "platform": "toj", "fingerprint": "0000000000000000", "stopped": false}
        });
        writer
            .write_all(serde_json::to_string(&response).unwrap().as_bytes())
            .unwrap();
        writer.write_all(b"\n").unwrap();
        writer.flush().unwrap();
    });
    let error = run_client(ClientConfig {
        address: addr.to_string(),
        workers: 1,
        reserve: 1,
        max_retries: 0,
        engines: EngineBinaries::single(engine),
        reporter: Arc::new(crate::progress::DiscardReporter),
        cancel: Arc::new(AtomicBool::new(false)),
    })
    .unwrap_err()
    .to_string();
    assert!(error.contains("fingerprint mismatch"), "{error}");
    server.join().unwrap();
}
