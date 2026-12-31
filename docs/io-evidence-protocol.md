# io evidence protocol

**Date:** 2026-12-31
**Status:** implementation contract for haipa-tune's compare/report changes. No implementation is included in this record.
**Campaign spec:** `haipa: docs/Experiments/2026-12-31-io-decision-spec.md`.
**Baseline record:** [io-evidence-baseline.md](io-evidence-baseline.md) (B0 identity, exact command, results and reading guide; produced under this contract).

## Scope

This contract covers evidence, not decision-making. The harness change must not change the engine, rules, match mechanics, tuner, digests or the engine wire protocol. Existing compare output stays as it is, including the `attack per piece (no multiplier)` line and the adoption-bar line. New output is additive.

Acceptance decisions use the JSON, not the log. The log lines are for humans.

## Seat design

Compare seats the first theta in seat 1 in every duel; the candidate is always the first side and there is no seat alternation. For each seed the seat self-match plays the first engine and first theta in both seats with the first-seat budget and is the only seat control. Its games never enter counts, ratios or the pooled win-rate score. The win-rate floor uses the per-seed seat-adjusted z (and the raw pooled win rate); pooled `seat_adjusted_z` is reported but not gated. The pooled win-rate gate is unadjusted for seat. The seat-adjusted z uses the existing statistic's independent-SE approximation; it is not a calibrated p-value, and a pass is a coarse guard, not proof of non-inferiority.

## Baseline artifacts

| Artifact | Path in haipa-tune | sha256 |
| --- | --- | --- |
| Frozen engine | `engines/haipa_engine_955dd25` | `68a0d65ac948943a5ace93240f788b317dd2e3a0c2597c0e7fa7ab4ebe3fd90c` |
| `io` baseline theta | `engines/io_prod_955dd25.theta` | `11c5035861f4abea17d7144d3cb352e880efda49a197730d27a4a0a71793aa77` |

Both are gitignored; their creation commands are in the campaign spec. The theta file is 1544 bytes: 193 packed little-endian f64. Never use the stale `engines/haipa_engine` (sha256 `a6d5cb1fbfc0eeecaca9c841a5f52ebe396538880d82940c3c155ec3dee1ca7f`).

B0 runs with the command in the campaign spec and must report `thetas.first == thetas.second ==` the snapshot, `platform "io"`, `games 128`, `seeds [101,102]`, `options.budget 200`, `options.moves 3600` and `options.threads 15`.

## Compare CLI

Add `--json <PATH>` to the compare subcommand. The parent directory must already exist (the tool does not create it; the evidence commands create the run directory with `mkdir -p`). Write one JSON object after the run. If the write fails (missing parent, permission, serialization of a non-finite value), the command exits nonzero. Normal compare output stays on stdout/stderr. No other CLI semantics change, and `--json` does not imply `--plain`.

## Reporter output

Append both lines below after all existing output lines, including the verdict and adoption-bar lines. Existing lines keep their text, order and semantics.

- `metrics pooled: first app=<a> bpp=<b> b2b_break=<c> [raw_attack=<n> b2b_clears=<n> b2b_breaks=<n> pieces=<n>] | second app=<a> bpp=<b> b2b_break=<c> [raw_attack=<n> b2b_clears=<n> b2b_breaks=<n> pieces=<n>]`
- `non-inferiority: <met|missed|not evaluable> (<informational summary>)`

`metrics pooled` prints for every compare, including one-seed runs, because it reports that run's pooled duel counts. Ratios are printed to 4 decimals, counts as integers. The two sides are the first and second compare sides (when `--engine-second` is omitted, the second side uses the shared `--engine` resolution; it equals the effective first side when `--engine-first` is also omitted, and may differ when `--engine-first` is given).

The status token on the `non-inferiority` line is exactly `met`, `missed` or `not evaluable`. The parenthetical is informational and is not parsed for decisions; JSON is authoritative. Print the line for every compare, including runs that cannot be evaluated. Suggested content: `met (pooled_score=0.5123; min_seed_seat_adjusted_z=+0.45)`, `missed (pooled_score=0.4870; min_seed_seat_adjusted_z=-2.31)`, `not evaluable (games < 128; per_seed_seat_adjusted_z undefined)`. Use 4 decimals for the score and 2 for z.

