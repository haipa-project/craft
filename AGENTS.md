# AGENTS.md

## Project

`haipa-craft` is standalone Rust tuning, comparison, distribution and TUI tooling for Tetris engines. It owns game rules and match simulation, the CMA-ES tuner, theta comparison, distributed connect host/helper/scan, and the Ratatui dashboard with a colored live-match board.

The Tetris engine and its move search/eval are supplied separately as a compiled `haipa_engine` binary; `haipa-craft` speaks the newline-delimited JSON `haipa-engine` v5 protocol over its stdin/stdout. `PROTOCOL.md` is authoritative for both the engine and connect wire protocols.

## Architecture

```
src/platform.rs    toj | botris | io enum shared by everything
src/theta.rs       little-endian f64 theta IO, defaults/zero/file resolution, atomic writes
src/protocol.rs    haipa-engine v5 request/response types and validation
src/engine/        stdio engine process client, handshake/version check, configure/move calls, probe
src/rules/         Rust-owned game rules and mechanics
  board.rs         10x40 colored board, placement, line clears, garbage rise
  piece.rs         piece enum, cell codes, preview shapes
  rng.rs           mt19937_64, mixed_seed, uniform helpers, bag shuffle
  toj.rs           toj attack/combo/b2b, packets, cancel, garbage rise, top-out
  botris.rs        botris attack, two-slot garbage queue, piece-count multiplier, messiness
  io.rs            tetr.io season 2 attack (surge packets, perfect-clear allclear packet, garbage-clear bonus via garbage_height), banked surge counted in raw attack/APP, margin time multiplier (+0.002/piece above 720), 16-entry garbage queue with delays, tick/rise
  mod.rs           PlatformRules trait and TurnOutcome
src/live.rs        live player/match snapshots for board rendering
src/progress.rs    Reporter trait, snapshots, metrics/tables, PlainReporter/DiscardReporter
src/game/          MatchOptions/MatchJob/MatchResult, score_result, seat-connection match simulation, local batch runner
src/cmaes/         active CMA-ES optimizer with JSON state and save/restore
src/tuner/         CMA-ES anchor-pool tuner, checkpoint/resume, diagnostics, tables, live board observer
src/compare/       duel + seat self-match comparison, z statistics, verdict/bar, pooled metrics/floor, JSON report, reporter updates
src/connect/       haipa-connect v1 host server, helper client, fingerprint, scan
src/ui/            colored board/match widgets, operation view, setup/running dashboard, operation TUI runner, typed config
src/cli.rs         clap commands (tune, compare, connect, tui), plain/TUI dispatch, theta resolution
src/main.rs        binary entry point and signal wiring
tests/             engine-gated integration tests and CLI smoke tests
```

### Boundaries and design rules

