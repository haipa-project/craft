# haipa-craft

Tuning, comparison, distributed execution and TUI tools for Tetris engines. Game rules and match simulation are implemented in Rust; move search and evaluation are delegated to a `haipa_engine` process over the newline-delimited JSON protocol described in [PROTOCOL.md](PROTOCOL.md).

## Concepts

- **Platforms**: `toj`, `botris`, and `io` are the three supported game-rule variants. They differ in attack, garbage, and top-out rules; `io` is a platform name, not input/output.
- **Theta**: the engine's numeric search/evaluation parameter vector. On the wire it is a JSON array of finite numbers; a theta file is a headerless sequence of little-endian `f64` values whose length must match the platform's `theta_dim` from the engine handshake. `defaults` selects the engine's default theta, and `zero` selects an all-zero theta.
- **Seat**: one of the two player positions in a match. Each seat has its own engine process and connection. A **seat self-match** plays the same theta in both seats to measure first-seat advantage; **seat-adjusted z** corrects a duel result for that measured bias.
- **Rules terms**: a **7-bag** deals each of the seven tetrominoes once per bag in random order; **b2b** (back-to-back) tracks consecutive difficult clears, and a **b2b break** is a clear that ends an active b2b chain and resets it to zero; **T-spin** classifies T-piece spins; a **perfect clear** clears the board completely.
- **Tuner diagnostics**: CMA-ES is an evolutionary optimizer. The tuner keeps an **anchor pool** of reference thetas; candidates play matches against anchors and strong candidates are promoted into the pool. It reports the null ceiling (best win rate expected by chance), top_z (z-score of the top candidate's win rate), rank rho (split-half rank correlation), and split-half/anchor/candidate reliability. The tuner score is an arithmetic formula over `winrate`, `app`, `apl`, `bpp`, and `b2b_break` (default `winrate + app`), configurable with `--score-formula` or the TUI `Score formula` field.
- **Comparison metrics**: the mean score per game is 1 for a win, 0.5 for a tie, and 0 for a loss, pooled across seeds. The **adoption bar** requires at least 2 seeds, at least 128 games, and seat-adjusted z >= 3 on every seed.

## Features

- **Rust-owned rules and match simulation** for `toj`, `botris` and `io`: boards, 7-bag piece streams, `mt19937_64`/garbage RNGs, attack tables, combo/b2b, perfect clears, garbage queues and top-out, covered by golden match tests across all three platforms.
- **Stdio engine protocol** with handshake and versioning: `haipa-craft` spawns one `haipa_engine` process per match seat, configures it, and requests moves as JSON lines (`handshake`, `configure`, `move`). See [PROTOCOL.md](PROTOCOL.md).
- **CMA-ES tuner** with an anchor pool, per-match atomic checkpoints and resume, customizable score formulas, seeded balanced seats, candidate/anchor tables (win rate, app, apl, bpp, b2b break, score), diagnostics and anchor output.
- **Theta comparison** with duel + seat self-match on shared seed pairs, seat-adjusted z, pooled multi-seed output and an adoption bar; each player can use its own engine binary and search budget.
- **Distributed connect host/helper** over JSON-lines TCP: local reserve pool, helper workers, requeue on disconnect, slow-match shadowing, engine fingerprint handshake and local-network scan.
- **Ratatui TUI** with a typed settings dashboard (Tune, Connect, Compare, Shared), per-tab descriptions, a shared settings tab for engine/platform/search/hosting/log options, concrete effective values instead of `(default)`, capitalized options, per-field hints, a live operation view, candidate/anchor tables, logs, and a colored two-player live match board (hold left, 10x20 grid with an active/pending garbage meter directly to its left, next queue right) with an adjustable turn update rate (0.1/s steps), optional forced synchronization, and persisted board visibility/sync/rate preferences.

## Build and run

`haipa-craft` does not include an engine binary. Running tuning, comparison, connect helpers or TUI match operations requires a `haipa_engine` executable implementing the `haipa-engine` v5 protocol (see [PROTOCOL.md](PROTOCOL.md)); any executable implementing that protocol can be used.

Build and run from this repository (replace `/path/to/haipa_engine` with your engine binary):

```sh
cargo build --release
mkdir -p engines && cp /path/to/haipa_engine engines/haipa_engine   # drop engine binaries here
./target/release/haipa-craft                                        # TUI dashboard
./target/release/haipa-craft tune --engine engines/haipa_engine --platform toj
./target/release/haipa-craft compare defaults defaults 128 1 --engine engines/haipa_engine --budget 200 --json report.json
./target/release/haipa-craft compare defaults defaults 128 1 --engine-first engines/a --engine-second engines/b --budget-first 200 --budget-second 100   # engines/a and engines/b are engine binaries/variants you provide
./target/release/haipa-craft connect 127.0.0.1:4321 --workers 8 --engine engines/haipa_engine
```

Without an engine binary, the build still succeeds, the TUI dashboard opens (but cannot start an operation until a binary is available), and engine-gated tests are skipped.

Compare positional arguments are:

```text
compare FIRST SECOND [GAMES] [SEEDS] [BUDGET_FIRST] [BUDGET_SECOND]
```

`FIRST` and `SECOND` are `defaults`, `zero`, or theta files. `GAMES` defaults to 128 per seed; `SEEDS` is a comma-separated list (a random seed is used if omitted). The example above runs 128 games on seed 1.

### Engine resolution

For CLI operations (`tune`, `compare`, `connect`), `--engine` resolves from the flag, then `HAIPA_ENGINE`, then `haipa_engine` on `PATH`. You can run `export HAIPA_ENGINE=engines/haipa_engine` once and omit `--engine` from CLI commands.

Compare accepts `--engine-first`/`--engine-second` and `--budget-first`/`--budget-second` (plus positional `BUDGET_FIRST`/`BUDGET_SECOND`) for per-player engines and budgets. `--json PATH` writes the completed run's report to `PATH` after normal output; the parent directory must already exist, and a failed, cancelled or incomplete run writes no report. Connect helpers accept `--engine-second` for two-engine compare hosts.

### TUI dashboard

The TUI dashboard reads executable, non-hidden files from a dedicated engines directory (Shared field `Engines directory`, default `engines` relative to the current directory) and lists them in the `Engine` selector, sorted by filename; use Left/Right, Enter or Space to cycle. Turning any file executable adds it to the list; removing it removes it. The directory and selected name are saved in the TUI config. Binaries placed in `engines/` are gitignored.

Compare has `Engine 1`/`Engine 2` and `Budget 1`/`Budget 2` fields, and Connect has `Engine 2`. Tune has `Adaptive` (default Yes), `Promote cap` (default 1), and `Score formula` (default `winrate + app`; terms `winrate`, `app`, `apl`, `bpp`, `b2b_break`) fields alongside its center, anchor, position start, state, and anchor output settings. The anchor pool is capped at the candidate count (population), and matches per anchor are computed automatically: each candidate plays each anchor once per generation, so anchor and candidate match totals stay equal as the pool fills. Unset overrides follow the effective Shared `Engine`/`Budget`; the form displays the effective value while the saved config keeps the override unset. Options shared by operations live on the Shared tab, so Tune, Connect and Compare only show their unique settings. Each tab shows a description of what it does, and fields display the concrete value that will be used rather than `(default)`.

An explicit `--engine` passed when opening the TUI overrides the Shared selector for that session (shown as `(flag)` in the header).

### Terminal output and TUI keys

On a TTY, `tune`, `compare` and `connect` open a live terminal view; pass `--plain` or redirect output for plain logs. Compare appends `metrics pooled:` (per-side pooled app, bpp and b2b_break with counts) and `non-inferiority:` (met, missed or not evaluable, with pooled score and minimum per-seed seat-adjusted z) after its existing output. Tuning runs until interrupted; its state file is written atomically after every match and generation and can be resumed by rerunning the same command. `tune --variant full|sep|simple` selects the covariance model (default `full`), `--population N` overrides the default population size (default `4 + floor(3 ln d)`), and `--generations N` stops after N generations. Adaptive re-evaluation is on by default (`--no-adaptive` disables it): after a generation whose candidate split-half reliability is below 0.5, the next generation doubles matches per anchor with no upper cap. The anchor pool is capped at the candidate count (population); generation 1 starts with the initial anchor and the pool grows to one anchor per candidate. Each candidate plays each anchor once per generation (one match per candidate-anchor pair), so anchor and candidate match totals stay equal as the pool fills. Tune defaults are promote cap 1 and score formula `winrate + app`. The score formula accepts numbers, terms `winrate` (seat score per match), `app` (raw attack per piece), `apl` (attack per line), `bpp` (b2b clears per piece), and `b2b_break` (b2b breaks per piece), with `+ - * /`, unary signs, and parentheses.

Dashboard while browsing:

- `1/2/3/4` switch pages (Tune / Connect / Compare / Shared); `Tab`/`Shift+Tab` cycle pages.
- Arrows or `j/k` move focus; `Enter` edits/toggles/cycles; `Space` toggles or cycles; `Left/Right` cycle a platform/engine selector or move the text cursor.
- While editing a text field, printable keys insert text, `Left/Right`/`Home/End` move the cursor, `Backspace`/`Delete` edit, `Enter` commits, `Esc` cancels the edit, and `Ctrl+S` commits and saves.
- `Ctrl+S` saves preferences; `r`/`F5` validates and starts the active operation tab (Shared is settings-only); `?` toggles help; `q`/`Esc`/`Ctrl+C` quit while browsing.

While an operation is running:

- `b` shows/hides the live board (hiding suspends sync so the match runs freely; showing resumes it).
- `s` toggles forced synchronization (render every turn in order, none skipped, still paced by the update rate).
- `Left`/`Right` adjust the board turn update rate by `0.1` turns/s (0.1–60.0/s, default 3.0/s; both player moves in a turn count as one update).
- `Tab` toggles tables/logs panes.
- `q`/`Esc` stop the operation and return to settings; `Ctrl+C` exits. A finished run stays open until `Enter`/`Esc`/`q`.

The active tab's description is shown under the header and the focused field's hint is shown below the form. Board visibility, sync and rate are saved to the TUI config and restored on the next operation.

## Tests

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Engine-gated tests find the engine via `HAIPA_ENGINE`. When it is absent they print a skip message and pass, so the suite runs standalone without an engine.

## Documentation

- [PROTOCOL.md](PROTOCOL.md): authoritative `haipa-engine` v5 and `haipa-connect` v1 wire contracts, versioning policy and fingerprint definition.
- [AGENTS.md](AGENTS.md): architecture, module boundaries, commands and development rules.
- [docs/io-evidence-protocol.md](docs/io-evidence-protocol.md): io compare/report evidence contract (pooled metrics, non-inferiority floor, JSON report).
- [docs/io-evidence-baseline.md](docs/io-evidence-baseline.md): recorded io baseline B0 (identity, exact command, pooled/per-seed results and how to read the output).

## License

MIT
