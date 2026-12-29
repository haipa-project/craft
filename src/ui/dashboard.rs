use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::compare::{self, CompareConfig};
use crate::connect::{self, ClientConfig};
use crate::engine::probe_engine;
use crate::game::runner::default_threads;
use crate::game::{EngineBinaries, MatchOptions, DEFAULT_BUDGET};
use crate::live::MatchSnapshot;
use crate::platform::Platform;
use crate::progress::{BoardControl, Reporter, Snapshot};
use crate::theta::{resolve_theta, validate_theta};
use crate::tuner::{self, TunerConfig};
use crate::ui::config::{
    parse_seeds, validate_host_port, ComparePrefs, ConnectPrefs, Page, SharedPrefs, TuiConfig,
    TunePrefs, DEFAULT_ENGINES_DIR,
};
use crate::ui::operation::{render_operation, OperationState};
use crate::ui::runner::{self, UiMessage};
use crate::ui::theme;

const TICK: Duration = Duration::from_millis(33);
const CANCEL_JOIN_TIMEOUT: Duration = Duration::from_millis(2000);
const LABEL_WIDTH: usize = 20;

pub fn run(cli_engine: Option<PathBuf>, shutdown: Arc<AtomicBool>) -> Result<()> {
    let mut terminal = ratatui::try_init().context("cannot initialize terminal")?;
    let result = set_alternate_scroll(false)
        .context("cannot disable terminal mouse wheel scrolling")
        .and_then(|()| run_dashboard(&mut terminal, cli_engine, shutdown));
    let _ = set_alternate_scroll(true);
    let restore = ratatui::try_restore();
    match (result, restore) {
        (Err(error), _) => Err(error),
        (Ok(()), Err(error)) => Err(error).context("cannot restore terminal"),
        (Ok(()), Ok(())) => Ok(()),
    }
}

fn set_alternate_scroll(enabled: bool) -> std::io::Result<()> {
    let sequence: &[u8] = if enabled {
        b"\x1b[?1007h"
    } else {
        b"\x1b[?1007l"
    };
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(sequence)?;
    stdout.flush()
}

fn run_dashboard(
    terminal: &mut DefaultTerminal,
    cli_engine: Option<PathBuf>,
    shutdown: Arc<AtomicBool>,
) -> Result<()> {
    let (config, load_warning, save_blocked) = match TuiConfig::load() {
        Ok(loaded) => (loaded.config, loaded.warning, loaded.save_blocked),
        Err(error) => (
            TuiConfig::default(),
            Some(format!("cannot load preferences: {error:#}")),
            true,
        ),
    };
    let mut app = Dashboard::new(config, load_warning, cli_engine);
    app.save_blocked = save_blocked;
    let mut redraw = true;
    loop {
        if shutdown.load(Ordering::SeqCst) {
            if let Some(running) = app.running.as_mut() {
                running.cancel.store(true, Ordering::SeqCst);
                running.state.board_control().release();
            }
            break;
        }
        let mut changed = false;
        changed |= app.poll_stopping();
        if app.running.is_some() {
            changed |= app.poll_running();
            if let Some(running) = app.running.as_mut() {
                if running.state.prepare_frame() {
                    changed = true;
                }
            }
        }
        if redraw || changed {
            terminal
                .draw(|frame| render_dashboard(frame, frame.area(), &mut app))
                .context("cannot draw dashboard")?;
            if let Some(running) = app.running.as_mut() {
                running.state.finish_frame();
            }
            redraw = false;
        }
        if app.board_prefs_dirty && app.running.as_ref().is_some_and(|running| running.finished) {
            app.persist_board_preferences();
        }
        let timeout = app
            .running
            .as_ref()
            .map(|running| runner::operation_poll_timeout(&running.state, !running.finished))
            .unwrap_or(TICK);
        if !event::poll(timeout).context("cannot poll terminal events")? {
            if app.board_prefs_dirty {
                app.persist_board_preferences();
            }
            continue;
        }
        let event = event::read().context("cannot read terminal event")?;
        redraw = true;
        let Event::Key(key) = event else {
            continue;
        };
        if app.running.is_some() {
            app.poll_running();
            let control = app.handle_running_key(&key);
            if app.board_prefs_dirty
                && (key.kind != KeyEventKind::Repeat
                    || !matches!(control, RunningControl::Continue))
            {
                app.persist_board_preferences();
            }
            match control {
                RunningControl::Continue => {}
                RunningControl::ReturnSetup => {}
                RunningControl::ExitDashboard => break,
            }
        } else {
            match app.handle_setup_key(&key) {
                SetupAction::None => {}
                SetupAction::Quit => break,
                SetupAction::Save => app.save_preferences(),
                SetupAction::Start(page) => app.start_run(page),
            }
        }
    }
    Ok(())
}

fn page_title(page: Page) -> &'static str {
    match page {
        Page::Shared => "Shared",
        Page::Tune => "Tune",
        Page::Compare => "Compare",
        Page::Connect => "Connect",
    }
}

fn page_description(page: Page) -> &'static str {
    match page {
        Page::Shared => {
            "Configure settings shared by the operation tabs: engine binary, platform, search budget, hosting and logging."
        }
        Page::Tune => {
            "Optimize theta parameters with CMA-ES against an anchor pool; checkpoints after every match so a run resumes from the state file."
        }
        Page::Connect => {
            "Join a Tune or Compare host as a worker helper and run matches from the selected engine."
        }
        Page::Compare => {
            "Pit two theta files through duel and seed-matched seat games, pooled z statistics and an adoption bar."
        }
    }
}

fn page_index(page: Page) -> usize {
    Page::ALL
        .iter()
        .position(|candidate| *candidate == page)
        .unwrap_or(0)
}

fn page_at(index: usize) -> Page {
    Page::ALL[index % Page::ALL.len()]
}

