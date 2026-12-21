# Protocols

This document defines every wire contract used by `haipa-craft`. Both protocols are newline-delimited JSON over UTF-8 streams. Each line is one complete JSON object. Peers must ignore unknown fields, preserve field order irrelevance, and reject non-finite numbers (JSON has no NaN or Infinity).

## Versioning

Engine protocol: name `haipa-engine`, version `1`.
Connect protocol: name `haipa-connect`, version `1`.

The protocol name and version are exchanged in the handshake. A peer accepts only an exact name and version match. Adding optional request or result fields is backward compatible inside a version when the receiver treats them as optional. Removing a field, changing a field's meaning or type, changing limits, coordinate conventions, or ordering guarantees requires a version bump. Both peers reject mismatches before doing any work and report the expected and received versions in the error message.

## Engine protocol (`haipa-engine` v1)

`haipa-craft` spawns a compiled `haipa_engine` binary and talks to its stdin and stdout. The engine reserves stdout for protocol frames and writes diagnostics to stderr. One connection carries one process and one engine seat at a time; one process serves one request at a time, in order. A match uses two connections, one per seat; when both seats use the same engine binary, `haipa-craft` spawns a second engine process rather than opening a second seat on the same connection. Parallelism is process-level.

Envelope:

```json
{"id": 1, "method": "handshake", "params": {}}
{"id": 1, "result": {}}
{"id": 1, "error": {"code": "invalid_request", "message": "..."}}
```

`id` is a positive integer unique within the process and increases by one per request. Responses carry the request's `id`. Exactly one of `result` and `error` is present. Error codes are `invalid_json`, `invalid_request`, `unsupported_protocol`, `unsupported_version`, `handshake_required`, `duplicate_handshake`, `not_configured`, `invalid_state`, `invalid_theta`, `engine_error`, and `internal_error`.

### `handshake`

Request params:

```json
{"protocol": "haipa-engine", "version": 1, "client": {"name": "haipa-craft", "version": "0.1.0"}}
```

Result:

```json
{
  "protocol": "haipa-engine",
  "version": 1,
  "engine": {"name": "haipa-engine", "version": "0.1.0"},
  "platforms": [
    {
      "name": "toj",
      "theta_dim": 247,
      "default_theta": [0.0, 0.0, 83.45],
      "board_width": 10,
      "board_height": 24,
      "visible_height": 20,
      "topout_height": 20,
      "lookahead_cap": null,
      "search_defaults": {
        "budget": 100,
        "maxdepth": 6,
        "sigma": 3.0,
        "peak": 0.75,
        "halt_percent": 95,
        "tt_bits": 14
      }
    }
  ]
}
```

`platforms` always contains `toj`, `botris`, and `io` in that order. `default_theta` is the platform's production theta and determines `theta_dim`. `visible_height` is the number of rows a board view shows. `topout_height` is the row at or above which a placement tops out; it is `20` for `toj` and `null` for `botris` and `io`, which follow their own match termination rules. `lookahead_cap` limits the search preview to the game's fair preview count; it is `5` for `io` and `null` for `toj` and `botris`, where the preview is `min(maxdepth, queue length)`.

The handshake must be the first request. A successful handshake can happen only once per process. Every other method before a successful handshake returns `handshake_required`.

### `configure`

