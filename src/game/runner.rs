use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::engine::EngineClient;
use crate::live::MatchSnapshot;
use crate::protocol::HandshakeResult;

use super::simulation::{execute_job, SnapshotObserver};
use super::{
    BatchCallback, BatchUpdate, EngineBinaries, MatchError, MatchJob, MatchResult, Observer,
};

pub fn default_threads() -> usize {
    thread::available_parallelism()
        .map(|count| count.get().saturating_sub(1).max(1))
        .unwrap_or(1)
}

pub struct MatchWorker {
    first: EngineClient,
    second: Option<EngineClient>,
}

impl MatchWorker {
    pub fn spawn(binary: &Path) -> anyhow::Result<Self> {
        Self::spawn_engines(&EngineBinaries::single(binary.to_path_buf()))
    }

    pub fn spawn_engines(engines: &EngineBinaries) -> anyhow::Result<Self> {
        let first = EngineClient::spawn(&engines.first)?;
        let second = match &engines.second {
            Some(binary) => Some(EngineClient::spawn(binary)?),
            None => None,
        };
        Ok(Self { first, second })
    }

    pub fn handshake(&self) -> &HandshakeResult {
        self.first.handshake()
    }

    pub fn engine_mut(&mut self) -> &mut EngineClient {
        &mut self.first
    }

    pub fn run(
        &mut self,
        job: &MatchJob,
        cancel: &AtomicBool,
        observer: Option<SnapshotObserver<'_>>,
    ) -> Result<MatchResult, MatchError> {
        execute_job(&mut self.first, self.second.as_mut(), job, cancel, observer)
    }

    pub fn run_observation(
        &mut self,
        job: &MatchJob,
        cancel: &AtomicBool,
        observer: Option<&Observer>,
    ) -> Result<MatchResult, MatchError> {
        let callback: Option<SnapshotObserver<'_>> =
            observer.map(|observer| observer.as_ref() as &(dyn Fn(MatchSnapshot) + Send + Sync));
        self.run(job, cancel, callback)
    }
}

fn store_error(slot: &Mutex<Option<MatchError>>, error: MatchError) {
    let mut slot = slot.lock().expect("error slot poisoned");
    if slot.is_none() {
        *slot = Some(error);
    }
}

pub fn run_batch<'a>(
    binary: &Path,
    jobs: &[MatchJob],
    threads: usize,
    cancel: Arc<AtomicBool>,
    observer: Option<Observer>,
    on_update: Option<&BatchCallback<'a>>,
) -> Result<Vec<MatchResult>, MatchError> {
    run_batch_engines(
        &EngineBinaries::single(binary.to_path_buf()),
        jobs,
        threads,
        cancel,
        observer,
        on_update,
    )
}

pub fn run_batch_engines<'a>(
    engines: &EngineBinaries,
    jobs: &[MatchJob],
    threads: usize,
    cancel: Arc<AtomicBool>,
    observer: Option<Observer>,
    on_update: Option<&BatchCallback<'a>>,
) -> Result<Vec<MatchResult>, MatchError> {
    if jobs.is_empty() {
        return Ok(Vec::new());
    }
    let requested = if threads == 0 {
        default_threads()
    } else {
        threads
    };
    let worker_count = requested.max(1).min(jobs.len());
    let next = AtomicUsize::new(0);
    let completed = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let error_slot: Mutex<Option<MatchError>> = Mutex::new(None);
    let results: Mutex<Vec<Option<MatchResult>>> = Mutex::new(vec![None; jobs.len()]);

    thread::scope(|scope| {
        for _ in 0..worker_count {
            scope.spawn(|| {
                let mut worker = match MatchWorker::spawn_engines(engines) {
                    Ok(worker) => worker,
                    Err(error) => {
                        store_error(&error_slot, MatchError::Engine(error));
                        stop.store(true, Ordering::Relaxed);
                        return;
                    }
                };
                loop {
                    if stop.load(Ordering::Relaxed) || cancel.load(Ordering::Relaxed) {
                        return;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    if index >= jobs.len() {
                        return;
                    }
                    let observer_ref: Option<SnapshotObserver<'_>> =
                        observer.as_ref().map(|observer| {
                            observer.as_ref() as &(dyn Fn(MatchSnapshot) + Send + Sync)
                        });
                    match worker.run(&jobs[index], &cancel, observer_ref) {
                        Ok(result) => {
                            let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                            if let Some(callback) = on_update {
                                callback(BatchUpdate {
                                    index,
                                    completed: done,
                                    running: jobs.len().saturating_sub(done).min(worker_count),
                                    total: jobs.len(),
                                    result: result.clone(),
                                    local: true,
                                });
                            }
                            results.lock().expect("result slot poisoned")[index] = Some(result);
                        }
                        Err(MatchError::Canceled) => return,
                        Err(error) => {
                            store_error(&error_slot, error);
                            stop.store(true, Ordering::Relaxed);
                            return;
                        }
                    }
                }
            });
        }
    });

    if let Some(error) = error_slot.into_inner().expect("error slot poisoned") {
        return Err(error);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(MatchError::Canceled);
    }
    let slots = results.into_inner().expect("result slot poisoned");
    let mut output = Vec::with_capacity(slots.len());
    for slot in slots {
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
