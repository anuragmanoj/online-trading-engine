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
  wire_bin.rs   # Fixed-width OTEB v1 binary wire codec (8B header + 80B frames)
  main.rs       # Streaming NDJSON, --binary, and --bench-native CLI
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

## Binary Wire Protocol (`--binary`, `OTEB` v1)
- **Header (8 bytes, little-endian):** `magic = "OTEB"` (`4B`), `version = 1` (`u16`), `frame_size = 80` (`u16`).
- **Frame (80 bytes, little-endian):** `tag` (`1=Submit`, `2=Cancel`, `3=Snapshot`, `4=Reset`, `5=KillSwitch`), `paper: u8` (`Submit` fails closed with `LiveExecutionForbiddenError` if `paper != 1`), `side`, `kind`, `flags`, `symbol_len`, `reserved[2]`, `id: u64`, `account_id: u64`, `ts_ns: u64`, `price_raw: i128`, `qty_raw: i128`, `symbol[16]`.
- Any malformed header, truncated frame, unknown tag, non-zero reserved/padding byte, or `i128::MIN` raw decimal fails closed immediately.

CLI flags: `--market NYSE|NASDAQ|NSE|BSE`, `--stp none|cancel_newest|cancel_oldest`, `--initial-cash DEC`, `--max-order-notional DEC`, `--max-symbol-position DEC`, `--daily-loss-limit DEC`, `--no-calendar`, `--allow-non-monotonic-ts`, `--batch`, `--binary`, `--bench-native`.

## Benchmark Summary (50,000 Synthetic L3 Events)
See [`benchmarks/results/latest.md`](benchmarks/results/latest.md) and [`benchmarks/results/latest.json`](benchmarks/results/latest.json) for full machine-readable output.

- **Exact parity verified:** `canonical_match=true`, `sha256_match=true` (`83dad3a8f8af60ef11b5c7ea9070e63ddf8fa2eabf8edad4e96e8b843060586d`, 25,411 fills) across Python, Rust NDJSON, Rust `--binary --batch`, and Rust `--binary --bench-native`.
- **Measured throughput (seed 42, 50,000 events):** Pure Python in-memory `565,178.0` orders/sec (`1.77 µs/event`), Rust NDJSON `--batch` `328,493.6` orders/sec (`0.58x`), Rust `--binary --batch` `1,008,423.7` orders/sec (`1.78x`), Rust `--binary --bench-native` subprocess `1,134,928.9` orders/sec (`2.01x`, wire decode `2.19 ms`), Rust in-engine L3 matching `2,861,946.8` orders/sec (`0.349 µs/event`, `5.06x`).
- **Methodology:** Pure-Python runs in-memory on pre-parsed dicts (no wire codec, pipe IPC, calendar, or risk guards). All Rust modes enforce NYSE DST calendar checks, pre-trade risk guards, STP `cancel_newest`, and atomic ledger accounting; `--binary --bench-native` reports exact integer `decode_ns` and `engine_elapsed_ns` separately from subprocess wall time.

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
