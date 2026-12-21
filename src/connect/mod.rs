mod client;
mod fingerprint;
mod scan;
mod server;
mod wire;

#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use anyhow::Result;

use crate::game::{BatchCallback, EngineBinaries, MatchError, MatchJob, MatchResult, Observer};
use crate::platform::Platform;
use crate::progress::{ClientInfo, Reporter, Snapshot};

pub const DEFAULT_ADDRESS: &str = "127.0.0.1:4321";
pub const DEFAULT_LISTEN_ADDRESS: &str = ":4321";
pub const MAX_WORKERS: usize = 256;
pub const MAX_RESERVE: usize = 4096;
pub const CONNECT_VERSION: u32 = 1;

pub struct ServerConfig {
    pub address: String,
    pub platform: Platform,
    pub engines: EngineBinaries,
    pub local_workers: usize,
    pub reserve: usize,
    pub reporter: Arc<dyn Reporter>,
}

#[derive(Clone, Debug, Default)]
pub struct ServerStats {
    pub clients: usize,
    pub workers: usize,
    pub capacity: usize,
    pub queued: usize,
    pub in_flight: usize,
    pub requeued: usize,
    pub completed: usize,
    pub shadowed: usize,
    pub client_list: Vec<ClientInfo>,
}

pub struct Server {
    inner: Arc<server::ServerInner>,
}

impl Server {
    pub fn listen(config: ServerConfig) -> Result<Arc<Self>> {
        let inner = server::ServerInner::listen(config)?;
        Ok(Arc::new(Self { inner }))
    }

    pub fn addr(&self) -> SocketAddr {
        self.inner.addr()
    }

    pub fn fingerprint(&self) -> &str {
        self.inner.fingerprint()
    }

    pub fn stats(&self) -> ServerStats {
        self.inner.stats()
    }

    pub fn apply_stats(&self, snapshot: &mut Snapshot, local_workers: usize) {
        let stats = self.stats();
        snapshot.clients = stats.clients;
        snapshot.workers = local_workers + stats.workers;
        snapshot.queued = stats.queued;
        snapshot.requeued = stats.requeued;
        snapshot.shadowed = stats.shadowed;
        snapshot.client_list = stats.client_list;
    }

    pub fn run_batch<'a>(
        &self,
        jobs: Vec<MatchJob>,
        observer: Option<Observer>,
        on_update: Option<&BatchCallback<'a>>,
        cancel: Arc<AtomicBool>,
    ) -> Result<Vec<MatchResult>, MatchError> {
        self.inner.run_batch(jobs, observer, on_update, cancel)
    }

    pub fn close(&self) {
        self.inner.close();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.inner.close();
    }
}

pub struct ClientConfig {
    pub address: String,
    pub workers: usize,
    pub reserve: usize,
    pub max_retries: usize,
    pub engines: EngineBinaries,
    pub reporter: Arc<dyn Reporter>,
    pub cancel: Arc<AtomicBool>,
}

pub fn run_client(config: ClientConfig) -> Result<()> {
    client::run_client(config)
}

#[derive(Clone, Debug)]
pub struct DiscoveredHost {
    pub address: String,
    pub platform: Platform,
    pub fingerprint: String,
}

pub fn scan(binary: &Path, cancel: Arc<AtomicBool>) -> Result<Vec<DiscoveredHost>> {
    scan::scan_engines(&EngineBinaries::single(binary.to_path_buf()), cancel)
}

pub fn scan_engines(
    engines: &EngineBinaries,
    cancel: Arc<AtomicBool>,
) -> Result<Vec<DiscoveredHost>> {
    scan::scan_engines(engines, cancel)
}

pub fn compute_fingerprint(binary: &Path, platform: Platform) -> Result<String> {
    fingerprint::compute_fingerprint(binary, platform)
}

pub fn compute_engines_fingerprint(engines: &EngineBinaries, platform: Platform) -> Result<String> {
    fingerprint::compute_engines_fingerprint(engines, platform)
}

#[cfg(test)]
pub(crate) fn test_engine_binary() -> Option<std::path::PathBuf> {
    if let Ok(value) = std::env::var("HAIPA_ENGINE") {
        if !value.is_empty() {
            let path = std::path::PathBuf::from(value);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    let default =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../haipa/build/haipa_engine");
    if default.is_file() {
        return Some(default);
    }
    None
}
