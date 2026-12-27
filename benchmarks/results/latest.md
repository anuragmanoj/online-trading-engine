# Benchmark Results (50,000 Synthetic L3 Events)

- **Environment:** `macOS-27.2.1-arm64-arm-64bit`, Python `3.12.7`
- **Workload:** seed `42`, 4 symbols (`AAPL`, `MSFT`, `NVDA`, `SPY`), 8 accounts, NYSE open UTC timestamps, `stp=cancel_newest`
- **Parity:** `canonical_match=True`, `sha256_match=True` (`83dad3a8f8af60ef11b5c7ea9070e63ddf8fa2eabf8edad4e96e8b843060586d`)

| Runner | Events | Elapsed (s) | Orders/sec | Mean (µs) | p50 (µs) | p99 (µs) | Fills |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Pure Python (`bisect`/`deque`) | 50,000 | 0.0849 | 588,673.6 | 1.70 | 0.96 | 8.12 | 25,411 |
| Rust NDJSON CLI (`--batch`) | 50,000 | 0.1966 | 254,284.9 | 3.93 | n/a | n/a | 25,411 |
| Rust NDJSON CLI (interactive pipe RTT) | 5,000 | 0.0867 | 57,638.1 | 17.34 | 14.25 | 42.13 | sample |

- **End-to-end subprocess batch speedup vs pure Python:** `0.43x`

> **Methodology note:** The pure-Python baseline operates on pre-parsed in-memory dicts without JSON decoding/encoding, pipe IPC, session-calendar checks, or pre-trade risk guards. The Rust runner executes end-to-end through `subprocess.run` over pipes including process spawn, NDJSON parsing, NYSE DST calendar validation, risk checks, L3 matching, atomic ledger updates, and JSON response serialization.
