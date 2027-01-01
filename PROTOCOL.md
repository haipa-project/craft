# Protocols

This document defines every wire contract used by `haipa-craft`. Both protocols are newline-delimited JSON over UTF-8 streams. Each line is one complete JSON object. Peers must ignore unknown fields, treat field order as irrelevant, and reject non-finite numbers (JSON has no NaN or Infinity).

## Versioning

Engine protocol: name `haipa-engine`, version `5`.

Connect protocol: name `haipa-connect`, version `1`. The connect wire has no separate protocol-name field; only its numeric `version` field is exchanged.

The engine handshake exchanges protocol name and version. In connect, `probe` responses and `hello` requests/responses carry the numeric version. A peer accepts only an exact name, where present, and version match. Adding optional request or response fields is backward compatible inside a version when the receiver treats them as optional. Removing a field, changing a field's meaning or type, changing limits, coordinate conventions, or ordering guarantees requires a version bump.

Both peers reject mismatches before doing any work: the engine checks the handshake name and version before validating the rest of the handshake, and connect peers check the numeric version before deserializing the remaining payload fields. Mismatches report the expected and received versions in the error message. This client and engine implement only `haipa-engine` version 5; version 1, version 2, version 3, and version 4 handshakes are rejected with `unsupported_version`.

## Engine protocol (`haipa-engine` v5)

`haipa-craft` spawns a compiled `haipa_engine` binary and talks to its stdin and stdout. The engine reserves stdout for protocol frames and writes diagnostics to stderr.

A **seat** is one of the two player positions in a match; each seat has its own engine process and connection. One connection carries one process and one engine seat at a time; one process serves one request at a time, in order. A match uses two connections, one per seat; when both seats use the same engine binary, `haipa-craft` spawns a second engine process rather than opening a second seat on the same connection. Parallelism is process-level.

A **theta** is the engine's numeric evaluation parameter vector: a JSON array of finite numbers whose length is the platform's `theta_dim` reported in the handshake.

Envelope:

Request:

```json
{"command": "handshake", "data": {"protocol": "haipa-engine", "version": 5}}
```

Success response:

```json
{"data": {}}
```

Error response:

```json
{"error": {"code": "invalid_request", "message": "..."}}
```

Every request carries a string `command` and an object `data`. Responses contain exactly one of `data` and `error`. Since one connection serves one request at a time in order, responses carry no request identifier. Error codes are `invalid_json`, `invalid_request`, `unsupported_protocol`, `unsupported_version`, `handshake_required`, `duplicate_handshake`, `not_configured`, `invalid_state`, `invalid_theta`, `engine_error`, and `internal_error`. `engine_error` is returned when engine seat preparation fails; `internal_error` is returned for other uncaught engine exceptions and unknown errors.

### `handshake`

Request data:

```json
{"protocol": "haipa-engine", "version": 5}
```

`version` must be a JSON integer.

Response data:

```json
{
  "protocol": "haipa-engine",
  "version": 5,
  "engine": {"name": "haipa-engine", "version": "0.1.0"},
  "platforms": [
    {
      "name": "toj",
      "theta_dim": 247,
      "default_theta": [theta_dim finite doubles],
      "board_width": 10,
      "topout_height": 20
    }
  ]
}
```

The example abbreviates the `platforms` array and `default_theta` for readability. `platforms` always contains `toj`, `botris`, and `io` in that order.

`default_theta` is the platform's default theta and determines `theta_dim`; it always has `theta_dim` finite values. Typical values are `247` for `toj`, `156` for `botris`, and `193` for `io`; clients must read the dimension from the handshake per platform and engine binary rather than hard-code it.

`topout_height` is the row at or above which a placement tops out; it is `20` for `toj` and `null` for `botris` and `io`, which follow their own match termination rules.

The handshake must be the first request. A successful handshake can happen only once per process. Every other command before a successful handshake returns `handshake_required`.

### `configure`

