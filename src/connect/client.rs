use std::collections::{HashMap, VecDeque};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};

use crate::game::runner::MatchWorker;
use crate::game::MatchError;
use crate::platform::Platform;
use crate::progress::{reporter_log_sink, Metric, Reporter, Snapshot};

use super::wire::{
    Ack, EmptyParams, HelloParams, Outcome, ProbeReply, RpcClient, RpcError, SubmitParams, WireJob,
    WorkParams, WorkReply, COMMAND_HELLO, COMMAND_PROBE, COMMAND_SUBMIT, COMMAND_WORK,
};
use super::{compute_engines_fingerprint, ClientConfig, CONNECT_VERSION, MAX_RESERVE, MAX_WORKERS};

const POLL_INTERVAL: Duration = Duration::from_millis(50);
const PROBE_INTERVAL: Duration = Duration::from_millis(250);
const POLL_SLICE: Duration = Duration::from_millis(25);
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_READ_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_LABEL: &str = "2s";

struct ClientFields {
    state: String,
    message: String,
    retries: usize,
    completed: usize,
    inflight: usize,
    unsent: usize,
    reserved: usize,
    host_closed: bool,
    finished: bool,
}

struct ClientState {
    fields: Mutex<ClientFields>,
    reporter: Arc<dyn Reporter>,
    addr: String,
    workers: usize,
    reserve: usize,
    started: Instant,
}

