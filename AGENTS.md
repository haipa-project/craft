# AGENTS.md

## Project

`haipa-craft` is the standalone Rust counterpart of the tuning, comparison, distribution and TUI tooling that formerly lived in haipa's Go tree. It owns game rules and match simulation, the CMA-ES tuner, theta comparison, distributed connect host/helper/scan, and the Ratatui dashboard with a colored live-match board.

The Tetris engine and its move search/eval stay in the sibling `haipa` C++ repository. `haipa-craft` spawns the compiled `haipa_engine` binary and speaks the newline-delimited JSON `haipa-engine` v1 protocol over its stdin/stdout. `PROTOCOL.md` is authoritative for both the engine and connect wire protocols.

## Architecture

```
src/platform.rs    toj | botris | io enum shared by everything
src/theta.rs       little-endian f64 theta IO, defaults/zero/file resolution, atomic writes
src/protocol.rs    haipa-engine v1 request/response types and validation
src/engine/        stdio engine process client, handshake/version check, configure/move calls, probe
src/rules/         Rust-owned game rules and mechanics
  board.rs         10x24 colored board, placement, line clears, garbage rise
  piece.rs         piece enum, cell codes, preview shapes
  rng.rs           C++-compatible mt19937_64, mixed_seed, uniform helpers, bag shuffle
  toj.rs           toj attack/combo/b2b, packets, cancel, garbage rise, top-out
  botris.rs        botris attack, two-slot garbage queue, piece-count multiplier, messiness
  io.rs            tetr.io season 2 attack, 16-entry garbage queue with delays, tick/rise
  mod.rs           PlatformRules trait and TurnOutcome
src/live.rs        live player/match snapshots for board rendering
src/progress.rs    Reporter trait, snapshots, metrics/tables, PlainReporter/DiscardReporter
src/game/          MatchOptions/MatchJob/MatchResult, score_result, seat-connection match simulation, local batch runner
src/cmaes/         active CMA-ES optimizer with JSON state and save/restore
src/tuner/         CMA-ES anchor-pool tuner, checkpoint/resume, diagnostics, tables, live board observer
src/compare/       duel + seat self-match comparison, z statistics, verdict/bar, reporter updates
src/connect/       haipa-connect v1 host server, helper client, fingerprint, scan
src/ui/            colored board/match widgets, operation view, setup/running dashboard, operation TUI runner, typed config
src/cli.rs         clap commands (tune, compare, connect, tui), plain/TUI dispatch, theta resolution
src/main.rs        binary entry point and signal wiring
tests/             engine-gated integration tests and CLI smoke tests
```

### Boundaries and design rules

