use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::engine::probe_engine;
use crate::game::runner::MatchWorker;
use crate::game::{
    BatchCallback, BatchUpdate, EngineBinaries, EngineSlot, MatchError, MatchJob, MatchResult,
    Observer,
};
use crate::platform::Platform;
use crate::progress::{ClientInfo, Reporter};
use crate::theta::validate_theta;

use super::wire::{
    error_frame, outcome_summary, parse_request, success_frame, Ack, EnvelopeError, HelloParams,
    Outcome, ProbeReply, RequestFrame, SubmitParams, WireJob, WorkParams, WorkReply,
    ERROR_FINGERPRINT_MISMATCH, ERROR_HANDSHAKE_REQUIRED, ERROR_INVALID_JSON,
    ERROR_INVALID_REQUEST, ERROR_INVALID_STATE, ERROR_PLATFORM_MISMATCH, ERROR_UNSUPPORTED_VERSION,
    METHOD_HELLO, METHOD_PROBE, METHOD_SUBMIT, METHOD_WORK,
};
use super::{
    compute_engines_fingerprint, ServerConfig, ServerStats, CONNECT_VERSION, MAX_RESERVE,
    MAX_WORKERS,
};

const SHADOW_FLOOR: Duration = Duration::from_millis(250);
const SHADOW_FACTOR: u32 = 3;
const SHADOW_MIN_SAMPLES: usize = 4;
const SHADOW_POLL: Duration = Duration::from_millis(250);
const CLOSE_WAIT: Duration = Duration::from_secs(1);
const CLOSE_POLL: Duration = Duration::from_millis(10);
const ACCEPT_POLL: Duration = Duration::from_millis(20);
const BATCH_POLL: Duration = Duration::from_millis(20);

pub(super) struct ServerInner {
    platform: Platform,
    engines: EngineBinaries,
    theta_dims: [usize; 2],
    fingerprint: String,
    addr: SocketAddr,
    local_workers: usize,
    reserve: usize,
    reporter: Arc<dyn Reporter>,
    state: Mutex<State>,
    cond: Condvar,
    close_started: AtomicBool,
    accept_handle: Mutex<Option<JoinHandle<()>>>,
    next_connection_id: AtomicU64,
}

struct State {
    closed: bool,
    queue: VecDeque<u64>,
    local_pool: VecDeque<u64>,
    local_active: usize,
    local_avg: Duration,
    local_samples: usize,
    jobs: HashMap<u64, JobRecord>,
    shadow_running: BTreeSet<u64>,
    connections: HashMap<u64, ConnectionRecord>,
    batches: HashMap<u64, BatchRecord>,
    next_job_id: u64,
    next_batch_id: u64,
    requeued: usize,
    completed: usize,
    shadowed: usize,
}

impl State {
    fn new() -> Self {
        Self {
            closed: false,
            queue: VecDeque::new(),
            local_pool: VecDeque::new(),
            local_active: 0,
            local_avg: Duration::ZERO,
            local_samples: 0,
            jobs: HashMap::new(),
            shadow_running: BTreeSet::new(),
            connections: HashMap::new(),
            batches: HashMap::new(),
            next_job_id: 0,
            next_batch_id: 0,
            requeued: 0,
            completed: 0,
            shadowed: 0,
        }
    }
}

struct JobRecord {
    id: u64,
    job: MatchJob,
    batch_id: u64,
    batch_index: usize,
    dispatched_at: Option<Instant>,
    session_id: Option<u64>,
    cancel: Arc<AtomicBool>,
}

struct ConnectionRecord {
    address: String,
    workers: usize,
    registered: bool,
    inflight: BTreeSet<u64>,
    stream: TcpStream,
}

struct BatchRecord {
    sender: mpsc::Sender<BatchEvent>,
    observer: Option<Observer>,
}

struct BatchEvent {
    index: usize,
    outcome: Outcome,
}

struct LocalTask {
    id: u64,
    job: MatchJob,
    cancel: Arc<AtomicBool>,
    shadow: bool,
    observer: Option<Observer>,
}

enum LocalResult {
    Success(MatchResult),
    Failure(String),
    Canceled,
}

struct RequestError {
    code: &'static str,
    message: String,
}

impl RequestError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid_request(message: impl Into<String>) -> Self {
        Self::new(ERROR_INVALID_REQUEST, message)
    }

    fn unsupported_version(message: impl Into<String>) -> Self {
        Self::new(ERROR_UNSUPPORTED_VERSION, message)
    }

    fn platform_mismatch(message: impl Into<String>) -> Self {
        Self::new(ERROR_PLATFORM_MISMATCH, message)
    }

    fn fingerprint_mismatch(message: impl Into<String>) -> Self {
        Self::new(ERROR_FINGERPRINT_MISMATCH, message)
    }
}

fn parse_params<T: DeserializeOwned>(params: Value) -> Result<T, RequestError> {
    serde_json::from_value(params)
        .map_err(|error| RequestError::invalid_request(format!("invalid params: {error}")))
}

fn normalize_listen_address(address: &str) -> String {
    if let Some(port) = address.strip_prefix(':') {
        format!("0.0.0.0:{port}")
    } else {
        address.to_string()
    }
}

fn slot_index(slot: EngineSlot) -> usize {
    slot.index()
}

pub(super) fn running_from_stats(stats: &ServerStats, completed: usize, total: usize) -> usize {
    if completed >= total {
        return 0;
    }
    let mut running = stats.in_flight;
    if stats.queued > 0 {
        running += 1;
    }
    running.min(stats.capacity)
}

fn refill_local_locked(state: &mut State, reserve: usize) {
    while state.local_pool.len() + state.local_active < reserve && !state.queue.is_empty() {
        let Some(id) = state.queue.pop_front() else {
            break;
        };
        if state.jobs.contains_key(&id) {
            state.local_pool.push_back(id);
        }
    }
}