Classification: `not evaluable` when there are fewer than 2 seeds, fewer than 128 games, or any per-seed seat-adjusted z is undefined; `met` when the floor function is true; otherwise `missed`. Undefined z is never a pass. The printed token and JSON `non_inferiority.classification` use this same rule. The `non_inferiority` name is the fixed JSON key for this literal floor; it is a coarse guard, not a calibrated proof of non-inferiority.

The adoption-bar printed line is unchanged: it is emitted only when the existing output guards hold (pooled duel `se > 0.0`, pooled seat-adjusted z defined, more than one seed and at least 128 games per seed) and reports `met` only when every per-seed seat-adjusted z is defined and at least 3.0. An undefined per-seed z counts as not met; if the line is printed in that case, the legacy code shows it as 0.00. Its threshold is not the floor. The JSON `adoption_bar` applies the same guards and is present on every report; it must never set `met` true when the pooled guards fail or any per-seed z is undefined.

## Floor rule

A pure function over the report data must compute:

```
seeds_ok       = seeds.len() >= 2
games_ok       = games >= 128
pooled_score_ok = pooled.duel.mean >= 0.5
min_z          = min(per_seed seat_adjusted_z) if every z is finite; otherwise None
met            = seeds_ok && games_ok && pooled_score_ok && min_z is Some && min_z >= -2.0
```

The comparison is full-precision f64; 0.5 and -2.0 are inclusive. An undefined, NaN or infinite z is not defined and cannot pass. The printed token follows the classification above; the JSON object is:

- `non_inferiority.met`: the boolean above.
- `non_inferiority.classification`: `met`, `missed` or `not evaluable`, exactly the printed token under the rule above; `met` is true if and only if classification is `met`.
- `seeds_ok`, `games_ok`, `pooled_score_ok`: booleans.
- `min_seed_seat_adjusted_z`: the minimum when every per-seed z is defined, else `null`.
- `reasons`: an array of stable codes for each failed condition: `seeds`, `games`, `pooled_score`, `per_seed_seat_adjusted_z`. Empty when met, including when every condition holds at the boundary.

The sample in the campaign is exactly 2 seeds x 128 games; the function's minimums encode that floor.

## JSON report

One object, printed nowhere except the file. The example shows one of the two `per_seed` elements; the `thetas` entries use a quoted placeholder for the 193-number arrays. All keys shown are required with the shown names and types; actual theta arrays contain JSON numbers. Additional keys are allowed but not needed. `games` is games per seed.

```json
{
  "platform": "io",
  "games": 128,
  "seeds": [101, 102],
  "options": {"moves": 3600, "budget": 200, "budget_first": null, "budget_second": null, "threads": 15},
  "engines": {"first": "engines/haipa_engine_955dd25", "second": "engines/haipa_engine_955dd25"},
  "thetas": {"first": ["... 193 f64 ..."], "second": ["... 193 f64 ..."]},
  "per_seed": [
    {
      "seed": 101,
      "duel": {"mean": 0.5, "se": 0.0442, "wins": 64, "ties": 0, "losses": 64, "z": 0.0},
      "seat": {"mean": 0.5, "se": 0.0442, "wins": 64, "ties": 0, "losses": 64},
      "seat_adjusted_z": 0.0,
      "first": {
        "counts": {"raw_attack": 0, "b2b_clears": 0, "b2b_breaks": 0, "pieces": 0},
        "ratios": {"app": 0.0, "bpp": 0.0, "b2b_break": 0.0},
        "composition": {"placements": 0, "clear_events": 0, "cleared_lines": 0, "b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "zero_line_b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "clears": [], "long_chain": {"both": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}, "own": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}}}
      },
      "second": {
        "counts": {"raw_attack": 0, "b2b_clears": 0, "b2b_breaks": 0, "pieces": 0},
        "ratios": {"app": 0.0, "bpp": 0.0, "b2b_break": 0.0},
        "composition": {"placements": 0, "clear_events": 0, "cleared_lines": 0, "b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "zero_line_b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "clears": [], "long_chain": {"both": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}, "own": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}}}
      }
    }
  ],
  "pooled": {
    "duel": {"mean": 0.5, "se": 0.0313, "wins": 128, "ties": 0, "losses": 128, "z": 0.0},
    "seat": {"mean": 0.5, "se": 0.0313, "wins": 128, "ties": 0, "losses": 128},
    "seat_adjusted_z": 0.0,
    "min_seed_seat_adjusted_z": 0.0,
    "first": {
      "counts": {"raw_attack": 0, "b2b_clears": 0, "b2b_breaks": 0, "pieces": 0},
      "ratios": {"app": 0.0, "bpp": 0.0, "b2b_break": 0.0},
      "composition": {"placements": 0, "clear_events": 0, "cleared_lines": 0, "b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "zero_line_b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "clears": [], "long_chain": {"both": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}, "own": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}}}
    },
    "second": {
      "counts": {"raw_attack": 0, "b2b_clears": 0, "b2b_breaks": 0, "pieces": 0},
      "ratios": {"app": 0.0, "bpp": 0.0, "b2b_break": 0.0},
      "composition": {"placements": 0, "clear_events": 0, "cleared_lines": 0, "b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "zero_line_b2b": {"extend": 0, "maintain": 0, "break": 0, "no-chain": 0}, "clears": [], "long_chain": {"both": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}, "own": {"eligible": 0, "extends": 0, "breaks": 0, "no_break_eligible": 0, "no_break_extends": 0}}}
    }
  },
  "adoption_bar": {
    "met": false,
    "seeds_ok": true,
    "games_ok": true,
    "pooled_guards_ok": true,
    "per_seed_seat_adjusted_z": [0.0, 0.0]
  },
  "non_inferiority": {
    "met": true,
    "classification": "met",
    "seeds_ok": true,
    "games_ok": true,
    "pooled_score_ok": true,
    "min_seed_seat_adjusted_z": 0.0,
    "reasons": []
  }
}
```

