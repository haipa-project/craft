use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::platform::Platform;

pub const CONFIG_VERSION: u32 = 1;
pub const CONFIG_DIR_NAME: &str = "haipa-tune";
pub const CONFIG_FILE_NAME: &str = "tui.json";
pub const DEFAULT_LISTEN: &str = "127.0.0.1:4321";
pub const DEFAULT_ANCHORS: usize = 8;
pub const DEFAULT_MATCHES_PER_ANCHOR: usize = 8;
pub const DEFAULT_POSITION_START: f64 = 0.3;
pub const DEFAULT_COMPARE_GAMES: u64 = 128;
pub const DEFAULT_STATE_FILE: &str = "cmaes_state.json";
pub const DEFAULT_ENGINES_DIR: &str = "engines";

pub const TUNE_FIELD_IDS: &[&str] = &[
    "threads",
    "iters",
    "anchors",
    "matches_per_anchor",
    "promote_cap",
    "center",
    "anchor",
    "position_start",
    "state",
    "anchor_output",
    "platform",
    "serve",
    "listen",
    "reserve",
    "log",
];

pub const COMPARE_FIELD_IDS: &[&str] = &[
    "theta_first",
    "theta_second",
    "games",
    "seeds",
    "iters",
    "platform",
    "serve",
    "listen",
    "reserve",
    "log",
];

pub const CONNECT_FIELD_IDS: &[&str] = &["address", "workers", "reserve", "retries", "log"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Tune,
    Connect,
    Compare,
}

impl Page {
    pub const ALL: [Page; 3] = [Page::Tune, Page::Connect, Page::Compare];