fn operation_title(page: Page) -> String {
    format!("haipa-craft {}", page.as_str())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FieldKind {
    Text,
    Integer,
    OptionalInteger,
    Float,
    Toggle,
    Platform,
    Engine,
}

#[derive(Clone, Copy, Debug)]
struct FieldDef {
    id: &'static str,
    label: &'static str,
    kind: FieldKind,
    hint: &'static str,
}

const fn field(
    id: &'static str,
    label: &'static str,
    kind: FieldKind,
    hint: &'static str,
) -> FieldDef {
    FieldDef {
        id,
        label,
        kind,
        hint,
    }
}

const ENGINES_DIR_FIELD: FieldDef = field(
    "engines_dir",
    "Engines directory",
    FieldKind::Text,
    "Directory containing engine binaries. Relative paths resolve against the current working directory; executable files are listed by the engine selector.",
);

const ENGINE_FIELD: FieldDef = field(
    "engine",
    "Engine",
    FieldKind::Engine,
    "Selected stdio engine binary from the engines directory. Left/Right, Enter or Space cycles through executable files; an explicit --engine flag overrides this selector for the current TUI session.",
);

const SHARED_FIELDS: &[FieldDef] = &[
    ENGINES_DIR_FIELD,
    ENGINE_FIELD,
    field(
        "platform",
        "Platform",
        FieldKind::Platform,
        "Game platform for Tune and Compare: toj, botris, or io. Left/Right cycles.",
    ),
    field(
        "budget",
        "Budget",
        FieldKind::OptionalInteger,
        "Search iteration budget per move. Higher values search more and are slower.",
    ),
    field(
        "serve",
        "Serve",
        FieldKind::Toggle,
        "Allow connect helpers to join active Tune and Compare runs.",
    ),
    field(
        "listen",
        "Listen address",
        FieldKind::Text,
        "TCP address the host listens on, for example 127.0.0.1:4321. Used when Serve is Yes.",
    ),
    field(
        "reserve",
        "Host reserve",
        FieldKind::OptionalInteger,
        "Matches held for local workers while Serve is Yes. Empty uses Tune Threads on Tune when set; Compare uses CPU count - 1.",
    ),
    field(
        "log",
        "Log file",
        FieldKind::Text,
        "Optional file that receives run or helper log lines. Empty disables log output to a file.",
    ),
];

const TUNE_FIELDS: &[FieldDef] = &[
    field(
        "threads",
        "Threads",
        FieldKind::OptionalInteger,
        "Worker threads for local matches. Empty uses CPU count - 1.",
    ),
    field(
        "anchors",
        "Anchors",
        FieldKind::Integer,
        "Maximum anchors kept in the anchor pool. Generation 1 starts with only the initial anchor.",
    ),
    field(
        "matches_per_anchor",
        "Matches per anchor",
        FieldKind::Integer,
        "Games each candidate plays against each anchor per generation; seats alternate.",
    ),
    field(
        "adaptive",
        "Adaptive",
        FieldKind::Toggle,
        "Increase matches per anchor after a generation when candidate split-half reliability is low, up to Max matches per anchor.",
    ),
    field(
        "max_matches_per_anchor",
        "Max matches/anchor",
        FieldKind::Integer,
        "Upper limit for adaptive re-evaluation matches per anchor. Default 4.",
    ),
    field(
        "promote_cap",
        "Promote cap",
        FieldKind::OptionalInteger,
        "Maximum candidates promoted into the anchor pool per generation. 0 means unlimited. Default 1.",
    ),
    field(
        "center",
        "Center theta",
        FieldKind::Text,
        "Search center: defaults, zero, or a theta file. Candidates decode as center + scale * point.",
    ),
    field(
        "anchor",
        "Initial anchor",
        FieldKind::Text,
        "Starting anchor theta for generation 1: defaults, zero, or a theta file.",
    ),
    field(
        "position_start",
        "Position start",
        FieldKind::Float,
        "Initial CMA-ES sigma (step size) in normalized coordinates. Default 0.3.",
    ),
    field(
        "state",
        "State file",
        FieldKind::Text,
        "State file rewritten atomically after every match and generation. Rerun the operation to resume.",
    ),
    field(
        "anchor_output",
        "Anchor output",
        FieldKind::Text,
        "Optional theta output file; the pool's top anchor is written after every generation.",
    ),
    field(
        "score_formula",
        "Score formula",
        FieldKind::Text,
        "Tuner objective as arithmetic over winrate, app (attack per piece), apl (attack per line), bpp (b2b clears per piece), and b2b_break (b2b breaks per piece), with + - * / and parentheses. Default: winrate + app.",
    ),
];

const COMPARE_FIELDS: &[FieldDef] = &[
    field(
        "theta_first",
        "Theta 1",
        FieldKind::Text,
        "First theta: defaults, zero, or a theta binary file. It also seeds the seat self-match baseline.",
    ),
    field(
        "engine_first",
        "Engine 1",
        FieldKind::Engine,
        "Engine binary for the first player. Left/Right, Enter or Space cycles through executable files; empty follows the effective Shared Engine.",
    ),
    field(
        "budget_first",
        "Budget 1",
        FieldKind::OptionalInteger,
        "Search budget per move for the first player. Empty uses the Shared Budget.",
    ),
    field(
        "theta_second",
        "Theta 2",
        FieldKind::Text,
        "Second theta: defaults, zero, or a theta binary file.",
    ),
    field(
        "engine_second",
        "Engine 2",
        FieldKind::Engine,
        "Engine binary for the second player. Left/Right, Enter or Space cycles through executable files; empty follows the effective Shared Engine.",
    ),
    field(
        "budget_second",
        "Budget 2",
        FieldKind::OptionalInteger,
        "Search budget per move for the second player. Empty uses the Shared Budget.",
    ),
    field(
        "games",
        "Games",
        FieldKind::Integer,
        "Games per seed. Each seed plays the duel and the matched seat self-match on the same seeds.",
    ),
    field(
        "seeds",
        "Seeds",
        FieldKind::Text,
        "Comma-separated seed list, for example 1,2,3. Empty picks one random seed.",
    ),
];

const CONNECT_FIELDS: &[FieldDef] = &[
    field(
        "address",
        "Address",
        FieldKind::Text,
        "Host address to join, for example 127.0.0.1:4321. Use haipa-craft connect --scan on the CLI to discover hosts.",
    ),
    field(
        "workers",
        "Workers",
        FieldKind::OptionalInteger,
        "Concurrent matches this helper runs. Empty uses CPU count - 1.",
    ),
    field(
        "reserve",
        "Helper reserve",
        FieldKind::OptionalInteger,
        "Buffered plus in-flight matches per helper. Empty matches the worker count.",
    ),
    field(
        "retries",
        "Retries",
        FieldKind::Integer,
        "Consecutive failed connection attempts before giving up. 0 retries forever.",
    ),
    field(
        "engine_second",
        "Engine 2",
        FieldKind::Engine,
        "Secondary engine binary for two-engine compare hosts. Left/Right, Enter or Space cycles through executable files; empty follows the effective Shared Engine.",
    ),
];

fn page_fields(page: Page) -> &'static [FieldDef] {
    match page {
        Page::Shared => SHARED_FIELDS,
        Page::Tune => TUNE_FIELDS,
        Page::Compare => COMPARE_FIELDS,
        Page::Connect => CONNECT_FIELDS,
    }
}

fn engines_dir_path(text: &str) -> PathBuf {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        PathBuf::from(DEFAULT_ENGINES_DIR)
    } else {
        PathBuf::from(trimmed)
    }
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

fn discover_engine_names(dir_text: &str) -> Vec<String> {
    let dir = engines_dir_path(dir_text);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if is_executable_file(&entry.path()) {
            names.push(name.to_string());
        }
    }
    names.sort();
    names
}

fn selected_engine_name(config: &TuiConfig) -> String {
    let entries = discover_engine_names(&config.engines_dir);
    let chosen = config.engine.trim();
    if entries.iter().any(|name| name == chosen) {
        return chosen.to_string();
    }
    entries.first().cloned().unwrap_or_default()
}

fn effective_engine_override_name(config: &TuiConfig, override_name: &str) -> String {
    let trimmed = override_name.trim();
    if trimmed.is_empty() {
        selected_engine_name(config)
    } else {
        trimmed.to_string()
    }
}

fn effective_engine_override_display(
    config: &TuiConfig,
    override_name: &str,
    cli_engine: Option<&Path>,
) -> String {
    let trimmed = override_name.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else if let Some(path) = cli_engine {
        path.display().to_string()
    } else {
        selected_engine_name(config)
    }
}

fn effective_budget(config: &TuiConfig, override_budget: Option<u64>) -> u64 {
    override_budget.unwrap_or_else(|| config.shared.budget.unwrap_or(DEFAULT_BUDGET))
}

fn platform_text(platform: Platform) -> String {
    match platform {
        Platform::Toj => "Toj",
        Platform::Botris => "Botris",
        Platform::Io => "Io",
    }
    .to_string()
}

fn bool_text(value: bool) -> String {
    if value { "Yes" } else { "No" }.to_string()
}

fn effective_connect_workers(config: &TuiConfig) -> usize {
    config.connect.workers.unwrap_or_else(default_threads)
}

fn field_value(config: &TuiConfig, page: Page, id: &str) -> String {
    match (page, id) {
        (Page::Shared, "engines_dir") => config.engines_dir.clone(),
        (Page::Shared, "engine") => selected_engine_name(config),
        (Page::Shared, "platform") => platform_text(config.shared.platform),
        (Page::Shared, "budget") => config.shared.budget.unwrap_or(DEFAULT_BUDGET).to_string(),
        (Page::Shared, "serve") => bool_text(config.shared.serve),
        (Page::Shared, "listen") => config.shared.listen.clone(),
        (Page::Shared, "reserve") => config
            .shared
            .reserve
            .unwrap_or_else(|| config.tune.threads.unwrap_or_else(default_threads))
            .to_string(),
        (Page::Shared, "log") => config.shared.log.clone(),
        (Page::Tune, "threads") => config
            .tune
            .threads
            .unwrap_or_else(default_threads)
            .to_string(),
        (Page::Tune, "anchors") => config.tune.anchors.to_string(),
        (Page::Tune, "matches_per_anchor") => config.tune.matches_per_anchor.to_string(),
        (Page::Tune, "adaptive") => bool_text(config.tune.adaptive),
        (Page::Tune, "max_matches_per_anchor") => config.tune.max_matches_per_anchor.to_string(),
        (Page::Tune, "promote_cap") => config.tune.promote_cap.unwrap_or(0).to_string(),
        (Page::Tune, "center") => config.tune.center.clone(),
        (Page::Tune, "anchor") => config.tune.anchor.clone(),
        (Page::Tune, "position_start") => config.tune.position_start.to_string(),
        (Page::Tune, "state") => config.tune.state.clone(),
        (Page::Tune, "anchor_output") => config.tune.anchor_output.clone(),
        (Page::Tune, "score_formula") => config.tune.score_formula.clone(),
        (Page::Compare, "theta_first") => config.compare.theta_first.clone(),
        (Page::Compare, "engine_first") => {
            effective_engine_override_name(config, &config.compare.engine_first)
        }
        (Page::Compare, "budget_first") => {
            effective_budget(config, config.compare.budget_first).to_string()
        }
        (Page::Compare, "theta_second") => config.compare.theta_second.clone(),
        (Page::Compare, "engine_second") => {
            effective_engine_override_name(config, &config.compare.engine_second)
        }
        (Page::Compare, "budget_second") => {
            effective_budget(config, config.compare.budget_second).to_string()
        }
        (Page::Compare, "games") => config.compare.games.to_string(),
        (Page::Compare, "seeds") => config.compare.seeds.clone(),
        (Page::Connect, "address") => config.connect.address.clone(),
        (Page::Connect, "workers") => effective_connect_workers(config).to_string(),
        (Page::Connect, "reserve") => config
            .connect
            .reserve
            .unwrap_or_else(|| effective_connect_workers(config))
            .to_string(),
        (Page::Connect, "retries") => config.connect.retries.to_string(),
        (Page::Connect, "engine_second") => {
            effective_engine_override_name(config, &config.connect.engine_second)
        }
        _ => String::new(),
    }
}

fn parse_optional_integer<T: std::str::FromStr>(
    text: &str,
) -> std::result::Result<Option<T>, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed
        .parse::<T>()
        .map(Some)
        .map_err(|_| "must be a non-negative integer or empty".to_string())
}

fn parse_integer<T: std::str::FromStr>(text: &str) -> std::result::Result<T, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("must be a non-negative integer".to_string());
    }
    trimmed
        .parse::<T>()
        .map_err(|_| "must be a non-negative integer".to_string())
}

fn parse_float_value(text: &str) -> std::result::Result<f64, String> {
    let trimmed = text.trim();
    let value = trimmed
        .parse::<f64>()
        .map_err(|_| "must be a number".to_string())?;
    if !value.is_finite() {
        return Err("must be finite".to_string());
    }
    Ok(value)
}