impl ClientState {
    fn new(addr: String, workers: usize, reserve: usize, reporter: Arc<dyn Reporter>) -> Self {
        Self {
            fields: Mutex::new(ClientFields {
                state: String::new(),
                message: String::new(),
                retries: 0,
                completed: 0,
                inflight: 0,
                unsent: 0,
                reserved: 0,
                host_closed: false,
                finished: false,
            }),
            reporter,
            addr,
            workers,
            reserve,
            started: Instant::now(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClientFields> {
        self.fields.lock().expect("connect client state poisoned")
    }

    fn snapshot_locked(&self, fields: &ClientFields) -> Snapshot {
        let mut snapshot = Snapshot::new("connect");
        snapshot.state = fields.state.clone();
        snapshot.message = fields.message.clone();
        snapshot.workers = self.workers;
        snapshot.running = fields.inflight;
        snapshot.elapsed_ms = self.started.elapsed().as_millis() as u64;
        snapshot.metrics = vec![
            Metric::new("address", self.addr.clone()),
            Metric::new("workers", self.workers.to_string()),
            Metric::new("reserve", self.reserve.to_string()),
            Metric::new("reserved", fields.reserved.to_string()),
            Metric::new("completed", fields.completed.to_string()),
            Metric::new("in-flight", fields.inflight.to_string()),
            Metric::new("retries", fields.retries.to_string()),
        ];
        snapshot
    }

    fn publish(&self) {
        let snapshot = {
            let fields = self.lock();
            self.snapshot_locked(&fields)
        };
        self.reporter.update(snapshot);
    }

    fn set(&self, state: &str, message: &str) {
        {
            let mut fields = self.lock();
            fields.state = state.to_string();
            fields.message = message.to_string();
        }
        self.publish();
    }

    fn retrying(&self, error: &str) -> String {
        let message = format!(
            "cannot reach {}: {error}; retrying in {RETRY_LABEL}",
            self.addr
        );
        {
            let mut fields = self.lock();
            fields.state = "retrying".to_string();
            fields.retries += 1;
            fields.message = message.clone();
        }
        self.publish();
        message
    }

    fn begin_match(&self) {
        {
            let mut fields = self.lock();
            fields.inflight += 1;
        }
        self.publish();
    }

    fn end_match(&self, reported: bool) {
        {
            let mut fields = self.lock();
            fields.inflight = fields.inflight.saturating_sub(1);
            if reported {
                fields.completed += 1;
            } else {
                fields.unsent += 1;
            }
        }
        self.publish();
    }

    fn adjust_reserved(&self, delta: isize) {
        {
            let mut fields = self.lock();
            if delta >= 0 {
                fields.reserved += delta as usize;
            } else {
                fields.reserved = fields.reserved.saturating_sub((-delta) as usize);
            }
        }
        self.publish();
    }

    fn set_reserved(&self, count: usize) {
        {
            let mut fields = self.lock();
            fields.reserved = count;
        }
        self.publish();
    }

    fn connected(&self) {
        let message = format!(
            "connected to {} with {} workers, reserving {} matches",
            self.addr, self.workers, self.reserve
        );
        {
            let mut fields = self.lock();
            fields.retries = 0;
            fields.state = "connected".to_string();
            fields.message = message.clone();
            fields.inflight = 0;
            fields.reserved = 0;
            fields.unsent = 0;
            fields.host_closed = false;
            fields.finished = false;
        }
        self.publish();
        self.log(&message);
    }

    fn host_stopped(&self) -> String {
        let message = {
            let mut fields = self.lock();
            if fields.finished {
                return String::new();
            }
            fields.host_closed = true;
            fields.state = "disconnected".to_string();
            let message = if fields.inflight > 0 {
                format!(
                    "host stopped; aborting {} in-flight matches",
                    fields.inflight
                )
            } else {
                "host stopped; disconnecting".to_string()
            };
            fields.message = message.clone();
            message
        };
        self.publish();
        self.log(&message);
        message
    }

    fn connection_lost(&self, error: &str) -> String {
        let message = {
            let mut fields = self.lock();
            if fields.finished {
                return String::new();
            }
            fields.state = "disconnected".to_string();
            let message = if fields.inflight > 0 {
                format!(
                    "lost connection to host: {error}; aborting {} in-flight matches",
                    fields.inflight
                )
            } else {
                format!("lost connection to host: {error}")
            };
            fields.message = message.clone();
            message
        };
        self.publish();
        self.log(&message);
        message
    }

    fn finish_session(&self) {
        let mut fields = self.lock();
        fields.finished = true;
    }

    fn lost(&self) -> usize {
        let fields = self.lock();
        fields.inflight + fields.unsent
    }

    fn log(&self, line: &str) {
        self.reporter.log(line);
    }
}

struct SessionShared {
    state: Arc<ClientState>,
    external_cancel: Arc<AtomicBool>,
    cancel: AtomicBool,
    watch_stop: AtomicBool,
    host_stopped: AtomicBool,
    error: Mutex<Option<String>>,
    handles: Mutex<Vec<TcpStream>>,
}

impl SessionShared {
    fn cancel_requested(&self) -> bool {
        self.external_cancel.load(Ordering::Relaxed) || self.cancel.load(Ordering::Relaxed)
    }

    fn shutdown_all(&self) {
        let handles = self
            .handles
            .lock()
            .expect("connect connection handles poisoned");
        for stream in handles.iter() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        self.shutdown_all();
    }

    fn fail(&self, error: String) {
        {
            let mut slot = self
                .error
                .lock()
                .expect("connect session error slot poisoned");
            if slot.is_none() {
                *slot = Some(error);
            }
        }
        self.request_cancel();
    }

    fn add_handle(&self, stream: TcpStream) {
        self.handles
            .lock()
            .expect("connect connection handles poisoned")
            .push(stream);
    }

    fn take_error(&self) -> Option<String> {
        self.error
            .lock()
            .expect("connect session error slot poisoned")
            .take()
    }
}

struct SessionEnd {
    host_stopped: bool,
    error: Option<String>,
}

enum EstablishError {
    Fatal(anyhow::Error),
    Retry(String),
}

pub(super) fn run_client(config: ClientConfig) -> Result<()> {
    if config.workers < 1 || config.workers > MAX_WORKERS {
        bail!("workers must be between 1 and {MAX_WORKERS}");
    }
    if config.reserve > MAX_RESERVE {
        bail!("reserve must be between 1 and {MAX_RESERVE}");
    }
    let reserve = if config.reserve == 0 {
        config.workers
    } else {
        config.reserve
    };
    let state = Arc::new(ClientState::new(
        config.address.clone(),
        config.workers,
        reserve,
        config.reporter.clone(),
    ));
    state.set(
        "connecting",
        &format!(
            "connecting to {} with {} workers reserving {} matches",
            config.address, config.workers, reserve
        ),
    );
    let log = reporter_log_sink(&config.reporter);
    let mut fingerprints: HashMap<Platform, String> = HashMap::new();
    let mut failures = 0usize;
    loop {
        if config.cancel.load(Ordering::Relaxed) {
            state.set("done", "stopped");
            return Ok(());
        }
        match establish_session(&config, &state, &mut fingerprints) {
            Ok(connections) => {
                failures = 0;
                let mut engines = Vec::with_capacity(config.workers);
                for _ in 0..config.workers {
                    match MatchWorker::spawn_engines(&config.engines, Some(Arc::clone(&log))) {
                        Ok(worker) => engines.push(worker),
                        Err(error) => {
                            drop(connections);
                            state.set("error", &error.to_string());
                            return Err(error);
                        }
                    }
                }
                let end = run_session(&config, &state, connections, engines, reserve);
                if config.cancel.load(Ordering::Relaxed) {
                    state.set("done", "stopped");
                    return Ok(());
                }
                let lost = state.lost();
                let message = retry_message(
                    &config.address,
                    end.error.as_deref(),
                    end.host_stopped,
                    lost,
                );
                state.set("retrying", &message);
                state.log(&message);
                if !wait_retry(&config.cancel) {
                    state.set("done", "stopped");
                    return Ok(());
                }
            }
            Err(EstablishError::Fatal(error)) => {
                state.set("error", &error.to_string());
                return Err(error);
            }
            Err(EstablishError::Retry(error)) => {
                if config.cancel.load(Ordering::Relaxed) {
                    state.set("done", "stopped");
                    return Ok(());
                }
                failures += 1;
                if retry_limit_reached(failures, config.max_retries) {
                    let message = format!(
                        "cannot reach {} after {} retries: {error}",
                        config.address, config.max_retries
                    );
                    state.set("error", &message);
                    return Err(anyhow!(message));
                }
                let message = state.retrying(&error);
                state.log(&message);
                if !wait_retry(&config.cancel) {
                    state.set("done", "stopped");
                    return Ok(());
                }
            }
        }
    }
}

fn retry_limit_reached(failures: usize, max_retries: usize) -> bool {
    max_retries > 0 && failures > max_retries
}

fn per_worker_capacity(reserve: usize, workers: usize) -> usize {
    (reserve / workers).max(1)
}

fn wait_retry(cancel: &Arc<AtomicBool>) -> bool {
    wait_unless_canceled(cancel, RETRY_INTERVAL)
}

fn wait_unless_canceled(cancel: &Arc<AtomicBool>, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        thread::sleep((deadline - now).min(POLL_SLICE));
    }
}

fn connect_tcp(address: &str, timeout: Duration) -> std::io::Result<TcpStream> {
    let addresses: Vec<SocketAddr> = address.to_socket_addrs()?.collect();
    if addresses.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrNotAvailable,
            format!("{address} resolved to no socket addresses"),
        ));
    }
    let mut last_error = None;
    for addr in addresses {
        match TcpStream::connect_timeout(&addr, timeout) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| std::io::Error::other("connection failed")))
}