fn shadow_candidate_locked(state: &mut State, now: Instant) -> Option<LocalTask> {
    if state.local_samples < SHADOW_MIN_SAMPLES || state.local_avg.is_zero() {
        return None;
    }
    let threshold = (state.local_avg * SHADOW_FACTOR).max(SHADOW_FLOOR);
    let mut newest: Option<(u64, Instant)> = None;
    for record in state.jobs.values() {
        let Some(dispatched) = record.dispatched_at else {
            continue;
        };
        if state.shadow_running.contains(&record.id) {
            continue;
        }
        if now.saturating_duration_since(dispatched) < threshold {
            continue;
        }
        let newer = match newest {
            None => true,
            Some((best_id, best_at)) => {
                dispatched > best_at || (dispatched == best_at && record.id > best_id)
            }
        };
        if newer {
            newest = Some((record.id, dispatched));
        }
    }
    let (id, _) = newest?;
    let record = state.jobs.get(&id)?;
    let task = LocalTask {
        id,
        job: record.job.clone(),
        cancel: record.cancel.clone(),
        shadow: true,
        observer: None,
    };
    state.shadow_running.insert(id);
    state.shadowed += 1;
    Some(task)
}

impl ServerInner {
    pub(super) fn listen(config: ServerConfig) -> Result<Arc<Self>> {
        if config.reserve == 0 || config.reserve > MAX_RESERVE {
            bail!("reserve must be between 1 and {MAX_RESERVE}");
        }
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
        let theta_dims = [first_info.theta_dim, second_info.theta_dim];
        let fingerprint = compute_engines_fingerprint(&config.engines, config.platform)?;
        let bind_address = normalize_listen_address(&config.address);
        let listener = TcpListener::bind(&bind_address)
            .with_context(|| format!("cannot listen on {}", config.address))?;
        let addr = listener
            .local_addr()
            .context("cannot read listener address")?;
        listener
            .set_nonblocking(true)
            .context("cannot configure listener")?;
        let mut workers = Vec::with_capacity(config.local_workers);
        for index in 0..config.local_workers {
            let worker = MatchWorker::spawn_engines(&config.engines)
                .with_context(|| format!("cannot start local worker {index} engine service"))?;
            workers.push(worker);
        }
        let inner = Arc::new(Self {
            platform: config.platform,
            engines: config.engines,
            theta_dims,
            fingerprint,
            addr,
            local_workers: config.local_workers,
            reserve: config.reserve,
            reporter: config.reporter,
            state: Mutex::new(State::new()),
            cond: Condvar::new(),
            close_started: AtomicBool::new(false),
            accept_handle: Mutex::new(None),
            next_connection_id: AtomicU64::new(0),
        });
        for worker in workers {
            let worker_inner = inner.clone();
            thread::spawn(move || worker_inner.local_worker(worker));
        }
        let accept_inner = inner.clone();
        let handle = thread::spawn(move || accept_loop(accept_inner, listener));
        *inner
            .accept_handle
            .lock()
            .expect("connect accept handle poisoned") = Some(handle);
        let watch_inner = inner.clone();
        thread::spawn(move || shadow_watch_loop(watch_inner));
        Ok(inner)
    }