- Rules own board, pieces, bags, attacks, garbage, top-out, and turn resolution. The engine owns move generation, reachability, search, evaluation and spin tagging; it returns an authoritative placement (`cells`) and spin. `haipa-craft` applies placements from the engine. Do not duplicate search/reachability in Rust.
- Engine calls are per move and per seat. Each seat uses its own stdio engine process/connection (`configure` then `move`), so a match uses two connections; when both seats need the same engine binary, workers spawn another connection rather than sharing a process. Each connection keeps its configured seat state (transposition table cache, bag tracker, last-clear/predicted board) across the match, and `configure` resets it for the next match.
- `haipa-engine` v5 requires `opener_remaining` (0..=14) in io own and opponent state, and carries `allow_stall`, fractional `burst_max` (finite number `1..=3`), `burst_credit`, and mirrored `opponent` state on `move` requests; responses are `{move, burst}`, `{stall, reason, confidence}`, or `{move: null}` for topout, with fractional `burst` in `1..=3`. Match simulation mirrors opponent state, sends `allow_stall=true`/`burst_max=1`/`burst_credit=0.0`, and rotates `allow_stall=false` between seats when both stall so matches cannot deadlock; `PROTOCOL.md` is authoritative.
- The io opener phase follows the official S2 per-packet exchange: `IoBattle` carries `opener_remaining` (default 14) and internal `garbage_sent`; `resolve_turn` applies the gate and break-on-leftover exchange and decrements after every placement; `engine_state` sends `opener_remaining` in own and opponent state. The engine protocol requires it (v5).
- `MatchJob` carries `engine_first`/`engine_second` slots (`primary`/`secondary`); workers hold a primary engine plus an optional secondary engine binary and open additional per-seat connections as needed. Compare's duel phase uses engine 1 for the first seat and engine 2 for the second, while its seat baseline uses engine 1 for both seats. Seats are fresh per match.
- Live `MatchSnapshot` frames are emitted after each player's move with a stable `match_key` and a `finished` flag. `progress::featured_board_observer` pins one match until it finishes and throttles it to a runtime-adjustable rate (default 3 turns/s) so the TUI board never jumps between concurrent matches.
- `BoardControl`, shared through `Reporter::board_control`, toggles sync mode (renders every turn at the configured update rate and waits for the UI to acknowledge each frame) and adjusts the update rate in 0.1/s steps. The rate counts turns (both player snapshots of one turn share one rate slot), not individual player-move frames. Board visibility, sync and rate are persisted in the `board` section of the TUI config and restored for new operations.
- The Rust simulation is validated move-for-move by golden tests across all three platforms and many seeds (identical attack/raw_attack/clear/moves/dead/b2b/b2b_break). Changes to rules, garbage order, RNG call order, seat configuration, or protocol fields can break that parity; add golden tests when touching them.
- Top-edge placements: on botris and io the engine can return a landing whose shape extends above row 23 (only toj tops out before placement). `Board::place_cells` accepts the 10x40 client board, places cells with `y < 40`, and ignores cells with `y >= 40` while still rejecting cells with `x` outside the width or `y < 0`. Golden cases are pinned in `tests/engine_integration.rs`.
- `Reporter` is the only channel from long-running operations to the TUI or plain output. Operations never touch terminal state directly: engine stderr is captured and forwarded through the reporter log sink (with a tail included in engine errors) and match warnings are logged via the same sink. Live match board frames go through `Reporter::board`.
- `MatchOptions` is the single source of truth for match and budget overrides. `seat_options` resolves explicit per-seat `SeatOptions` budgets; the protocol has no sentinel zeroes. Validation limits: moves 1..=10000, budget 1..=100000, per-seat budget 1..=100000. `budget` is the user-facing and wire name for the engine's per-move search iteration budget.
- Search lookahead is driven by the move queue length (match simulation sends 6 queue pieces, 5 on io); beam shape, halt threshold, and transposition table sizing stay engine-internal defaults.
- Tuner and compare execute matches through `game::runner` (`run_batch` local workers) or, with `--listen`, through `connect::Server::run_batch` so local workers and remote helpers share one submission path. Do not add another match execution path.
- Connect uses JSON-lines on TCP with `probe`/`hello`/`work`/`submit`, version 1. The host owns job IDs, the queue, a local reserve pool, requeue on disconnect, at-most-once completion, and local shadowing of slow delegated jobs. The helper runs one TCP connection per worker (`hello workers=1`) with per-worker reserve buffers, plus a dedicated probe connection for its watchdog probe every 250 ms.
- Fingerprints are the 16-digit lowercase hex FNV-1a digest from the definition in `PROTOCOL.md`, computed through the same Rust runner and engine binary as real matches. Host and helper must have compatible engine behavior and rules; with two distinct engine binaries the pair digest mixes both single-engine digests in order.
- TUI layout: `haipa-craft` with no subcommand (or `tui`) opens the dashboard with Tune/Connect/Compare/Shared tabs and a one-line description of each tab's purpose. Shared (the last tab) holds the options shared across tabs (engines directory, engine, platform, budget, serve, listen address, host reserve, log file); Tune, Connect and Compare contain only their operation-specific settings.
- TUI overrides: Compare has `Engine 1`/`Engine 2` and `Budget 1`/`Budget 2` fields; Connect has `Engine 2`. Unset overrides follow the effective Shared Engine (including an explicit `--engine` flag) and unset budgets follow Shared `Budget`; the form displays the effective value while the saved config keeps the override unset. Field labels and toggle/platform values are capitalized, and fields display concrete effective values instead of `(default)`.
- TUI engine selection: the dashboard picks its stdio engine from executable files in the configured engines directory (`engines_dir`, default `engines` relative to cwd) via the `engine` selector; an explicit `--engine` flag overrides the selector for that TUI session. CLI operations (`tune`, `compare`, `connect`) keep the `--engine` / `HAIPA_ENGINE` / PATH resolution.
- TUI hints and operation view: the focused field's hint is rendered below the settings form. On a TTY, `tune`, `compare` and `connect` use the live operation view; `--plain` or non-TTY uses plain log lines. `--plain` is rejected for `tui`.
- Board view: the two-player match panel with hold on the left, 10x20 grid, and next queue on the right, colored per piece; a garbage meter directly left of the grid shows active (bright red, rises on the current move if no clear) and pending (dark red) garbage, filled from the bottom; it is fed only by real match snapshots.
- TUI config: typed and stored at `$XDG_CONFIG_HOME/haipa-craft/tui.json` (or `~/.config/haipa-craft/tui.json`) with 0600 permissions, top-level `engines_dir`/`engine` keys, a `board` section (`visible`, `sync`, `rate`) saved automatically when changed during a run, and `shared`/`tune`/`compare`/`connect` sections (`shared.budget`, tune `adaptive`/`promote_cap`/`score_formula`, compare `engine_first`/`engine_second`/`budget_first`/`budget_second`, connect `engine_second`).
- Config migration and warnings: version 1 files (which stored shared options in each tab) are migrated into the shared section with a warning; version 2 files migrate with adaptive re-evaluation off, and versions 2 and 3 drop the removed `anchors`, `matches_per_anchor`, and `max_matches_per_anchor` tune fields, all with a warning. Unknown fields produce non-blocking warnings. Malformed, invalid-version, or future-version files are not overwritten: defaults are loaded with a warning, and saves (manual, start-of-run, and board preference updates) are refused until the file is fixed or removed and the application restarted.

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

