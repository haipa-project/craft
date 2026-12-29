use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Args, Parser, Subcommand};

use crate::cmaes::Variant;
use crate::compare::CompareConfig;
use crate::connect::{self, ClientConfig};
use crate::engine::{engine_binary, probe_engine};
use crate::game::runner::default_threads;
use crate::game::{EngineBinaries, MatchOptions};
use crate::platform::Platform;
use crate::progress::{PlainReporter, Reporter};
use crate::theta::{resolve_theta, validate_theta};
use crate::tuner::{self, TunerConfig};

#[derive(Parser, Debug)]
#[command(
    name = "haipa-craft",
    version,
    about = "Tuner, comparison, distribution and TUI for haipa Tetris engines"
)]
struct Cli {
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help = "Path to the haipa_engine stdio service; for the TUI, overrides the engines directory selector"
    )]
    engine: Option<PathBuf>,
    #[arg(long, global = true, help = "Disable the interactive terminal view")]
    plain: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    Tune(TuneArgs),
    Compare(CompareArgs),
    Connect(ConnectArgs),
    Tui,
}

#[derive(Args, Debug)]
struct SearchFlags {
    #[arg(long, help = "Base search iteration budget")]
    budget: Option<u64>,
    #[arg(long, help = "Maximum turns per match")]
    moves: Option<u64>,
}

#[derive(Args, Debug)]
struct TuneArgs {
    #[arg(long, default_value = "toj")]
    platform: Platform,
    #[arg(
        long,
        default_value = "full",
        help = "CMA-ES covariance variant: full, sep, or simple"
    )]
    variant: Variant,
    #[arg(long, help = "Stop after this many generations")]
    generations: Option<usize>,
    #[arg(
        long,
        default_value_t = 0,
        help = "CMA-ES population size; 0 or omitted uses the default"
    )]
    population: usize,
    #[arg(
        long,
        conflicts_with = "no_adaptive",
        help = "Increase re-evaluation rounds when candidate split-half reliability drops below 0.5 (default)"
    )]
    adaptive: bool,
    #[arg(
        long,
        conflicts_with = "adaptive",
        help = "Disable adaptive re-evaluation"
    )]
    no_adaptive: bool,
    #[arg(
        long,
        value_name = "N",
        help = "Maximum matches per anchor with adaptive re-evaluation (default 4)"
    )]
    max_matches_per_anchor: Option<usize>,
    #[arg(long, help = "Worker threads; 0 or omitted uses cpu_count - 1")]
    threads: Option<usize>,
    #[arg(long, default_value_t = tuner::DEFAULT_ANCHORS)]
    anchors: usize,
    #[arg(long, default_value_t = tuner::DEFAULT_MATCHES_PER_ANCHOR)]
    matches_per_anchor: usize,
    #[arg(long, default_value_t = tuner::DEFAULT_PROMOTE_CAP)]
    promote_cap: usize,
    #[arg(long, default_value_t = 0.3)]
    position_start: f64,
    #[arg(long, default_value = "defaults")]
    anchor: String,
    #[arg(long, default_value = "defaults")]
    center: String,
    #[arg(long, default_value = "cmaes_state.json")]
    state: PathBuf,
    #[arg(long)]
    anchor_output: Option<PathBuf>,
    #[arg(
        long,
        value_name = "FORMULA",
        default_value_t = tuner::DEFAULT_SCORE_FORMULA.to_string(),
        help = "Score formula over winrate, app, apl, bpp, b2b_break with + - * / and parentheses"
    )]
    score_formula: String,
    #[arg(
        long,
        value_name = "ADDR",
        help = "Listen for connect helpers on this address"
    )]
    listen: Option<String>,
    #[arg(
        long,
        requires = "listen",
        value_name = "N",
        help = "Local matches held for local workers (default: threads)"
    )]
    reserve: Option<usize>,
    #[command(flatten)]
    search: SearchFlags,
}

