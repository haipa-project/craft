# Protocols

This document defines every wire contract used by `haipa-craft`. Both protocols are newline-delimited JSON over UTF-8 streams. Each line is one complete JSON object. Peers must ignore unknown fields, preserve field order irrelevance, and reject non-finite numbers (JSON has no NaN or Infinity).

## Versioning

Engine protocol: name `haipa-engine`, version `1`.
Connect protocol: name `haipa-connect`, version `1`. The connect wire has no separate protocol-name field; only its numeric `version` field is exchanged.

The engine handshake exchanges protocol name and version. Connect `probe` and `hello` exchange the numeric version. A peer accepts only an exact name, where present, and version match. Adding optional request or response fields is backward compatible inside a version when the receiver treats them as optional. Removing a field, changing a field's meaning or type, changing limits, coordinate conventions, or ordering guarantees requires a version bump. Both peers reject mismatches before doing any work: the engine checks the handshake name and version before validating the rest of the handshake, and connect peers check the numeric version before deserializing the remaining payload fields. Mismatches report the expected and received versions in the error message.

## Engine protocol (`haipa-engine` v1)

`haipa-craft` spawns a compiled `haipa_engine` binary and talks to its stdin and stdout. The engine reserves stdout for protocol frames and writes diagnostics to stderr. One connection carries one process and one engine seat at a time; one process serves one request at a time, in order. A match uses two connections, one per seat; when both seats use the same engine binary, `haipa-craft` spawns a second engine process rather than opening a second seat on the same connection. Parallelism is process-level.

Envelope:

Request:

```json
{"command": "handshake", "data": {"protocol": "haipa-engine", "version": 1, "client": {"name": "haipa-craft", "version": "0.1.0"}}}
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
{"protocol": "haipa-engine", "version": 1, "client": {"name": "haipa-craft", "version": "0.1.0"}}
```

`version` must be a JSON integer.

Response data:

```json
{
  "protocol": "haipa-engine",
  "version": 1,
  "engine": {"name": "haipa-engine", "version": "0.1.0"},
  "platforms": [
    {
      "name": "toj",
      "theta_dim": 247,
      "default_theta": [theta_dim finite doubles],
      "board_width": 10,
      "board_height": 24,
      "visible_height": 20,
      "topout_height": 20,
      "lookahead_cap": null
    }
  ]
}
```

The example abbreviates the `platforms` array and `default_theta` for readability. `platforms` always contains `toj`, `botris`, and `io` in that order. `default_theta` is the platform's production theta and determines `theta_dim`; it always has `theta_dim` finite values. In the shipped engine `theta_dim` is `247` for `toj`, `156` for `botris`, and `193` for `io`; clients must read the dimension from the handshake per platform and engine binary rather than hard-code it. `visible_height` is the number of rows a board view shows. `topout_height` is the row at or above which a placement tops out; it is `20` for `toj` and `null` for `botris` and `io`, which follow their own match termination rules. `lookahead_cap` limits how much of the supplied queue the engine looks ahead through; it is `5` for `io` and `null` for `toj` and `botris`, where the engine uses the full queue length.

The handshake must be the first request. A successful handshake can happen only once per process. Every other command before a successful handshake returns `handshake_required`.

### `configure`