A connection serves one engine seat configured for one match: a theta, search budget, and platform-specific search state (such as the io bag tracker and the seat's transposition cache). `configure` sets that seat and persists across moves to reproduce the engine state of a match seat. Calling `configure` again replaces the previous seat and resets its engine state, so a worker can reuse the connection for the next match. For `io`, `configure` also resets the engine's internal cumulative garbage-sent counter; a mid-game configure or engine reload loses it (a live-only caveat; match simulation configures once per match). To run two seats, open two connections.

Request data:

```json
{
  "platform": "toj",
  "theta": [theta_dim finite doubles],
  "spawn_height": 20,
  "options": {
    "budget": 100
  }
}
```

`theta.len()` must equal `theta_dim` reported for the configured platform by this engine and every value must be a finite JSON number. `options.budget` must be a JSON integer in 1..=100000. Beam shape, halt threshold, and transposition table sizing are engine-internal defaults.

`spawn_height` is a JSON integer in `2..=22` (the engine evaluates the bottom 24 rows of the board, leaving two rows of headroom above the spawn line). It uses the same bottom-left absolute coordinate convention as `move.position`: it is the y coordinate of a piece's bounding-box bottom-left corner when it spawns. New pieces spawn in rotation 0 with the horizontal position centered: `x = (board_width - piece_width) / 2` using integer division, where `piece_width` is the width of the piece's spawn shape. `haipa-craft` match simulation sends the platform spawn height (`20` on `toj`, `19` on `botris`, `21` on `io`). The engine uses `spawn_height` when spawning pieces during lookahead search and for spawn-line evaluation.

Response data:

```json
{}
```

`configure` validates and prepares an engine seat, applies theta, the search budget, the spawn configuration, and the platform's standard search configuration: `allow_180 = false` (180-degree rotations disabled) on `toj` and `botris`, and bag tracking enabled on `io` (tracking the platform's piece bag across moves).

### `move`

Request data:

```json
{
  "board": [row masks, row 0 bottom],
  "current": "T",
  "position": [3, 20],
  "rotation": 0,
  "start_y": 20,
  "queue": ["I", "O", "S", "Z", "J"],
  "hold": "L",
  "can_hold": true,
  "state": {},
  "allow_stall": true,
  "burst_max": 1.5,
  "burst_credit": 1.35,
  "opponent": {
    "board": [row masks, row 0 bottom],
    "current": "I",
    "position": [3, 21],
    "rotation": 0,
    "start_y": 21,
    "queue": ["T", "O", "S", "Z", "J"],
    "hold": "T",
    "can_hold": true,
    "state": {}
  }
}
```

Coordinates: board width is 10. `board` is an array of row masks from row 0 upward; `board[y]` is a 10-bit mask with bit `x` set for an occupied cell at column `x`, row `y`, and bits 10 and above are zero. The engine evaluates the bottom 24 rows: rows above row 23 are ignored, and rows missing above the end of the array are treated as empty. Board height may differ between real games and simulated games. Piece names are one of `T Z S J L O I`. `hold` is the held piece or `null`. `can_hold` is a JSON boolean: `true` when the current piece may still be held this turn, `false` when hold is locked because it was already used for this piece. When `can_hold` is `false` the engine must not return `hold: true`; when it is `true` the standard swap semantics apply.

`position` is `[x, y]`, two JSON integers giving the absolute board coordinate of the current piece's bounding-box bottom-left corner: `x` is the leftmost occupied column and `y` is the bottommost occupied row. `rotation` is a JSON integer in `0..=3`: `0` is the spawn orientation, `1` is 90 degrees clockwise, `2` is 180 degrees, and `3` is 270 degrees clockwise (90 degrees counterclockwise). All four rotation values are valid for every piece; `O` has the same shape in every rotation. Together with `current`, `position` and `rotation` identify the active piece's absolute cells, and the engine starts its search from that state. `position[0]` must be in `0..=9` and `position[1]` in `0..=127`; malformed or missing fields return `invalid_request`. `haipa-craft` match simulation sends each piece at its platform spawn position with rotation `0`; on `io`, when the previous move cleared lines, a spawn that collides with the board is raised to the first non-colliding row, capped at the top of the 24-row evaluation field.

`start_y` is a JSON integer in `0..=22`, using the same bottom-left absolute coordinate convention: it is the y coordinate of a fresh piece before the bot starts moving for this move and may change from move to move. It is reserved for real-game clients and is currently accepted but ignored by the engine. `haipa-craft` match simulation sends the platform spawn height (`20` on `toj`, `19` on `botris`, `21` on `io`) on every move.