    pub(super) fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub(super) fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("connect state poisoned")
    }

    fn log(&self, line: &str) {
        self.reporter.log(line);
    }

    pub(super) fn stats(&self) -> ServerStats {
        let state = self.lock();
        let mut clients = 0usize;
        let mut workers = 0usize;
        let mut client_list = Vec::new();
        for connection in state
            .connections
            .values()
            .filter(|connection| connection.registered)
        {
            clients += 1;
            workers += connection.workers;
            client_list.push(ClientInfo {
                address: connection.address.clone(),
                workers: connection.workers,
                in_flight: connection.inflight.len(),
            });
        }
        client_list.sort_by(|left, right| left.address.cmp(&right.address));
        let queued = state.queue.len();
        let in_flight = state.jobs.len().saturating_sub(queued);
        ServerStats {
            clients,
            workers,
            capacity: self.local_workers + workers,
            queued,
            in_flight,
            requeued: state.requeued,
            completed: state.completed,
            shadowed: state.shadowed,
            client_list,
        }
    }

    pub(super) fn run_batch<'a>(
        &self,
        jobs: Vec<MatchJob>,
        observer: Option<Observer>,
        on_update: Option<&BatchCallback<'a>>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Vec<MatchResult>, MatchError> {
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        for (index, job) in jobs.iter().enumerate() {
            if job.platform != self.platform {
                return Err(MatchError::Invalid(format!(
                    "match platform {} does not match host platform {}",
                    job.platform, self.platform
                )));
            }
            if self.engines.second.is_none()
                && (!job.engine_first.is_primary() || !job.engine_second.is_primary())
            {
                return Err(MatchError::Invalid(format!(
                    "job {index} requires a secondary engine binary"
                )));
            }
            job.options
                .validate()
                .map_err(|reason| MatchError::Invalid(format!("job {index} options: {reason}")))?;
            let first_dim = self.theta_dims[slot_index(job.engine_first)];
            validate_theta(&job.theta_first, first_dim).map_err(|error| {
                MatchError::Invalid(format!("job {index} theta_first: {error}"))
            })?;
            let second_dim = self.theta_dims[slot_index(job.engine_second)];
            validate_theta(&job.theta_second, second_dim).map_err(|error| {
                MatchError::Invalid(format!("job {index} theta_second: {error}"))
            })?;
        }
        let total = jobs.len();
        let (batch_id, receiver) = {
            let mut state = self.lock();
            if state.closed {
                return Err(MatchError::Engine(anyhow::anyhow!("connect: host closed")));
            }
            if cancel.load(Ordering::Relaxed) {
                return Err(MatchError::Canceled);
            }
            state.next_batch_id += 1;
            let batch_id = state.next_batch_id;
            let (sender, receiver) = mpsc::channel();
            state
                .batches
                .insert(batch_id, BatchRecord { sender, observer });
            for (batch_index, job) in jobs.into_iter().enumerate() {
                state.next_job_id += 1;
                let id = state.next_job_id;
                state.jobs.insert(
                    id,
                    JobRecord {
                        id,
                        job,
                        batch_id,
                        batch_index,
                        dispatched_at: None,
                        session_id: None,
                        cancel: Arc::new(AtomicBool::new(false)),
                    },
                );
                state.queue.push_back(id);
            }
            self.cond.notify_all();
            (batch_id, receiver)
        };
        let mut results: Vec<Option<MatchResult>> = (0..total).map(|_| None).collect();
        let mut received = 0usize;
        let mut first_error: Option<String> = None;
        loop {
            if received == total {
                break;
            }
            if cancel.load(Ordering::Relaxed) {
                self.cancel_batch(batch_id);
                return Err(MatchError::Canceled);
            }
            match receiver.recv_timeout(BATCH_POLL) {
                Ok(event) => {
                    received += 1;
                    let index = event.index;
                    let Outcome {
                        local,
                        result,
                        error,
                        ..
                    } = event.outcome;
                    match (result, error) {
                        (Some(result), None) => {
                            results[index] = Some(result.clone());
                            if let Some(callback) = on_update {
                                let stats = self.stats();
                                let running = running_from_stats(&stats, received, total);
                                callback(BatchUpdate {
                                    index,
                                    completed: received,
                                    running,
                                    total,
                                    result,
                                    local,
                                });
                            }
                        }
                        (None, Some(error)) => {
                            if first_error.is_none() {
                                first_error = Some(error);
                            }
                        }
                        _ => {
                            if first_error.is_none() {
                                first_error =
                                    Some("match completed without a result or error".to_string());
                            }
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.remove_batch(batch_id);
                    return Err(MatchError::Invalid(
                        "connect batch channel closed".to_string(),
                    ));
                }
            }
        }
        self.remove_batch(batch_id);
        if let Some(error) = first_error {
            return Err(MatchError::Engine(anyhow::anyhow!(error)));
        }
        let mut output = Vec::with_capacity(total);
        for slot in results {
            match slot {
                Some(result) => output.push(result),
                None => {
                    return Err(MatchError::Invalid(
                        "match batch did not produce every result".to_string(),
                    ))
                }
            }
        }
        Ok(output)
    }

    fn remove_batch(&self, batch_id: u64) {
        let mut state = self.lock();
        state.batches.remove(&batch_id);
    }

    fn cancel_batch(&self, batch_id: u64) {
        let mut state = self.lock();
        let ids: Vec<u64> = state
            .jobs
            .iter()
            .filter(|(_, record)| record.batch_id == batch_id)
            .map(|(id, _)| *id)
            .collect();
        let removed: HashSet<u64> = ids.iter().copied().collect();
        for id in &ids {
            if let Some(record) = state.jobs.remove(id) {
                record.cancel.store(true, Ordering::Relaxed);
                if let Some(conn_id) = record.session_id {
                    if let Some(connection) = state.connections.get_mut(&conn_id) {
                        connection.inflight.remove(id);
                    }
                }
            }
        }
        state.queue.retain(|id| !removed.contains(id));
        state.local_pool.retain(|id| !removed.contains(id));
        state.batches.remove(&batch_id);
        self.cond.notify_all();
    }

    pub(super) fn close(&self) {
        if self
            .close_started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let discarded;
        {
            let mut state = self.lock();
            state.closed = true;
            let records: Vec<JobRecord> = state.jobs.drain().map(|(_, record)| record).collect();
            discarded = records.len();
            for record in records {
                record.cancel.store(true, Ordering::Relaxed);
                if let Some(batch) = state.batches.get(&record.batch_id) {
                    let _ = batch.sender.send(BatchEvent {
                        index: record.batch_index,
                        outcome: Outcome {
                            id: record.id,
                            local: false,
                            result: None,
                            error: Some("connect: host closed".to_string()),
                        },
                    });
                }
            }
            state.queue.clear();
            state.local_pool.clear();
            self.cond.notify_all();
        }
        if let Some(handle) = self
            .accept_handle
            .lock()
            .expect("connect accept handle poisoned")
            .take()
        {
            let _ = handle.join();
        }
        self.log(&format!(
            "host closed; discarded {discarded} unfinished matches"
        ));
        let deadline = Instant::now() + CLOSE_WAIT;
        loop {
            let registered = {
                let state = self.lock();
                state
                    .connections
                    .values()
                    .filter(|connection| connection.registered)
                    .count()
            };
            if registered == 0 || Instant::now() >= deadline {
                break;
            }
            thread::sleep(CLOSE_POLL);
        }
        let state = self.lock();
        for connection in state
            .connections
            .values()
            .filter(|connection| connection.registered)
        {
            let _ = connection.stream.shutdown(Shutdown::Both);
        }
        self.cond.notify_all();
    }

    fn local_worker(self: Arc<Self>, mut worker: MatchWorker) {
        loop {
            let Some(task) = self.local_take() else {
                return;
            };
            if task.shadow {
                self.log(&format!("shadowing match {} locally", task.id));
            }
            let started = Instant::now();
            let outcome =
                worker.run_observation(&task.job, task.cancel.as_ref(), task.observer.as_ref());
            let elapsed = started.elapsed();
            self.local_finished(task, outcome, elapsed);
        }
    }

    fn local_take(&self) -> Option<LocalTask> {
        let mut state = self.lock();
        loop {
            if state.closed {
                return None;
            }
            refill_local_locked(&mut state, self.reserve);
            if let Some(id) = state.local_pool.pop_front() {
                let Some(record) = state.jobs.get(&id) else {
                    continue;
                };
                let observer = state
                    .batches
                    .get(&record.batch_id)
                    .and_then(|batch| batch.observer.clone());
                let task = LocalTask {
                    id,
                    job: record.job.clone(),
                    cancel: record.cancel.clone(),
                    shadow: false,
                    observer,
                };
                state.local_active += 1;
                self.cond.notify_all();
                return Some(task);
            }
            if let Some(task) = shadow_candidate_locked(&mut state, Instant::now()) {
                state.local_active += 1;
                self.cond.notify_all();
                return Some(task);
            }
            state = self.cond.wait(state).expect("connect state poisoned");
        }
    }

    fn local_finished(
        &self,
        task: LocalTask,
        outcome: Result<MatchResult, MatchError>,
        elapsed: Duration,
    ) {
        let success = outcome.is_ok();
        let local_result = match outcome {
            Ok(result) => LocalResult::Success(result),
            Err(MatchError::Canceled) => LocalResult::Canceled,
            Err(error) => LocalResult::Failure(error.to_string()),
        };
        let mut won = false;
        let mut shadow_won = false;
        {
            let mut state = self.lock();
            if task.shadow {
                state.shadow_running.remove(&task.id);
            }
            if success {
                if state.local_samples == 0 {
                    state.local_avg = elapsed;
                } else {
                    state.local_avg = (state.local_avg * 9 + elapsed) / 10;
                }
                state.local_samples += 1;
            }
            if !matches!(&local_result, LocalResult::Canceled) {
                if let Some(record) = state.jobs.remove(&task.id) {
                    record.cancel.store(true, Ordering::Relaxed);
                    state.completed += 1;
                    let outcome = match &local_result {
                        LocalResult::Success(result) => Outcome {
                            id: task.id,
                            local: true,
                            result: Some(result.clone()),
                            error: None,
                        },
                        LocalResult::Failure(error) => Outcome {
                            id: task.id,
                            local: true,
                            result: None,
                            error: Some(error.clone()),
                        },
                        LocalResult::Canceled => unreachable!(),
                    };
                    if let Some(batch) = state.batches.get(&record.batch_id) {
                        let _ = batch.sender.send(BatchEvent {
                            index: record.batch_index,
                            outcome,
                        });
                    }
                    won = true;
                    shadow_won = task.shadow;
                }
            }
            state.local_active = state.local_active.saturating_sub(1);
            refill_local_locked(&mut state, self.reserve);
            self.cond.notify_all();
        }
        if won && shadow_won {
            self.log(&format!(
                "match {} completed locally while delegated",
                task.id
            ));
        }
    }

    fn handle_request(&self, conn_id: u64, request: RequestFrame) -> Value {
        let id = request.id;
        let result: Result<Value, RequestError> = match request.method.as_str() {
            METHOD_PROBE => self
                .handle_probe()
                .map(|reply| serde_json::to_value(reply).expect("probe reply serializes")),
            METHOD_HELLO => {
                let params = match parse_params::<HelloParams>(request.params) {
                    Ok(params) => params,
                    Err(error) => return error_frame(id, error.code, &error.message),
                };
                self.handle_hello(conn_id, params)
                    .map(|reply| serde_json::to_value(reply).expect("hello reply serializes"))
            }
            METHOD_WORK => {
                let params = match parse_params::<WorkParams>(request.params) {
                    Ok(params) => params,
                    Err(error) => return error_frame(id, error.code, &error.message),
                };
                self.handle_work(conn_id, params)
                    .map(|reply| serde_json::to_value(reply).expect("work reply serializes"))
            }
            METHOD_SUBMIT => {
                let params = match parse_params::<SubmitParams>(request.params) {
                    Ok(params) => params,
                    Err(error) => return error_frame(id, error.code, &error.message),
                };
                self.handle_submit(conn_id, params)
                    .map(|reply| serde_json::to_value(reply).expect("submit reply serializes"))
            }
            other => Err(RequestError::invalid_request(format!(
                "unknown method: {other}"
            ))),
        };
        match result {
            Ok(result) => success_frame(id, &result),
            Err(error) => error_frame(id, error.code, &error.message),
        }
    }

    fn handle_probe(&self) -> Result<ProbeReply, RequestError> {
        let stopped = self.lock().closed;
        Ok(ProbeReply {
            version: CONNECT_VERSION,
            platform: self.platform,
            fingerprint: self.fingerprint.clone(),
            stopped,
        })
    }

    fn handle_hello(&self, conn_id: u64, params: HelloParams) -> Result<ProbeReply, RequestError> {
        if params.version != CONNECT_VERSION {
            return Err(RequestError::unsupported_version(format!(
                "protocol version {}, host needs {}",
                params.version, CONNECT_VERSION
            )));
        }
        if params.workers < 1 || params.workers > MAX_WORKERS {
            return Err(RequestError::invalid_request(format!(
                "workers must be between 1 and {MAX_WORKERS}"
            )));
        }
        if params.platform != self.platform {
            return Err(RequestError::platform_mismatch(format!(
                "platform {} does not match host platform {}",
                params.platform, self.platform
            )));
        }
        if params.fingerprint != self.fingerprint {
            return Err(RequestError::fingerprint_mismatch(format!(
                "engine fingerprint mismatch on platform {}: host {}, client {}",
                self.platform, self.fingerprint, params.fingerprint
            )));
        }
        let mut state = self.lock();
        if state.closed {
            return Ok(ProbeReply {
                version: CONNECT_VERSION,
                platform: self.platform,
                fingerprint: self.fingerprint.clone(),
                stopped: true,
            });
        }
        let (address, joined_new) = {
            let connection = state.connections.get_mut(&conn_id).ok_or_else(|| {
                RequestError::new(ERROR_INVALID_STATE, "connection is no longer tracked")
            })?;
            let joined_new = !connection.registered;
            connection.registered = true;
            connection.workers = params.workers;
            (connection.address.clone(), joined_new)
        };
        drop(state);
        if joined_new {
            self.log(&format!(
                "client {address} joined with {} workers",
                params.workers
            ));
        }
        Ok(ProbeReply {
            version: CONNECT_VERSION,
            platform: self.platform,
            fingerprint: self.fingerprint.clone(),
            stopped: false,
        })
    }

    fn handle_work(&self, conn_id: u64, params: WorkParams) -> Result<WorkReply, RequestError> {
        let mut state = self.lock();
        let address = {
            let connection = state
                .connections
                .get(&conn_id)
                .filter(|connection| connection.registered)
                .ok_or_else(|| {
                    RequestError::new(ERROR_HANDSHAKE_REQUIRED, "hello is required before work")
                })?;
            connection.address.clone()
        };
        if params.count < 1 || params.count > MAX_RESERVE {
            return Err(RequestError::invalid_request(format!(
                "match count must be between 1 and {MAX_RESERVE}"
            )));
        }
        if state.closed {
            return Ok(WorkReply {
                stop: true,
                wait: false,
                jobs: Vec::new(),
            });
        }
        let now = Instant::now();
        let requested = params.count.min(state.queue.len());
        let mut jobs = Vec::with_capacity(requested);
        for _ in 0..requested {
            let Some(id) = state.queue.pop_front() else {
                break;
            };
            let Some(record) = state.jobs.get_mut(&id) else {
                continue;
            };
            record.dispatched_at = Some(now);
            record.session_id = Some(conn_id);
            let job = WireJob {
                id,
                job: record.job.clone(),
            };
            if let Some(connection) = state.connections.get_mut(&conn_id) {
                connection.inflight.insert(id);
            }
            jobs.push(job);
        }
        let wait = jobs.is_empty();
        drop(state);
        for job in &jobs {
            self.log(&format!("delegated match {} to {address}", job.id));
        }
        Ok(WorkReply {
            stop: false,
            wait,
            jobs,
        })
    }

    fn handle_submit(&self, conn_id: u64, params: SubmitParams) -> Result<Ack, RequestError> {
        let mut state = self.lock();
        let address = {
            let connection = state
                .connections
                .get(&conn_id)
                .filter(|connection| connection.registered)
                .ok_or_else(|| {
                    RequestError::new(ERROR_HANDSHAKE_REQUIRED, "hello is required before submit")
                })?;
            connection.address.clone()
        };
        let outcome = Outcome::from_wire(params.outcome).map_err(RequestError::invalid_request)?;
        if let Some(connection) = state.connections.get_mut(&conn_id) {
            connection.inflight.remove(&outcome.id);
        }
        let mut completed = false;
        if let Some(record) = state.jobs.get(&outcome.id) {
            if record.session_id == Some(conn_id) {
                if let Some(record) = state.jobs.remove(&outcome.id) {
                    record.cancel.store(true, Ordering::Relaxed);
                    state.completed += 1;
                    let mut reported = outcome.clone();
                    reported.local = false;
                    if let Some(batch) = state.batches.get(&record.batch_id) {
                        let _ = batch.sender.send(BatchEvent {
                            index: record.batch_index,
                            outcome: reported,
                        });
                    }
                    completed = true;
                }
            }
        }
        let stop = state.closed;
        drop(state);
        if completed {
            self.log(&format!(
                "match {} result from {address}: {}",
                outcome.id,
                outcome_summary(outcome.result.as_ref(), outcome.error.as_deref())
            ));
        }
        Ok(Ack { stop })
    }

    fn drop_connection(&self, conn_id: u64) {
        let mut state = self.lock();
        let Some(connection) = state.connections.remove(&conn_id) else {
            return;
        };
        let registered = connection.registered;
        let address = connection.address;
        let closed = state.closed;
        let mut requeued = 0usize;
        if !closed && registered {
            for id in connection.inflight {
                if let Some(record) = state.jobs.get_mut(&id) {
                    if record.session_id == Some(conn_id) && record.dispatched_at.is_some() {
                        record.dispatched_at = None;
                        record.session_id = None;
                        state.queue.push_back(id);
                        requeued += 1;
                    }
                }
            }
            state.requeued += requeued;
        }
        self.cond.notify_all();
        drop(state);
        if registered {
            if closed {
                self.log(&format!(
                    "client {address} left; host closed, unfinished matches discarded"
                ));
            } else if requeued > 0 {
                self.log(&format!(
                    "client {address} left; requeued {requeued} in-flight matches"
                ));
            } else {
                self.log(&format!("client {address} left"));
            }
        }
    }

    fn is_closed(&self) -> bool {
        self.lock().closed
    }
}