Field rules:

- `thetas.first`/`thetas.second` are the fully resolved theta arrays in effect (for `defaults`, the engine handshake's default). Each side is validated against its own engine's reported theta dim; the two sides may differ in length. Full f64 precision. In this campaign both are 193. `thetas` is the evidence identity: inspect it against the known theta bytes.
- `engines` records the effective binaries actually used. When `--engine-second` is omitted, the second side uses the shared `--engine` resolution; `engines.second` equals `engines.first` when `--engine-first` is also omitted, and may differ when `--engine-first` is given.
- `options` records effective values: `moves`, base `budget`, per-side budget overrides (`null` when not set) and effective threads.
- `per_seed` is in seed order. Each `duel` and `seat` object uses the existing summary fields plus `wins`, `ties`, `losses`; only `duel` has `z = (mean - 0.5) / se` (null when `se == 0`). `seat_adjusted_z` uses the existing seat-adjusted formula and is null when undefined.
- `seat` summaries use the existing seat self-match for that seed (first engine/theta both seats, first-seat budget). They are reported but never enter counts or ratios.
- A side object's `counts` come only from that seed's duel results for that side: `raw_attack = sum(PlayerResult.raw_attack)`, `b2b_clears = sum(PlayerResult.b2b)`, `b2b_breaks = sum(PlayerResult.b2b_break)`, `pieces = sum(PlayerResult.moves)`. `ratios` are `raw_attack/pieces`, `b2b_clears/pieces`, `b2b_breaks/pieces` for that scope. A zero denominator gives 0.0 (finite), with the counts still present; a side with zero pieces is rejected as evidence.
- For `io`, every `first`/`second` side object in `per_seed` and `pooled` also carries `composition`; it is required for `io` reports and omitted for other platforms. It is accumulated only from duel results and never from seat games. `placements` counts every placement; `b2b` counts all placements by `extend`, `maintain`, `break` or `no-chain`; `zero_line_b2b` counts only placements that cleared no lines. `clear_events` and `cleared_lines` count line-clearing placements and lines; `clears` aggregates identical line-clearing events (`lines` 1..=4, `spin`, `piece` `t`/`non_t`, `garbage_rows`, `stack_rows`, `perfect_clear`, `b2b`) into sorted entries with a `count`. In current io rules a line-clearing placement extends/starts a chain or breaks it, so `maintain` can only occur on a zero-line placement. The pooled composition is the integer sum of per-seed duel compositions, including grouped `clears` counts. Every side must reconcile: `placements == counts.pieces == sum(b2b)`, `b2b.extend == counts.b2b_clears`, `b2b.break == counts.b2b_breaks`, `clear_events == sum(clears[].count)`, `cleared_lines == sum(clears[].lines * count)`, `placements == clear_events + sum(zero_line_b2b)`, and `zero_line_b2b.extend == zero_line_b2b.break == 0`. An `io` report with missing or inconsistent composition is rejected. For `io` reports produced by this version, each composition also carries `long_chain` (appended after `clears`), with `both` and `own` variants, each containing `eligible`, `extends`, `breaks`, `no_break_eligible` and `no_break_extends`. This is the reference archive's long-chain BPP diagnostic: own B2B-extending clears over own eligible placements, with eligibility read at frame start. `both` requires own B2B >= 30 and opponent B2B >= 30; `own` requires only own B2B >= 30. In this placement-stepped simulation the frame-start pair is captured at the start of each outer turn, before either side places, and both sides use that same pre-turn pair even if the other side already placed in the turn; `own_b2b_before` is read immediately before `resolve_turn`; a placement increments the numerator when `b2b_clear` is true (a perfect clear that adds 2 to the counter counts once); zero-line breaks and maintains remain in the denominator; topout and invalid placements are not recorded. A turn is a pair of placements rather than a fixed 60 Hz frame, so this turn-start snapshot is an approximation of the reference frame start, not exact timing. The no-break variant excludes own break placements from the denominator, so `no_break_eligible == eligible - breaks` and `no_break_extends == extends`. The pooled `long_chain` is the integer sum of the per-seed `long_chain`. Every side must also reconcile: `both.eligible <= own.eligible <= placements`, `both.extends <= own.extends <= b2b.extend`, `both.breaks <= own.breaks <= b2b.break`, `both.no_break_eligible <= own.no_break_eligible <= placements`, `both.no_break_extends <= own.no_break_extends <= b2b.extend`, `no_break_eligible == eligible - breaks`, `no_break_extends == extends`, `extends + breaks <= eligible`, `no_break_extends <= no_break_eligible`, and the pooled `long_chain` equals the sum of the per-seed `long_chain`. Reports written before this field was added remain readable: a missing `long_chain` deserializes as zeros, and new reports always emit it. Derived long-chain BPP, no-break BPP and occupancy values are computed in the evidence summary from these raw counts as ratios of sums; they are not stored in the JSON, and zero denominators are reported as N/A. M1 evidence requires the new `long_chain` field.
- `pooled` duel and seat summaries are the existing pooled summaries. `pooled.first`/`pooled.second` counts are sums of all seeds' duel counts; ratios are sums over sums, not averages of per-seed ratios. `pooled.seat_adjusted_z` is the same formula on the pooled summaries. `pooled.min_seed_seat_adjusted_z` is the minimum of per-seed seat-adjusted z when every seed z is defined, else null.
- `adoption_bar` uses the existing rule and the printed line's reachability guards: `seeds_ok = seeds.len() > 1`, `games_ok = games >= 128`, `pooled_guards_ok = pooled.duel.se > 0.0 && pooled.seat_adjusted_z is not null`, and `met = seeds_ok && games_ok && pooled_guards_ok` and every per-seed seat-adjusted z is defined and `>= 3.0`. Per-seed `seat_adjusted_z` entries in this object are `null` when undefined, and `met` is false then. It is JSON-only extra detail; the old printed bar line is unchanged.
- Non-finite numbers are never serialized. Undefined z values become null. Ratios with zero denominators are 0.0; all other ratio and summary values in a completed run are finite.
- JSON is written only for a completed run. A failed, cancelled or incomplete compare produces no report. On a write failure the command exits nonzero. A run with a missing JSON, a nonzero exit or an identity mismatch is invalid evidence.

Count precision notes:

- `pieces` / `PlayerResult.moves` increments only after `resolve_turn`; a topout or invalid placement returns before the increment and is not a piece.
- In Season 2 a perfect clear adds 2 to the battle's B2B counter, but `b2b_clear` is one boolean per turn: it counts as one `b2b_clears` turn, not two.

## Implementation map

- `src/compare/mod.rs`: add `b2b` and `b2b_break` per-side count arrays to the per-seed and pooled reports (Rust field names may follow the existing style; the JSON names are `b2b_clears` and `b2b_breaks`). Accumulate only from the duel players (seat results excluded). Add the ratio helpers, floor and adoption-bar evaluation, reporter lines, JSON DTO and unit tests.
- `src/cli.rs`: add the `--json <PATH>` argument to compare and write the report after the completed run. No other flags or defaults change.
- Tests: extend unit/integration tests. No new dependency is needed (`serde` derive and `serde_json` with `float_roundtrip` are already in `Cargo.toml`).
- Do not touch `src/tuner`, `src/rules`, the match engine, goldens, digest pins or the engine wire protocol. The output/JSON change is not a protocol change.
- If the repository documentation lists compare flags or outputs, add `--json` and the two lines there. The help text comes from the CLI definition. Do not edit `PROTOCOL.md` for this.

## Required tests

1. Pooled ratios are ratios of sums across seeds for both sides; a test with differing per-seed ratios must not average them. Counts pool by integer addition.
2. Seat games are excluded from counts and ratios for both sides. Structure the test so that changing the seat results leaves `b2b_clears`, `b2b_breaks`, `raw_attack`, `pieces` and all ratios unchanged.
3. Zero `pieces` yields finite 0.0 ratios and keeps the counts.
4. Floor boundaries: with 2 seeds and 128 games, `pooled_score = 0.5` and `min_z = -2.0` pass; `0.4999` fails; a missing/undefined per-seed z fails; one seed fails; 127 games fails; one z below -2.0 fails. Check `met`, `classification` and `reasons` for each.
5. Adoption-bar threshold is unchanged: meets only with at least 2 seeds, 128 games and every defined per-seed z >= 3.0; one z = 2.999 or undefined fails; it is independent of the floor. Also cover the printed line's reachability guards: `pooled_guards_ok` is false and `met` is false when pooled duel `se == 0` or pooled seat-adjusted z is undefined; undefined per-seed z entries are `null` and `met` is false.
6. JSON: required keys and types; theta arrays are the resolved inputs; each summary's wins/ties/losses cover the games; per-seed z and seat-adjusted z match their formulas; pooled counts are sums; the non-inferiority object matches the floor function; `classification` matches the printed token and agrees with `met`; the exact key names `b2b_clears` and `b2b_breaks` are present; non-finite values cannot occur. Cover an engine-backed compare when `HAIPA_ENGINE` is available (small game count is fine) and a pure-serialization test without an engine.
7. Theta identity: `thetas.first`/`thetas.second` round-trip bit-exactly (`f64::to_bits`) for default thetas and for thetas loaded from files; each side is validated against its own engine's theta dim.
8. Engines and options: with `--engine-second` omitted, `engines.second` uses the shared `--engine` resolution and equals `engines.first` when `--engine-first` is also omitted (it may differ when `--engine-first` is given); `budget_first` and `budget_second` are `null` when not set and equal the passed values when set; effective threads are recorded.
9. Undefined z: per-seed `duel.z` is `null` when `se == 0`, per-seed `seat_adjusted_z` is `null` when undefined, adoption-bar per-seed z entries are `null`, and `pooled.min_seed_seat_adjusted_z` is `null` when any per-seed z is undefined. A valid JSON is still written; the floor and adoption bar are false.
10. JSON lifecycle: a completed run writes one report; a failed, cancelled or incomplete run writes none. A write failure (missing parent or unwritable path) exits nonzero after the normal compare output has printed. Existing CLI behavior without `--json` is unchanged.
11. Existing reporter output: the prefix up to the existing lines is unchanged, and the new `metrics pooled:` and `non-inferiority:` lines are appended after all existing output, including after `verdict:`/`bar:` when those are printed. `metrics pooled:` is printed for one-seed runs too. Existing tests must still pass.

Run from `haipa-tune`:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
HAIPA_ENGINE=/home/icly/Documents/GitHub/haipa-tune/engines/haipa_engine_955dd25 cargo test
cargo build --release
```

## Evidence checks

After each compare, save the command's stdout/stderr, record the exit code, and verify identity from the JSON. Run this from `haipa-tune`; for an acceptance claim, pass the extracted candidate theta as the second argument and the frozen baseline snapshot as the third. For B0 pass the baseline snapshot as both. Run it once the report exists; it is a local sanity check, not a replacement for Auditor review.

```sh
python3 - "$RUN/report.json" "$RUN/candidate.theta" engines/io_prod_955dd25.theta <<'PY'
import json, struct, sys

report = json.load(open(sys.argv[1]))
candidate = open(sys.argv[2], "rb").read()
baseline = open(sys.argv[3], "rb").read()

def values(data):
    return list(struct.unpack("<%dd" % (len(data) // 8), data))

def bits(xs):
    return [struct.pack("<d", x) for x in xs]

assert report["platform"] == "io"
assert report["games"] == 128
assert len(report["seeds"]) >= 2
assert len(values(candidate)) == 193
assert len(values(baseline)) == 193
assert bits(report["thetas"]["first"]) == bits(values(candidate))
assert bits(report["thetas"]["second"]) == bits(values(baseline))

for side in ("first", "second"):
    for scope in [report["pooled"]] + report["per_seed"]:
        counts = scope[side]["counts"]
        p = counts["pieces"]
        assert p > 0
        for ratio, numerator in (("app", "raw_attack"), ("bpp", "b2b_clears"), ("b2b_break", "b2b_breaks")):
            assert abs(scope[side]["ratios"][ratio] - counts[numerator] / p) < 1e-12

keys = ("raw_attack", "b2b_clears", "b2b_breaks", "pieces")
for side in ("first", "second"):
    totals = {k: sum(s[side]["counts"][k] for s in report["per_seed"]) for k in keys}
    assert report["pooled"][side]["counts"] == totals

z = [s["seat_adjusted_z"] for s in report["per_seed"]]
expected = (report["games"] >= 128 and len(report["seeds"]) >= 2
            and report["pooled"]["duel"]["mean"] >= 0.5
            and all(v is not None and v >= -2.0 for v in z))
assert report["non_inferiority"]["met"] == expected
classification = ("not evaluable" if (report["games"] < 128 or len(report["seeds"]) < 2
                  or any(v is None for v in z)) else ("met" if expected else "missed"))
assert report["non_inferiority"]["classification"] == classification
print("identity, ratios, sums and floor OK")
PY
```

Also record in `identity.txt`: date, `haipa-tune` commit, `haipa` commit, compiler/build tooling (`clang++ --version` and the engine build type/flags; `rustc --version`, `cargo --version` and the haipa-tune build profile), `sha256sum` of `target/release/haipa-craft`, the engine binary and the theta files, and the exit code. Compare `report.json` and the log: if they disagree, the JSON is authoritative for decisions and the run must be investigated before it is reused. Never edit a report or log by hand, never overwrite an earlier evidence file (use a new attempt directory), and never copy a report between runs.

## Seeds log

`$EVIDENCE/seeds.md` records every evidence run:

```
| Date | Run tag | Purpose | Seeds | Candidate | Harness commit | Result | Evidence |
| --- | --- | --- | --- | --- | --- | --- | --- |
| 2026-12-31 | baseline | B0 control | 101,102 | baseline 955dd25 | <commit> | | baseline/ |
| ... | acceptance/<tag> | acceptance | 101,102 | exp/io-<tag> | <commit> | pass/fail | acceptance/<tag>/ |
```

Add the planned row with seeds and candidate identity before the run, then fill in the result. Seed pairs for acceptance are assigned from the next unused pair and are never reused for a different candidate or changed after seeing results. A failed candidate is rejected; a changed candidate needs a new pair. 101/102 are used by B0 and the first acceptance candidate only because B0 measures the frozen baseline, not a candidate. Development compares use 1/2 and never appear as acceptance evidence. Invalid runs (tool error, missing JSON, identity mismatch) are repeated from scratch for the same candidate with a new attempt directory; record both attempts and do not change the candidate or seeds to recover a result.

## Evidence discipline

- Acceptance evidence is the completed JSON with the candidate and baseline thetas verified and the floor recomputed independently.
- The log is rounded and supplementary. A verdict is never taken from a rounded log value.
- The Auditor's measurement-validity review is separate from the harness unit tests; no evidence run is final until that review is done.
- The evidence tree is local, never committed, and contains no tokens, account IDs, bot IDs or replays. The private reference archive is credited only as "mibot"; bot IDs are never published.