- Rules own board, pieces, bags, attacks, garbage, top-out, and turn resolution. The engine owns move generation, reachability, search, evaluation and spin tagging; it returns an authoritative placement (`cells`) and spin. `haipa-craft` applies placements from the engine. Do not duplicate search/reachability in Rust.
- Engine calls are per move and per seat. Each seat uses its own stdio engine process/connection (`configure` then `move`), so a match uses two connections; when both seats need the same engine binary, workers spawn another connection rather than sharing a process. Each connection keeps its configured seat state (TT cache, bag tracker, last-clear/predicted board) across the match like a C++ match seat, and `configure` resets it for the next match. `MatchJob` carries `engine_first`/`engine_second` slots (`primary`/`secondary`); workers hold a primary engine plus an optional secondary engine binary and open additional per-seat connections as needed. Compare's duel phase uses engine 1 for the first seat and engine 2 for the second, while its seat baseline uses engine 1 for both seats. Seats are fresh per match. Live `MatchSnapshot` frames are emitted after each player's move with a stable `match_key` and a `finished` flag; `progress::featured_board_observer` pins one match until it finishes and throttles it to a runtime-adjustable rate (default 3 turns/s) so the TUI board never jumps between concurrent matches. Its `BoardControl` shared through `Reporter::board_control` can toggle sync mode, which renders every turn at the configured update rate and waits for the UI to acknowledge each frame, or adjust the update rate in 0.1/s steps. The rate counts turns (both player snapshots of one turn share one rate slot), not individual player-move frames; board visibility, sync and rate are persisted in the `board` section of the TUI config and restored for new operations.
- The Rust simulation was validated move-for-move against the pre-port C++ `MatchSim`/match API across all three platforms and many seeds (identical attack/clear/moves/dead). Changes to rules, garbage order, RNG call order, seat configuration, or protocol fields can break that parity; add golden tests when touching them.
- Top-edge placements: on botris and io the engine can return a landing whose shape extends above row 23 (only toj tops out before placement). C++ `Board::put` masks those cells off, so `Board::place_cells` ignores cells with `y >= 24` while still rejecting cells with `x` outside the width or `y < 0`; cells in bounds are placed normally. Do not turn the top-edge case back into a hard error without fixing the engine/service boundary too. The zero-theta parity cases are pinned in `tests/engine_integration.rs`.
- `Reporter` is the only channel from long-running operations to the TUI or plain output. Operations never touch terminal state directly. Live match board frames go through `Reporter::board`.
- `MatchOptions` is the single source of truth for match and budget overrides. `seat_options` resolves explicit per-seat `SeatOptions` budgets; the protocol has no sentinel zeroes. Validation limits: moves 1..=10000, budget 1..=100000, per-seat budget 1..=100000. `budget` is the user-facing and wire name for the engine's per-move search iteration budget. Search lookahead is driven by the move queue length (6 pieces from match simulation, capped at 5 on io); beam shape, halt threshold, and transposition table sizing stay engine-internal defaults.
- Tuner and compare execute matches through `game::runner` (`run_batch` local workers) or, with `--listen`, through `connect::Server::run_batch` so local workers and remote helpers share one submission path. Do not add another match execution path.
- Connect uses JSON-lines on TCP with `probe`/`hello`/`work`/`submit`. It is version 1, incompatible with the retired Go gob/net/rpc protocol. The host owns job IDs, the queue, a local reserve pool, requeue on disconnect, at-most-once completion, and local shadowing of slow delegated jobs; the helper runs one TCP connection per worker (`hello workers=1`) with per-worker reserve buffers, plus a dedicated probe connection for its watchdog probe every 250 ms.
- Fingerprints are the 16-digit lowercase FNV-1a digest from the PROTOCOL.md mirror self-play definition, computed through the same Rust runner and engine binary as real matches. Host and helper must have compatible engine behavior and rules; with two distinct engine binaries the pair digest mixes both single-engine digests in order.
- TUI: `haipa-craft` with no subcommand (or `tui`) opens the dashboard with Tune/Connect/Compare/Shared tabs and a one-line description of each tab's purpose. Shared (the last tab) holds the options previously repeated across tabs (engines directory, engine, platform, budget, serve, listen address, host reserve, log file); Tune, Connect and Compare contain only their operation-specific settings. Compare has `Engine 1`/`Engine 2` and `Budget 1`/`Budget 2` fields; Connect has `Engine 2`; empty engine overrides follow the effective Shared Engine (including an explicit `--engine` flag) and empty budget overrides follow Shared `Budget`. Field labels and toggle/platform values are capitalized, and implicit defaults are shown as their literal effective values instead of `(default)`. The dashboard picks its stdio engine from executable files in the configured engines directory (`engines_dir`, default `engines` relative to cwd) via the `engine` selector; an explicit `--engine` flag overrides the selector for that TUI session. CLI operations (`tune`, `compare`, `connect`) keep the `--engine` / `HAIPA_ENGINE` / PATH resolution. The focused field's hint is rendered below the settings form. On a TTY, `tune`, `compare` and `connect` use the live operation view; `--plain` or non-TTY uses plain log lines. `--plain` is rejected for `tui`. The board view is the two-player match panel with hold on the left, 10x20 grid, and next queue on the right, colored per piece; it is fed only by real match snapshots.

## Commands