`queue` lists upcoming pieces after `current` and must contain at least one piece. The engine may look ahead through the full supplied queue; there is no protocol-level lookahead cap, so the client controls search depth by the queue length it supplies. `haipa-craft` match simulation supplies six queue pieces (five on `io`); sending a longer queue deepens search and increases runtime.

`state` carries the match state owned by `haipa-craft` and needed by the engine's search evaluation. It has one of three shapes. `combo` and `under_attack` (on `toj`) are 32-bit signed JSON integers. `b2b` is a JSON boolean on `toj` and `botris`, and a 32-bit signed JSON integer chain counter on `io`.

`toj`:

```json
{"combo": 0, "b2b": false, "under_attack": 0}
```

`b2b` is a JSON boolean.

`botris`:

```json
{"combo": 0, "b2b": false, "garbage": [0, 0], "multiplier": 1.0}
```

`b2b` is a JSON boolean. `garbage` is the two-slot botris garbage queue (slot 0 due now, slot 1 pending); each slot is a non-negative JSON integer up to 2147483647. `multiplier` is a finite positive JSON number: the piece-count attack multiplier from the platform rules.

`io`:

```json
{"combo": 0, "b2b": 0, "garbage": [{"amount": 2, "delay": 1}], "multiplier": 1.0, "garbage_height": 0, "opener_remaining": 14}
```

`b2b` is the io b2b chain counter. `garbage` is the ordered garbage queue, front first, at most 16 entries; each entry's `amount` and `delay` are JSON integers in 0..=255. `multiplier` is a finite positive JSON number: the effective attack multiplier for the current piece, including io margin time (the configured base multiplier plus `0.002` per piece above 720). `garbage_height` is an optional JSON integer in 0..=24: the number of contiguous garbage rows at the bottom of the board, used by the io garbage-clear bonus; omitted means `0`. `opener_remaining` is a required JSON integer in 0..=14: the number of own placements remaining before the current placement (14 at match start, decremented after every own placement including zero-line, 0 when the opener phase is off or exhausted). It is not a phase flag. Both own state and `opponent.state` must carry it; missing, non-integer, negative, or greater-than-14 values return `invalid_state` with no silent default.

The standard S2 opener exchange is applied per placement in packet order (Surge segments, main attack, all-clear). With `R = opener_remaining` before the placement, `S` the cumulative garbage actually sent so far, and `P` the sum of all pending queue amounts, each packet `a` uses `gate = R > 0 && P >= S`, cancels up to `a + (gate ? a : 0)` pending rows (integer rows only, zero-skipping queue reduction), sends the leftover `a - cancelled`, adds that leftover to `S`, and stops processing further packets when the leftover is nonzero (later packets are sent unchanged and do not update `S`). The engine and `haipa-craft` each track the internal sent counter from the moves; it is not a protocol field.

`allow_stall` is an optional JSON boolean, default `true`. When `false`, the engine must return a placement or `move: null`, never a stall response. When `true`, the engine may return a stall response instead of a placement.

`burst_max` is an optional finite JSON number in `1..=3`, default `1`. `burst_max = 1` disables burst; values above `1` (including fractional values such as `1.5`) allow the engine to request up to that multiple of the client's configured pieces per second when `burst_credit >= 1.0`. `burst_credit` is an optional finite non-negative JSON number, default `0.0`: the client's current burst credit in pieces, accumulated while stalling or waiting at the configured PPS and consumed one per placement. The engine treats credit as available when it is at least `1.0`; clients own credit accrual and pacing.

`opponent` is an optional object mirroring the same fields as the request (board, current piece, position, rotation, start_y, queue, hold, can_hold, state) for the opponent's current state, or omitted when no opponent is observable. The engine uses it only for opponent-aware decisions such as stall and burst timing; it never mutates the opponent state. For `io`, the engine validates `opponent.board` and `opponent.state` when present. For `toj` and `botris`, `allow_stall`, `burst_max`, `burst_credit`, and `opponent` are accepted and ignored; the engine never stalls and reports `burst: 1`.

Response data:

