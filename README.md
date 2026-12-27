# online-trading-engine

> **DISCLAIMER — PAPER / SIMULATION ONLY:** This repository is a strictly offline, deterministic simulation engine for research, testing, and benchmarking. It contains **no** broker integrations, **no** network clients, **no** credential handling, and **no** live trading capability. Any order with `paper: false` (or missing `paper`) is rejected immediately with `LiveExecutionForbiddenError`.

Zero-dependency Rust 2021 (`std` only, `#![forbid(unsafe_code)]`) L3 price-time priority matching engine, pre-trade risk guard, multi-market session calendar (NYSE/NASDAQ with DST, NSE/BSE), VWAP/PnL ledger, and streaming NDJSON CLI.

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