#[derive(Args, Debug)]
struct CompareArgs {
    #[arg(value_name = "THETA")]
    first: String,
    #[arg(value_name = "THETA")]
    second: String,
    #[arg(value_name = "GAMES", default_value_t = 128)]
    games: usize,
    #[arg(value_name = "SEEDS")]
    seeds: Option<String>,
    #[arg(value_name = "BUDGET_FIRST")]
    budget_first_pos: Option<u64>,
    #[arg(value_name = "BUDGET_SECOND")]
    budget_second_pos: Option<u64>,
    #[arg(long, default_value = "toj")]
    platform: Platform,
    #[arg(
        long,
        value_name = "PATH",
        help = "Engine binary for the first player (default: --engine)"
    )]
    engine_first: Option<PathBuf>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Engine binary for the second player (default: --engine)"
    )]
    engine_second: Option<PathBuf>,
    #[arg(
        long,
        value_name = "N",
        help = "Search budget per move for the first player (default: --budget)"
    )]
    budget_first: Option<u64>,
    #[arg(
        long,
        value_name = "N",
        help = "Search budget per move for the second player (default: --budget)"
    )]
    budget_second: Option<u64>,
    #[arg(long, help = "Base search iteration budget")]
    budget: Option<u64>,
    #[arg(long, help = "Turns per match")]
    moves: Option<u64>,
    #[arg(long, help = "Worker threads; omitted uses cpu_count - 1")]
    threads: Option<usize>,
    #[arg(
        long,
        value_name = "ADDR",
        help = "Listen for connect helpers on this address"
    )]
    listen: Option<String>,
    #[arg(long, requires = "listen", value_name = "N")]
    reserve: Option<usize>,
}

#[derive(Args, Debug)]
struct ConnectArgs {
    #[arg(long, help = "Scan the local network for compatible hosts")]
    scan: bool,
    #[arg(value_name = "ADDRESS")]
    address: Option<String>,
    #[arg(long, help = "Concurrent matches; omitted uses cpu_count - 1")]
    workers: Option<usize>,
    #[arg(
        long,
        value_name = "PATH",
        help = "Second engine binary for two-engine compare hosts (default: --engine)"
    )]
    engine_second: Option<PathBuf>,
    #[arg(long, value_name = "N")]
    reserve: Option<usize>,
    #[arg(
        long,
        default_value_t = 0,
        help = "Consecutive failed connection attempts before giving up; 0 retries forever"
    )]
    retries: usize,
}

pub fn run(shutdown: Arc<AtomicBool>) -> Result<i32> {
    let cli = Cli::parse();
    let cli_engine = cli.engine.clone();
    let engine = engine_binary(cli_engine.clone());
    match cli.command.unwrap_or(Command::Tui) {
        Command::Tui => {
            if cli.plain {
                bail!("--plain is not supported for the tui command");
            }
            crate::ui::dashboard::run(cli_engine, shutdown)?;
            Ok(0)
        }
        Command::Tune(args) => run_tune(args, engine, cli.plain, shutdown),
        Command::Compare(args) => run_compare(args, engine, cli.plain, shutdown),
        Command::Connect(args) => run_connect(args, engine, cli.plain, shutdown),
    }
}