```json
{"move": {"piece": "T", "hold": false, "cells": [[4, 0], [5, 0], [6, 0], [5, 1]], "spin": "none"}, "burst": 1}
```

`move` is `null` when the engine finds no placeable landing. `burst` is an optional finite JSON number in `1..=3` (default `1`); the client clamps it to the request's `burst_max`. `burst` is a pacing hint for the placement that follows; `1` means the client's base PPS and values above `1` (including fractional values such as `1.5`) allow up to that multiple of base PPS while burst credit is available.

A stall response has no `move` field:

```json
{"stall": true, "reason": "wait_attack", "confidence": 0.5}
```

`stall` must be a boolean; `stall: true` is valid only when the request's `allow_stall` was `true` and must not be combined with `move`. `reason` is an optional string and `confidence` is an optional finite JSON number in `0..=1`. A stall response means the client should keep the current piece alive without placing it and re-query the engine after the next self or opponent lock (or after the client's stall timeout); a stall is distinct from `move: null`, which means top-out/no placeable landing.

Clients request moves after both self and opponent locks. In `haipa-craft` match simulation, both seats receive mirrored `opponent` state, `allow_stall` is `true` for `io`, `burst_max` is `1`, and `burst_credit` is `0.0`. If both seats stall on the same turn, the simulation rotates the forced seat (first seat, then second seat) with `allow_stall: false` for one request so the match cannot deadlock. A real-game client must also enforce a stall timeout (bridge-io uses 5 seconds) and force `allow_stall: false` after it. `elapsed_ms` is intentionally not part of the protocol; clients own timing and margin-time clocks, and may re-query with an updated multiplier.

`hold` is true when the engine swaps the current piece into hold before placing, and must be false when the request had `can_hold: false`. `piece` is the piece actually placed: `current` when `hold` is false; `queue[0]` when `hold` is true and `hold` was empty; or the old held piece when `hold` is true and `hold` was occupied.