fn assign_text(
    config: &mut TuiConfig,
    page: Page,
    id: &str,
    text: &str,
) -> std::result::Result<(), String> {
    match (page, id) {
        (Page::Shared, "engines_dir") => {
            let trimmed = text.trim();
            config.engines_dir = if trimmed.is_empty() {
                DEFAULT_ENGINES_DIR.to_string()
            } else {
                trimmed.to_string()
            };
            let entries = discover_engine_names(&config.engines_dir);
            if !config.engine.trim().is_empty()
                && !entries.iter().any(|name| name == config.engine.trim())
            {
                config.engine.clear();
            }
            for override_name in [
                &mut config.compare.engine_first,
                &mut config.compare.engine_second,
                &mut config.connect.engine_second,
            ] {
                let trimmed = override_name.trim();
                if !trimmed.is_empty() && !entries.iter().any(|name| name == trimmed) {
                    override_name.clear();
                }
            }
        }
        (Page::Shared, "budget") => config.shared.budget = parse_optional_integer(text)?,
        (Page::Shared, "listen") => config.shared.listen = text.to_string(),
        (Page::Shared, "reserve") => config.shared.reserve = parse_optional_integer(text)?,
        (Page::Shared, "log") => config.shared.log = text.to_string(),
        (Page::Tune, "threads") => config.tune.threads = parse_optional_integer(text)?,
        (Page::Tune, "anchors") => config.tune.anchors = parse_integer(text)?,
        (Page::Tune, "matches_per_anchor") => config.tune.matches_per_anchor = parse_integer(text)?,
        (Page::Tune, "max_matches_per_anchor") => {
            config.tune.max_matches_per_anchor = parse_integer(text)?
        }
        (Page::Tune, "promote_cap") => {
            let value: Option<usize> = parse_optional_integer(text)?;
            config.tune.promote_cap = value.filter(|value| *value != 0);
        }
        (Page::Tune, "center") => config.tune.center = text.to_string(),
        (Page::Tune, "anchor") => config.tune.anchor = text.to_string(),
        (Page::Tune, "position_start") => config.tune.position_start = parse_float_value(text)?,
        (Page::Tune, "state") => config.tune.state = text.to_string(),
        (Page::Tune, "anchor_output") => config.tune.anchor_output = text.to_string(),
        (Page::Tune, "score_formula") => config.tune.score_formula = text.to_string(),
        (Page::Compare, "theta_first") => config.compare.theta_first = text.to_string(),
        (Page::Compare, "budget_first") => {
            config.compare.budget_first = parse_optional_integer(text)?
        }
        (Page::Compare, "theta_second") => config.compare.theta_second = text.to_string(),
        (Page::Compare, "budget_second") => {
            config.compare.budget_second = parse_optional_integer(text)?
        }
        (Page::Compare, "games") => config.compare.games = parse_integer(text)?,
        (Page::Compare, "seeds") => config.compare.seeds = text.to_string(),
        (Page::Connect, "address") => config.connect.address = text.to_string(),
        (Page::Connect, "workers") => config.connect.workers = parse_optional_integer(text)?,
        (Page::Connect, "reserve") => config.connect.reserve = parse_optional_integer(text)?,
        (Page::Connect, "retries") => config.connect.retries = parse_integer(text)?,
        _ => return Err("field is not text-editable".to_string()),
    }
    Ok(())
}

fn toggle_field(config: &mut TuiConfig, page: Page, id: &str) -> bool {
    match (page, id) {
        (Page::Shared, "serve") => {
            config.shared.serve = !config.shared.serve;
            true
        }
        (Page::Tune, "adaptive") => {
            config.tune.adaptive = !config.tune.adaptive;
            true
        }
        _ => false,
    }
}

fn cycle_platform_field(config: &mut TuiConfig, page: Page, id: &str, forward: bool) -> bool {
    let platform = match (page, id) {
        (Page::Shared, "platform") => &mut config.shared.platform,
        _ => return false,
    };
    let index = Platform::ALL
        .iter()
        .position(|candidate| candidate == platform)
        .unwrap_or(0);
    let len = Platform::ALL.len();
    let next = if forward {
        (index + 1) % len
    } else {
        (index + len - 1) % len
    };
    *platform = Platform::ALL[next];
    true
}

#[cfg(test)]
fn cycle_engine_field(config: &mut TuiConfig, page: Page, id: &str, forward: bool) -> bool {
    cycle_engine_field_with(config, page, id, forward, None)
}