fn use_tui(plain: bool) -> bool {
    !plain && std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn execute_operation<F>(
    title: &'static str,
    plain: bool,
    shutdown: Arc<AtomicBool>,
    operation: F,
) -> Result<i32>
where
    F: FnOnce(Arc<dyn Reporter>, Arc<AtomicBool>) -> Result<()> + Send + 'static,
{
    if use_tui(plain) {
        match crate::ui::run_operation_tui(title, Arc::clone(&shutdown), operation) {
            Ok(()) => Ok(0),
            Err(error) if error.to_string().contains("interrupted") => Ok(130),
            Err(error) => Err(error),
        }
    } else {
        let reporter: Arc<dyn Reporter> = Arc::new(PlainReporter);
        let result = operation(reporter, Arc::clone(&shutdown));
        match result {
            Ok(()) if shutdown.load(Ordering::SeqCst) => Ok(130),
            Ok(()) => Ok(0),
            Err(_error) if shutdown.load(Ordering::SeqCst) => {
                eprintln!("haipa-craft: interrupted");
                Ok(130)
            }
            Err(error) => Err(error),
        }
    }
}

fn resolve_search_flags(flags: &SearchFlags) -> Result<MatchOptions> {
    let mut options = MatchOptions::default();
    if let Some(value) = flags.moves {
        options.moves = value;
    }
    if let Some(value) = flags.budget {
        options.budget = value;
    }
    options.validate().map_err(|reason| anyhow!(reason))?;
    Ok(options)
}

fn optional_theta(spec: &str, defaults: &[f64]) -> Result<Option<Vec<f64>>> {
    if spec == "defaults" {
        return Ok(None);
    }
    let values = resolve_theta(spec, defaults)?;
    validate_theta(&values, defaults.len())?;
    Ok(Some(values))
}

fn validate_named_theta(spec: &str, values: &[f64], dim: usize) -> Result<()> {
    validate_theta(values, dim).with_context(|| format!("invalid theta {spec}"))
}

fn validate_reserve(reserve: Option<usize>) -> Result<()> {
    if let Some(value) = reserve {
        if value == 0 || value > connect::MAX_RESERVE {
            bail!("reserve must be between 1 and {}", connect::MAX_RESERVE);
        }
    }
    Ok(())
}

fn run_tune(
    args: TuneArgs,
    engine: PathBuf,
    plain: bool,
    shutdown: Arc<AtomicBool>,
) -> Result<i32> {
    let options = resolve_search_flags(&args.search)?;
    validate_reserve(args.reserve)?;
    if args.anchors == 0 {
        bail!("anchors must be at least 1");
    }
    if args.matches_per_anchor == 0 {
        bail!("matches-per-anchor must be at least 1");
    }
    if args.generations == Some(0) {
        bail!("generations must be at least 1");
    }
    if args.population == 1 {
        bail!("population must be at least 2");
    }
    let adaptive = args.adaptive || !args.no_adaptive;
    let requested_max = args.max_matches_per_anchor.filter(|value| *value != 0);
    let max_matches_per_anchor = if adaptive {
        requested_max.unwrap_or(tuner::DEFAULT_MAX_MATCHES_PER_ANCHOR)
    } else {
        if requested_max.is_some() {
            bail!("max-matches-per-anchor requires adaptive re-evaluation");
        }
        0
    };
    if adaptive && args.matches_per_anchor == 1 {
        bail!("adaptive re-evaluation requires matches-per-anchor at least 2");
    }
    if adaptive && max_matches_per_anchor < args.matches_per_anchor {
        bail!("max-matches-per-anchor must be at least matches-per-anchor");
    }
    if !args.position_start.is_finite() || args.position_start <= 0.0 {
        bail!("position-start must be a finite number greater than 0");
    }
    tuner::validate_score_formula(&args.score_formula).map_err(anyhow::Error::msg)?;
    let handshake = probe_engine(&engine)?;
    let info = handshake
        .platform(args.platform)
        .map_err(anyhow::Error::msg)?;
    let center =
        optional_theta(&args.center, &info.default_theta).context("invalid center theta")?;
    let anchor =
        optional_theta(&args.anchor, &info.default_theta).context("invalid anchor theta")?;
    let threads = args.threads.unwrap_or(0);
    let config = TunerConfig {
        platform: args.platform,
        variant: args.variant,
        population: args.population,
        adaptive,
        max_matches_per_anchor,
        engine_binary: engine,
        threads,
        state_path: args.state,
        anchor_output: args.anchor_output,
        match_options: options,
        matches_per_anchor: args.matches_per_anchor,
        anchors: args.anchors,
        promote_cap: args.promote_cap,
        position_start: args.position_start,
        seed: 1,
        center,
        anchor,
        score_formula: args.score_formula,
        generations: args.generations,
        listen: args.listen,
        reserve: args.reserve,
        reporter: Arc::new(PlainReporter),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    let title = "haipa-craft tune";
    execute_operation(title, plain, shutdown, move |reporter, cancel| {
        let mut config = config;
        config.reporter = reporter;
        config.cancel = cancel;
        let outcome = tuner::run(config)?;
        if outcome.stopped_by_cancel {
            return Err(anyhow!("operation interrupted"));
        }
        Ok(())
    })
}

fn parse_seeds(value: &str) -> Result<Vec<u64>> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    trimmed
        .split(',')
        .map(|part| {
            part.trim()
                .parse::<u64>()
                .with_context(|| format!("invalid seed {part:?}"))
        })
        .collect()
}

fn run_compare(
    args: CompareArgs,
    engine: PathBuf,
    plain: bool,
    shutdown: Arc<AtomicBool>,
) -> Result<i32> {
    validate_reserve(args.reserve)?;
    if args.games == 0 {
        bail!("games must be positive");
    }
    if args.budget_first.is_some() && args.budget_first_pos.is_some() {
        bail!("first player budget was given both positionally and with --budget-first");
    }
    if args.budget_second.is_some() && args.budget_second_pos.is_some() {
        bail!("second player budget was given both positionally and with --budget-second");
    }
    let mut options = MatchOptions::default();
    if let Some(value) = args.moves {
        options.moves = value;
    }
    if let Some(value) = args.budget {
        options.budget = value;
    }
    options.budget_first = args.budget_first.or(args.budget_first_pos);
    options.budget_second = args.budget_second.or(args.budget_second_pos);
    options.validate().map_err(|reason| anyhow!(reason))?;
    let seeds = match args.seeds.as_deref() {
        Some(value) => {
            let seeds = parse_seeds(value)?;
            if seeds.is_empty() {
                bail!("seeds must not be empty");
            }
            Some(seeds)
        }
        None => None,
    };
    let engine_first = args.engine_first.unwrap_or_else(|| engine.clone());
    let engine_second = args.engine_second.unwrap_or(engine);
    let engines = EngineBinaries::pair(engine_first, engine_second);
    let handshake = probe_engine(&engines.first)?;
    let first_info = handshake
        .platform(args.platform)
        .map_err(anyhow::Error::msg)?;
    let second_handshake = match &engines.second {
        Some(binary) => Some(probe_engine(binary)?),
        None => None,
    };
    let second_info = match &second_handshake {
        Some(handshake) => handshake
            .platform(args.platform)
            .map_err(anyhow::Error::msg)?,
        None => first_info,
    };
    let first_theta = resolve_theta(&args.first, &first_info.default_theta)
        .with_context(|| format!("cannot resolve first theta {}", args.first))?;
    let second_theta = resolve_theta(&args.second, &second_info.default_theta)
        .with_context(|| format!("cannot resolve second theta {}", args.second))?;
    validate_named_theta(&args.first, &first_theta, first_info.theta_dim)?;
    validate_named_theta(&args.second, &second_theta, second_info.theta_dim)?;
    let threads = args.threads.unwrap_or(0);
    let config = CompareConfig {
        platform: args.platform,
        engines,
        first_theta,
        second_theta,
        games: args.games,
        seeds,
        match_options: options,
        threads,
        listen: args.listen,
        reserve: args.reserve,
        reporter: Arc::new(PlainReporter),
        cancel: Arc::new(AtomicBool::new(false)),
    };
    execute_operation(
        "haipa-craft compare",
        plain,
        shutdown,
        move |reporter, cancel| {
            let mut config = config;
            config.reporter = reporter;
            config.cancel = cancel;
            crate::compare::run(config)?;
            Ok(())
        },
    )
}

fn run_connect(
    args: ConnectArgs,
    engine: PathBuf,
    plain: bool,
    shutdown: Arc<AtomicBool>,
) -> Result<i32> {
    if args.scan && args.address.is_some() {
        bail!("--scan does not take an address");
    }
    if !args.scan && args.address.is_none() {
        bail!("connect needs an address or --scan");
    }
    let workers = args.workers.unwrap_or_else(default_threads);
    if workers == 0 || workers > connect::MAX_WORKERS {
        bail!("workers must be between 1 and {}", connect::MAX_WORKERS);
    }
    if let Some(reserve) = args.reserve {
        if reserve == 0 || reserve > connect::MAX_RESERVE {
            bail!("reserve must be between 1 and {}", connect::MAX_RESERVE);
        }
    }
    let address_arg = args.address;
    let scan = args.scan;
    let reserve = args.reserve.unwrap_or(0);
    let retries = args.retries;
    let engine_second = args.engine_second.unwrap_or_else(|| engine.clone());
    let engines = EngineBinaries::pair(engine, engine_second);
    execute_operation(
        "haipa-craft connect",
        plain,
        shutdown,
        move |reporter, cancel| {
            let address = if scan {
                reporter.log("scanning the local network for compatible hosts...");
                let hosts = connect::scan_engines(&engines, Arc::clone(&cancel))?;
                match hosts.len() {
                    0 => return Err(anyhow!("no compatible hosts found on the local network")),
                    1 => {
                        let host = &hosts[0];
                        reporter.log(&format!("found host {} ({})", host.address, host.platform));
                        host.address.clone()
                    }
                    _ => {
                        for host in &hosts {
                            reporter
                                .log(&format!("found host {} ({})", host.address, host.platform));
                        }
                        return Err(anyhow!("found multiple hosts; pass one as the address"));
                    }
                }
            } else {
                address_arg.context("connect needs an address")?
            };
            connect::run_client(ClientConfig {
                address,
                workers,
                reserve,
                max_retries: retries,
                engines: engines.clone(),
                reporter,
                cancel,
            })
        },
    )
}
