# Architecture Decisions

## ADR-001: Zero-Dependency Rust 2021 Core
- **Status:** Accepted
- **Date:** 2026-12-27
- **Summary:** Build the entire matching, risk, calendar, ledger, and NDJSON engine using Rust 2021 standard library only (`[dependencies]` empty) with `#![forbid(unsafe_code)]`.
- **Rationale:** Eliminates supply-chain risk, guarantees zero network/broker/credential transitive crates, keeps release builds fast and reproducible, and ensures deterministic behavior.
- **Alternatives considered:** Using `serde`/`tokio`/`rust_decimal` (rejected to enforce zero external dependencies and strictly offline simulation).

## ADR-002: Fixed-Point `FixedDec(i128)` Arithmetic (`10^8` Scale)
- **Status:** Accepted
- **Date:** 2026-12-27
- **Summary:** Represent prices, quantities, notionals, cash, and PnL as signed 128-bit integers scaled by `10^8` with checked arithmetic, 256-bit restoring division for intermediate wide products, and truncate-toward-zero division.
- **Rationale:** Eliminates binary floating-point rounding drift and allows exact cash/cost-basis/realized-PnL conservation across Python and Rust replays.
- **Alternatives considered:** `f64` (rejected due to representation drift), arbitrary-precision BigInt (rejected due to heap allocation overhead on the hot path).

## ADR-003: Paper-Only Fail-Closed Guard
- **Status:** Accepted
- **Date:** 2026-12-27
- **Summary:** Every order requires `paper: true`; missing, non-boolean, or `false` values fail closed with `LiveExecutionForbiddenError` during both JSON parsing and `Engine::submit()`.
- **Rationale:** Prevents accidental live execution by construction; no broker adapters, HTTP clients, or credential loaders exist anywhere in the codebase.
- **Alternatives considered:** Runtime CLI flag (rejected because callers could misconfigure it).

## ADR-004: NDJSON Stdin/Stdout Protocol & Canonical Snapshot Hash
- **Status:** Accepted
- **Date:** 2026-12-27
- **Summary:** Expose engine commands (`submit`, `cancel`, `snapshot`, `reset`, `kill_switch`) via streaming line-delimited JSON on stdin/stdout with a deterministic pure-Rust FIPS 180-4 SHA-256 state hash.
- **Rationale:** Provides a language-agnostic subprocess boundary without sockets, ports, or serialization crates, enabling bit-exact cross-implementation verification against Python.
- **Alternatives considered:** Local TCP/gRPC server (rejected to preserve zero-network isolation and simplicity).

## ADR-005: `OrderSlot` Arena Free List, Generation Tags & Atomic Ledger Undo Log
- **Status:** Accepted
- **Date:** 2026-12-27
- **Summary:** Recycle canceled and exhausted arena slots via a `Vec<usize>` free list protected by monotonically incrementing generation tags; commit fill batches using a per-leg undo log (`apply_fills_atomic`) rather than cloning the full ledger.
- **Rationale:** Bounds arena growth under high cancel churn, prevents stale `VecDeque` tombstone aliasing even when order IDs are reused, and guarantees rollback atomicity with O(fills) work instead of O(accounts × symbols).
- **Alternatives considered:** Unbounded arena growth (rejected for memory churn) and full-`Ledger` clone per order (rejected after profiling showed unnecessary map copies on fills).

## ADR-006: Cross-Language Verification Harness & Honest Subprocess Measurement
- **Status:** Accepted
- **Date:** 2026-12-27
- **Summary:** Benchmark 50,000 synthetic L3 events in `benchmarks/bench.py` against a pure-Python `bisect`/`deque` reference engine using matching truncate-toward-zero fixed-point math, asserting byte-identical canonical state and SHA-256 digests, while reporting subprocess batch throughput separately from interactive pipe RTT.
- **Rationale:** Separates end-to-end IPC/JSON overhead from in-memory matching so published throughput and latency numbers reflect the actual boundary tested without apples-to-oranges claims.
- **Alternatives considered:** Stripping JSON/calendar/risk from the Rust benchmark binary (rejected because the CLI boundary is the shipped verification target).