fn accept_loop(inner: Arc<ServerInner>, listener: TcpListener) {
    loop {
        if inner.is_closed() {
            return;
        }
        match listener.accept() {
            Ok((stream, _peer)) => {
                let conn_id = inner.next_connection_id.fetch_add(1, Ordering::Relaxed) + 1;
                let connection_inner = inner.clone();
                thread::spawn(move || handle_connection(connection_inner, conn_id, stream));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(ACCEPT_POLL)
            }
            Err(_) => return,
        }
    }
}

fn handle_connection(inner: Arc<ServerInner>, conn_id: u64, stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let address = stream
        .peer_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_default();
    let reader_stream = match stream.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };
    let shutdown_stream = match stream.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };
    {
        let mut state = inner.lock();
        if state.closed {
            return;
        }
        state.connections.insert(
            conn_id,
            ConnectionRecord {
                address,
                workers: 0,
                registered: false,
                inflight: BTreeSet::new(),
                stream: shutdown_stream,
            },
        );
    }
    let mut writer = stream;
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();
    loop {
        line.clear();
        let read = match reader.read_line(&mut line) {
            Ok(read) => read,
            Err(_) => break,
        };
        if read == 0 {
            break;
        }
        let response = match parse_request(line.trim_end()) {
            Ok(request) => inner.handle_request(conn_id, request),
            Err(EnvelopeError::InvalidJson(message)) => {
                error_frame(Value::Null, ERROR_INVALID_JSON, &message)
            }
            Err(EnvelopeError::InvalidRequest { id, message }) => {
                error_frame(id, ERROR_INVALID_REQUEST, &message)
            }
        };
        let mut output = match serde_json::to_string(&response) {
            Ok(output) => output,
            Err(_) => break,
        };
        output.push('\n');
        if writer.write_all(output.as_bytes()).is_err() {
            break;
        }
        if writer.flush().is_err() {
            break;
        }
    }
    inner.drop_connection(conn_id);
}