fn fingerprint_mismatch_error(platform: Platform, host: &str, client: &str) -> anyhow::Error {
    anyhow!(
        "engine fingerprint mismatch on platform {platform}: host {host}, client {client} (one side runs a stale engine build or a different haipa_engine)"
    )
}

fn establish_session(
    config: &ClientConfig,
    state: &ClientState,
    fingerprints: &mut HashMap<Platform, String>,
) -> std::result::Result<Vec<TcpStream>, EstablishError> {
    if config.cancel.load(Ordering::Relaxed) {
        return Err(EstablishError::Retry("interrupted".to_string()));
    }
    let stream = connect_tcp(&config.address, DIAL_TIMEOUT)
        .map_err(|error| EstablishError::Retry(error.to_string()))?;
    stream
        .set_read_timeout(Some(DIAL_TIMEOUT))
        .map_err(|error| EstablishError::Retry(error.to_string()))?;
    stream
        .set_write_timeout(Some(DIAL_TIMEOUT))
        .map_err(|error| EstablishError::Retry(error.to_string()))?;
    let mut rpc =
        RpcClient::new(stream).map_err(|error| EstablishError::Retry(error.to_string()))?;
    let probe: ProbeReply =
        match rpc.call_versioned(COMMAND_PROBE, &EmptyParams {}, CONNECT_VERSION) {
            Ok(reply) => reply,
            Err(RpcError::Remote { code, message }) => {
                return Err(EstablishError::Fatal(anyhow!(
                    "host rejected probe [{code}]: {message}"
                )));
            }
            Err(RpcError::Protocol(message)) => {
                return Err(EstablishError::Fatal(anyhow!(
                    "invalid host probe response: {message}"
                )));
            }
            Err(RpcError::Io(message)) => return Err(EstablishError::Retry(message)),
        };
    if probe.stopped {
        return Err(EstablishError::Retry("host is stopping".to_string()));
    }
    let local_fingerprint = match fingerprints.get(&probe.platform) {
        Some(fingerprint) => fingerprint.clone(),
        None => {
            let fingerprint = compute_engines_fingerprint(&config.engines, probe.platform)
                .map_err(|error| {
                    EstablishError::Fatal(error.context("cannot compute local engine fingerprint"))
                })?;
            fingerprints.insert(probe.platform, fingerprint.clone());
            fingerprint
        }
    };
    if probe.fingerprint != local_fingerprint {
        return Err(EstablishError::Fatal(fingerprint_mismatch_error(
            probe.platform,
            &probe.fingerprint,
            &local_fingerprint,
        )));
    }
    state.log(&format!(
        "engine fingerprint {} (platform {})",
        local_fingerprint, probe.platform
    ));
    drop(rpc);
    let mut connections = Vec::with_capacity(config.workers);
    for _ in 0..config.workers {
        if config.cancel.load(Ordering::Relaxed) {
            return Err(EstablishError::Retry("interrupted".to_string()));
        }
        let stream = connect_tcp(&config.address, DIAL_TIMEOUT)
            .map_err(|error| EstablishError::Retry(error.to_string()))?;
        stream
            .set_read_timeout(Some(DIAL_TIMEOUT))
            .map_err(|error| EstablishError::Retry(error.to_string()))?;
        stream
            .set_write_timeout(Some(DIAL_TIMEOUT))
            .map_err(|error| EstablishError::Retry(error.to_string()))?;
        let mut rpc =
            RpcClient::new(stream).map_err(|error| EstablishError::Retry(error.to_string()))?;
        let hello = HelloParams {
            version: CONNECT_VERSION,
            workers: 1,
            platform: probe.platform,
            fingerprint: local_fingerprint.clone(),
        };
        let reply: ProbeReply = match rpc.call_versioned(COMMAND_HELLO, &hello, CONNECT_VERSION) {
            Ok(reply) => reply,
            Err(RpcError::Remote { code, message }) => {
                return Err(EstablishError::Fatal(anyhow!(
                    "host rejected hello [{code}]: {message}"
                )));
            }
            Err(RpcError::Protocol(message)) => {
                return Err(EstablishError::Fatal(anyhow!(
                    "invalid host hello response: {message}"
                )));
            }
            Err(RpcError::Io(message)) => return Err(EstablishError::Retry(message)),
        };
        if reply.platform != probe.platform {
            return Err(EstablishError::Fatal(anyhow!(
                "host platform {} does not match probed platform {}",
                reply.platform,
                probe.platform
            )));
        }
        if reply.fingerprint != local_fingerprint {
            return Err(EstablishError::Fatal(fingerprint_mismatch_error(
                probe.platform,
                &reply.fingerprint,
                &local_fingerprint,
            )));
        }
        if reply.stopped {
            return Err(EstablishError::Retry("host is stopping".to_string()));
        }
        let stream = rpc.into_stream();
        stream
            .set_read_timeout(None)
            .map_err(|error| EstablishError::Retry(error.to_string()))?;
        stream
            .set_write_timeout(None)
            .map_err(|error| EstablishError::Retry(error.to_string()))?;
        connections.push(stream);
    }
    Ok(connections)
}

