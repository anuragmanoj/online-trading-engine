# Security Policy

## Scope & Simulation-Only Boundary

`online-trading-engine` is a strictly offline, deterministic **paper/simulation-only** matching and ledger engine:

- Zero external Rust dependencies (`[dependencies]` is empty; `std` only).
- `#![forbid(unsafe_code)]` enforced across both the library crate and binary entrypoint.
- No network clients, sockets, broker adapters, or credential loaders exist anywhere in the repository.
- Every order requires `paper: true` (NDJSON) or `paper == 1` (`OTEB` v1 binary framing). Any missing, non-boolean, or false value fails closed immediately with `LiveExecutionForbiddenError` at both deserialization and `Engine::submit()`.

## Hardening & DoS Bounds (v0.2)

- **Bounded NDJSON streaming:** `src/main.rs` reads at most `MAX_JSON_BYTES + 2` bytes per line (`64 KiB + 2`) without allocating unbounded heap buffers; oversized or invalid UTF-8 lines emit `ProtocolError` and drain safely to the next newline.
- **Bounded JSON parser:** `src/json.rs` enforces strict limits on nesting depth (`32`), total payload size (`64 KiB`), string length (`4096` bytes), numeric token length (`64` bytes), object keys (`64`), array elements (`1024`), duplicate keys, and scientific notation rejection.
- **Strict binary wire framing (`OTEB` v1):** `src/wire_bin.rs` validates fixed 8-byte headers and 80-byte frames, rejects unknown tags, non-zero reserved/padding bytes, truncated frames, and `i128::MIN` raw decimals.
- **Checked fixed-point arithmetic & atomic rollback:** `FixedDec(i128)` uses checked operations and 256-bit restoring division. `OrderBook` tracks high-magnitude resting orders so `Engine::submit()` snapshots and rolls back book state on any mid-submit or ledger settlement `ArithmeticOverflow`.

## Reporting a Vulnerability

If you discover a security or safety-invariant issue (panic on malformed input, arithmetic overflow, conservation drift, or paper-only bypass):

1. Do **not** open a public issue with exploit details for active vulnerabilities.
2. Report privately via GitHub Security Advisories on `anuragmanoj/online-trading-engine`.
3. Include a minimal deterministic reproduction (NDJSON stream, binary frame hex, or Rust unit test) and the expected vs. observed error code.