A connection serves one engine seat configured for one match: production theta, search overrides, and platform-specific search state (such as the io bag tracker and the seat's transposition cache). `configure` sets that seat and persists across moves to reproduce the engine state of a match seat. Calling `configure` again replaces the previous seat and resets its engine state, so a worker can reuse the connection for the next match. To run two seats, open two connections.

Request params:

```json
{
  "platform": "toj",
  "theta": [247 finite doubles],
  "options": {
    "budget": 100,
    "maxdepth": 6,
    "sigma": 3.0,
    "peak": 0.75,
    "halt_percent": 95,
    "tt_bits": 14
  }
}
```

`theta.len()` must equal the platform's `theta_dim` and every value must be finite. `options` must be fully resolved by the client; the ranges are `budget` 1..=100000, `maxdepth` 1..=12, `sigma` finite in (0, 64], `peak` finite in (0, 2], `halt_percent` 51..=100, and `tt_bits` 8..=20. Result:

```json
{}
```

The service prepares an engine seat, applies theta, sets the search overrides, and applies the platform's production search configuration: `allow_180 = false` on `toj` and `botris`, and bag tracking enabled on `io`.

### `move`

Request params:

```json
{
  "board": [24 row masks, row 0 bottom],
  "current": "T",
  "queue": ["I", "O", "S", "Z", "J"],
  "hold": "L",
  "state": {}
}
```

Coordinates: board width is 10 and height is 24 on every platform. `board[y]` is a 10-bit mask with bit `x` set for an occupied cell at column `x`, row `y`; row `0` is the bottom row and bits 10 and above are zero. Piece names are one of `T Z S J L O I`. `queue` lists upcoming pieces after `current`. It must contain at least `lookahead` pieces, where `lookahead = min(options.maxdepth, lookahead_cap)` if the platform has a cap and `options.maxdepth` otherwise; the engine uses exactly the first `lookahead` entries. `hold` is the held piece or `null`. The engine is always allowed to hold (the match rules allow hold every turn, with the standard swap semantics).

`state` carries the match state owned by `haipa-craft` and needed by the engine's search evaluation. It has one of three shapes:

`toj`:

```json
{"combo": 0, "b2b": false, "under_attack": 0}
```

`botris`:

```json
{"combo": 0, "b2b": false, "garbage": [0, 0], "multiplier": 1.0}
```

`garbage` is the two-slot botris garbage queue (slot 0 due now, slot 1 pending); `multiplier` is the piece-count attack multiplier from the production rules.

`io`:

```json
{"combo": 0, "b2b": 0, "garbage": [{"amount": 2, "delay": 1}], "multiplier": 1.0}
```

`b2b` is the io b2b chain counter. `garbage` is the ordered garbage queue, front first, at most 16 entries; each entry's `amount` and `delay` are bytes 0..=255. `multiplier` is the production rules multiplier.

Result:

```json
{"move": {"piece": "T", "hold": false, "cells": [[4, 0], [5, 0], [6, 0], [5, 1]], "spin": "none"}}
```

`move` is `null` when the engine finds no placeable landing (the seat tops out).

`piece` is the piece actually placed: the held piece after a swap, or `current` when `hold` is false. `hold` is true when the engine swaps the current piece into hold before placing. `cells` is the authoritative placement: four `[x, y]` occupied cell coordinates in board coordinates, sorted by `y` then `x`; cells are inside the 10x24 board, non-overlapping, and empty on the supplied board. `spin` is `none`, `mini`, or `full`: `toj` uses T-spin classification, `io` uses its spin classification, and `botris` reports `full` for an all-spin landing and `none` otherwise.

The client applies `cells` directly to its own board, clears full lines, adds garbage, and updates the match state. The client consumes its piece stream as follows: if `hold` is false it advances one piece; if `hold` is true and hold was empty it holds the old current piece and advances two queue pieces (the new current is the first queue piece); if `hold` is true and hold was occupied it puts the old current piece into hold and advances one queue piece (the piece placed is the old hold piece). The client validates that `piece` matches this expectation.

`move` requires a preceding `configure` on the same connection; otherwise it returns `not_configured`. A seat lives on its connection, and dropping the process releases it.

### Engine process behaviour

The process reads stdin until EOF, answers one frame per line, flushes every response, and exits 0 on EOF. A malformed JSON line receives an `invalid_json` error with `id: null` and does not terminate the process. A request with a wrong `id` type or missing required fields receives `invalid_request`. Engine exceptions are caught per request and returned as `internal_error` while the process stays alive. On stdout EOF the process exits.

## Connect protocol (`haipa-connect` v1)

`haipa-craft tune --listen` and `haipa-craft compare --listen` start a host. `haipa-craft connect <address>` starts a helper. The host and helper communicate over TCP using newline-delimited JSON with the same request/response envelope as the engine protocol. The host protocol version is `1`; it replaces the retired Go `net/rpc` protocol and is intentionally not wire-compatible with it.

Methods:

- `probe` with params `{}` returns `{"version": 1, "platform": "toj", "fingerprint": "0123456789abcdef", "stopped": false}`. It may be called before `hello` and while the host is stopping.
- `hello` with params `{"version": 1, "workers": N, "platform": "toj", "fingerprint": "..."}` returns the same shape as `probe`. The host requires `version == 1`, `workers` in 1..=256, the host's platform, and the host's fingerprint. A mismatch is a protocol error and the helper treats it as fatal. A successful `hello` registers the connection as a worker session.
- `work` with params `{"count": N}` returns `{"stop": false, "wait": false, "jobs": []}`. If the host is closing, `stop` is true and `jobs` is empty. If fewer than `count` matches are queued, the host returns what is available with `wait` true when none were available and false otherwise. Each job is `{"id": u64, "platform": "toj", "theta_first": [..], "theta_second": [..], "seed_first": u64, "seed_second": u64, "options": MatchOptions}` plus an optional `"label"` string used only for display and optional `"engine_first"`/`"engine_second"` fields set to `"secondary"` when that seat uses the secondary engine binary; omitted fields mean `"primary"`. Dispatched jobs are owned by the connection until submitted or until it disconnects.
- `submit` with params `{"outcome": {"id": u64, "local": false, "result": MatchResult | null, "error": string | null}}` returns `{"stop": bool}`. Exactly one of `result` and `error` is non-null. Outcomes for jobs the host no longer tracks are ignored. `local` is informational and always false from helpers.

`MatchOptions` is the JSON form of the Rust match options: `moves`, `budget`, `maxdepth` (with defaults 3600, 100, 6) and optional per-seat overrides `budget_first`, `budget_second`, `maxdepth_first`, `maxdepth_second`, `sigma_first`, `sigma_second`, `peak_first`, `peak_second`, `halt_first`, `halt_second`, `tt_bits_first`, `tt_bits_second`; absent or null optional values mean the platform engine default. `MatchResult` is `{"first": PlayerResult, "second": PlayerResult}` with each result `{"attack": u64, "raw_attack": u64, "clear": u64, "moves": u64, "dead": bool}`.

The helper probes first, learns the host platform, verifies the host protocol version, computes its own fingerprint for that platform, and refuses to join on a mismatch. The fingerprint is the 16-digit lowercase hex FNV-1a digest computed from mirror self-play matches of the platform production theta with budget 100, maxdepth 6, seed 1 and seed stream pairs `mixed_seed(1, 2*i)` / `mixed_seed(1, 2*i+1)`, stopping once both players' total placements plus deaths reaches 100, mixing per player in seat order `attack`, `clear`, `moves`, `dead`. The hash uses offset basis `1469598103934665603` and prime `1099511628211`, matching the historical haipa connect fingerprint definition. Since matches now run in `haipa-craft` against the stdio engine service, the fingerprint covers both the Rust rules/match simulation and the engine build. When a host or helper is configured with two distinct engine binaries, the fingerprint combines the two single-engine digests in order by mixing each 64-bit digest into a fresh FNV-1a state; with one engine binary the single-engine digest is used unchanged.

The host dispatches queued matches to connected helpers, runs local reserve workers, requeues in-flight matches when a helper disconnects, and shadows slow delegated matches locally when the local pool is idle. At-most-once accounting is enforced under the host's single state lock: a job completes once, whether a helper or a local/shadow worker wins first. That lock and condition-variable implementation detail is specified in `src/connect/`.
