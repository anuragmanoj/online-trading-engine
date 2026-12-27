# online-trading-engine

> **DISCLAIMER — PAPER / SIMULATION ONLY:** This repository is a strictly offline, deterministic simulation engine for research, testing, and benchmarking. It contains **no** broker integrations, **no** network clients, **no** credential handling, and **no** live trading capability. Any order with `paper: false` (or missing/non-boolean `paper`) fails closed immediately with `LiveExecutionForbiddenError` at both deserialization and `Engine::submit()`.

Zero-dependency Rust 2021 (`std` only, `#![forbid(unsafe_code)]`) L3 price-time priority matching engine, pre-trade risk guard, multi-market session calendar (NYSE/NASDAQ with 1987–2006 & 2007+ DST, standard holidays, and 13:00 ET early closes; NSE/BSE with fixed holidays), VWAP/PnL ledger, and streaming NDJSON CLI.

## Safety & Invariants
- **Paper-only guard:** `paper == true` required on every order; `false`, missing, or non-boolean fails closed with `LiveExecutionForbiddenError`.
- **Fixed-point math:** `FixedDec(i128)` scaled by `10^8` with checked operations and 256-bit intermediate restoring division (zero `f64`/`f32` in money, price, quantity, or PnL).
- **Pre-trade risk:** Persistent `kill_switch` (preserved across `reset`, blocks new orders, allows cancels), `max_order_notional`, `max_symbol_position`, and `daily_loss_limit`.
- **Exact conservation:** `cash + sum(cost_basis) - realized_pnl == initial_cash` across every fill, reduction, and long/short flip.
- **Calendar limits:** Pure integer UTC rules cover standard fixed/nth-weekday US holidays, 13:00 ET early closes (Black Friday, Christmas Eve, July 3), and fixed India holidays; lunar/variable exchange holidays require external overrides.

## Architecture
```text
src/
  lib.rs        # Public exports, Order, Fill, Side, OrderKind, StpPolicy, SymbolId
  decimal.rs    # FixedDec (i128, 10^8 scale), checked ops, 256-bit mul_div
  error.rs      # EngineError & RiskViolation
  calendar.rs   # NYSE/NASDAQ (DST + holidays + early closes) and NSE/BSE checks
  risk.rs       # Persistent kill switch & pre-trade caps
  book.rs       # L3 BTreeMap + VecDeque + OrderSlot arena with free list & STP
  ledger.rs     # Per-account cash, VWAP cost basis, PnL, undo-log atomicity, SHA-256
  engine.rs     # Orchestrator with monotonic ts_ns & canonical state snapshots
  json.rs       # Hand-rolled JSON parser/serializer (no serde, no f64 decimals)
  main.rs       # Streaming stdin/stdout NDJSON CLI
benchmarks/
  engine_client.py  # Pipe-safe Python subprocess client with stderr drain & timeouts
  bench.py          # Pure-Python bisect/deque baseline + Rust CLI parity harness
```

## NDJSON Protocol
```json
{"cmd":"submit","id":1,"account_id":10,"symbol":"AAPL","side":"ask","kind":"limit","price":"150.25","qty":"10","ts_ns":1781532000000000000,"paper":true}
{"cmd":"cancel","id":1,"ts_ns":1781532000000001000}
{"cmd":"kill_switch","enabled":true}
{"cmd":"snapshot"}
{"cmd":"reset"}
```

CLI flags: `--market NYSE|NASDAQ|NSE|BSE`, `--stp none|cancel_newest|cancel_oldest`, `--initial-cash DEC`, `--max-order-notional DEC`, `--max-symbol-position DEC`, `--daily-loss-limit DEC`, `--no-calendar`, `--allow-non-monotonic-ts`, `--batch`.

## Benchmark Summary (50,000 Synthetic L3 Events)
See [`benchmarks/results/latest.md`](benchmarks/results/latest.md) and [`benchmarks/results/latest.json`](benchmarks/results/latest.json) for full machine-readable output.

- **Exact parity verified:** `canonical_match=true`, `sha256_match=true` (`83dad3a8f8af60ef11b5c7ea9070e63ddf8fa2eabf8edad4e96e8b843060586d`, 25,411 fills).
- **Methodology:** Pure-Python runs in-memory on pre-parsed dicts (no JSON codec, pipe IPC, calendar, or risk guards). Rust runs end-to-end as a subprocess over pipes including NDJSON parsing, NYSE DST calendar checks, pre-trade risk guards, atomic ledger accounting, and JSON serialization.

## Verification

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
python3 benchmarks/bench.py --orders 50000 --verify
```

## License

MIT — see `LICENSE`.