For CLI operations `--engine` is global and resolved from the flag, then `HAIPA_ENGINE`, then `haipa_engine` on `PATH`. The dashboard instead lists executable files in the engines directory (`engines_dir`, default `engines`) in its `engine` selector; `--engine` overrides that selector for the TUI session. Supply any `haipa_engine` binary implementing `PROTOCOL.md`; copy variants into `engines/` for TUI selection.

### Tune flags

`--platform toj|botris|io` (default toj), `--threads N` (0/omitted = cpu_count-1), `--adaptive`/`--no-adaptive` (default adaptive: double matches per anchor after a generation when candidate split-half reliability is below 0.5, with no upper cap), `--promote-cap N` (1; 0 = unlimited), `--variant full|sep|simple`, `--population N` (0 = default), `--generations N`, `--position-start X` (0.3), `--center defaults|zero|file`, `--anchor defaults|zero|file`, `--state FILE` (cmaes_state.json), `--anchor-output FILE`, `--score-formula FORMULA` (default `winrate + app`), `--listen ADDR`, `--reserve N` (requires `--listen`), plus `--budget N`, `--moves N`.

There is no generation cap; stop with interruption. State is Rust schema version 1, checkpointed atomically after every match and generation, so resume works after interruption or crash. Candidate/anchor tables, null ceiling, top_z, rank rho, split-half and per-block reliability are reported; the anchor pool is capped at the candidate count (population), and each candidate plays each anchor once per generation (one match per pair) so anchor and candidate match totals stay equal as the pool fills; `--promote-cap` anchor-count accounting uses actual capped pool growth. The tuner score is an arithmetic formula over `winrate` (seat score per match), `app` (raw attack per piece), `apl` (attack per line), `bpp` (b2b clears per piece), and `b2b_break` (b2b breaks per piece), using numbers, `+ - * /`, unary signs, and parentheses; the TUI `Score formula` field and `--score-formula` flag configure it, and resumed state is rejected if its formula differs from the configured one.

### Compare flags

`compare FIRST SECOND [GAMES=128] [SEEDS=comma list] [BUDGET_FIRST] [BUDGET_SECOND]` with `--platform`, `--engine-first/second`, `--budget`, `--budget-first/second`, `--moves`, `--threads`, `--listen`, `--reserve`, `--json PATH`.

`defaults`, `zero`, or a theta file may be used; each theta resolves against its player's engine defaults. `GAMES` is per seed; seeds are deterministic from each seed value (ChaCha8 seed pairs shared by duel and seat phases). The seat baseline applies the first seat's effective budget and engine to both seats. `--json PATH` writes the completed run's report after normal output; the parent directory must already exist, and failed, cancelled or incomplete runs write none. Connect helpers joining a two-engine host accept `--engine-second PATH`.

Output/log lines use the format: per-seed line, pooled line, attack per piece, verdict (raw z +-2), the adoption bar (`>=2 seeds`, `>=128 games`, seat-adjusted z >=3 on every seed), then `metrics pooled:` (per-side app/bpp/b2b_break and counts) and `non-inferiority:` (met, missed or not evaluable, with pooled score and minimum per-seed seat-adjusted z).

### UI keys

Dashboard while browsing:

- `1/2/3/4` or Tab/Shift+Tab switch pages (1 Tune, 2 Connect, 3 Compare, 4 Shared); arrows or j/k move focus.
- Enter edits/toggles/cycles; Space toggles/cycles; Left/Right cycle platform or engine selector or move the text cursor.
- While editing, printable keys are text, Backspace/Delete edit, Home/End and Left/Right move the cursor, Enter commits, Esc cancels the edit, and Ctrl+S commits and saves.
- `r`/F5 validates and starts the active operation tab (Shared is settings-only); `?` toggles help; `Ctrl+S` saves config; `q`/Esc/Ctrl+C quit while browsing.