`cells` is the authoritative placement: four `[x, y]` occupied cell coordinates in absolute board coordinates (the same convention as `position`), sorted by `y` then `x`; the cells form the tetromino named by `piece`, have `x` in 0..=9 and `y >= 0`, are non-overlapping, and do not collide with occupied cells on the supplied board. On `botris` and `io`, top-edge placements may include cells with `y >= 24` (above the engine's 24-row evaluation field); clients must validate the piece shape and cells with `y >= 0` and `x` in range, place cells inside their board, and ignore cells at or above their board height. On `toj`, any placement with a cell at or above `topout_height` (20) tops out before placement: the seat dies without placing the piece or incrementing its move count.

`spin` is `none`, `mini`, or `full`: `toj` uses T-spin classification, `io` uses the io platform's spin classification, and `botris` reports `full` for an all-spin landing and `none` otherwise.

The client applies `cells` directly to its own board, clears full lines, adds garbage, and updates the match state. The client consumes its piece stream as follows: if `hold` is false, it places `current` and advances one piece (the new current is `queue[0]`); if `hold` is true and hold was empty, it places `queue[0]`, moves the old `current` into hold, and advances two pieces (the new current is `queue[1]`); if `hold` is true and hold was occupied, it places the old held piece, moves the old `current` into hold, and advances one piece (the new current is `queue[0]`). The client validates that `piece` matches this expectation.

`move` requires a preceding `configure` on the same connection; otherwise it returns `not_configured`. A seat lives on its connection, and dropping the process releases it.

### Engine process behaviour

The process reads stdin until EOF, answers one frame per line, flushes every response, and exits 0 on stdin EOF. A malformed JSON line receives an `invalid_json` error frame and does not terminate the process. A request with a missing required field or wrong field type receives `invalid_request`. Protocol errors return their specific error code; `engine_error` is returned if seat preparation fails, and other uncaught engine exceptions are caught per request and returned as `internal_error` while the process stays alive.

## Connect protocol (`haipa-connect` v1)

`haipa-craft tune --listen` and `haipa-craft compare --listen` start a host. `haipa-craft connect <address>` starts a helper. The host and helper communicate over TCP using newline-delimited JSON with the same request/response envelope as the engine protocol: every request carries `command` and an object `data`, and responses contain exactly one of `data` and `error`. Each connection carries one request at a time, in order, so responses carry no request identifier. The host protocol version is `1`.

Connect has no transport security: it is plain unencrypted, unauthenticated TCP intended for a trusted network. The fingerprint is a compatibility digest, not authentication or authorization. In CLI listen addresses, binding `:PORT` normalizes to `0.0.0.0:PORT`; the TUI listen field requires a host. Use firewall rules or restrict the listen address to trusted networks.

`MatchOptions` is the JSON form of the Rust match options: `moves` (JSON integer 1..=10000, default 3600) and `budget` (JSON integer 1..=100000, default 100), with optional per-seat overrides `budget_first`, `budget_second` (each JSON integer 1..=100000); absent or null optional values mean the base option.

`MatchResult` is `{"first": PlayerResult, "second": PlayerResult}` with each result `{"attack": u64, "raw_attack": u64, "clear": u64, "moves": u64, "dead": bool, "b2b": u64, "b2b_break": u64}`. `attack` is the attack total used for scoring, `raw_attack` is the raw attack total used for attack-per-piece reporting, `clear` is lines cleared, `moves` is pieces placed, `dead` indicates top-out, `b2b` is the number of difficult clears that extended or started a b2b chain, and `b2b_break` is the number of clears that ended an active b2b chain and reset the chain to zero. Older peers that omit `b2b` and `b2b_break` deserialize both as zero.

For `io`, `MatchResult` also carries a `composition` object: `{"first": SideComposition, "second": SideComposition}`. It is omitted for other platforms and by older peers; the host requires it on every `io` duel result when building a compare report. A `SideComposition` is `{"placements": u64, "clear_events": u64, "cleared_lines": u64, "b2b": B2bCounts, "zero_line_b2b": B2bCounts, "clears": [ClearCount]}`. `B2bCounts` is `{"extend": u64, "maintain": u64, "break": u64, "no-chain": u64}` and counts every placement by the event it caused in the B2B chain. `zero_line_b2b` counts only placements that cleared no lines. A `ClearCount` is `{"spin": "none"|"mini"|"full", "lines": 1..=4, "piece": "t"|"non_t", "garbage_rows": u8, "stack_rows": u8, "perfect_clear": bool, "b2b": "extend"|"maintain"|"break"|"no-chain", "count": u64}`; it aggregates identical clear events and `clears` is sorted. In current `io` rules a line-clearing placement either extends an active or starts a new chain or breaks an active chain, so `maintain` can only occur on a zero-line placement. `placements` is the sum of all `b2b` counts and equals `clear_events` plus the sum of `zero_line_b2b` counts; `b2b.extend` and `b2b.break` equal the corresponding `PlayerResult.b2b` and `PlayerResult.b2b_break` counts; `clear_events` is the sum of `clear.count`; `cleared_lines` is the sum of `clear.lines * clear.count`; and `zero_line_b2b.extend` and `zero_line_b2b.break` are zero.

Commands:

- `probe` with data `{}` returns `{"version": 1, "platform": "toj", "fingerprint": "0123456789abcdef", "stopped": false}`. It may be called before `hello` and while the host is stopping.
- `hello` with data `{"version": 1, "workers": N, "platform": "toj", "fingerprint": "..."}` returns the same shape as `probe`. The host checks `version` first, then requires `version == 1`, `workers` in 1..=256, the host's platform, and the host's fingerprint. A version mismatch returns `unsupported_version`; platform and fingerprint mismatches use `platform_mismatch` and `fingerprint_mismatch`; the helper treats a protocol error as fatal. A successful `hello` on a running host registers the connection as a worker session. If the host is stopping, `hello` returns success with `stopped: true` and does not register the connection.
- `work` with data `{"count": N}` requires a registered `hello` connection (otherwise `handshake_required`) and `count` in 1..=4096. It returns `{"stop": false, "wait": true, "jobs": []}` when no job is available. If the host is closing, `stop` is true, `wait` is false, and `jobs` is empty. Otherwise the host returns up to `count` available jobs; `wait` is true when the non-stopping response has no jobs and false when it contains jobs. Each job is `{"id": u64, "platform": "toj", "theta_first": [..], "theta_second": [..], "seed_first": u64, "seed_second": u64, "options": MatchOptions}` plus an optional `"label"` string used only for display and optional `"engine_first"`/`"engine_second"` fields set to `"secondary"` when that seat uses the secondary engine binary; omitted fields mean `"primary"`. Dispatched jobs are owned by the connection until submitted or until it disconnects.
- `submit` with data `{"outcome": {"id": u64, "local": false, "result": MatchResult | null, "error": string | null}}` requires a registered `hello` connection and returns `{"stop": bool}`. Exactly one of `result` and `error` is non-null. Outcomes for jobs the host no longer tracks are ignored. `local` is informational and always false from helpers.

Connect error codes are `invalid_json`, `invalid_request`, `handshake_required`, `unsupported_version`, `platform_mismatch`, `fingerprint_mismatch`, and `invalid_state`. `invalid_json` and `invalid_request` cover malformed envelopes, missing or non-object `data`, bad fields, unknown commands, and out-of-range limits; `handshake_required` is returned for `work` and `submit` before a registered `hello`; `invalid_state` is returned if a connection is no longer tracked.

The helper opens a temporary connection to `probe` the host, then one TCP connection per worker (`hello workers=1`) with per-worker reserve buffers. It also opens a dedicated probe connection for its watchdog, which sends `probe` every 250 ms to detect a stopping host. The helper probes first, learns the host platform, verifies the host protocol version and `stopped` flag before fingerprinting, computes its own fingerprint for that platform, and refuses to join on a mismatch. A stopped host is treated as stopping and is not joined.

The fingerprint is the 16-digit lowercase hex digest computed from self-play matches where both seats use the platform default theta with budget 100. For a single engine, the digest state starts at `FNV_OFFSET = 1469598103934665603` and the mixing operation for a `u64` value `v` is whole-word FNV-1a: `digest = (digest ^ v) * FNV_PRIME` modulo 2^64, with `FNV_PRIME = 1099511628211` and 64-bit wrapping arithmetic (not bytewise serialization).

Matches are indexed `i = 0, 1, ...`; before each match let `remaining = 100 - (pieces + dead)` and set `moves = max(remaining / 2 + 1, 1)` using integer division. Each match uses seed stream pair `mixed_seed(1, 2*i)` for the first seat and `mixed_seed(1, 2*i + 1)` for the second seat, the platform default theta for both seats, budget 100, moves as computed, and otherwise default `MatchOptions`. `mixed_seed(seed, stream)` uses 64-bit wrapping arithmetic:

```text
v = seed + 0x9E3779B97F4A7C15 * (stream + 1)
v = (v ^ (v >> 30)) * 0xBF58476D1CE4E5B9
v = (v ^ (v >> 27)) * 0x94D049BB133111EB
mixed_seed = v ^ (v >> 31)
```

After each match, in seat order first then second: add that player's `moves` to `pieces`, add 1 to `dead` if `dead` is true, and mix the six `u64` values `attack`, `clear`, `moves`, `u64::from(dead)`, `b2b`, and `b2b_break` in that order via the mixing operation (`raw_attack` is excluded). The loop condition is `while pieces + dead < 100`; because both players are mixed per match, `pieces + dead` can overshoot to at most 104 (at most 4 above the threshold). The digest is formatted as 16 lowercase hex digits zero-padded on the left.

When a host or helper is configured with two distinct engine binaries (the runner treats identical paths as a single binary), compute each single-engine digest in order, parse each 16-hex digest back to a `u64`, start a fresh hasher at `FNV_OFFSET`, mix the first digest and then the second digest with the same mixing operation, and format the result as 16 lowercase hex digits; with one engine binary the single-engine digest is used unchanged. Since matches run in `haipa-craft` against the stdio engine service, the fingerprint covers both the Rust rules/match simulation and the engine build.

The host dispatches queued matches to connected helpers, runs local reserve workers, requeues in-flight matches when a helper disconnects, and shadows slow delegated matches locally when the local pool is idle. At-most-once accounting is enforced under the host's single state lock: a job completes once, whether a helper or a local/shadow worker wins first. That lock and condition-variable implementation detail is specified in `src/connect/server.rs`.