    pub const fn as_str(self) -> &'static str {
        match self {
            Page::Tune => "tune",
            Page::Compare => "compare",
            Page::Connect => "connect",
        }
    }

    pub const fn field_ids(self) -> &'static [&'static str] {
        match self {
            Page::Tune => TUNE_FIELD_IDS,
            Page::Compare => COMPARE_FIELD_IDS,
            Page::Connect => CONNECT_FIELD_IDS,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct TunePrefs {
    pub threads: Option<usize>,
    pub iters: Option<u64>,
    pub anchors: usize,
    pub matches_per_anchor: usize,
    pub promote_cap: Option<usize>,
    pub center: String,
    pub anchor: String,
    pub position_start: f64,
    pub state: String,
    pub anchor_output: String,
    pub platform: Platform,
    pub serve: bool,
    pub listen: String,
    pub reserve: Option<usize>,
    pub log: String,
}

impl Default for TunePrefs {
    fn default() -> Self {
        Self {
            threads: None,
            iters: None,
            anchors: DEFAULT_ANCHORS,
            matches_per_anchor: DEFAULT_MATCHES_PER_ANCHOR,
            promote_cap: None,
            center: "defaults".to_string(),
            anchor: "defaults".to_string(),
            position_start: DEFAULT_POSITION_START,
            state: DEFAULT_STATE_FILE.to_string(),
            anchor_output: String::new(),
            platform: Platform::Toj,
            serve: false,
            listen: DEFAULT_LISTEN.to_string(),
            reserve: None,
            log: String::new(),
        }
    }
}

impl TunePrefs {
    pub fn validate(&self) -> std::result::Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if let Some(threads) = self.threads {
            if threads == 0 || threads > 256 {
                errors.push("threads: must be between 1 and 256".to_string());
            }
        }
        if let Some(iters) = self.iters {
            if iters == 0 || iters > 100_000 {
                errors.push("iters: must be between 1 and 100000".to_string());
            }
        }
        if self.anchors == 0 {
            errors.push("anchors: must be at least 1".to_string());
        }
        if self.matches_per_anchor == 0 {
            errors.push("matches_per_anchor: must be at least 1".to_string());
        }
        if self.promote_cap == Some(0) {
            errors.push("promote_cap: must be at least 1 when set".to_string());
        }
        if self.center.trim().is_empty() {
            errors.push("center: must be defaults, zero, or a theta file".to_string());
        }
        if self.anchor.trim().is_empty() {
            errors.push("anchor: must be defaults, zero, or a theta file".to_string());
        }
        if !self.position_start.is_finite() || self.position_start <= 0.0 {
            errors.push("position_start: must be a finite number greater than 0".to_string());
        }
        if self.state.trim().is_empty() {
            errors.push("state: must be a file path".to_string());
        }
        if let Err(message) = validate_host_port(&self.listen) {
            errors.push(format!("listen: {message}"));
        }
        if let Some(reserve) = self.reserve {
            if reserve == 0 || reserve > crate::connect::MAX_RESERVE {
                errors.push(format!(
                    "reserve: must be between 1 and {}",
                    crate::connect::MAX_RESERVE
                ));
            }
            if !self.serve {
                errors.push("reserve: requires listen (serve enabled)".to_string());
            }
        }
        finish(errors)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ComparePrefs {
    pub theta_first: String,
    pub theta_second: String,
    pub games: u64,
    pub seeds: String,
    pub iters: Option<u64>,
    pub platform: Platform,
    pub serve: bool,
    pub listen: String,
    pub reserve: Option<usize>,
    pub log: String,
}

impl Default for ComparePrefs {
    fn default() -> Self {
        Self {
            theta_first: "defaults".to_string(),
            theta_second: "defaults".to_string(),
            games: DEFAULT_COMPARE_GAMES,
            seeds: String::new(),
            iters: None,
            platform: Platform::Toj,
            serve: false,
            listen: DEFAULT_LISTEN.to_string(),
            reserve: None,
            log: String::new(),
        }
    }
}

impl ComparePrefs {
    pub fn validate(&self) -> std::result::Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.theta_first.trim().is_empty() {
            errors.push("theta_first: must be defaults, zero, or a theta file".to_string());
        }
        if self.theta_second.trim().is_empty() {
            errors.push("theta_second: must be defaults, zero, or a theta file".to_string());
        }
        if self.games == 0 {
            errors.push("games: must be at least 1".to_string());
        }
        if let Err(message) = parse_seeds(&self.seeds) {
            errors.push(format!("seeds: {message}"));
        }
        if let Some(iters) = self.iters {
            if iters == 0 || iters > 100_000 {
                errors.push("iters: must be between 1 and 100000".to_string());
            }
        }
        if let Err(message) = validate_host_port(&self.listen) {
            errors.push(format!("listen: {message}"));
        }
        if let Some(reserve) = self.reserve {
            if reserve == 0 || reserve > crate::connect::MAX_RESERVE {
                errors.push(format!(
                    "reserve: must be between 1 and {}",
                    crate::connect::MAX_RESERVE
                ));
            }
            if !self.serve {
                errors.push("reserve: requires listen (serve enabled)".to_string());
            }
        }
        finish(errors)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct ConnectPrefs {
    pub address: String,
    pub workers: Option<usize>,
    pub reserve: Option<usize>,
    pub retries: u32,
    pub log: String,
}

impl Default for ConnectPrefs {
    fn default() -> Self {
        Self {
            address: DEFAULT_LISTEN.to_string(),
            workers: None,
            reserve: None,
            retries: 0,
            log: String::new(),
        }
    }
}

impl ConnectPrefs {
    pub fn validate(&self) -> std::result::Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if let Err(message) = validate_host_port(&self.address) {
            errors.push(format!("address: {message}"));
        }
        if let Some(workers) = self.workers {
            if workers == 0 || workers > crate::connect::MAX_WORKERS {
                errors.push(format!(
                    "workers: must be between 1 and {}",
                    crate::connect::MAX_WORKERS
                ));
            }
        }
        if let Some(reserve) = self.reserve {
            if reserve == 0 || reserve > crate::connect::MAX_RESERVE {
                errors.push(format!(
                    "reserve: must be between 1 and {}",
                    crate::connect::MAX_RESERVE
                ));
            }
        }
        finish(errors)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TuiConfig {
    pub version: u32,
    pub engines_dir: String,
    pub engine: String,
    pub tune: TunePrefs,
    pub compare: ComparePrefs,
    pub connect: ConnectPrefs,
}

impl Default for TuiConfig {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            engines_dir: DEFAULT_ENGINES_DIR.to_string(),
            engine: String::new(),
            tune: TunePrefs::default(),
            compare: ComparePrefs::default(),
            connect: ConnectPrefs::default(),
        }
    }
}

impl TuiConfig {
    pub fn validate(&self) -> std::result::Result<(), Vec<String>> {
        let mut errors = Vec::new();
        if self.version != CONFIG_VERSION {
            errors.push(format!(
                "version: unsupported version {} (expected {CONFIG_VERSION})",
                self.version
            ));
        }
        if self.engines_dir.trim().is_empty() {
            errors.push("engines_dir: must be a directory path".to_string());
        }
        for (page, result) in [
            ("tune", self.tune.validate()),
            ("compare", self.compare.validate()),
            ("connect", self.connect.validate()),
        ] {
            if let Err(page_errors) = result {
                for error in page_errors {
                    errors.push(format!("{page}.{error}"));
                }
            }
        }
        finish(errors)
    }

    pub fn load() -> Result<LoadedConfig> {
        load_config()
    }

    pub fn save(&self) -> Result<()> {
        save_config(self)
    }
}

#[derive(Clone, Debug)]
pub struct LoadedConfig {
    pub config: TuiConfig,
    pub warning: Option<String>,
}

fn finish(errors: Vec<String>) -> std::result::Result<(), Vec<String>> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

pub fn validate_host_port(value: &str) -> std::result::Result<(), String> {
    let trimmed = value.trim();
    let Some((host, port)) = trimmed.rsplit_once(':') else {
        return Err(format!("{trimmed:?} must be host:port"));
    };
    if host.is_empty() {
        return Err(format!("{trimmed:?} has no host"));
    }
    match port.parse::<u16>() {
        Ok(port) if port > 0 => Ok(()),
        _ => Err(format!("{trimmed:?} has an invalid port")),
    }
}

pub fn parse_seeds(value: &str) -> std::result::Result<Vec<u64>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let mut seeds = Vec::new();
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err("must be comma-separated unsigned integers".to_string());
        }
        let seed = part
            .parse::<u64>()
            .map_err(|_| format!("seed {part:?} is not an unsigned integer"))?;
        seeds.push(seed);
    }
    Ok(seeds)
}