| Action | Command |
| --- | --- |
| Build | `cargo build --release` |
| Test | `cargo test` (engine-gated tests skip with a message when no engine is found) |
| Format | `cargo fmt --check` (or `cargo fmt`) |
| Lint | `cargo clippy --all-targets -- -D warnings` |
| TUI | `cargo run --release --` (or `tui`; picks an executable from `engines/`, or pass `--engine PATH` to override for the session) |
| Tune | `cargo run --release -- tune --engine /path/to/haipa_engine --platform toj --state cmaes_state.json --anchor-output best.bin` |
| Tune listen | add `--listen 127.0.0.1:4321 [--reserve N]`; helpers join with `haipa-craft connect 127.0.0.1:4321 --engine /path/to/haipa_engine` |
| Compare | `cargo run --release -- compare defaults defaults 128 1 --platform toj --engine /path/to/haipa_engine` |
| Helper | `cargo run --release -- connect 127.0.0.1:4321 --workers 8 --engine /path/to/haipa_engine` |
| Scan | `cargo run --release -- connect --scan --engine /path/to/haipa_engine` |

For CLI operations `--engine` is global and resolved from the flag, then `HAIPA_ENGINE`, then `haipa_engine` on `PATH`. The dashboard instead lists executable files in the engines directory (`engines_dir`, default `engines`) in its `engine` selector; `--engine` overrides that selector for the TUI session. Build the engine in the haipa checkout with `cmake --build build --target haipa_engine`; copy variants into `engines/` for TUI selection.

### Tune flags

`--platform toj|botris|io` (default toj), `--threads N` (0/omitted = cpu_count-1), `--anchors N` (8), `--matches-per-anchor N` (8), `--promote-cap N` (0 = unlimited), `--position-start X` (0.3), `--center defaults|zero|file`, `--anchor defaults|zero|file`, `--state FILE` (cmaes_state.json), `--anchor-output FILE`, `--listen ADDR`, `--reserve N` (requires `--listen`), plus `--budget N`, `--moves N`. No generation cap; stop with interruption. State is new Rust schema version 1 (not Go state v18), checkpointed atomically after every match and generation; resume works after interruption or crash. Candidate/anchor tables, null ceiling, top_z, rank rho, split-half and per-block reliability are reported as in the Go tuner; promoteCap anchor-count accounting uses actual capped pool growth.

### Compare flags

`compare FIRST SECOND [GAMES=128] [SEEDS=comma list] [BUDGET_FIRST] [BUDGET_SECOND]` with `--platform`, `--engine-first/second`, `--budget`, `--budget-first/second`, `--moves`, `--threads`, `--listen`, `--reserve`. `defaults`, `zero`, or a theta file may be used; each theta resolves against its player's engine defaults. Seeds are deterministic from each seed value (ChaCha8 seed pairs shared by duel and seat phases). The seat baseline applies the first seat's effective budget and engine to both seats, intentionally fixing the Go omission. Connect helpers joining a two-engine host accept `--engine-second PATH`. Output/log lines preserve the Go format: per-seed line, pooled line, attack per piece, verdict (raw z +-2), and the adoption bar (`>=2 seeds`, `>=128 games`, seat-adjusted z >=3 on every seed).

### UI keys