Dashboard setup details:

- The first two fields on Shared are `Engines directory` (path, default `engines`, relative to cwd) and `Engine` (selector over executable files in that directory, sorted by filename; files starting with `.` are skipped).
- The header shows a description of the selected tab. The hint line below the form explains the focused field and is included while editing.
- The header shows the effective engine and its source: `(engines)` for the directory selector or `(flag)` for an explicit `--engine`; with no usable binaries and no flag the header reports `no executables in <dir>` and starting a run is blocked with that error.

Dashboard while running:

- The operation view shows status, tables, logs and the live board (hold left, grid with garbage meter on its left edge, next right; mini and grid cells are two columns wide so each mino is square, and no piece-name letters are printed beside the minos). Board frames arrive after each player's move, pinned to one featured match at an adjustable turn rate (default 3.0 turns/s).
- `b` toggles the board panel on/off (hiding suspends active sync so the worker does not wait for hidden renders; showing resumes it while keeping the saved sync preference).
- `s` toggles forced synchronization (every turn rendered in order at the configured rate, no frame skipped; the worker waits for the UI to draw each frame).
- Left/Right adjust the update rate by 0.1/s from 0.1 to 60.0.
- Tab toggles tables/logs panes (also in the finished view).
- Esc/q cancels and returns to setup; Ctrl+C cancels and exits; normal completion stays until Enter/Esc/q.
- If cancellation does not complete within two seconds, setup is shown with an error and a new run is blocked until the old worker exits.

CLI operation view keys: `b` toggles the board, `s` toggles forced synchronization, Left/Right adjust the board rate, Tab toggles panes, Esc/q/Ctrl+C cancels, and the final view closes with Enter/Esc/q/Ctrl+C.

## Rules

- No code comments (only legal headers and rarely a genuinely non-obvious why). Tests are mostly self-describing; no stale comments.
- No fallback paths that silently hide failure. If engine, protocol, state or a theta is wrong, return an error with context. One implementation, one code path.
- Modularity over DRY: modules own their state and coordinate through the types above. Prefer small self-contained modules over cross-module sharing that couples unrelated modes.
- Prefer maintained crates for JSON, CLI, TUI, RNG and math; game rules and CMA-ES math stay in this repository because they define behavior and state formats.
- Do not commit generated files. `target/`, `cmaes_state.json`, theta outputs and scratch probes are not deliverables.

## Tests

`cargo test` runs the library tests plus engine-gated integration tests. Engine-gated tests find the engine via `HAIPA_ENGINE`; when absent they print a skip reason and pass (CI works standalone). Coverage highlights:

- `rules::` pins mt19937_64 vs reference vectors, bag shuffles, attack/combo/b2b/perfect-clear tables, b2b clear/break event tracking, garbage queues/delays/rise order, TOJ packet cancellation, botris multiplier/quirks, IO season-2 surge and zero-amount garbage.
- `protocol::`, `engine::` and connect tests pin JSON field names (`budget`), envelope and version validation, handshake metadata, configure/move behavior, move-before-configure rejection, configured seat use across a match, and golden match parity results (toj/botris/io 8 moves, 20 budget, 6-piece lookahead, seeds 3/7).
- `cmaes::` and `tuner::` pin optimizer updates, exact JSON state roundtrip/next-ask, scoring and custom formula evaluation/table ordering, b2b/apl/bpp metric aggregation, anchor promotion/caps, diagnostics, resume validation (including formula mismatch) and byte-identical unfinished-generation resume (engine-gated).
- `compare::` pins summaries, seat-adjusted z, seat-baseline option resolution, determinism, seed sensitivity, identical-theta zero seat effect, multi-seed pooling, pooled count/ratio sums, the non-inferiority floor and adoption-bar guards, reporter line ordering, JSON schema/theta identity/undefined z, and listen-vs-local equality (engine-gated).
- `connect::` pins wire protocol (including b2b result fields), fingerprint stability and format (mixing b2b and b2b_break), remote dispatch equal to local, disconnect requeue, reserve, shadow at-most-once, stop probe, helper retry/cancel, scan math; most integration tests are engine-gated.
- `ui::` pins colored board rendering (HOLD left/NEXT right, overflow, two players, narrow stacking), operation view and small-terminal layout, table/log panes, dashboard form navigation/editing/config building, score-formula editing and validation labels, page order, per-field hints, engines-directory discovery/selector/CLI override, blocked saves for malformed/future configs, config persistence/migration/warnings, stopping-worker handling, and runner key behavior.

## Git

- `main` is the working branch. Commit only green trees, one logical change per commit, concise message. Do not commit unrelated or generated files.
- Commit after making changes; do not leave completed work uncommitted.