fn shadow_watch_loop(inner: Arc<ServerInner>) {
    loop {
        thread::sleep(SHADOW_POLL);
        let closed = {
            let state = inner.lock();
            if state.closed {
                true
            } else {
                inner.cond.notify_all();
                false
            }
        };
        if closed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::test_engine_binary;
    use crate::engine::probe_engine;
    use crate::game::runner::run_batch as run_local_batch;
    use crate::game::EngineBinaries;
    use crate::game::MatchOptions;
    use crate::progress::DiscardReporter;
    use std::sync::mpsc;

    #[derive(Default)]
    struct TestReporter {
        logs: Mutex<Vec<String>>,
    }

    impl Reporter for TestReporter {
        fn update(&self, _snapshot: crate::progress::Snapshot) {}

        fn log(&self, line: &str) {
            self.logs
                .lock()
                .expect("logs poisoned")
                .push(line.to_string());
        }
    }

    fn job_record(id: u64, batch_id: u64, batch_index: usize) -> JobRecord {
        JobRecord {
            id,
            job: MatchJob {
                label: format!("job-{id}"),
                ..MatchJob::default()
            },
            batch_id,
            batch_index,
            dispatched_at: None,
            session_id: None,
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    #[test]
    fn running_from_stats_matches_reference() {
        let make = |in_flight: usize, queued: usize, capacity: usize| ServerStats {
            in_flight,
            queued,
            capacity,
            ..ServerStats::default()
        };
        assert_eq!(running_from_stats(&make(2, 0, 4), 10, 10), 0);
        assert_eq!(running_from_stats(&make(2, 0, 4), 4, 10), 2);
        assert_eq!(running_from_stats(&make(2, 1, 4), 4, 10), 3);
        assert_eq!(running_from_stats(&make(2, 1, 2), 4, 10), 2);
        assert_eq!(running_from_stats(&make(0, 1, 0), 0, 3), 0);
    }

    #[test]
    fn local_pool_respects_reserve_and_refills() {
        let mut state = State::new();
        for id in 1..=5 {
            state.jobs.insert(id, job_record(id, 1, (id - 1) as usize));
            state.queue.push_back(id);
        }
        let reserve = 2;
        refill_local_locked(&mut state, reserve);
        assert_eq!(
            state.local_pool.iter().copied().collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(
            state.queue.iter().copied().collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        let taken = state.local_pool.pop_front().unwrap();
        state.local_active += 1;
        assert_eq!(taken, 1);
        refill_local_locked(&mut state, reserve);
        assert_eq!(
            state.local_pool.iter().copied().collect::<Vec<_>>(),
            vec![2]
        );
        assert_eq!(
            state.queue.iter().copied().collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        state.local_active -= 1;
        refill_local_locked(&mut state, reserve);
        assert_eq!(
            state.local_pool.iter().copied().collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(state.queue.iter().copied().collect::<Vec<_>>(), vec![4, 5]);
        state.local_pool.pop_front();
        state.local_active += 1;
        refill_local_locked(&mut state, reserve);
        assert_eq!(state.local_pool.len() + state.local_active, reserve);
    }

    #[test]
    fn shadow_candidate_picks_newest_straggler_and_counts() {
        let now = Instant::now();
        let mut state = State::new();
        state.local_avg = Duration::from_secs(1);
        state.local_samples = 4;
        let mut old = job_record(3, 1, 0);
        old.dispatched_at = Some(now - Duration::from_secs(5));
        let mut fresh = job_record(4, 1, 1);
        fresh.dispatched_at = Some(now);
        let mut young = job_record(5, 1, 2);
        young.dispatched_at = Some(now - Duration::from_secs(5));
        state.jobs.insert(3, old);
        state.jobs.insert(4, fresh);
        state.jobs.insert(5, young);
        let first = shadow_candidate_locked(&mut state, now).unwrap();
        assert_eq!(first.id, 5);
        assert!(first.shadow);
        assert_eq!(state.shadowed, 1);
        let second = shadow_candidate_locked(&mut state, now).unwrap();
        assert_eq!(second.id, 3);
        assert_eq!(state.shadowed, 2);
        assert!(shadow_candidate_locked(&mut state, now).is_none());
        state.local_samples = 3;
        assert!(shadow_candidate_locked(&mut state, now).is_none());
    }

    #[test]
    fn shadow_candidate_skips_fresh_work_and_uses_floor() {
        let now = Instant::now();
        let mut state = State::new();
        state.local_avg = Duration::from_millis(10);
        state.local_samples = 10;
        let mut fresh = job_record(1, 1, 0);
        fresh.dispatched_at = Some(now - Duration::from_millis(200));
        state.jobs.insert(1, fresh);
        assert!(shadow_candidate_locked(&mut state, now).is_none());
        let mut old = job_record(2, 1, 1);
        old.dispatched_at = Some(now - Duration::from_millis(250));
        state.jobs.insert(2, old);
        assert_eq!(shadow_candidate_locked(&mut state, now).unwrap().id, 2);
    }

    #[test]
    fn requeue_moves_pending_inflight_jobs_to_tail() {
        let mut state = State::new();
        for id in 1..=4 {
            state.jobs.insert(id, job_record(id, 1, (id - 1) as usize));
        }
        state.jobs.get_mut(&1).unwrap().session_id = Some(10);
        state.jobs.get_mut(&1).unwrap().dispatched_at = Some(Instant::now());
        state.jobs.get_mut(&2).unwrap().session_id = Some(10);
        state.jobs.get_mut(&2).unwrap().dispatched_at = Some(Instant::now());
        state.jobs.get_mut(&4).unwrap().session_id = Some(10);
        state.jobs.get_mut(&4).unwrap().dispatched_at = Some(Instant::now());
        state.queue.push_back(3);
        let mut inflight = BTreeSet::new();
        inflight.insert(1);
        inflight.insert(2);
        inflight.insert(99);
        let mut requeued = 0;
        for id in inflight {
            if let Some(record) = state.jobs.get_mut(&id) {
                if record.session_id == Some(10) && record.dispatched_at.is_some() {
                    record.dispatched_at = None;
                    record.session_id = None;
                    state.queue.push_back(id);
                    requeued += 1;
                }
            }
        }
        state.requeued += requeued;
        assert_eq!(requeued, 2);
        assert_eq!(state.requeued, 2);
        assert_eq!(
            state.queue.iter().copied().collect::<Vec<_>>(),
            vec![3, 1, 2]
        );
        assert!(state.jobs[&1].dispatched_at.is_none());
        assert_eq!(state.jobs[&4].session_id, Some(10));
    }

    #[test]
    fn reserve_validation_rejects_out_of_range() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        for reserve in [0, MAX_RESERVE + 1] {
            let error = match ServerInner::listen(ServerConfig {
                address: addr.to_string(),
                platform: Platform::Toj,
                engines: EngineBinaries::single("missing-engine"),
                local_workers: 0,
                reserve,
                reporter: Arc::new(DiscardReporter),
            }) {
                Ok(_) => panic!("invalid reserve {reserve} accepted"),
                Err(error) => error.to_string(),
            };
            assert!(error.contains("reserve"), "{error}");
        }
    }

    #[test]
    fn listen_address_normalization_accepts_empty_host() {
        assert_eq!(normalize_listen_address(":4321"), "0.0.0.0:4321");
        assert_eq!(normalize_listen_address("0.0.0.0:4321"), "0.0.0.0:4321");
        assert_eq!(normalize_listen_address("127.0.0.1:0"), "127.0.0.1:0");
        let Some(engine) = test_engine_binary() else {
            println!("skipping listen address test: no haipa_engine binary available");
            return;
        };
        let server = ServerInner::listen(ServerConfig {
            address: ":0".to_string(),
            platform: Platform::Toj,
            engines: EngineBinaries::single(engine),
            local_workers: 0,
            reserve: 1,
            reporter: Arc::new(DiscardReporter),
        })
        .unwrap();
        assert_ne!(server.addr().port(), 0);
        assert_eq!(server.stats().clients, 0);
        server.close();
    }

    #[test]
    fn shadow_completes_straggler_once_and_ignores_late_submit() {
        let Some(engine) = test_engine_binary() else {
            println!("skipping shadow test: no haipa_engine binary available");
            return;
        };
        let reporter = Arc::new(TestReporter::default());
        let dyn_reporter: Arc<dyn Reporter> = reporter.clone();
        let server = ServerInner::listen(ServerConfig {
            address: "127.0.0.1:0".to_string(),
            platform: Platform::Toj,
            engines: EngineBinaries::single(engine.clone()),
            local_workers: 1,
            reserve: 1,
            reporter: dyn_reporter,
        })
        .unwrap();
        let handshake = probe_engine(&engine).unwrap();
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
                moves: 20,
                budget: 20,
                maxdepth: 6,
                ..MatchOptions::default()
            },
            label: String::new(),
            ..MatchJob::default()
        };
        let expected = run_local_batch(
            &engine,
            std::slice::from_ref(&job),
            1,
            Arc::new(AtomicBool::new(false)),
            None,
            None,
        )
        .unwrap()
        .remove(0);
        let (sender, receiver) = mpsc::channel();
        {
            let mut state = server.lock();
            state.local_avg = Duration::from_secs(1);
            state.local_samples = 10;
            state.batches.insert(
                1,
                BatchRecord {
                    sender,
                    observer: None,
                },
            );
            state.next_job_id = 1;
            state.jobs.insert(
                1,
                JobRecord {
                    id: 1,
                    job,
                    batch_id: 1,
                    batch_index: 0,
                    dispatched_at: Some(Instant::now() - Duration::from_secs(10)),
                    session_id: Some(1),
                    cancel: Arc::new(AtomicBool::new(false)),
                },
            );
            server.cond.notify_all();
        }
        let event = receiver
            .recv_timeout(Duration::from_secs(5))
            .expect("straggler was not shadowed");
        assert_eq!(event.index, 0);
        assert!(event.outcome.local);
        assert!(event.outcome.error.is_none());
        assert_eq!(event.outcome.result.unwrap(), expected);
        let stats = server.stats();
        assert_eq!(stats.shadowed, 1);
        assert_eq!(stats.completed, 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            let logs = reporter.logs.lock().expect("logs poisoned");
            if logs.iter().any(|line| line.contains("shadowing match 1"))
                && logs
                    .iter()
                    .any(|line| line.contains("match 1 completed locally while delegated"))
            {
                break;
            }
            drop(logs);
            thread::sleep(Duration::from_millis(10));
        }
        {
            let logs = reporter.logs.lock().expect("logs poisoned");
            assert!(
                logs.iter().any(|line| line.contains("shadowing match 1")),
                "{logs:?}"
            );
            assert!(
                logs.iter()
                    .any(|line| line.contains("match 1 completed locally while delegated")),
                "{logs:?}"
            );
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_accepted, _) = listener.accept().unwrap();
        {
            let mut state = server.lock();
            state.connections.insert(
                1,
                ConnectionRecord {
                    address: "127.0.0.1:5000".to_string(),
                    workers: 1,
                    registered: true,
                    inflight: BTreeSet::from([1]),
                    stream: stream.try_clone().unwrap(),
                },
            );
        }
        let late = super::super::wire::WireOutcome {
            id: 1,
            local: false,
            result: Some(expected),
            error: None,
        };
        let ack = server
            .handle_submit(1, SubmitParams { outcome: late })
            .unwrap_or_else(|_| panic!("late submit failed"));
        assert!(!ack.stop);
        assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
        let stats = server.stats();
        assert_eq!(stats.completed, 1);
        assert_eq!(stats.shadowed, 1);
        drop(stream);
        server.close();
    }

    #[test]
    fn connection_dispatch_requeue_without_engine() {
        let inner = Arc::new(ServerInner {
            platform: Platform::Toj,
            engines: EngineBinaries::single("missing-engine"),
            theta_dims: [1, 1],
            fingerprint: "fp".to_string(),
            addr: "127.0.0.1:1".parse().unwrap(),
            local_workers: 0,
            reserve: 1,
            reporter: Arc::new(DiscardReporter),
            state: Mutex::new(State::new()),
            cond: Condvar::new(),
            close_started: AtomicBool::new(false),
            accept_handle: Mutex::new(None),
            next_connection_id: AtomicU64::new(0),
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_accepted, _) = listener.accept().unwrap();
        let mut state = inner.lock();
        state.connections.insert(
            1,
            ConnectionRecord {
                address: stream.peer_addr().unwrap().to_string(),
                workers: 1,
                registered: true,
                inflight: BTreeSet::from([1]),
                stream: stream.try_clone().unwrap(),
            },
        );
        let mut record = job_record(1, 1, 0);
        record.session_id = Some(1);
        record.dispatched_at = Some(Instant::now());
        state.jobs.insert(1, record);
        drop(state);
        inner.drop_connection(1);
        let stats = inner.stats();
        assert_eq!(stats.clients, 0);
        assert_eq!(stats.requeued, 1);
        assert_eq!(stats.queued, 1);
        let state = inner.lock();
        assert!(state.jobs[&1].dispatched_at.is_none());
        assert_eq!(state.jobs[&1].session_id, None);
    }

    #[test]
    fn dispatch_work_and_submit_once_without_engine() {
        let inner = Arc::new(ServerInner {
            platform: Platform::Toj,
            engines: EngineBinaries::single("missing-engine"),
            theta_dims: [1, 1],
            fingerprint: "fp".to_string(),
            addr: "127.0.0.1:1".parse().unwrap(),
            local_workers: 0,
            reserve: 1,
            reporter: Arc::new(DiscardReporter),
            state: Mutex::new(State::new()),
            cond: Condvar::new(),
            close_started: AtomicBool::new(false),
            accept_handle: Mutex::new(None),
            next_connection_id: AtomicU64::new(0),
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (_accepted, _) = listener.accept().unwrap();
        let (sender, receiver) = mpsc::channel();
        {
            let mut state = inner.lock();
            state.connections.insert(
                1,
                ConnectionRecord {
                    address: "127.0.0.1:5000".to_string(),
                    workers: 1,
                    registered: true,
                    inflight: BTreeSet::new(),
                    stream: stream.try_clone().unwrap(),
                },
            );
            state.batches.insert(
                1,
                BatchRecord {
                    sender,
                    observer: None,
                },
            );
            let record = job_record(1, 1, 0);
            state.jobs.insert(1, record);
            state.queue.push_back(1);
        }
        let work = inner
            .handle_work(1, WorkParams { count: 1 })
            .unwrap_or_else(|_| panic!("work failed"));
        assert!(!work.wait);
        assert_eq!(work.jobs.len(), 1);
        assert_eq!(work.jobs[0].id, 1);
        assert_eq!(inner.stats().queued, 0);
        let outcome = super::super::wire::WireOutcome {
            id: 1,
            local: true,
            result: Some(MatchResult::default()),
            error: None,
        };
        let ack = inner
            .handle_submit(1, SubmitParams { outcome })
            .unwrap_or_else(|_| panic!("submit failed"));
        assert!(!ack.stop);
        let event = receiver.recv_timeout(Duration::from_millis(100)).unwrap();
        assert_eq!(event.index, 0);
        assert!(!event.outcome.local);
        assert!(event.outcome.result.is_some());
        let late = super::super::wire::WireOutcome {
            id: 1,
            local: false,
            result: Some(MatchResult::default()),
            error: None,
        };
        let ack = inner
            .handle_submit(1, SubmitParams { outcome: late })
            .unwrap_or_else(|_| panic!("late submit failed"));
        assert!(!ack.stop);
        assert!(receiver.recv_timeout(Duration::from_millis(50)).is_err());
        let stats = inner.stats();
        assert_eq!(stats.completed, 1);
        assert!(!inner.lock().jobs.contains_key(&1));
        drop(stream);
    }
}
