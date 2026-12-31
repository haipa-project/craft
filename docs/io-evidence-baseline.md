# io evidence baseline (B0)

**Date:** 2026-12-31
**Status:** recorded baseline for the io decision-making campaign. B0 is a measurement control, not an acceptance gate.
**Contract:** [io-evidence-protocol.md](io-evidence-protocol.md) (compare/report output, JSON schema, floor rule, evidence checks).
**Campaign spec:** `haipa: docs/Experiments/2026-12-31-io-decision-spec.md`.
**Stage-2 record:** `haipa: docs/Experiments/2026-12-31-io-stage2-baseline.md`.

This document records the current production `io` baseline (B0): the exact command that produced it, the binary/theta identity, the pooled and per-seed results, and how to read the harness output. The evidence files themselves live outside the repos (see [Evidence paths](#evidence-paths)) and are never committed; this document is the durable pointer to them.

## Identity

| Item | Value |
| --- | --- |
| Harness commit (`haipa-tune`) | `7a43f8796e09e8421e1cf2cb026586f415ca3b7d` (`compare: add pooled metrics, non-inferiority floor, and JSON report`) |
| Golden refresh (`haipa-tune`, test-only) | `0d10066efad678739ab79698d2ffdd051ff3d06f` |
| Protocol wording fix (`haipa-tune`) | `81352609641a6ec3a08f81eb0ef678e2126390ce` |
| Campaign spec (`haipa`) | `45199e01cbba122a8693f87e7c212de6f4198da3` |
| Engine source commit (`haipa`) | `955dd25d7220229a9f9ec9c3a2fc407f002c04ff` (`Adopt tuned botris and io thetas`) |
| `haipa-craft` binary | `target/release/haipa-craft`, sha256 `9be59a28b95a90531d20ffe29c975367432eecab06bbdfaf14ada1ae29dda262` |
| Engine binary | `engines/haipa_engine_955dd25`, sha256 `68a0d65ac948943a5ace93240f788b317dd2e3a0c2597c0e7fa7ab4ebe3fd90c` (byte-identical to `haipa/build/haipa_engine` at build time) |
| Baseline theta | `engines/io_prod_955dd25.theta`, sha256 `11c5035861f4abea17d7144d3cb352e880efda49a197730d27a4a0a71793aa77` (1544 bytes: 193 packed little-endian f64) |

Toolchain for the recorded run: `cargo 1.93.1` / `rustc 1.93.1` (release profile) and `clang++ 21.1.8` for the engine (`CMAKE_BUILD_TYPE=Debug`, `HAIPA_LTO=ON`, `HAIPA_NATIVE_ARCH=ON`, `HAIPA_PROFILE=OFF`; flags `-g -std=c++23 -O3 -ffp-contract=off -flto -march=native`). Full detail is in `baseline/identity.txt` in the evidence root.

Both `engines/` artifacts are gitignored local snapshots; the commit plus the theta bytes are the durable identity. Never use the stale `engines/haipa_engine` (sha256 `a6d5cb1fbfc0eeecaca9c841a5f52ebe396538880d82940c3c155ec3dee1ca7f`) for evidence.

## Exact B0 command

Run from the `haipa-tune` repository root. Reproduced verbatim from `baseline/identity.txt`; the run exited 0.

```sh
EVIDENCE=/home/icly/Documents/haipa-evidence/io-2026-12-31
mkdir -p "$EVIDENCE/baseline"
./target/release/haipa-craft --plain compare \
  defaults engines/io_prod_955dd25.theta 128 101,102 \
  --platform io --budget 200 --moves 3600 --threads 15 \
  --engine-first engines/haipa_engine_955dd25 \
  --engine-second engines/haipa_engine_955dd25 \
  --json "$EVIDENCE/baseline/report.json" \
  > "$EVIDENCE/baseline/compare.log" 2>&1
```

B0 is a self-comparison: the first side uses the engine's `defaults` theta and the second side uses the snapshot file, both on `engines/haipa_engine_955dd25`. The JSON must show `thetas.first == thetas.second ==` the snapshot (bit-exact, 193 values), `platform "io"`, `games 128`, `seeds [101,102]`, `options.budget 200`, `options.moves 3600` and `options.threads 15`. The protocol's evidence-check snippet verifies this identity from the JSON.

## Results

Pooled duel counts and ratios (ratios to 4 decimals here; the JSON carries full precision and is authoritative):

| Side | raw_attack | b2b_clears | b2b_breaks | pieces | app | bpp | b2b_break |
| --- | --- | --- | --- | --- | --- | --- | --- |
| first | 78012 | 14040 | 4656 | 56362 | 1.3841 | 0.2491 | 0.0826 |
| second | 78085 | 14041 | 4711 | 56356 | 1.3856 | 0.2491 | 0.0836 |

Per-seed duel results:

| Seed | W/L/T | Win rate (mean score) | Raw z | Seat-adjusted z | First app / bpp / b2b_break | Second app / bpp / b2b_break |
| --- | --- | --- | --- | --- | --- | --- |
| 101 | 70/58/0 | 0.5469 | +1.06 | +0.00 | 1.3834 / 0.2510 / 0.0818 | 1.3759 / 0.2493 / 0.0840 |
| 102 | 61/67/0 | 0.4766 | −0.53 | +0.00 | 1.3849 / 0.2472 / 0.0834 | 1.3952 / 0.2490 / 0.0832 |
| pooled | 131/125/0 | 0.5117 (SE 0.0313) | +0.37 | +0.00 | 1.3841 / 0.2491 / 0.0826 | 1.3856 / 0.2491 / 0.0836 |

Per-seed counts used for the pooled sums (first side, then second): seed 101 first `raw_attack 38967, b2b_clears 7071, b2b_breaks 2304, pieces 28168`, second `38741 / 7019 / 2364 / 28156`; seed 102 first `39045 / 6969 / 2352 / 28194`, second `39344 / 7022 / 2347 / 28200`. Pooled counts are the integer sums of the per-seed counts.

Classification of B0: non-inferiority floor `met` (pooled score 0.5117 ≥ 0.50; minimum per-seed seat-adjusted z +0.00 ≥ −2.0) and adoption bar `missed` (seat-adjusted z +0.00 < 3.0 on every seed). Both are expected for a self-comparison measured against itself; neither is an acceptance result. Against the campaign targets (bpp ≥ 0.40, b2b_break ≤ 0.03, app > 1.5) the baseline sits far below on all three ratios, which is the campaign's starting point, not a defect in the measurement.

Known log note: the log contains 10 `invalid placement ... marking player dead` warnings. They are 5 distinct duel games played twice (duel plus seat self-match replay with identical theta/engine on both sides), so 5 of 256 duel games (1.95%) end this way. This is pre-existing behaviour (an `io` stack overflow detected as an occupied placement), the games are scored as deaths, nothing is dropped, and the JSON and log agree.

## How to read the harness output

Compare appends two lines after all existing output (including the `verdict:` and `bar:` lines):

```text
metrics pooled: first app=1.3841 bpp=0.2491 b2b_break=0.0826 [raw_attack=78012 b2b_clears=14040 b2b_breaks=4656 pieces=56362] | second app=1.3856 bpp=0.2491 b2b_break=0.0836 [raw_attack=78085 b2b_clears=14041 b2b_breaks=4711 pieces=56356]
non-inferiority: met (pooled_score=0.5117; min_seed_seat_adjusted_z=+0.00)
```

- `metrics pooled:` reports per-side pooled `app` (raw attack per piece), `bpp` (b2b clears per piece) and `b2b_break` (b2b breaks per piece) with their summed counts. Pooled ratios are **ratios of summed counts** over all seeds — `sum(raw_attack) / sum(pieces)` and likewise for the other two — never averages of per-seed ratios. The counts come from duel games only; seat self-match games never enter counts, ratios or the pooled win-rate score. The line prints for every compare, including one-seed runs.
- `non-inferiority:` prints the floor classification: `met`, `missed` or `not evaluable`, with the pooled score and the minimum per-seed seat-adjusted z in the parenthetical. The floor is a coarse non-inferiority guard, not proof: it needs at least 2 seeds and 128 games per seed, pooled win rate ≥ 0.50, and no per-seed seat-adjusted z below −2. It is **not** the `z >= 3` adoption bar printed by the existing `bar:` line (and JSON `adoption_bar`); both are reported, and neither substitutes for the other.
- **Win rate** is the mean duel score per game: win = 1, tie = 0.5, loss = 0, pooled across all seeds. The printed `(+- SE)` is the summary standard error.
- **Raw z** is `(mean − 0.5) / SE` for that scope's duel summary.
- **Seat-adjusted z** corrects the duel mean for first-seat advantage measured by the same seed's seat self-match (first engine and first theta in both seats): `(duel_mean − seat_mean) / sqrt(duel_se² + seat_se²)`. It uses the existing independent-SE approximation and is not a calibrated p-value. In B0 the seat self-match replays the identical games (same theta and engine on both sides), so duel and seat means coincide and every seat-adjusted z is +0.00.
- **Seat design:** the candidate is always the first side, seated in seat 1 in every duel; there is no seat alternation. The seat self-match is the only seat control.

The JSON report (`--json PATH`) is the authoritative record for evidence; the log is rounded (ratios/score to 4 decimals, z to 2) and supplementary. Log and JSON should agree; if they disagree, the JSON governs and the run must be investigated before reuse. `--json` writes one report only after a completed run — a failed, cancelled or incomplete compare writes no report, a write failure exits nonzero, and the parent directory must already exist (the tool does not create it). Decisions use full-precision JSON values, never rounded log values.

## Seed policy

- Seeds **101/102 are reserved** for B0 and the first candidate acceptance run. They are never used for tuning, development compares or candidate selection.
- Development compares and tuner runs use seeds **1/2** only.
- Every evidence run is logged in `$EVIDENCE/seeds.md` (date, run tag, purpose, seeds, candidate, harness commit, result, evidence path) before it is relied on; invalid runs are recorded, not deleted or overwritten.
- The candidate is always seat 1 (first side); the seat self-match uses the first engine/theta in both seats and is excluded from metrics.

## Evidence paths

Evidence root: `/home/icly/Documents/haipa-evidence/io-2026-12-31` (local only, never committed; contains no tokens, account IDs or bot IDs).

| File | Contents |
| --- | --- |
| `baseline/report.json` | authoritative B0 JSON report (identity, per-seed duel/seat summaries, pooled counts/ratios, floor and adoption bar) |
| `baseline/compare.log` | plain-text compare output for the same run, including the two new reporter lines |
| `baseline/identity.txt` | date, commits, toolchain/build flags, sha256 hashes, exact command, exit code |
| `seeds.md` | the evidence seeds log; one row per run |

Reproducing B0 from `main` means rebuilding `haipa-craft` from the harness commit (or later, with unchanged compare behaviour), using the frozen engine and theta snapshot above, and running the exact command in this document. The Auditor's stage-2 review recomputed B0 from `report.json` (identity, ratios, sums, floor) and found no blockers.

## Related documents

- [io-evidence-protocol.md](io-evidence-protocol.md): the compare/report contract, JSON schema, floor rule and evidence checks that B0 was produced under.
- `haipa: docs/Experiments/2026-12-31-io-decision-spec.md`: campaign specification (gates, definitions, seed plan, live test).
- `haipa: docs/Experiments/2026-12-31-io-stage2-baseline.md`: stage-2 record (harness merged, B0 baseline, audit outcome, next step).
- `haipa: docs/Experiments/2026-12-31-io-stage3-campaign.md`: stage-3 interim record (E1 theta tuning and three E2 levers screened on seeds 1/2; no candidate reached the gates; no acceptance run).
