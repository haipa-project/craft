use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::engine::EngineClient;
use crate::live::MatchSnapshot;
use crate::progress::LogSink;
use crate::protocol::HandshakeResult;

use super::simulation::{execute_job, SnapshotObserver};
use super::{
    BatchCallback, BatchUpdate, EngineBinaries, EngineSlot, MatchError, MatchJob, MatchResult,
    Observer,
};

pub fn default_threads() -> usize {
    thread::available_parallelism()
        .map(|count| count.get().saturating_sub(1).max(1))
        .unwrap_or(1)
}

pub struct MatchWorker {
    engines: EngineBinaries,
    primary: Vec<EngineClient>,
    secondary: Vec<EngineClient>,
    log: Option<LogSink>,
}

impl MatchWorker {
    pub fn spawn(binary: &Path) -> anyhow::Result<Self> {
        Self::spawn_engines(&EngineBinaries::single(binary.to_path_buf()), None)
    }

    pub fn spawn_engines(engines: &EngineBinaries, log: Option<LogSink>) -> anyhow::Result<Self> {
        let mut worker = Self {
            engines: engines.clone(),
            primary: Vec::new(),
            secondary: Vec::new(),
            log,
        };
        worker.ensure_primary(1)?;
        if let Some(binary) = &engines.second {
            worker
                .secondary
                .push(EngineClient::spawn_with_log(binary, worker.log.clone())?);
        }
        Ok(worker)
    }

    pub fn handshake(&self) -> &HandshakeResult {
        self.primary
            .first()
            .expect("match worker always has a primary engine connection")
            .handshake()
    }

    fn ensure_primary(&mut self, count: usize) -> anyhow::Result<()> {
        while self.primary.len() < count {
            self.primary.push(EngineClient::spawn_with_log(
                &self.engines.first,
                self.log.clone(),
            )?);
        }
        Ok(())
    }

    fn ensure_secondary(&mut self, count: usize) -> anyhow::Result<()> {
        let binary = self
            .engines
            .second
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("secondary engine binary is not configured"))?;
        while self.secondary.len() < count {
            self.secondary
                .push(EngineClient::spawn_with_log(binary, self.log.clone())?);
        }
        Ok(())
    }

    pub fn run(
        &mut self,
        job: &MatchJob,
        cancel: &AtomicBool,
        observer: Option<SnapshotObserver<'_>>,
    ) -> Result<MatchResult, MatchError> {
        let primary_count = usize::from(job.engine_first.is_primary())
            + usize::from(job.engine_second.is_primary());
        let secondary_count = 2 - primary_count;
        if secondary_count > 0 && self.engines.second.is_none() {
            return Err(MatchError::Invalid(format!(
                "match job requires the secondary engine binary for seat slots {:?}/{:?}",
                job.engine_first, job.engine_second
            )));
        }
        self.ensure_primary(primary_count)
            .map_err(MatchError::Engine)?;
        if secondary_count > 0 {
            self.ensure_secondary(secondary_count)
                .map_err(MatchError::Engine)?;
        }
        let (first, second) = match (job.engine_first, job.engine_second) {
            (EngineSlot::Primary, EngineSlot::Primary) => {
                let (first, rest) = self.primary.split_at_mut(1);
                (&mut first[0], &mut rest[0])
            }
            (EngineSlot::Secondary, EngineSlot::Secondary) => {
                let (first, rest) = self.secondary.split_at_mut(1);
                (&mut first[0], &mut rest[0])
            }
            (EngineSlot::Primary, EngineSlot::Secondary) => {
                (&mut self.primary[0], &mut self.secondary[0])
            }
            (EngineSlot::Secondary, EngineSlot::Primary) => {
                (&mut self.secondary[0], &mut self.primary[0])
            }
        };
        let log = self
            .log
            .as_ref()
            .map(|log| log.as_ref() as &(dyn Fn(&str) + Send + Sync));
        execute_job(first, second, job, cancel, observer, log)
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
    log: Option<LogSink>,
) -> Result<Vec<MatchResult>, MatchError> {
    run_batch_engines(
        &EngineBinaries::single(binary.to_path_buf()),
        jobs,
        threads,
        cancel,
        observer,
        on_update,
        log,
    )
}

pub fn run_batch_engines<'a>(
    engines: &EngineBinaries,
    jobs: &[MatchJob],
    threads: usize,
    cancel: Arc<AtomicBool>,
    observer: Option<Observer>,
    on_update: Option<&BatchCallback<'a>>,
    log: Option<LogSink>,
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
                let mut worker = match MatchWorker::spawn_engines(engines, log.clone()) {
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
