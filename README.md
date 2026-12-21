# haipa-craft

Standalone tuning, comparison, distribution and TUI tools for haipa Tetris engines. Game rules and match simulation live in this Rust crate; the move search and evaluation stay in the sibling [haipa](../haipa) C++ engine, exposed through the compiled `haipa_engine` stdio JSON service.

The project replaces haipa's former Go tuner, compare, connect and dashboard tooling. `haipa join` and the live botris client remain in haipa; `haipa tune|compare|connect|tui` forward to this binary when `haipa-craft` is on `PATH` or `HAIPA_CRAFT` is set.

## Features

- **Rust-owned rules and match simulation** for `toj`, `botris` and `io`: boards, 7-bag piece streams, C++-compatible `mt19937_64`/garbage RNGs, attack tables, combo/b2b, perfect clears, garbage queues and top-out, validated move-for-move against the pre-port C++ `MatchSim`.
- **Stdio engine protocol** with handshake and versioning: `haipa-craft` spawns one `haipa_engine` process per match seat, configures it, and requests moves as JSON lines (`handshake`, `configure`, `move`). See [PROTOCOL.md](PROTOCOL.md).
- **CMA-ES tuner** with an anchor pool, per-match atomic checkpoints and resume, seeded balanced seats, candidate/anchor tables, null ceiling, rank reliability metrics and anchor output.
- **Theta comparison** with duel + seat self-match on shared seed pairs, seat-adjusted z, pooled multi-seed output and an adoption bar; each player can use its own engine binary and search budget.
- **Distributed connect host/helper** over JSON-lines TCP: local reserve pool, helper workers, requeue on disconnect, slow-match shadowing, engine fingerprint handshake and local-network scan.
- **Ratatui TUI** with a typed settings dashboard (Tune, Connect, Compare, Shared), per-tab purpose descriptions, a shared settings tab for engine/platform/search/hosting/log options, literal effective defaults, capitalized options, per-field hints, live operation view, candidate/anchor tables, logs, and a colored two-player live match board with hold on the left, the 10x20 grid in the center, the next queue on the right, adjustable turn update rate (0.1/s steps), an optional force-sync toggle that renders every turn without skipping, and persisted board visibility/sync/rate preferences.

## Build and run

Build the engine service in the haipa checkout first:

```sh
cmake -B build -G Ninja -DCMAKE_CXX_COMPILER=clang++
cmake --build build --target haipa_engine
```

Then build and run haipa-craft from this repository:

```sh
cargo build --release
mkdir -p engines && cp ../haipa/build/haipa_engine engines/haipa_engine   # drop engine binaries here
./target/release/haipa-craft                                             # TUI dashboard
./target/release/haipa-craft tune --engine ../haipa/build/haipa_engine --platform toj
./target/release/haipa-craft compare defaults defaults 128 1 --engine ../haipa/build/haipa_engine --budget 200
./target/release/haipa-craft compare defaults defaults 128 1 --engine-first engines/a --engine-second engines/b --budget-first 200 --budget-second 100   # engines/a and engines/b are engine binaries/variants you provide
./target/release/haipa-craft connect 127.0.0.1:4321 --workers 8 --engine ../haipa/build/haipa_engine
```

For your own shell you can instead run `export HAIPA_ENGINE=/path/to/haipa_engine` once and omit `--engine` from CLI commands.

For CLI operations (`tune`, `compare`, `connect`), `--engine` resolves from the flag, then `HAIPA_ENGINE`, then `haipa_engine` on `PATH`. Compare accepts `--engine-first`/`--engine-second` and `--budget-first`/`--budget-second` (plus positional `BUDGET_FIRST`/`BUDGET_SECOND`) for per-player engines and budgets; connect helpers accept `--engine-second` for two-engine compare hosts. The TUI dashboard instead reads executable binaries from a dedicated engines directory (Shared field `Engines directory`, default `engines` relative to the current directory) and lists them in the `Engine` selector, sorted by filename; use Left/Right, Enter or Space to cycle. Compare has `Engine 1`/`Engine 2` and `Budget 1`/`Budget 2` fields, and Connect has `Engine 2`; empty engine fields follow the Shared `Engine` selector and empty budget fields follow the Shared `Budget`. Options shared by operations live on the Shared tab, so Tune, Connect and Compare only show their unique settings; each tab shows a description of what it does and literal effective defaults. Turning any file executable adds it to the list; removing it removes it. The directory and selected name are saved in the TUI config. An explicit `--engine` passed when opening the TUI overrides the Shared selector for that session (shown as `(flag)` in the header). Binaries placed in `engines/` are gitignored.

On a TTY, `tune`, `compare` and `connect` open a live terminal view; pass `--plain` or redirect output for plain logs. Tuning runs until interrupted; its state file is written atomically after every match and generation and can be resumed by rerunning the same command.

Useful TUI keys: `1/2/3/4` or `Tab` switch pages (Tune / Connect / Compare / Shared), arrows or `j/k` move focus, `Enter` edits/toggles/cycles, `Ctrl+S` saves, `r`/`F5` starts the active operation tab, `q`/`Esc` goes back or quits. The active tab's description is shown under the header and the focused field's hint/explanation is shown below the form. While running, `b` shows/hides the live board (hiding suspends sync so the match runs freely; showing resumes it), `s` toggles forced synchronization (render every turn in order, none skipped, still paced by the update rate), `Left`/`Right` adjust the board turn update rate by `0.1` turns/s (0.1–60.0/s, default 3.0/s; both player moves in a turn count as one update), `Tab` toggles tables/logs panes, `q`/`Esc` stops and returns to settings, and `Ctrl+C` exits. Board visibility, sync and rate are saved to the TUI config and restored on the next operation.

## Tests

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Engine-gated tests use `HAIPA_ENGINE` or `../haipa/build/haipa_engine`; when neither exists they print a skip message and pass, so the suite runs standalone.

## Documentation

- [PROTOCOL.md](PROTOCOL.md): authoritative `haipa-engine` v1 and `haipa-connect` v1 wire contracts, versioning policy and fingerprint definition.
- [AGENTS.md](AGENTS.md): architecture, module boundaries, commands and development rules.

## License

MIT