pub fn parse_optional_usize(
    field: &str,
    value: &str,
) -> std::result::Result<Option<usize>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<usize>()
        .map(Some)
        .map_err(|_| format!("{field}: must be an unsigned integer or empty"))
}

pub fn parse_optional_u64(field: &str, value: &str) -> std::result::Result<Option<u64>, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<u64>()
        .map(Some)
        .map_err(|_| format!("{field}: must be an unsigned integer or empty"))
}

pub fn parse_f64(field: &str, value: &str) -> std::result::Result<f64, String> {
    let trimmed = value.trim();
    let parsed = trimmed
        .parse::<f64>()
        .map_err(|_| format!("{field}: must be a number"))?;
    if !parsed.is_finite() {
        return Err(format!("{field}: must be finite"));
    }
    Ok(parsed)
}

pub fn resolve_config_dir(xdg_config_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.filter(|path| !path.as_os_str().is_empty()) {
        return Some(xdg.join(CONFIG_DIR_NAME));
    }
    home.filter(|path| !path.as_os_str().is_empty())
        .map(|path| path.join(".config").join(CONFIG_DIR_NAME))
}

pub fn config_dir() -> Result<PathBuf> {
    let xdg = env::var_os("XDG_CONFIG_HOME").filter(|value| !value.is_empty());
    let home = env::var_os("HOME").filter(|value| !value.is_empty());
    resolve_config_dir(
        xdg.as_deref().map(Path::new),
        home.as_deref().map(Path::new),
    )
    .context("cannot determine config directory: set XDG_CONFIG_HOME or HOME")
}

pub fn config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join(CONFIG_FILE_NAME))
}

pub fn load_config() -> Result<LoadedConfig> {
    load_config_from(&config_path()?)
}

pub fn save_config(config: &TuiConfig) -> Result<()> {
    save_config_to(&config_path()?, config)
}