Dashboard: `1/2/3/4` or Tab/Shift+Tab switch pages while browsing (1 Tune, 2 Connect, 3 Compare, 4 Shared); arrows or j/k move focus; Enter edits/toggles/cycles; Left/Right cycle platform or engine selector or move text cursor; Esc cancels an edit; Ctrl+S saves config (also commits an active edit); `r`/F5 validates and starts the active operation tab (Shared is settings-only); `?` toggles help; `q`/Esc/Ctrl+C quit while browsing (while editing, printable keys are text). The first two fields on Shared are `Engines directory` (path, default `engines`, relative to cwd) and `Engine` (selector over executable files in that directory, sorted by filename; files starting with `.` are skipped). The header shows a description of what the selected tab does. The hint line below the form explains the focused field and is included while editing. Header shows the effective engine and its source: `(engines)` for the directory selector or `(flag)` for an explicit `--engine`; with no usable binaries and no flag the header reports `no executables in <dir>` and starting a run is blocked with that error. Config is typed and stored at `$XDG_CONFIG_HOME/haipa-craft/tui.json` (or `~/.config/haipa-craft/tui.json`) with 0600 permissions, top-level `engines_dir`/`engine` keys, a `board` section (`visible`, `sync`, `rate`) saved automatically when changed during a run, and `shared`/`tune`/`compare`/`connect` sections (`shared.budget`, compare `engine_first`/`engine_second`/`budget_first`/`budget_second`, connect `engine_second`); version 1 files are migrated into the shared section with a warning, and malformed/future files are not overwritten and warnings are shown; while such a load warning is active, saves (manual, start-of-run, and board preference updates) are refused until the file is fixed and the application restarted. During a run the operation view shows status, tables, logs and the live board (hold left, grid, next right; mini and grid cells are two columns wide so each mino is square, and no piece-name letters are printed beside the minos). Board frames arrive after each player's move, pinned to one featured match at an adjustable turn rate (default 3.0 turns/s). `b` toggles the board panel on/off (hiding suspends active sync so the worker does not wait for hidden renders; showing resumes it while keeping the saved sync preference), `s` toggles forced synchronization (every turn rendered in order at the configured rate, no frame skipped; the worker waits for the UI to draw each frame), Left/Right adjust the update rate by 0.1/s from 0.1 to 60.0, `Tab` toggles tables/logs panes (also in the finished view), Esc/q cancels and returns to setup, Ctrl+C cancels and exits, normal completion stays until Enter/Esc/q. If cancellation does not complete within two seconds, setup is shown with an error and a new run is blocked until the old worker exits. CLI operation view keys: `b` toggles the board, `s` toggles forced synchronization, Left/Right adjust the board rate, Tab toggles panes, Esc/q/Ctrl+C cancels, final view closes with Enter/Esc/q.

## Rules

- No code comments (only legal headers and rarely a genuinely non-obvious why, e.g. the compare seat-baseline divergence note). Tests are mostly self-describing; no stale comments.
- No fallback paths that silently hide failure. If engine, protocol, state or a theta is wrong, return an error with context. One implementation, one code path.
- Modularity over DRY: modules own their state and coordinate through the types above. Prefer small self-contained modules over cross-module sharing that couples unrelated modes.
- Prefer maintained crates for JSON, CLI, TUI, RNG and math; game rules and CMA-ES math stay in this repository because they define behavior and state formats.
- Do not commit generated files. `target/`, `cmaes_state.json`, theta outputs and scratch probes are not deliverables.

## Tests

`cargo test` runs the library tests plus engine-gated integration tests. Engine-gated tests find the engine via `HAIPA_ENGINE` or `../haipa/build/haipa_engine`; when absent they print a skip reason and pass (CI works standalone). Coverage highlights:

- `rules::` pins mt19937_64 vs C++ vectors, bag shuffles, attack/combo/b2b/PC tables, garbage queues/delays/rise order, TOJ packet cancellation, botris multiplier/quirks, IO season-2 surge and zero-amount garbage.
- `protocol::`, `engine::` and connect tests pin JSON field names (`budget`), envelope and version validation, handshake metadata, configure/move behavior, move-before-configure rejection, configured seat use across a match, and golden match parity results (toj/botris/io 8 moves, 20 budget, 6-piece lookahead, seeds 3/7).
- `cmaes::` and `tuner::` pin optimizer updates, exact JSON state roundtrip/next-ask, scoring, anchor promotion/caps, diagnostics, resume validation and byte-identical unfinished-generation resume (engine-gated).
- `compare::` pins summaries, seat-adjusted z, seat-baseline option resolution, determinism, seed sensitivity, identical-theta zero seat effect, multi-seed pooling, and listen-vs-local equality (engine-gated).
- `connect::` pins wire protocol, fingerprint stability/format, remote dispatch equal to local, disconnect requeue, reserve, shadow at-most-once, stop probe, helper retry/cancel, scan math; most integration tests are engine-gated.
- `ui::` pins colored board rendering (HOLD left/NEXT right, overflow, two players, narrow stacking), operation view and small-terminal layout, table/log panes, dashboard form navigation/editing/config building, page order, per-field hints, validation labels, engines-directory discovery/selector/CLI override, blocked saves for malformed/future configs, config persistence/migration/warnings, stopping-worker handling, and runner key behavior.

## Git

- `main` is the working branch. Commit only green trees, one logical change per commit, concise message. Do not commit unrelated or generated files.
- Commit after making changes; do not leave completed work uncommitted.