fn cycle_engine_field_with(
    config: &mut TuiConfig,
    page: Page,
    id: &str,
    forward: bool,
    cli_engine: Option<&Path>,
) -> bool {
    let entries = discover_engine_names(&config.engines_dir);
    if entries.is_empty() {
        return false;
    }
    let shared = selected_engine_name(config);
    let is_override = matches!(
        (page, id),
        (Page::Compare, "engine_first")
            | (Page::Compare, "engine_second")
            | (Page::Connect, "engine_second")
    );
    if is_override && cli_engine.is_some() {
        let current = match (page, id) {
            (Page::Compare, "engine_first") => config.compare.engine_first.trim().to_string(),
            (Page::Compare, "engine_second") => config.compare.engine_second.trim().to_string(),
            (Page::Connect, "engine_second") => config.connect.engine_second.trim().to_string(),
            _ => return false,
        };
        let current_index = if current.is_empty() {
            Some(0)
        } else {
            entries
                .iter()
                .position(|name| name == &current)
                .map(|index| index + 1)
        };
        let len = entries.len() + 1;
        let delta = if forward { 1isize } else { -1 };
        let next = match current_index {
            Some(index) => (index as isize + delta).rem_euclid(len as isize) as usize,
            None if forward => 1,
            None => len - 1,
        };
        let chosen = if next == 0 {
            String::new()
        } else {
            entries[next - 1].clone()
        };
        match (page, id) {
            (Page::Compare, "engine_first") => config.compare.engine_first = chosen,
            (Page::Compare, "engine_second") => config.compare.engine_second = chosen,
            (Page::Connect, "engine_second") => config.connect.engine_second = chosen,
            _ => return false,
        }
        return true;
    }
    let current = match (page, id) {
        (Page::Shared, "engine") => shared.clone(),
        (Page::Compare, "engine_first") => {
            effective_engine_override_name(config, &config.compare.engine_first)
        }
        (Page::Compare, "engine_second") => {
            effective_engine_override_name(config, &config.compare.engine_second)
        }
        (Page::Connect, "engine_second") => {
            effective_engine_override_name(config, &config.connect.engine_second)
        }
        _ => return false,
    };
    let index = entries
        .iter()
        .position(|name| name == &current)
        .unwrap_or(0);
    let next = if forward {
        (index + 1) % entries.len()
    } else {
        (index + entries.len() - 1) % entries.len()
    };
    let chosen = entries[next].clone();
    match (page, id) {
        (Page::Shared, "engine") => config.engine = chosen,
        (Page::Compare, "engine_first") => {
            config.compare.engine_first = if chosen == shared {
                String::new()
            } else {
                chosen
            };
        }
        (Page::Compare, "engine_second") => {
            config.compare.engine_second = if chosen == shared {
                String::new()
            } else {
                chosen
            };
        }
        (Page::Connect, "engine_second") => {
            config.connect.engine_second = if chosen == shared {
                String::new()
            } else {
                chosen
            };
        }
        _ => return false,
    }
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StatusKind {
    Info,
    Success,
    Error,
}

impl StatusKind {
    fn style(self) -> Style {
        match self {
            StatusKind::Info => theme::text_style(),
            StatusKind::Success => theme::success_style(),
            StatusKind::Error => theme::error_style(),
        }
    }

    fn prefix(self) -> &'static str {
        match self {
            StatusKind::Info => "info",
            StatusKind::Success => "ok",
            StatusKind::Error => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StatusMessage {
    kind: StatusKind,
    text: String,
}

impl StatusMessage {
    fn info(text: impl Into<String>) -> Self {
        Self {
            kind: StatusKind::Info,
            text: text.into(),
        }
    }

    fn error(text: impl Into<String>) -> Self {
        Self {
            kind: StatusKind::Error,
            text: text.into(),
        }
    }
}

#[derive(Clone, Debug)]
struct EditState {
    field: usize,
    buffer: String,
    cursor: usize,
}

impl EditState {
    fn new(field: usize, buffer: String) -> Self {
        let cursor = buffer.chars().count();
        Self {
            field,
            buffer,
            cursor,
        }
    }

    fn insert(&mut self, ch: char) {
        let mut chars: Vec<char> = self.buffer.chars().collect();
        let index = self.cursor.min(chars.len());
        chars.insert(index, ch);
        self.cursor = index + 1;
        self.buffer = chars.into_iter().collect();
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut chars: Vec<char> = self.buffer.chars().collect();
        let index = (self.cursor - 1).min(chars.len().saturating_sub(1));
        if index < chars.len() {
            chars.remove(index);
        }
        self.cursor -= 1;
        self.buffer = chars.into_iter().collect();
    }

    fn delete(&mut self) {
        let mut chars: Vec<char> = self.buffer.chars().collect();
        if self.cursor < chars.len() {
            chars.remove(self.cursor);
            self.buffer = chars.into_iter().collect();
        }
    }

    fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    fn move_right(&mut self) {
        let len = self.buffer.chars().count();
        self.cursor = (self.cursor + 1).min(len);
    }

    fn home(&mut self) {
        self.cursor = 0;
    }

    fn end(&mut self) {
        self.cursor = self.buffer.chars().count();
    }
}

struct Running {
    state: OperationState,
    receiver: Receiver<UiMessage>,
    cancel: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<()>>>,
    finished: bool,
}

struct Dashboard {
    config: TuiConfig,
    load_warning: Option<String>,
    save_blocked: bool,
    status: Option<StatusMessage>,
    cli_engine: Option<PathBuf>,
    page: Page,
    focus: usize,
    scroll: usize,
    form_visible_rows: usize,
    editing: Option<EditState>,
    help_visible: bool,
    running: Option<Running>,
    stopping: Option<JoinHandle<Result<()>>>,
    board_prefs_dirty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EngineSource {
    Flag,
    Engines,
}

impl EngineSource {
    const fn tag(self) -> &'static str {
        match self {
            EngineSource::Flag => "flag",
            EngineSource::Engines => "engines",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SetupAction {
    None,
    Quit,
    Save,
    Start(Page),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunningControl {
    Continue,
    ReturnSetup,
    ExitDashboard,
}

impl Dashboard {
    fn new(config: TuiConfig, load_warning: Option<String>, cli_engine: Option<PathBuf>) -> Self {
        Self {
            config,
            load_warning,
            save_blocked: false,
            status: None,
            cli_engine,
            page: Page::Tune,
            focus: 0,
            scroll: 0,
            form_visible_rows: 8,
            editing: None,
            help_visible: false,
            running: None,
            stopping: None,
            board_prefs_dirty: false,
        }
    }

    fn field_value(&self, page: Page, id: &str) -> String {
        match (page, id) {
            (Page::Compare, "engine_first") => effective_engine_override_display(
                &self.config,
                &self.config.compare.engine_first,
                self.cli_engine.as_deref(),
            ),
            (Page::Compare, "engine_second") => effective_engine_override_display(
                &self.config,
                &self.config.compare.engine_second,
                self.cli_engine.as_deref(),
            ),
            (Page::Connect, "engine_second") => effective_engine_override_display(
                &self.config,
                &self.config.connect.engine_second,
                self.cli_engine.as_deref(),
            ),
            _ => field_value(&self.config, page, id),
        }
    }

    fn materialize_engine_selection(&mut self) {
        if self.cli_engine.is_none() {
            let selected = selected_engine_name(&self.config);
            if !selected.is_empty() && self.config.engine.trim() != selected {
                self.config.engine = selected;
            }
        }
    }

    fn poll_stopping(&mut self) -> bool {
        let Some(handle) = self.stopping.as_ref() else {
            return false;
        };
        if !handle.is_finished() {
            return false;
        }
        let handle = self.stopping.take().expect("stopping handle is present");
        match handle.join() {
            Ok(Ok(())) => {
                self.set_status(StatusKind::Info, "previous operation stopped");
            }
            Ok(Err(error)) => {
                self.set_status(
                    StatusKind::Error,
                    format!("stopped operation failed: {error:#}"),
                );
            }
            Err(_) => {
                self.set_status(
                    StatusKind::Error,
                    "stopped operation thread panicked".to_string(),
                );
            }
        }
        true
    }

    fn engine_choice(&self) -> Option<(PathBuf, EngineSource)> {
        if let Some(path) = &self.cli_engine {
            return Some((path.clone(), EngineSource::Flag));
        }
        let named = selected_engine_name(&self.config);
        if named.is_empty() {
            return None;
        }
        let path = engines_dir_path(&self.config.engines_dir).join(named);
        Some((path, EngineSource::Engines))
    }

    fn effective_engine(&self) -> std::result::Result<PathBuf, String> {
        match self.engine_choice() {
            Some((path, _)) => Ok(path),
            None => Err(format!(
                "no executable engine binaries in {}",
                engines_dir_path(&self.config.engines_dir).display()
            )),
        }
    }

    fn resolve_engine_override(
        &self,
        label: &str,
        override_name: &str,
        fallback: &Path,
    ) -> std::result::Result<PathBuf, String> {
        let trimmed = override_name.trim();
        if trimmed.is_empty() {
            return Ok(fallback.to_path_buf());
        }
        let dir = engines_dir_path(&self.config.engines_dir);
        let path = dir.join(trimmed);
        if is_executable_file(&path) {
            Ok(path)
        } else {
            Err(format!(
                "{label} binary {trimmed} is not executable in {}",
                dir.display()
            ))
        }
    }

    fn run_engines(&self, page: Page) -> std::result::Result<EngineBinaries, String> {
        let primary = self.effective_engine()?;
        match page {
            Page::Compare => {
                let first = self.resolve_engine_override(
                    "Engine 1",
                    &self.config.compare.engine_first,
                    &primary,
                )?;
                let second = self.resolve_engine_override(
                    "Engine 2",
                    &self.config.compare.engine_second,
                    &primary,
                )?;
                Ok(EngineBinaries::pair(first, second))
            }
            Page::Connect => {
                let second = self.resolve_engine_override(
                    "Engine 2",
                    &self.config.connect.engine_second,
                    &primary,
                )?;
                Ok(EngineBinaries::pair(primary, second))
            }
            Page::Shared | Page::Tune => Ok(EngineBinaries::single(primary)),
        }
    }

    fn set_status(&mut self, kind: StatusKind, text: impl Into<String>) {
        self.status = Some(StatusMessage {
            kind,
            text: text.into(),
        });
    }

    fn fields(&self) -> &'static [FieldDef] {
        page_fields(self.page)
    }

    fn move_focus(&mut self, delta: isize) {
        let len = self.fields().len();
        if len == 0 {
            return;
        }
        let current = self.focus.min(len - 1) as isize;
        self.focus = (current + delta).rem_euclid(len as isize) as usize;
        self.ensure_focus_visible();
    }

    fn ensure_focus_visible(&mut self) {
        let rows = self.form_visible_rows.max(1);
        let total = self.fields().len();
        let max_scroll = total.saturating_sub(rows);
        if self.focus < self.scroll {
            self.scroll = self.focus;
        }
        if self.focus >= self.scroll + rows {
            self.scroll = self.focus + 1 - rows;
        }
        if self.scroll > max_scroll {
            self.scroll = max_scroll;
        }
    }

    fn switch_page(&mut self, page: Page) {
        if self.page == page {
            return;
        }
        self.page = page;
        self.focus = 0;
        self.scroll = 0;
        self.editing = None;
        self.status = None;
    }

    fn next_page(&mut self) {
        let next = page_at(page_index(self.page) + 1);
        self.switch_page(next);
    }

    fn previous_page(&mut self) {
        let previous = page_at((page_index(self.page) + Page::ALL.len() - 1) % Page::ALL.len());
        self.switch_page(previous);
    }

    fn start_edit(&mut self) {
        let Some(field) = self.fields().get(self.focus).copied() else {
            return;
        };
        let buffer = self.field_value(self.page, field.id);
        self.editing = Some(EditState::new(self.focus, buffer));
        self.status = None;
    }

    fn commit_edit(&mut self) -> bool {
        let Some(editing) = self.editing.as_ref() else {
            return true;
        };
        let field_index = editing.field;
        let buffer = editing.buffer.clone();
        let Some(field) = self.fields().get(field_index).copied() else {
            self.editing = None;
            return true;
        };
        if field.kind == FieldKind::OptionalInteger
            && buffer == field_value(&self.config, self.page, field.id)
        {
            self.editing = None;
            self.status = None;
            return true;
        }
        match assign_text(&mut self.config, self.page, field.id, &buffer) {
            Ok(()) => {
                self.editing = None;
                self.status = None;
                true
            }
            Err(message) => {
                self.set_status(StatusKind::Error, format!("{}: {message}", field.label));
                false
            }
        }
    }

    fn activate_focus(&mut self) {
        let Some(field) = self.fields().get(self.focus).copied() else {
            return;
        };
        match field.kind {
            FieldKind::Toggle => {
                if toggle_field(&mut self.config, self.page, field.id) {
                    self.status = None;
                }
            }
            FieldKind::Platform => {
                if cycle_platform_field(&mut self.config, self.page, field.id, true) {
                    self.status = None;
                }
            }
            FieldKind::Engine => {
                if cycle_engine_field_with(
                    &mut self.config,
                    self.page,
                    field.id,
                    true,
                    self.cli_engine.as_deref(),
                ) {
                    self.status = None;
                }
            }
            FieldKind::Text
            | FieldKind::Integer
            | FieldKind::OptionalInteger
            | FieldKind::Float => {
                self.start_edit();
            }
        }
    }

    fn activate_space(&mut self) {
        let Some(field) = self.fields().get(self.focus).copied() else {
            return;
        };
        match field.kind {
            FieldKind::Toggle => {
                if toggle_field(&mut self.config, self.page, field.id) {
                    self.status = None;
                }
            }
            FieldKind::Platform => {
                if cycle_platform_field(&mut self.config, self.page, field.id, true) {
                    self.status = None;
                }
            }
            FieldKind::Engine
                if cycle_engine_field_with(
                    &mut self.config,
                    self.page,
                    field.id,
                    true,
                    self.cli_engine.as_deref(),
                ) =>
            {
                self.status = None;
            }
            _ => {}
        }
    }

    fn cycle_choice_focus(&mut self, forward: bool) {
        let Some(field) = self.fields().get(self.focus).copied() else {
            return;
        };
        let changed = match field.kind {
            FieldKind::Platform => {
                cycle_platform_field(&mut self.config, self.page, field.id, forward)
            }
            FieldKind::Engine => cycle_engine_field_with(
                &mut self.config,
                self.page,
                field.id,
                forward,
                self.cli_engine.as_deref(),
            ),
            _ => false,
        };
        if changed {
            self.status = None;
        }
    }

    fn request_run(&mut self) -> SetupAction {
        if self.page == Page::Shared {
            self.set_status(
                StatusKind::Info,
                "Shared settings apply to the operation tabs; press 1 Tune, 2 Connect or 3 Compare to run",
            );
            return SetupAction::None;
        }
        match validate_page(&self.config, self.page) {
            Ok(()) => SetupAction::Start(self.page),
            Err(errors) => {
                self.set_status(
                    StatusKind::Error,
                    format!(
                        "cannot start: {}",
                        validation_errors_with_labels(self.page, errors).join("; ")
                    ),
                );
                SetupAction::None
            }
        }
    }

    fn save_preferences(&mut self) {
        if self.save_blocked {
            self.set_status(
                StatusKind::Error,
                "cannot save preferences: existing TUI preferences file was left unchanged after a load warning; fix or remove it and restart",
            );
            return;
        }
        self.materialize_engine_selection();
        match save_config_with_labels(&self.config) {
            Ok(()) => {
                self.load_warning = None;
                self.set_status(StatusKind::Success, "preferences saved");
            }
            Err(error) => self.set_status(
                StatusKind::Error,
                format!("cannot save preferences: {error:#}"),
            ),
        }
    }

    fn handle_setup_key(&mut self, key: &KeyEvent) -> SetupAction {
        if !is_key_press(key) {
            return SetupAction::None;
        }
        if is_ctrl_c(key) {
            return SetupAction::Quit;
        }
        if self.editing.is_some() {
            return self.handle_edit_key(key);
        }
        if is_ctrl_s(key) {
            return SetupAction::Save;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
        {
            return SetupAction::None;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Char('Q') | KeyCode::Esc => SetupAction::Quit,
            KeyCode::Tab => {
                self.next_page();
                SetupAction::None
            }
            KeyCode::BackTab => {
                self.previous_page();
                SetupAction::None
            }
            KeyCode::Char('1') => {
                self.switch_page(Page::Tune);
                SetupAction::None
            }
            KeyCode::Char('2') => {
                self.switch_page(Page::Connect);
                SetupAction::None
            }
            KeyCode::Char('3') => {
                self.switch_page(Page::Compare);
                SetupAction::None
            }
            KeyCode::Char('4') => {
                self.switch_page(Page::Shared);
                SetupAction::None
            }
            KeyCode::Char('?') => {
                self.help_visible = !self.help_visible;
                SetupAction::None
            }
            KeyCode::Char('r') | KeyCode::Char('R') | KeyCode::F(5) => self.request_run(),
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_focus(-1);
                SetupAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_focus(1);
                SetupAction::None
            }
            KeyCode::Left => {
                self.cycle_choice_focus(false);
                SetupAction::None
            }
            KeyCode::Right => {
                self.cycle_choice_focus(true);
                SetupAction::None
            }
            KeyCode::Enter => {
                self.activate_focus();
                SetupAction::None
            }
            KeyCode::Char(' ') => {
                self.activate_space();
                SetupAction::None
            }
            _ => SetupAction::None,
        }
    }

    fn handle_edit_key(&mut self, key: &KeyEvent) -> SetupAction {
        if is_ctrl_s(key) {
            if self.commit_edit() {
                return SetupAction::Save;
            }
            return SetupAction::None;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT)
        {
            return SetupAction::None;
        }
        match key.code {
            KeyCode::Esc => self.editing = None,
            KeyCode::Enter => {
                self.commit_edit();
            }
            KeyCode::Backspace => {
                if let Some(editing) = self.editing.as_mut() {
                    editing.backspace();
                }
            }
            KeyCode::Delete => {
                if let Some(editing) = self.editing.as_mut() {
                    editing.delete();
                }
            }
            KeyCode::Left => {
                if let Some(editing) = self.editing.as_mut() {
                    editing.move_left();
                }
            }
            KeyCode::Right => {
                if let Some(editing) = self.editing.as_mut() {
                    editing.move_right();
                }
            }
            KeyCode::Home => {
                if let Some(editing) = self.editing.as_mut() {
                    editing.home();
                }
            }
            KeyCode::End => {
                if let Some(editing) = self.editing.as_mut() {
                    editing.end();
                }
            }
            KeyCode::Char(character) => {
                if let Some(editing) = self.editing.as_mut() {
                    editing.insert(character);
                }
            }
            _ => {}
        }
        SetupAction::None
    }

    fn start_run(&mut self, page: Page) {
        if page == Page::Shared {
            self.set_status(
                StatusKind::Info,
                "Shared settings apply to the operation tabs; press 1 Tune, 2 Connect or 3 Compare to run",
            );
            return;
        }
        if self.stopping.is_some() {
            self.set_status(
                StatusKind::Error,
                "cannot start: previous operation is still stopping",
            );
            return;
        }
        if let Err(errors) = validate_page(&self.config, page) {
            self.set_status(
                StatusKind::Error,
                format!(
                    "cannot start: {}",
                    validation_errors_with_labels(page, errors).join("; ")
                ),
            );
            return;
        }
        let engines = match self.run_engines(page) {
            Ok(engines) => engines,
            Err(message) => {
                self.set_status(StatusKind::Error, message);
                return;
            }
        };
        self.materialize_engine_selection();
        if !self.save_blocked {
            match save_config_with_labels(&self.config) {
                Ok(()) => self.load_warning = None,
                Err(error) => {
                    self.load_warning = Some(format!("cannot save preferences: {error:#}"));
                }
            }
        }
        let board_control = Arc::new(BoardControl::default());
        let mut state = OperationState::new(operation_title(page))
            .with_board_control(Arc::clone(&board_control));
        state.apply_board_prefs(&self.config.board);
        if let Some(warning) = &self.load_warning {
            state.apply_log(&format!("warning: {warning}"));
        }
        let (reporter, receiver) =
            runner::channel_reporter_with_control(Arc::clone(&board_control));
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let config = self.config.clone();
        let handle = thread::Builder::new()
            .name("dashboard-operation".to_string())
            .spawn(move || run_worker(page, config, engines, reporter, worker_cancel));
        match handle {
            Ok(handle) => {
                self.status = None;
                self.running = Some(Running {
                    state,
                    receiver,
                    cancel,
                    handle: Some(handle),
                    finished: false,
                });
            }
            Err(error) => self.set_status(
                StatusKind::Error,
                format!("cannot start operation: {error}"),
            ),
        }
    }

    fn poll_running(&mut self) -> bool {
        let Some(running) = self.running.as_mut() else {
            return false;
        };
        let changed = runner::drain_messages(&running.receiver, &mut running.state);
        if running.finished {
            return changed;
        }
        if !running
            .handle
            .as_ref()
            .is_some_and(|handle| handle.is_finished())
        {
            return changed;
        }
        let handle = running.handle.take().expect("worker handle is present");
        runner::drain_messages(&running.receiver, &mut running.state);
        let result = match handle.join() {
            Ok(result) => result,
            Err(_) => Err(anyhow!("operation thread panicked")),
        };
        runner::drain_messages(&running.receiver, &mut running.state);
        runner::finalize(&mut running.state, &result);
        running.finished = true;
        let _ = changed;
        true
    }

    fn refresh_board_preferences(&mut self) -> bool {
        let Some(running) = self.running.as_ref() else {
            return false;
        };
        let changed = runner::update_board_preferences(&mut self.config, &running.state);
        if changed {
            self.board_prefs_dirty = true;
        }
        changed
    }

    fn persist_board_preferences(&mut self) {
        self.board_prefs_dirty = false;
        if self.save_blocked {
            let message = "cannot save preferences: existing TUI preferences file was left unchanged after a load warning";
            if let Some(running) = self.running.as_mut() {
                running.state.apply_log(&format!("error: {message}"));
            } else {
                self.set_status(StatusKind::Error, message.to_string());
            }
            return;
        }
        match save_config_with_labels(&self.config) {
            Ok(()) => self.load_warning = None,
            Err(error) => {
                let message = format!("cannot save preferences: {error:#}");
                if let Some(running) = self.running.as_mut() {
                    running.state.apply_log(&format!("error: {message}"));
                } else {
                    self.set_status(StatusKind::Error, message);
                }
            }
        }
    }

    fn finish_to_setup(&mut self) {
        let Some(running) = self.running.take() else {
            return;
        };
        let snapshot = running.state.snapshot();
        self.status = Some(if snapshot.state == "error" {
            let message = if snapshot.message.is_empty() {
                "run failed".to_string()
            } else {
                format!("run failed: {}", snapshot.message)
            };
            StatusMessage::error(message)
        } else {
            StatusMessage::info("run finished")
        });
    }

    fn handle_running_key(&mut self, key: &KeyEvent) -> RunningControl {
        if !is_key_press(key) {
            return RunningControl::Continue;
        }
        if is_ctrl_c(key) {
            let leftover = if let Some(running) = self.running.as_mut() {
                running.cancel.store(true, Ordering::SeqCst);
                running.state.board_control().release();
                wait_for_worker(&mut running.handle, CANCEL_JOIN_TIMEOUT)
            } else {
                None
            };
            if let Some(handle) = leftover {
                self.stopping = Some(handle);
            }
            self.running = None;
            return RunningControl::ExitDashboard;
        }
        if key.code == KeyCode::Tab {
            if let Some(running) = self.running.as_mut() {
                running.state.toggle_pane();
            }
            return RunningControl::Continue;
        }
        let finished = self
            .running
            .as_ref()
            .is_some_and(|running| running.finished);
        if finished {
            let handled = self
                .running
                .as_mut()
                .is_some_and(|running| runner::handle_board_control(&mut running.state, key));
            if handled {
                self.refresh_board_preferences();
                return RunningControl::Continue;
            }
            if matches!(
                key.code,
                KeyCode::Enter | KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q')
            ) {
                self.finish_to_setup();
                return RunningControl::ReturnSetup;
            }
            return RunningControl::Continue;
        }
        let handled = self
            .running
            .as_mut()
            .is_some_and(|running| runner::handle_board_control(&mut running.state, key));
        if handled {
            self.refresh_board_preferences();
            return RunningControl::Continue;
        }
        if matches!(
            key.code,
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('Q')
        ) {
            let leftover = if let Some(running) = self.running.as_mut() {
                running.cancel.store(true, Ordering::SeqCst);
                running.state.board_control().release();
                wait_for_worker(&mut running.handle, CANCEL_JOIN_TIMEOUT)
            } else {
                None
            };
            self.running = None;
            if let Some(handle) = leftover {
                self.stopping = Some(handle);
                self.set_status(
                    StatusKind::Error,
                    "operation is still stopping; wait for it to finish before starting another run",
                );
            } else {
                self.set_status(StatusKind::Info, "run stopped");
            }
            return RunningControl::ReturnSetup;
        }
        RunningControl::Continue
    }
}

fn validate_page(config: &TuiConfig, page: Page) -> std::result::Result<(), Vec<String>> {
    match page {
        Page::Shared => config.shared.validate(),
        Page::Tune => combine_errors(config.shared.validate(), config.tune.validate()),
        Page::Compare => combine_errors(config.shared.validate(), config.compare.validate()),
        Page::Connect => config.connect.validate(),
    }
}

fn validation_errors_with_labels(page: Page, errors: Vec<String>) -> Vec<String> {
    let mut fields: Vec<&FieldDef> = Vec::new();
    if matches!(page, Page::Tune | Page::Compare) {
        fields.extend(SHARED_FIELDS.iter());
    }
    fields.extend(page_fields(page).iter());
    errors
        .into_iter()
        .map(|error| {
            let Some((key, rest)) = error.split_once(':') else {
                return error;
            };
            match fields.iter().find(|field| field.id == key) {
                Some(field) => format!("{}:{rest}", field.label),
                None => error,
            }
        })
        .collect()
}

fn validation_errors_from_config(errors: &[String]) -> Vec<String> {
    errors
        .iter()
        .map(|error| {
            let Some((key, rest)) = error.split_once(':') else {
                return error.clone();
            };
            let (page_name, field_id) = match key.split_once('.') {
                Some((page, field)) => (Some(page), field),
                None => (None, key),
            };
            let label = match (page_name, field_id) {
                (None, "version") => Some("Version"),
                (None, "engines_dir") => Some("Engines directory"),
                (Some("board"), "visible") => Some("Board visible"),
                (Some("board"), "sync") => Some("Board sync"),
                (Some("board"), "rate") => Some("Board rate"),
                (Some(page_name), field_id) => Page::ALL
                    .iter()
                    .find(|page| page.as_str() == page_name)
                    .and_then(|page| {
                        page_fields(*page)
                            .iter()
                            .find(|field| field.id == field_id)
                            .map(|field| field.label)
                    }),
                _ => None,
            };
            match label {
                Some(label) => format!("{label}:{rest}"),
                None => error.clone(),
            }
        })
        .collect()
}

fn save_config_with_labels(config: &TuiConfig) -> Result<()> {
    if let Err(errors) = config.validate() {
        bail!(
            "refusing to save invalid TUI preferences: {}",
            validation_errors_from_config(&errors).join("; ")
        );
    }
    config.save()
}

fn combine_errors(
    first: std::result::Result<(), Vec<String>>,
    second: std::result::Result<(), Vec<String>>,
) -> std::result::Result<(), Vec<String>> {
    let mut errors = Vec::new();
    if let Err(items) = first {
        errors.extend(items);
    }
    if let Err(items) = second {
        errors.extend(items);
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

fn is_key_press(key: &KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

fn is_ctrl_c(key: &KeyEvent) -> bool {
    key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn is_ctrl_s(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('s') | KeyCode::Char('S'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn wait_for_worker(
    handle: &mut Option<JoinHandle<Result<()>>>,
    timeout: Duration,
) -> Option<JoinHandle<Result<()>>> {
    let worker = handle.take()?;
    let deadline = Instant::now() + timeout;
    while !worker.is_finished() {
        if Instant::now() >= deadline {
            return Some(worker);
        }
        thread::sleep(Duration::from_millis(10));
    }
    let _ = worker.join();
    None
}

struct FileReporter {
    inner: Arc<dyn Reporter>,
    file: Mutex<File>,
}

impl Reporter for FileReporter {
    fn update(&self, snapshot: Snapshot) {
        self.inner.update(snapshot);
    }

    fn log(&self, line: &str) {
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(file, "{line}");
        }
        self.inner.log(line);
    }

    fn board(&self, snapshot: MatchSnapshot) {
        self.inner.board(snapshot);
    }

    fn board_control(&self) -> Option<Arc<BoardControl>> {
        self.inner.board_control()
    }
}

fn reporter_with_log_file(path: &str, reporter: Arc<dyn Reporter>) -> Result<Arc<dyn Reporter>> {
    let path = path.trim();
    if path.is_empty() {
        return Ok(reporter);
    }
    let file = File::create(path).with_context(|| format!("cannot open log file {path}"))?;
    Ok(Arc::new(FileReporter {
        inner: reporter,
        file: Mutex::new(file),
    }))
}

fn run_worker(
    page: Page,
    config: TuiConfig,
    engines: EngineBinaries,
    reporter: Arc<dyn Reporter>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    match page {
        Page::Shared => bail!("shared settings cannot be run directly"),
        Page::Tune => run_tune_worker(config.shared, config.tune, engines.first, reporter, cancel),
        Page::Compare => {
            run_compare_worker(config.shared, config.compare, engines, reporter, cancel)
        }
        Page::Connect => {
            run_connect_worker(config.shared, config.connect, engines, reporter, cancel)
        }
    }
}

fn run_tune_worker(
    shared: SharedPrefs,
    prefs: TunePrefs,
    engine: PathBuf,
    reporter: Arc<dyn Reporter>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let reporter = reporter_with_log_file(&shared.log, reporter)?;
    let handshake = probe_engine(&engine)?;
    let info = handshake
        .platform(shared.platform)
        .map_err(anyhow::Error::msg)?;
    let config = build_tuner_config(
        &shared,
        &prefs,
        engine,
        &info.default_theta,
        reporter,
        cancel,
    )?;
    let outcome = tuner::run(config)?;
    if outcome.stopped_by_cancel {
        return Ok(());
    }
    Ok(())
}

fn run_compare_worker(
    shared: SharedPrefs,
    prefs: ComparePrefs,
    engines: EngineBinaries,
    reporter: Arc<dyn Reporter>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let reporter = reporter_with_log_file(&shared.log, reporter)?;
    let handshake = probe_engine(&engines.first)?;
    let first_info = handshake
        .platform(shared.platform)
        .map_err(anyhow::Error::msg)?;
    let second_handshake = match &engines.second {
        Some(binary) => Some(probe_engine(binary)?),
        None => None,
    };
    let second_info = match &second_handshake {
        Some(handshake) => handshake
            .platform(shared.platform)
            .map_err(anyhow::Error::msg)?,
        None => first_info,
    };
    let config = build_compare_config(
        &shared,
        &prefs,
        engines,
        &first_info.default_theta,
        &second_info.default_theta,
        reporter,
        cancel,
    )?;
    compare::run(config)?;
    Ok(())
}

fn run_connect_worker(
    shared: SharedPrefs,
    prefs: ConnectPrefs,
    engines: EngineBinaries,
    reporter: Arc<dyn Reporter>,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let reporter = reporter_with_log_file(&shared.log, reporter)?;
    let config = build_client_config(&prefs, engines, reporter, cancel)?;
    connect::run_client(config)
}

fn build_match_options(budget: Option<u64>) -> Result<MatchOptions> {
    let options = MatchOptions {
        budget: budget.unwrap_or(DEFAULT_BUDGET),
        ..MatchOptions::default()
    };
    options.validate().map_err(anyhow::Error::msg)?;
    Ok(options)
}

fn optional_theta_spec(spec: &str, defaults: &[f64]) -> Result<Option<Vec<f64>>> {
    let spec = spec.trim();
    if spec == "defaults" {
        return Ok(None);
    }
    let values =
        resolve_theta(spec, defaults).with_context(|| format!("cannot resolve theta {spec}"))?;
    validate_theta(&values, defaults.len())?;
    Ok(Some(values))
}

fn required_theta_spec(spec: &str, defaults: &[f64]) -> Result<Vec<f64>> {
    let spec = spec.trim();
    let values =
        resolve_theta(spec, defaults).with_context(|| format!("cannot resolve theta {spec}"))?;
    validate_theta(&values, defaults.len())?;
    Ok(values)
}

fn seed_list(spec: &str) -> Result<Option<Vec<u64>>> {
    let seeds = parse_seeds(spec).map_err(anyhow::Error::msg)?;
    if seeds.is_empty() {
        Ok(None)
    } else {
        Ok(Some(seeds))
    }
}

fn resolve_listen(
    serve: bool,
    listen: &str,
    reserve: Option<usize>,
) -> Result<(Option<String>, Option<usize>)> {
    if !serve {
        if reserve.is_some() {
            bail!("reserve requires Serve enabled");
        }
        return Ok((None, None));
    }
    let listen = listen.trim();
    validate_host_port(listen).map_err(anyhow::Error::msg)?;
    if let Some(value) = reserve {
        if value == 0 || value > crate::connect::MAX_RESERVE {
            bail!(
                "reserve must be between 1 and {}",
                crate::connect::MAX_RESERVE
            );
        }
    }
    Ok((Some(listen.to_string()), reserve))
}

fn build_tuner_config(
    shared: &SharedPrefs,
    prefs: &TunePrefs,
    engine: PathBuf,
    default_theta: &[f64],
    reporter: Arc<dyn Reporter>,
    cancel: Arc<AtomicBool>,
) -> Result<TunerConfig> {
    shared
        .validate()
        .map_err(|errors| anyhow!("invalid shared preferences: {}", errors.join("; ")))?;
    prefs
        .validate()
        .map_err(|errors| anyhow!("invalid tune preferences: {}", errors.join("; ")))?;
    let center = optional_theta_spec(&prefs.center, default_theta)?;
    let anchor = optional_theta_spec(&prefs.anchor, default_theta)?;
    let match_options = build_match_options(shared.budget)?;
    let (listen, reserve) = resolve_listen(shared.serve, &shared.listen, shared.reserve)?;
    let anchor_output = if prefs.anchor_output.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(prefs.anchor_output.trim()))
    };
    Ok(TunerConfig {
        platform: shared.platform,
        variant: crate::cmaes::Variant::Full,
        population: 0,
        adaptive: prefs.adaptive,
        max_matches_per_anchor: if prefs.adaptive {
            prefs.max_matches_per_anchor
        } else {
            0
        },
        engine_binary: engine,
        threads: prefs.threads.unwrap_or(0),
        state_path: PathBuf::from(prefs.state.trim()),
        anchor_output,
        match_options,
        matches_per_anchor: prefs.matches_per_anchor,
        anchors: prefs.anchors,
        promote_cap: prefs.promote_cap.unwrap_or(0),
        position_start: prefs.position_start,
        seed: 1,
        center,
        anchor,
        generations: None,
        score_formula: prefs.score_formula.clone(),
        listen,
        reserve,
        reporter,
        cancel,
    })
}

fn build_compare_config(
    shared: &SharedPrefs,
    prefs: &ComparePrefs,
    engines: EngineBinaries,
    default_theta_first: &[f64],
    default_theta_second: &[f64],
    reporter: Arc<dyn Reporter>,
    cancel: Arc<AtomicBool>,
) -> Result<CompareConfig> {
    shared
        .validate()
        .map_err(|errors| anyhow!("invalid shared preferences: {}", errors.join("; ")))?;
    prefs
        .validate()
        .map_err(|errors| anyhow!("invalid compare preferences: {}", errors.join("; ")))?;
    let first_theta = required_theta_spec(&prefs.theta_first, default_theta_first)
        .context("cannot resolve first theta")?;
    let second_theta = required_theta_spec(&prefs.theta_second, default_theta_second)
        .context("cannot resolve second theta")?;
    let mut match_options = build_match_options(shared.budget)?;
    match_options.budget_first = prefs.budget_first;
    match_options.budget_second = prefs.budget_second;
    match_options.validate().map_err(anyhow::Error::msg)?;
    let seeds = seed_list(&prefs.seeds)?;
    let games = usize::try_from(prefs.games).context("games does not fit this platform")?;
    let (listen, reserve) = resolve_listen(shared.serve, &shared.listen, shared.reserve)?;
    Ok(CompareConfig {
        platform: shared.platform,
        engines,
        first_theta,
        second_theta,
        games,
        seeds,
        match_options,
        threads: 0,
        listen,
        reserve,
        reporter,
        cancel,
    })
}

fn build_client_config(
    prefs: &ConnectPrefs,
    engines: EngineBinaries,
    reporter: Arc<dyn Reporter>,
    cancel: Arc<AtomicBool>,
) -> Result<ClientConfig> {
    prefs
        .validate()
        .map_err(|errors| anyhow!("invalid connect preferences: {}", errors.join("; ")))?;
    let address = prefs.address.trim().to_string();
    validate_host_port(&address).map_err(anyhow::Error::msg)?;
    let workers = prefs.workers.unwrap_or_else(default_threads);
    if workers == 0 || workers > crate::connect::MAX_WORKERS {
        bail!(
            "workers must be between 1 and {}",
            crate::connect::MAX_WORKERS
        );
    }
    let reserve = prefs.reserve.unwrap_or(0);
    if reserve > crate::connect::MAX_RESERVE {
        bail!(
            "reserve must be between 1 and {}",
            crate::connect::MAX_RESERVE
        );
    }
    Ok(ClientConfig {
        address,
        workers,
        reserve,
        max_retries: prefs.retries as usize,
        engines,
        reporter,
        cancel,
    })
}

fn render_dashboard(frame: &mut Frame, area: Rect, app: &mut Dashboard) {
    if app.running.is_some() {
        if let Some(running) = app.running.as_ref() {
            render_operation(frame, area, &running.state);
        }
    } else {
        render_setup(frame, area, app);
    }
}

struct FooterLines {
    status: Vec<Line<'static>>,
    hint: Vec<Line<'static>>,
}

fn render_setup(frame: &mut Frame, area: Rect, app: &mut Dashboard) {
    let area = area.intersection(frame.area());
    if area.width == 0 || area.height == 0 {
        return;
    }
    let footer = build_footer_lines(app, area.width);
    let header_height = area.height.min(header_height(app, area.width));
    let min_form = if area.height >= 16 {
        6
    } else if area.height >= 8 {
        4
    } else {
        1
    };
    let max_footer = area.height.saturating_sub(header_height + min_form) as usize;
    let footer_lines = fit_footer(footer, max_footer);
    let footer_height = footer_lines.len() as u16;
    let form_height = area.height.saturating_sub(header_height + footer_height);
    render_header(
        frame,
        Rect::new(area.x, area.y, area.width, header_height),
        app,
    );
    if form_height > 0 {
        render_form(
            frame,
            Rect::new(area.x, area.y + header_height, area.width, form_height),
            app,
        );
    }
    if footer_height > 0 {
        let footer_rect = Rect::new(
            area.x,
            area.y + area.height - footer_height,
            area.width,
            footer_height,
        );
        frame.render_widget(Paragraph::new(footer_lines), footer_rect);
    }
}

fn fit_footer(footer: FooterLines, max: usize) -> Vec<Line<'static>> {
    if max == 0 {
        return Vec::new();
    }
    let status = footer.status;
    let mut hint = footer.hint;
    if status.len() >= max {
        let start = status.len() - max;
        return status[start..].to_vec();
    }
    let mut lines = status;
    let remaining = max - lines.len();
    hint.truncate(remaining);
    lines.extend(hint);
    lines
}

fn styled_wrapped(text: &str, style: Style, width: u16) -> Vec<Line<'static>> {
    let width = width.max(1) as usize;
    wrap_text(text, width)
        .into_iter()
        .map(|chunk| Line::from(Span::styled(chunk, style)))
        .collect()
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for logical in text.split('\n') {
        let mut current = String::new();
        let mut count = 0usize;
        for ch in logical.chars() {
            if ch.is_control() {
                continue;
            }
            if count == width {
                lines.push(std::mem::take(&mut current));
                count = 0;
            }
            current.push(ch);
            count += 1;
        }
        lines.push(current);
    }
    lines
}

fn build_footer_lines(app: &Dashboard, width: u16) -> FooterLines {
    let mut status = Vec::new();
    if let Some(warning) = &app.load_warning {
        status.extend(styled_wrapped(
            &format!("warning: {warning}"),
            theme::warning_style(),
            width,
        ));
    }
    if let Some(message) = &app.status {
        status.extend(styled_wrapped(
            &format!("{}: {}", message.kind.prefix(), message.text),
            message.kind.style(),
            width,
        ));
    }
    let hint = if app.editing.is_some() {
        let mut lines = Vec::new();
        if let Some(field) = app.fields().get(app.focus) {
            lines.extend(styled_wrapped(
                &format!("Hint — {}", field.hint),
                theme::text_style(),
                width,
            ));
        }
        lines.extend(styled_wrapped(
            "Enter commit  Esc cancel  Backspace delete  Left/Right cursor  Home/End  Ctrl+S save",
            theme::muted_style(),
            width,
        ));
        lines
    } else if app.help_visible {
        build_help_lines(width)
    } else {
        let mut lines = Vec::new();
        if let Some(field) = app.fields().get(app.focus) {
            lines.extend(styled_wrapped(
                &format!("Hint — {}", field.hint),
                theme::text_style(),
                width,
            ));
        }
        lines.extend(styled_wrapped(
            "Up/Down move  Enter edit  Left/Right cycle  Tab/1-4 page  r run  Ctrl+S save  ? help  q quit",
            theme::muted_style(),
            width,
        ));
        lines
    };
    FooterLines { status, hint }
}

fn build_help_lines(width: u16) -> Vec<Line<'static>> {
    let mut lines = styled_wrapped("Keys", theme::accent_style(), width);
    let entries = [
        ("Up/Down or j/k", "move field focus"),
        (
            "Enter",
            "edit text, toggle boolean, cycle platform or engine selector",
        ),
        ("Space", "toggle boolean, cycle platform or engine selector"),
        (
            "Left/Right",
            "cycle platform or engine selector, or move text cursor",
        ),
        ("Tab / Shift-Tab", "switch page"),
        (
            "1 / 2 / 3 / 4",
            "switch to Tune / Connect / Compare / Shared",
        ),
        ("r or F5", "validate, save and run current operation tab"),
        ("Ctrl+S", "validate and save preferences"),
        ("Enter / Esc", "commit or cancel text editing"),
        ("Backspace / Delete", "edit text"),
        ("q / Esc / Ctrl+C", "quit"),
        ("?", "close help"),
    ];
    for (key, description) in entries {
        let text = format!("  {key:<18} {description}");
        lines.extend(styled_wrapped(&text, theme::muted_style(), width));
    }
    lines
}

fn description_lines(page: Page, width: u16) -> Vec<String> {
    let mut lines = wrap_text(page_description(page), width.max(1) as usize);
    lines.truncate(3);
    lines
}

fn header_height(app: &Dashboard, width: u16) -> u16 {
    2 + description_lines(app.page, width).len() as u16
}

fn render_header(frame: &mut Frame, area: Rect, app: &Dashboard) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let mut spans = vec![Span::styled("haipa-craft", theme::title_style())];
    for (index, page) in Page::ALL.iter().enumerate() {
        spans.push(Span::raw("  ".to_string()));
        let label = format!("{} {}", index + 1, page_title(*page));
        if *page == app.page {
            spans.push(Span::styled(format!("[{label}]"), theme::accent_style()));
        } else {
            spans.push(Span::styled(format!(" {label} "), theme::muted_style()));
        }
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    if area.height >= 2 {
        let text = match app.engine_choice() {
            Some((engine_path, source)) => {
                format!("engine: {} ({})", engine_path.display(), source.tag())
            }
            None => format!(
                "engine: no executables in {}",
                engines_dir_path(&app.config.engines_dir).display()
            ),
        };
        let engine = Line::from(Span::styled(text, theme::muted_style()));
        frame.render_widget(
            Paragraph::new(engine),
            Rect::new(area.x, area.y + 1, area.width, 1),
        );
    }
    if area.height >= 3 {
        let lines: Vec<Line<'static>> = description_lines(app.page, area.width)
            .into_iter()
            .map(|line| Line::from(Span::styled(line, theme::text_style())))
            .collect();
        let height = (area.height - 2).min(lines.len() as u16);
        frame.render_widget(
            Paragraph::new(lines),
            Rect::new(area.x, area.y + 2, area.width, height),
        );
    }
}

fn label_column_width(inner_width: u16) -> usize {
    let width = inner_width as usize;
    if width >= 52 {
        LABEL_WIDTH
    } else {
        width.saturating_sub(18).clamp(4, LABEL_WIDTH)
    }
}

fn clip_text(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_string()
    } else {
        text.chars().take(width).collect()
    }
}

fn render_form(frame: &mut Frame, area: Rect, app: &mut Dashboard) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    let fields = page_fields(app.page);
    let total = fields.len();
    let rows = area.height.saturating_sub(2) as usize;
    app.form_visible_rows = rows.max(1);
    if total > 0 && app.focus >= total {
        app.focus = total - 1;
    }
    if rows > 0 {
        let max_scroll = total.saturating_sub(rows);
        if app.scroll > max_scroll {
            app.scroll = max_scroll;
        }
        if app.focus < app.scroll {
            app.scroll = app.focus;
        }
        if app.focus >= app.scroll + rows {
            app.scroll = app.focus + 1 - rows;
        }
    }
    let title = format!("{} settings", page_title(app.page));
    let mut block = Block::bordered()
        .border_style(theme::border_style())
        .title(Line::from(Span::styled(title, theme::title_style())));
    if rows > 0 && total > rows {
        let start = app.scroll + 1;
        let end = (app.scroll + rows).min(total);
        let note = format!("fields {start}-{end} of {total}");
        block = block
            .title_bottom(Line::from(Span::styled(note, theme::muted_style())).right_aligned());
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if rows == 0 || inner.width == 0 || inner.height == 0 {
        return;
    }
    let label_width = label_column_width(inner.width);
    let buf = frame.buffer_mut();
    for visible_index in 0..rows {
        let field_index = app.scroll + visible_index;
        if field_index >= total {
            break;
        }
        let field = fields[field_index];
        let row_y = inner.y + visible_index as u16;
        let focused = field_index == app.focus;
        if focused {
            let row_style = Style::new().bg(theme::PANEL);
            for x in inner.x..inner.x + inner.width {
                if let Some(cell) = buf.cell_mut((x, row_y)) {
                    cell.set_style(row_style);
                }
            }
        }
        put(
            buf,
            inner,
            inner.x,
            row_y,
            if focused { "▶" } else { " " },
            if focused {
                theme::accent_style()
            } else {
                theme::muted_style()
            },
        );
        let label_x = inner.x + 2;
        let label_style = if focused {
            theme::accent_style()
        } else {
            theme::text_style()
        };
        put(
            buf,
            inner,
            label_x,
            row_y,
            &clip_text(field.label, label_width),
            label_style,
        );
        let value_x = label_x + label_width as u16 + 2;
        if value_x >= inner.x + inner.width {
            continue;
        }
        let value_width = (inner.x + inner.width - value_x) as usize;
        let editing = focused
            && app
                .editing
                .as_ref()
                .is_some_and(|editing| editing.field == field_index);
        if editing {
            if let Some(edit) = app.editing.as_ref() {
                render_edit_value(buf, inner, value_x, row_y, edit, value_width);
            }
        } else {
            let raw = app.field_value(app.page, field.id);
            let (display, style) = display_field(field, &raw, focused);
            put(buf, inner, value_x, row_y, &display, style);
        }
    }
}

fn display_field(field: FieldDef, raw: &str, focused: bool) -> (String, Style) {
    match field.kind {
        FieldKind::Toggle => {
            if raw == "Yes" {
                (raw.to_string(), theme::success_style())
            } else {
                (raw.to_string(), theme::muted_style())
            }
        }
        FieldKind::Platform => (
            raw.to_string(),
            if focused {
                theme::accent_style()
            } else {
                theme::text_style()
            },
        ),
        FieldKind::Engine => {
            if raw.is_empty() {
                ("No engine binaries".to_string(), theme::warning_style())
            } else if focused {
                (raw.to_string(), theme::accent_style())
            } else {
                (raw.to_string(), theme::text_style())
            }
        }
        FieldKind::OptionalInteger => (raw.to_string(), theme::text_style()),
        FieldKind::Text => {
            if raw.is_empty() {
                if field.id == "seeds" {
                    ("Random".to_string(), theme::muted_style())
                } else {
                    ("None".to_string(), theme::muted_style())
                }
            } else {
                (raw.to_string(), theme::text_style())
            }
        }
        FieldKind::Integer | FieldKind::Float => (raw.to_string(), theme::text_style()),
    }
}

fn render_edit_value(buf: &mut Buffer, area: Rect, x: u16, y: u16, edit: &EditState, width: usize) {
    if width == 0 {
        return;
    }
    let chars: Vec<char> = edit.buffer.chars().collect();
    let text_width = width.saturating_sub(1);
    let start = edit.cursor.saturating_sub(text_width);
    let end = (start + text_width).min(chars.len());
    let visible: String = chars[start..end].iter().collect();
    if !visible.is_empty() {
        put(buf, area, x, y, &visible, theme::text_style());
    }
    let cursor_x = x + edit.cursor.saturating_sub(start) as u16;
    if cursor_x < area.x + area.width && y >= area.y && y < area.y + area.height {
        if let Some(cell) = buf.cell_mut((cursor_x, y)) {
            let style = Style::new()
                .bg(theme::ACCENT)
                .fg(theme::BACKGROUND)
                .add_modifier(Modifier::BOLD);
            if edit.cursor < chars.len() {
                cell.set_symbol(&chars[edit.cursor].to_string())
                    .set_style(style);
            } else {
                cell.set_symbol(" ").set_style(style);
            }
        }
    }
}

fn in_rect(area: Rect, x: u16, y: u16) -> bool {
    x >= area.x && x < area.x + area.width && y >= area.y && y < area.y + area.height
}

fn put(buf: &mut Buffer, area: Rect, x: u16, y: u16, text: &str, style: Style) {
    if !in_rect(area, x, y) {
        return;
    }
    let max_width = (area.x + area.width - x) as usize;
    buf.set_stringn(x, y, text, max_width, style);
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod config_tests;