pub fn load_config_from(path: &Path) -> Result<LoadedConfig> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(LoadedConfig {
                config: TuiConfig::default(),
                warning: None,
            });
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("cannot read TUI preferences at {}", path.display()))
        }
    };
    let fallback = |message: String| LoadedConfig {
        config: TuiConfig::default(),
        warning: Some(message),
    };
    let value: Value = match serde_json::from_slice(&data) {
        Ok(value) => value,
        Err(error) => {
            return Ok(fallback(format!(
                "ignoring malformed TUI preferences at {}: {error}; using defaults and leaving the file unchanged",
                path.display()
            )));
        }
    };
    let object = match value.as_object() {
        Some(object) => object,
        None => {
            return Ok(fallback(format!(
                "ignoring malformed TUI preferences at {}: expected a JSON object; using defaults and leaving the file unchanged",
                path.display()
            )));
        }
    };
    let version = match object.get("version") {
        None => 0u32,
        Some(Value::Number(number)) => match number.as_u64() {
            Some(version) if version <= u32::MAX as u64 => version as u32,
            _ => {
                return Ok(fallback(format!(
                    "ignoring malformed TUI preferences at {}: invalid version; using defaults and leaving the file unchanged",
                    path.display()
                )));
            }
        },
        Some(_) => {
            return Ok(fallback(format!(
                "ignoring malformed TUI preferences at {}: version must be an integer; using defaults and leaving the file unchanged",
                path.display()
            )));
        }
    };
    if version > CONFIG_VERSION {
        return Ok(fallback(format!(
            "TUI preferences at {} use version {version}, newer than supported version {CONFIG_VERSION}; using defaults and leaving the file unchanged",
            path.display()
        )));
    }
    let mut warnings = Vec::new();
    let mut unknown = Vec::new();
    collect_unknown(
        object,
        &[
            "version",
            "engines_dir",
            "engine",
            "tune",
            "compare",
            "connect",
        ],
        "",
        &mut unknown,
    );
    for page in Page::ALL {
        if let Some(page_object) = object.get(page.as_str()).and_then(Value::as_object) {
            collect_unknown(page_object, page.field_ids(), page.as_str(), &mut unknown);
        }
    }
    if !unknown.is_empty() {
        warnings.push(format!(
            "ignored unknown TUI preference fields in {}: {}; the file is only rewritten when preferences are saved",
            path.display(),
            unknown.join(", ")
        ));
    }
    if version < CONFIG_VERSION {
        warnings.push(format!(
            "migrated TUI preferences at {} from version {version} to version {CONFIG_VERSION}",
            path.display()
        ));
    }
    let mut config: TuiConfig = match serde_json::from_value(value.clone()) {
        Ok(config) => config,
        Err(error) => {
            return Ok(fallback(format!(
                "ignoring malformed TUI preferences at {}: {error}; using defaults and leaving the file unchanged",
                path.display()
            )));
        }
    };
    config.version = CONFIG_VERSION;
    if let Err(errors) = config.validate() {
        warnings.push(format!(
            "TUI preferences at {} need attention: {}; the file is left unchanged until valid preferences are saved",
            path.display(),
            errors.join("; ")
        ));
    }
    let warning = if warnings.is_empty() {
        None
    } else {
        Some(warnings.join("; "))
    };
    Ok(LoadedConfig { config, warning })
}

fn collect_unknown(
    object: &serde_json::Map<String, Value>,
    known: &[&str],
    prefix: &str,
    unknown: &mut Vec<String>,
) {
    for key in object.keys() {
        if !known.contains(&key.as_str()) {
            if prefix.is_empty() {
                unknown.push(key.clone());
            } else {
                unknown.push(format!("{prefix}.{key}"));
            }
        }
    }
}