A connection serves one engine seat configured for one match: production theta, search budget, and platform-specific search state (such as the io bag tracker and the seat's transposition cache). `configure` sets that seat and persists across moves to reproduce the engine state of a match seat. Calling `configure` again replaces the previous seat and resets its engine state, so a worker can reuse the connection for the next match. To run two seats, open two connections.

Request data:

```json
{
  "platform": "toj",
  "theta": [theta_dim finite doubles],
  "options": {
    "budget": 100
  }
}
```

`theta.len()` must equal `theta_dim` reported for the configured platform by this engine and every value must be a finite JSON number. `options.budget` must be a JSON integer in 1..=100000. Beam shape, halt threshold, and transposition table sizing are engine-internal defaults. Response data:

```json
{}
```

`configure` validates and prepares an engine seat, applies theta and the search budget, and applies the platform's production search configuration: `allow_180 = false` on `toj` and `botris`, and bag tracking enabled on `io`.

### `move`

Request data:

```json
{
  "board": [24 row masks, row 0 bottom],
  "current": "T",
  "queue": ["I", "O", "S", "Z", "J"],
  "hold": "L",
  "state": {}
}
```

Coordinates: board width is 10 and height is 24 on every platform. `board[y]` is a 10-bit mask with bit `x` set for an occupied cell at column `x`, row `y`; row `0` is the bottom row and bits 10 and above are zero. Piece names are one of `T Z S J L O I`. `queue` lists upcoming pieces after `current` and must contain at least one piece. The engine looks ahead through the supplied queue, using `min(queue.len(), lookahead_cap)` entries when the platform has a cap and the full queue length otherwise. Match simulation supplies six queue pieces (five on `io`); because `toj` and `botris` have no lookahead cap, sending a longer queue deepens search and increases runtime. `hold` is the held piece or `null`. The engine is always allowed to hold (the match rules allow hold every turn, with the standard swap semantics).

`state` carries the match state owned by `haipa-craft` and needed by the engine's search evaluation. It has one of three shapes. `combo`, `b2b`, and `under_attack` counters are 32-bit signed JSON integers.

`toj`:

```json
{"combo": 0, "b2b": false, "under_attack": 0}
```

`b2b` is a JSON boolean.

`botris`:

```json
{"combo": 0, "b2b": false, "garbage": [0, 0], "multiplier": 1.0}
```

`b2b` is a JSON boolean. `garbage` is the two-slot botris garbage queue (slot 0 due now, slot 1 pending); each slot is a non-negative JSON integer up to 2147483647. `multiplier` is a finite positive JSON number: the piece-count attack multiplier from the production rules.

`io`:

```json
{"combo": 0, "b2b": 0, "garbage": [{"amount": 2, "delay": 1}], "multiplier": 1.0}
```

`b2b` is the io b2b chain counter. `garbage` is the ordered garbage queue, front first, at most 16 entries; each entry's `amount` and `delay` are JSON integers in 0..=255. `multiplier` is a finite positive JSON number: the production rules multiplier.

Response data:

```json
{"move": {"piece": "T", "hold": false, "cells": [[4, 0], [5, 0], [6, 0], [5, 1]], "spin": "none"}}
```

`move` is `null` when the engine finds no placeable landing.

`hold` is true when the engine swaps the current piece into hold before placing. `piece` is the piece actually placed: `current` when `hold` is false; `queue[0]` when `hold` is true and `hold` was empty; or the old held piece when `hold` is true and `hold` was occupied. `cells` is the authoritative placement: four `[x, y]` occupied cell coordinates in board coordinates, sorted by `y` then `x`; the cells form the tetromino named by `piece`, have `x` in 0..=9 and `y >= 0`, are non-overlapping, and do not collide with occupied cells on the supplied board. On `botris` and `io`, top-edge placements may include cells with `y >= 24` (above row 23); clients must validate the piece shape and in-board cells, place only cells with `y < 24`, and mask off `y >= 24` cells like the C++ board. On `toj`, clients apply the platform top-out rule at row 20 before placing. `spin` is `none`, `mini`, or `full`: `toj` uses T-spin classification, `io` uses its spin classification, and `botris` reports `full` for an all-spin landing and `none` otherwise.

The client applies `cells` directly to its own board, clears full lines, adds garbage, and updates the match state. The client consumes its piece stream as follows: if `hold` is false, it places `current` and advances one piece (the new current is `queue[0]`); if `hold` is true and hold was empty, it places `queue[0]`, moves the old `current` into hold, and advances two pieces (the new current is `queue[1]`); if `hold` is true and hold was occupied, it places the old held piece, moves the old `current` into hold, and advances one piece (the new current is `queue[0]`). The client validates that `piece` matches this expectation.

`move` requires a preceding `configure` on the same connection; otherwise it returns `not_configured`. A seat lives on its connection, and dropping the process releases it.

### Engine process behaviour

The process reads stdin until EOF, answers one frame per line, flushes every response, and exits 0 on stdin EOF. A malformed JSON line receives an `invalid_json` error frame and does not terminate the process. A request with a missing required field or wrong field type receives `invalid_request`. Protocol errors return their specific error code; `engine_error` is returned if seat preparation fails, and other uncaught engine exceptions are caught per request and returned as `internal_error` while the process stays alive.

## Connect protocol (`haipa-connect` v1)

`haipa-craft tune --listen` and `haipa-craft compare --listen` start a host. `haipa-craft connect <address>` starts a helper. The host and helper communicate over TCP using newline-delimited JSON with the same request/response envelope as the engine protocol: every request carries `command` and an object `data`, and responses contain exactly one of `data` and `error`. Each connection carries one request at a time, in order, so responses carry no request identifier. The host protocol version is `1`; it replaces the retired Go `net/rpc` protocol and is intentionally not wire-compatible with it.

Connect has no transport security: it is plain unencrypted, unauthenticated TCP intended for a trusted network. The fingerprint is a compatibility digest, not authentication or authorization. Binding `:PORT` normalizes to `0.0.0.0:PORT`; use firewall rules or restrict the listen address to trusted networks.

Commands:

- `probe` with data `{}` returns `{"version": 1, "platform": "toj", "fingerprint": "0123456789abcdef", "stopped": false}`. It may be called before `hello` and while the host is stopping.
- `hello` with data `{"version": 1, "workers": N, "platform": "toj", "fingerprint": "..."}` returns the same shape as `probe`. The host checks `version` first, then requires `version == 1`, `workers` in 1..=256, the host's platform, and the host's fingerprint. A version mismatch returns `unsupported_version`; platform and fingerprint mismatches use `platform_mismatch` and `fingerprint_mismatch`; the helper treats a protocol error as fatal. A successful `hello` on a running host registers the connection as a worker session. If the host is stopping, `hello` returns success with `stopped: true` and does not register the connection.
- `work` with data `{"count": N}` requires a registered `hello` connection (otherwise `handshake_required`) and `count` in 1..=4096. It returns `{"stop": false, "wait": false, "jobs": []}`. If the host is closing, `stop` is true, `wait` is false, and `jobs` is empty. Otherwise the host returns up to `count` available jobs; `wait` is true when the non-stopping response has no jobs and false when it contains jobs. Each job is `{"id": u64, "platform": "toj", "theta_first": [..], "theta_second": [..], "seed_first": u64, "seed_second": u64, "options": MatchOptions}` plus an optional `"label"` string used only for display and optional `"engine_first"`/`"engine_second"` fields set to `"secondary"` when that seat uses the secondary engine binary; omitted fields mean `"primary"`. Dispatched jobs are owned by the connection until submitted or until it disconnects.
- `submit` with data `{"outcome": {"id": u64, "local": false, "result": MatchResult | null, "error": string | null}}` requires a registered `hello` connection and returns `{"stop": bool}`. Exactly one of `result` and `error` is non-null. Outcomes for jobs the host no longer tracks are ignored. `local` is informational and always false from helpers.

`MatchOptions` is the JSON form of the Rust match options: `moves` (JSON integer 1..=10000, default 3600) and `budget` (JSON integer 1..=100000, default 100), with optional per-seat overrides `budget_first`, `budget_second` (each JSON integer 1..=100000); absent or null optional values mean the base option. `MatchResult` is `{"first": PlayerResult, "second": PlayerResult}` with each result `{"attack": u64, "raw_attack": u64, "clear": u64, "moves": u64, "dead": bool}`.

Connect error codes are `invalid_json`, `invalid_request`, `handshake_required`, `unsupported_version`, `platform_mismatch`, `fingerprint_mismatch`, and `invalid_state`. `invalid_json` and `invalid_request` cover malformed envelopes, missing or non-object `data`, bad fields, unknown commands, and out-of-range limits; `handshake_required` is returned for `work` and `submit` before a registered `hello`; `invalid_state` is returned if a connection is no longer tracked.

The helper opens a temporary connection to `probe` the host, then one TCP connection per worker (`hello workers=1`) with per-worker reserve buffers. It also opens a dedicated probe connection for its watchdog, which sends `probe` every 250 ms to detect a stopping host. The helper probes first, learns the host platform, verifies the host protocol version and `stopped` flag before fingerprinting, computes its own fingerprint for that platform, and refuses to join on a mismatch. A stopped host is treated as stopping and is not joined.

The fingerprint is the 16-digit lowercase hex digest computed from mirror self-play matches of the platform production theta with budget 100. For a single engine, the digest state starts at `FNV_OFFSET = 1469598103934665603` and the mixing operation for a `u64` value `v` is whole-word FNV-1a: `digest = (digest ^ v) * FNV_PRIME` modulo 2^64, with `FNV_PRIME = 1099511628211` and 64-bit wrapping arithmetic (not bytewise serialization). Matches are indexed `i = 0, 1, ...`; before each match let `remaining = 100 - (pieces + dead)` and set `moves = max(remaining / 2 + 1, 1)` using integer division. Each match uses seed stream pair `mixed_seed(1, 2*i)` for the first seat and `mixed_seed(1, 2*i + 1)` for the second seat, the platform production theta for both seats, budget 100, moves as computed, and otherwise default `MatchOptions`. After each match, in seat order first then second: add that player's `moves` to `pieces`, add 1 to `dead` if `dead` is true, and mix the four `u64` values `attack`, `clear`, `moves`, and `u64::from(dead)` in that order via the mixing operation (`raw_attack` is excluded). The loop condition is `while pieces + dead < 100`; because both players are mixed per match, the total can overshoot to at most 102 placements. The digest is formatted as 16 lowercase hex digits zero-padded on the left. When a host or helper is configured with two distinct engine binaries (the runner treats identical paths as a single binary), compute each single-engine digest in order, parse each 16-hex digest back to a `u64`, start a fresh hasher at `FNV_OFFSET`, mix the first digest and then the second digest with the same mixing operation, and format the result as 16 lowercase hex digits; with one engine binary the single-engine digest is used unchanged. Since matches run in `haipa-craft` against the stdio engine service, the fingerprint covers both the Rust rules/match simulation and the engine build.

The host dispatches queued matches to connected helpers, runs local reserve workers, requeues in-flight matches when a helper disconnects, and shadows slow delegated matches locally when the local pool is idle. At-most-once accounting is enforced under the host's single state lock: a job completes once, whether a helper or a local/shadow worker wins first. That lock and condition-variable implementation detail is specified in `src/connect/`.