fn run_session(
    config: &ClientConfig,
    state: &Arc<ClientState>,
    connections: Vec<TcpStream>,
    engines: Vec<MatchWorker>,
    reserve: usize,
) -> SessionEnd {
    state.connected();
    let shared = Arc::new(SessionShared {
        state: state.clone(),
        external_cancel: config.cancel.clone(),
        cancel: AtomicBool::new(false),
        watch_stop: AtomicBool::new(false),
        host_stopped: AtomicBool::new(false),
        error: Mutex::new(None),
        handles: Mutex::new(Vec::new()),
    });
    let capacity = per_worker_capacity(reserve, config.workers);
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let mut worker_handles = Vec::new();
    for (stream, engine) in connections.into_iter().zip(engines) {
        let handle = match stream.try_clone() {
            Ok(handle) => handle,
            Err(error) => {
                shared.fail(format!("cannot clone host connection: {error}"));
                continue;
            }
        };
        shared.add_handle(handle);
        let worker_shared = shared.clone();
        let done = done_tx.clone();
        worker_handles.push(thread::spawn(move || {
            worker_thread(worker_shared, engine, stream, capacity);
            let _ = done.send(());
        }));
    }
    drop(done_tx);
    let worker_count = worker_handles.len();
    let watch_shared = shared.clone();
    let watch_state = state.clone();
    let address = config.address.clone();
    let watch_handle = thread::spawn(move || watchdog_thread(watch_shared, watch_state, address));
    let mut finished = 0usize;
    while finished < worker_count {
        if config.cancel.load(Ordering::Relaxed) && !shared.cancel.load(Ordering::Relaxed) {
            shared.request_cancel();
        }
        match done_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(()) => finished += 1,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    shared.watch_stop.store(true, Ordering::Relaxed);
    shared.shutdown_all();
    for handle in worker_handles {
        let _ = handle.join();
    }
    let _ = watch_handle.join();
    state.set_reserved(0);
    state.finish_session();
    let host_stopped = shared.host_stopped.load(Ordering::Relaxed);
    let error = shared.take_error();
    SessionEnd {
        host_stopped,
        error,
    }
}

fn worker_thread(
    shared: Arc<SessionShared>,
    engine: MatchWorker,
    stream: TcpStream,
    capacity: usize,
) {
    let result = worker_loop(&shared, engine, stream, capacity);
    if let Err(error) = result {
        if !shared.cancel_requested() && !shared.watch_stop.load(Ordering::Relaxed) {
            shared.fail(error.to_string());
        }
    }
}

fn release_buffer(state: &ClientState, buffer: &mut VecDeque<WireJob>) {
    if !buffer.is_empty() {
        let count = buffer.len();
        buffer.clear();
        state.adjust_reserved(-(count as isize));
    }
}

fn worker_loop(
    shared: &SessionShared,
    mut engine: MatchWorker,
    stream: TcpStream,
    capacity: usize,
) -> std::result::Result<(), RpcError> {
    let mut rpc = RpcClient::new(stream)?;
    let mut buffer: VecDeque<WireJob> = VecDeque::new();
    loop {
        if shared.cancel_requested() {
            release_buffer(&shared.state, &mut buffer);
            return Ok(());
        }
        if buffer.is_empty() {
            let reply: WorkReply = rpc.call(COMMAND_WORK, &WorkParams { count: capacity })?;
            if shared.cancel_requested() {
                return Ok(());
            }
            if reply.stop {
                return Ok(());
            }
            if reply.jobs.is_empty() {
                if !sleep_interruptible(shared, POLL_INTERVAL) {
                    return Ok(());
                }
                continue;
            }
            shared
                .state
                .log(&format!("reserved {} matches from host", reply.jobs.len()));
            shared.state.adjust_reserved(reply.jobs.len() as isize);
            buffer.extend(reply.jobs);
            continue;
        }
        let job = buffer.pop_front().expect("connect job buffer is not empty");
        if shared.cancel_requested() {
            shared.state.adjust_reserved(-1);
            release_buffer(&shared.state, &mut buffer);
            return Ok(());
        }
        shared.state.begin_match();
        shared.state.log(&format!(
            "executing match {} from host (platform {}, seeds {:016x}/{:016x})",
            job.id, job.job.platform, job.job.seed_first, job.job.seed_second
        ));
        let outcome = engine.run_observation(&job.job, &shared.cancel, None);
        match outcome {
            Ok(result) => {
                let reported = Outcome {
                    id: job.id,
                    local: false,
                    result: Some(result),
                    error: None,
                };
                let submitted = rpc.call(
                    COMMAND_SUBMIT,
                    &SubmitParams {
                        outcome: reported.to_wire(),
                    },
                );
                match submitted {
                    Ok(Ack { stop }) => {
                        shared.state.end_match(true);
                        shared.state.adjust_reserved(-1);
                        shared.state.log(&format!(
                            "reported match {} to host: {}",
                            job.id,
                            reported.summary()
                        ));
                        if stop {
                            release_buffer(&shared.state, &mut buffer);
                            return Ok(());
                        }
                    }
                    Err(error) => {
                        shared.state.end_match(false);
                        shared.state.adjust_reserved(-1);
                        release_buffer(&shared.state, &mut buffer);
                        return Err(error);
                    }
                }
            }
            Err(MatchError::Canceled) => {
                shared.state.end_match(false);
                shared.state.adjust_reserved(-1);
                release_buffer(&shared.state, &mut buffer);
                return Ok(());
            }
            Err(error) => {
                let reported = Outcome {
                    id: job.id,
                    local: false,
                    result: None,
                    error: Some(error.to_string()),
                };
                let submitted = rpc.call(
                    COMMAND_SUBMIT,
                    &SubmitParams {
                        outcome: reported.to_wire(),
                    },
                );
                match submitted {
                    Ok(Ack { stop }) => {
                        shared.state.end_match(true);
                        shared.state.adjust_reserved(-1);
                        shared.state.log(&format!(
                            "reported match {} to host: {}",
                            job.id,
                            reported.summary()
                        ));
                        if stop {
                            release_buffer(&shared.state, &mut buffer);
                            return Ok(());
                        }
                    }
                    Err(error) => {
                        shared.state.end_match(false);
                        shared.state.adjust_reserved(-1);
                        release_buffer(&shared.state, &mut buffer);
                        return Err(error);
                    }
                }
            }
        }
    }
}

fn sleep_interruptible(shared: &SessionShared, duration: Duration) -> bool {
    let deadline = Instant::now() + duration;
    loop {
        if shared.cancel_requested() || shared.watch_stop.load(Ordering::Relaxed) {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        thread::sleep((deadline - now).min(POLL_SLICE.min(Duration::from_millis(10))));
    }
}

fn watchdog_thread(shared: Arc<SessionShared>, state: Arc<ClientState>, address: String) {
    if shared.watch_stop.load(Ordering::Relaxed) || shared.cancel_requested() {
        return;
    }
    let stream = match connect_tcp(&address, DIAL_TIMEOUT) {
        Ok(stream) => stream,
        Err(error) => {
            if shared.watch_stop.load(Ordering::Relaxed) || shared.cancel_requested() {
                return;
            }
            let message = format!("cannot open host probe connection: {error}");
            let _ = state.connection_lost(&message);
            shared.fail(message);
            return;
        }
    };
    if stream.set_read_timeout(Some(PROBE_READ_TIMEOUT)).is_err()
        || stream.set_write_timeout(Some(DIAL_TIMEOUT)).is_err()
    {
        let message = "cannot configure host probe connection".to_string();
        let _ = state.connection_lost(&message);
        shared.fail(message);
        return;
    }
    let handle = match stream.try_clone() {
        Ok(handle) => handle,
        Err(error) => {
            let message = format!("cannot clone host probe connection: {error}");
            let _ = state.connection_lost(&message);
            shared.fail(message);
            return;
        }
    };
    shared.add_handle(handle);
    if shared.watch_stop.load(Ordering::Relaxed) || shared.cancel_requested() {
        return;
    }
    let mut rpc = match RpcClient::new(stream) {
        Ok(rpc) => rpc,
        Err(error) => {
            let message = error.to_string();
            let _ = state.connection_lost(&message);
            shared.fail(message);
            return;
        }
    };
    loop {
        let deadline = Instant::now() + PROBE_INTERVAL;
        loop {
            if shared.watch_stop.load(Ordering::Relaxed) {
                return;
            }
            if shared.cancel.load(Ordering::Relaxed) {
                return;
            }
            if shared.external_cancel.load(Ordering::Relaxed) {
                shared.request_cancel();
                return;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            thread::sleep((deadline - now).min(POLL_SLICE));
        }
        match rpc.call_versioned::<ProbeReply>(COMMAND_PROBE, &EmptyParams {}, CONNECT_VERSION) {
            Ok(reply) => {
                if reply.stopped {
                    shared.host_stopped.store(true, Ordering::Relaxed);
                    let _ = state.host_stopped();
                    shared.request_cancel();
                    return;
                }
            }
            Err(error) => {
                if shared.watch_stop.load(Ordering::Relaxed)
                    || shared.cancel.load(Ordering::Relaxed)
                {
                    return;
                }
                if shared.external_cancel.load(Ordering::Relaxed) {
                    return;
                }
                let message = error.to_string();
                let _ = state.connection_lost(&message);
                shared.fail(message);
                return;
            }
        }
    }
}

fn retry_message(addr: &str, error: Option<&str>, host_stopped: bool, lost: usize) -> String {
    if host_stopped {
        if lost > 0 {
            return format!(
                "host stopped; aborting {lost} in-flight matches; reconnecting in {RETRY_LABEL}"
            );
        }
        return format!("host stopped; reconnecting in {RETRY_LABEL}");
    }
    if let Some(error) = error {
        let mut message = format!("disconnected from {addr}: {error}");
        if lost > 0 {
            message.push_str(&format!(
                "; {lost} in-flight matches were not reported and will be requeued by the host"
            ));
        }
        message.push_str(&format!("; reconnecting in {RETRY_LABEL}"));
        return message;
    }
    if lost > 0 {
        return format!("host ended the run; {lost} unfinished matches are no longer needed; reconnecting in {RETRY_LABEL}");
    }
    format!("host ended the run; reconnecting in {RETRY_LABEL}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::DiscardReporter;
    use std::net::TcpListener;

    #[test]
    fn retry_messages_match_reference() {
        assert_eq!(
            retry_message("10.0.0.5:4321", None, false, 0),
            "host ended the run; reconnecting in 2s"
        );
        assert_eq!(
            retry_message("10.0.0.5:4321", None, false, 4),
            "host ended the run; 4 unfinished matches are no longer needed; reconnecting in 2s"
        );
        assert_eq!(
            retry_message("10.0.0.5:4321", None, true, 2),
            "host stopped; aborting 2 in-flight matches; reconnecting in 2s"
        );
        assert_eq!(
            retry_message("10.0.0.5:4321", None, true, 0),
            "host stopped; reconnecting in 2s"
        );
        let error = "read tcp: connection reset";
        assert_eq!(
            retry_message("10.0.0.5:4321", Some(error), false, 3),
            "disconnected from 10.0.0.5:4321: read tcp: connection reset; 3 in-flight matches were not reported and will be requeued by the host; reconnecting in 2s"
        );
        let no_lost = retry_message("10.0.0.5:4321", Some(error), false, 0);
        assert!(!no_lost.contains("requeued"), "{no_lost}");
    }

    #[test]
    fn retry_limit_counts_retries_after_initial_attempt() {
        assert!(!retry_limit_reached(1, 0));
        assert!(!retry_limit_reached(100, 0));
        assert!(!retry_limit_reached(1, 1));
        assert!(retry_limit_reached(2, 1));
        assert!(retry_limit_reached(4, 3));
    }

    #[test]
    fn per_worker_capacity_respects_reserve() {
        for (reserve, workers, expected) in [(5usize, 2usize, 2usize), (2, 2, 1), (1, 8, 1)] {
            assert_eq!(per_worker_capacity(reserve, workers), expected);
        }
    }

    #[test]
    fn client_state_snapshot_reports_metrics() {
        let state = ClientState::new("127.0.0.1:9".to_string(), 4, 8, Arc::new(DiscardReporter));
        state.set("connecting", "hello");
        state.begin_match();
        state.adjust_reserved(3);
        let snapshot = {
            let fields = state.lock();
            state.snapshot_locked(&fields)
        };
        assert_eq!(snapshot.mode, "connect");
        assert_eq!(snapshot.state, "connecting");
        assert_eq!(snapshot.workers, 4);
        assert_eq!(snapshot.running, 1);
        let labels: Vec<&str> = snapshot
            .metrics
            .iter()
            .map(|metric| metric.label.as_str())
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
        let value = |label: &str| {
            snapshot
                .metrics
                .iter()
                .find(|metric| metric.label == label)
                .unwrap()
                .value
                .clone()
        };
        assert_eq!(value("reserved"), "3");
        assert_eq!(value("in-flight"), "1");
        state.end_match(false);
        assert_eq!(state.lost(), 1);
    }

    #[test]
    fn run_client_validates_arguments() {
        let base = || ClientConfig {
            address: "127.0.0.1:1".to_string(),
            workers: 0,
            reserve: 0,
            max_retries: 0,
            engines: crate::game::EngineBinaries::single("missing-engine"),
            reporter: Arc::new(DiscardReporter),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let error = run_client(base()).unwrap_err().to_string();
        assert!(error.contains("workers"), "{error}");
        let mut config = base();
        config.workers = MAX_WORKERS + 1;
        assert!(run_client(config)
            .unwrap_err()
            .to_string()
            .contains("workers"));
        let mut config = base();
        config.workers = 1;
        config.reserve = MAX_RESERVE + 1;
        assert!(run_client(config)
            .unwrap_err()
            .to_string()
            .contains("reserve"));
        let mut config = base();
        config.workers = 1;
        config.reserve = 1;
        config.cancel = Arc::new(AtomicBool::new(true));
        run_client(config).unwrap();
    }

    #[test]
    fn run_client_rejects_wrong_probe_version_as_fatal() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            use std::io::{BufRead, Write};
            reader.read_line(&mut line).unwrap();
            let request: serde_json::Value = serde_json::from_str(line.trim_end()).unwrap();
            assert_eq!(request["command"], "probe");
            let response = serde_json::json!({
                "data": {"version": CONNECT_VERSION + 1}
            });
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
            writer.flush().unwrap();
        });
        let config = ClientConfig {
            address: addr.to_string(),
            workers: 1,
            reserve: 0,
            max_retries: 0,
            engines: crate::game::EngineBinaries::single("missing-engine"),
            reporter: Arc::new(DiscardReporter),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let error = run_client(config).unwrap_err().to_string();
        assert!(error.contains("protocol version"), "{error}");
        assert!(error.contains('2') && error.contains('1'), "{error}");
        server.join().unwrap();
    }

    #[test]
    fn establish_session_stops_before_fingerprinting_a_stopped_host() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            use std::io::{BufRead, Write};
            reader.read_line(&mut line).unwrap();
            let response = serde_json::json!({
                "data": {"version": CONNECT_VERSION, "platform": "toj", "fingerprint": "x", "stopped": true}
            });
            writer
                .write_all(serde_json::to_string(&response).unwrap().as_bytes())
                .unwrap();
            writer.write_all(b"\n").unwrap();
            writer.flush().unwrap();
        });
        let config = ClientConfig {
            address: addr.to_string(),
            workers: 1,
            reserve: 0,
            max_retries: 0,
            engines: crate::game::EngineBinaries::single("missing-engine"),
            reporter: Arc::new(DiscardReporter),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let state = Arc::new(ClientState::new(
            config.address.clone(),
            config.workers,
            1,
            config.reporter.clone(),
        ));
        let mut fingerprints = HashMap::new();
        match establish_session(&config, &state, &mut fingerprints) {
            Err(EstablishError::Retry(message)) => assert_eq!(message, "host is stopping"),
            _ => panic!("stopped host was not rejected as retry"),
        }
        assert!(fingerprints.is_empty());
        server.join().unwrap();
    }

    #[test]
    fn run_client_gives_up_after_retry_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let config = ClientConfig {
            address: addr.to_string(),
            workers: 1,
            reserve: 0,
            max_retries: 1,
            engines: crate::game::EngineBinaries::single("missing-engine"),
            reporter: Arc::new(DiscardReporter),
            cancel: Arc::new(AtomicBool::new(false)),
        };
        let error = run_client(config).unwrap_err().to_string();
        assert!(error.contains("after 1 retries"), "{error}");
    }
}