pub fn save_config_to(path: &Path, config: &TuiConfig) -> Result<()> {
    if let Err(errors) = config.validate() {
        bail!(
            "refusing to save invalid TUI preferences: {}",
            errors.join("; ")
        );
    }
    let mut data = serde_json::to_vec_pretty(config).context("cannot serialize TUI preferences")?;
    data.push(b'\n');
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        create_config_dir(parent)
            .with_context(|| format!("cannot create config directory {}", parent.display()))?;
    }
    let temporary = unique_temp_path(path)?;
    let result = (|| -> Result<()> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .with_context(|| format!("cannot create {}", temporary.display()))?;
        file.write_all(&data)
            .with_context(|| format!("cannot write {}", temporary.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| format!("cannot set permissions on {}", temporary.display()))?;
        }
        file.sync_all()
            .with_context(|| format!("cannot sync {}", temporary.display()))?;
        drop(file);
        fs::rename(&temporary, path)
            .with_context(|| format!("cannot replace {}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

fn create_config_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(dir)
    }
}

fn unique_temp_path(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(CONFIG_FILE_NAME);
    for attempt in 0..1000u32 {
        let candidate = parent.join(format!(".{name}.{}.{attempt}.tmp", std::process::id()));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    bail!(
        "cannot allocate a temporary file next to {}",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(CONFIG_FILE_NAME);
        (dir, path)
    }

    #[test]
    fn defaults_expose_stable_field_ids_and_valid_values() {
        let config = TuiConfig::default();
        assert_eq!(config.version, CONFIG_VERSION);
        assert!(config.validate().is_ok());
        assert_eq!(config.engines_dir, DEFAULT_ENGINES_DIR);
        assert!(config.engine.is_empty());
        assert_eq!(Page::ALL, [Page::Tune, Page::Connect, Page::Compare]);
        assert_eq!(config.tune.anchors, DEFAULT_ANCHORS);
        assert_eq!(config.tune.matches_per_anchor, DEFAULT_MATCHES_PER_ANCHOR);
        assert_eq!(config.tune.position_start, DEFAULT_POSITION_START);
        assert_eq!(config.tune.platform, Platform::Toj);
        assert_eq!(config.compare.games, DEFAULT_COMPARE_GAMES);
        assert_eq!(config.connect.address, DEFAULT_LISTEN);
        assert_eq!(Page::Tune.field_ids(), TUNE_FIELD_IDS);
        assert_eq!(Page::Compare.field_ids(), COMPARE_FIELD_IDS);
        assert_eq!(Page::Connect.field_ids(), CONNECT_FIELD_IDS);
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["engines_dir"], DEFAULT_ENGINES_DIR);
        assert_eq!(value["engine"], "");
        for page in Page::ALL {
            for id in page.field_ids() {
                assert!(
                    value[page.as_str()].get(*id).is_some(),
                    "missing {}.{id}",
                    page.as_str()
                );
            }
        }
        let serialized = serde_json::to_string(&config).unwrap();
        for forbidden in ["token", "secret", "password", "room_key", "BOTRIS_"] {
            assert!(!serialized.contains(forbidden), "{serialized}");
        }
        assert_eq!(
            resolve_config_dir(Some(Path::new("/xdg")), Some(Path::new("/home/u"))),
            Some(PathBuf::from("/xdg/haipa-tune"))
        );
        assert_eq!(
            resolve_config_dir(None, Some(Path::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/haipa-tune"))
        );
        assert_eq!(
            resolve_config_dir(Some(Path::new("")), Some(Path::new("/home/u"))),
            Some(PathBuf::from("/home/u/.config/haipa-tune"))
        );
        assert_eq!(resolve_config_dir(None, None), None);
    }

    #[test]
    fn roundtrip_saves_and_loads_typed_preferences() {
        let dir = tempfile::tempdir().unwrap();
        let config_dir = resolve_config_dir(Some(dir.path()), None).unwrap();
        let path = config_dir.join(CONFIG_FILE_NAME);
        let mut config = TuiConfig {
            engines_dir: "/opt/haipa-engines".to_string(),
            engine: "haipa_engine_v2".to_string(),
            ..TuiConfig::default()
        };
        config.tune.platform = Platform::Io;
        config.tune.iters = Some(250);
        config.tune.anchors = 12;
        config.tune.position_start = 0.45;
        config.tune.serve = true;
        config.tune.listen = "0.0.0.0:4400".to_string();
        config.compare.games = 64;
        config.compare.seeds = "11,12".to_string();
        config.compare.theta_first = "a.bin".to_string();
        config.compare.serve = true;
        config.connect.address = "10.0.0.5:4321".to_string();
        config.connect.workers = Some(4);
        config.connect.retries = 3;
        save_config_to(&path, &config).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
        assert_eq!(loaded.config, config);
        let names: Vec<String> = fs::read_dir(&config_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![CONFIG_FILE_NAME.to_string()]);
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.trim_end().ends_with('}'));
        assert!(raw.contains("\"matches_per_anchor\""));
        assert!(raw.contains("\"engines_dir\": \"/opt/haipa-engines\""));
        assert!(raw.contains("\"engine\": \"haipa_engine_v2\""));
    }

    #[cfg(unix)]
    #[test]
    fn save_creates_directory_and_file_with_private_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join(CONFIG_FILE_NAME);
        save_config_to(&path, &TuiConfig::default()).unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700);
        let mut updated = TuiConfig::default();
        updated.compare.games = 256;
        save_config_to(&path, &updated).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let loaded = load_config_from(&path).unwrap();
        assert_eq!(loaded.config.compare.games, 256);
    }

    #[test]
    fn malformed_and_future_files_warn_without_being_overwritten() {
        let (_dir, path) = temp_path();
        let malformed = "{ not json";
        fs::write(&path, malformed).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert_eq!(loaded.config, TuiConfig::default());
        let warning = loaded.warning.unwrap();
        assert!(warning.contains("malformed"), "{warning}");
        assert!(warning.contains("unchanged"), "{warning}");
        assert_eq!(fs::read_to_string(&path).unwrap(), malformed);
        fs::write(&path, "[1, 2, 3]").unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert!(loaded.warning.unwrap().contains("malformed"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "[1, 2, 3]");
        let bad_type = "{\"version\":1,\"tune\":{\"anchors\":\"many\"}}";
        fs::write(&path, bad_type).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert_eq!(loaded.config, TuiConfig::default());
        assert!(loaded.warning.unwrap().contains("malformed"));
        assert_eq!(fs::read_to_string(&path).unwrap(), bad_type);
        let future = "{\"version\":99,\"tune\":{\"anchors\":3}}";
        fs::write(&path, future).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert_eq!(loaded.config, TuiConfig::default());
        let warning = loaded.warning.unwrap();
        assert!(warning.contains("99"), "{warning}");
        assert!(warning.contains("newer"), "{warning}");
        assert_eq!(fs::read_to_string(&path).unwrap(), future);
    }

    #[test]
    fn unversioned_files_migrate_with_warning() {
        let (_dir, path) = temp_path();
        let legacy = "{\"compare\":{\"games\":77,\"seeds\":\"5,6\"},\"connect\":{\"address\":\"127.0.0.1:5000\"}}";
        fs::write(&path, legacy).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert_eq!(loaded.config.version, CONFIG_VERSION);
        assert_eq!(loaded.config.compare.games, 77);
        assert_eq!(loaded.config.compare.seeds, "5,6");
        assert_eq!(loaded.config.connect.address, "127.0.0.1:5000");
        let warning = loaded.warning.unwrap();
        assert!(warning.contains("migrated"), "{warning}");
        assert!(warning.contains("version 0"), "{warning}");
        assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
        save_config_to(&path, &loaded.config).unwrap();
        let reloaded = load_config_from(&path).unwrap();
        assert!(reloaded.warning.is_none(), "{:?}", reloaded.warning);
        assert_eq!(reloaded.config, loaded.config);
    }

    #[test]
    fn unknown_fields_warn_and_are_not_persisted() {
        let (_dir, path) = temp_path();
        let raw = "{\"version\":1,\"tune\":{\"anchors\":3,\"future_setting\":true,\"token\":\"secret-value\"},\"compare\":{\"games\":32,\"room_key\":\"abc\"},\"secret_top\":\"topsecret\"}";
        fs::write(&path, raw).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert_eq!(loaded.config.tune.anchors, 3);
        assert_eq!(loaded.config.compare.games, 32);
        assert_eq!(
            loaded.config.tune.matches_per_anchor,
            DEFAULT_MATCHES_PER_ANCHOR
        );
        let warning = loaded.warning.unwrap();
        assert!(warning.contains("unknown"), "{warning}");
        assert!(warning.contains("future_setting"), "{warning}");
        assert!(warning.contains("token"), "{warning}");
        assert!(warning.contains("secret_top"), "{warning}");
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        let saved = serde_json::to_string(&loaded.config).unwrap();
        assert!(!saved.contains("secret-value"), "{saved}");
        assert!(!saved.contains("room_key"), "{saved}");
        assert!(!saved.contains("future_setting"), "{saved}");
        assert!(!saved.contains("topsecret"), "{saved}");
    }

    #[test]
    fn engine_preferences_load_from_top_level_and_are_validated() {
        let (_dir, path) = temp_path();
        let legacy = "{\"version\":1,\"tune\":{\"anchors\":3}}";
        fs::write(&path, legacy).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
        assert_eq!(loaded.config.engines_dir, DEFAULT_ENGINES_DIR);
        assert!(loaded.config.engine.is_empty());
        let selected =
            "{\"version\":1,\"engines_dir\":\"engines/stable\",\"engine\":\"haipa_engine_b\"}";
        fs::write(&path, selected).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert!(loaded.warning.is_none(), "{:?}", loaded.warning);
        assert_eq!(loaded.config.engines_dir, "engines/stable");
        assert_eq!(loaded.config.engine, "haipa_engine_b");
        let config = TuiConfig {
            engines_dir: "   ".to_string(),
            ..TuiConfig::default()
        };
        let errors = config.validate().unwrap_err();
        assert!(
            errors.iter().any(|error| error.contains("engines_dir")),
            "{errors:?}"
        );
    }

    #[test]
    fn invalid_ranges_warn_on_load_and_are_rejected_on_save() {
        let (_dir, path) = temp_path();
        let raw = "{\"version\":1,\"tune\":{\"anchors\":0},\"connect\":{\"address\":\"bad\"}}";
        fs::write(&path, raw).unwrap();
        let loaded = load_config_from(&path).unwrap();
        assert_eq!(loaded.config.tune.anchors, 0);
        let warning = loaded.warning.unwrap();
        assert!(warning.contains("need attention"), "{warning}");
        assert!(warning.contains("tune.anchors"), "{warning}");
        assert!(warning.contains("connect.address"), "{warning}");
        assert_eq!(fs::read_to_string(&path).unwrap(), raw);
        let before = fs::read(&path).unwrap();
        assert!(save_config_to(&path, &loaded.config).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }

    #[test]
    fn validation_helpers_report_field_errors() {
        assert!(validate_host_port("127.0.0.1:4321").is_ok());
        assert!(validate_host_port("localhost:0").is_err());
        assert!(validate_host_port("localhost").is_err());
        assert!(validate_host_port(":4321").is_err());
        assert_eq!(parse_seeds("").unwrap(), Vec::<u64>::new());
        assert_eq!(parse_seeds("1, 2,3").unwrap(), vec![1, 2, 3]);
        assert!(parse_seeds("1,,2").is_err());
        assert_eq!(parse_optional_usize("workers", "").unwrap(), None);
        assert_eq!(parse_optional_usize("workers", "4").unwrap(), Some(4));
        assert!(parse_optional_usize("workers", "four").is_err());
        assert_eq!(parse_optional_u64("iters", " 250 ").unwrap(), Some(250));
        assert!(parse_optional_u64("iters", "abc").is_err());
        assert_eq!(parse_f64("position_start", "0.5").unwrap(), 0.5);
        assert!(parse_f64("position_start", "NaN").is_err());
        assert!(parse_f64("position_start", "nope").is_err());
        let mut config = TuiConfig::default();
        config.tune.anchors = 0;
        config.tune.matches_per_anchor = 0;
        config.tune.position_start = f64::NAN;
        config.tune.state.clear();
        config.compare.games = 0;
        config.compare.seeds = "1,two".to_string();
        config.compare.listen = "nope".to_string();
        config.connect.address = "host:notaport".to_string();
        config.connect.workers = Some(0);
        config.connect.reserve = Some(0);
        let errors = config.validate().unwrap_err();
        for expected in [
            "tune.anchors",
            "tune.matches_per_anchor",
            "tune.position_start",
            "tune.state",
            "compare.games",
            "compare.seeds",
            "compare.listen",
            "connect.address",
            "connect.workers",
            "connect.reserve",
        ] {
            assert!(
                errors.iter().any(|error| error.contains(expected)),
                "missing {expected} in {errors:?}"
            );
        }
        let (_dir, path) = temp_path();
        save_config_to(&path, &TuiConfig::default()).unwrap();
        let before = fs::read(&path).unwrap();
        assert!(save_config_to(&path, &config).is_err());
        assert_eq!(fs::read(&path).unwrap(), before);
    }
}
