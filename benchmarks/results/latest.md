# Benchmark Results (50,000 Synthetic L3 Events)

- **Environment:** `macOS-27.2.1-arm64-arm-64bit`, Python `3.12.7`
- **Workload:** seed `42`, 4 symbols (`AAPL`, `MSFT`, `NVDA`, `SPY`), 8 accounts, NYSE open UTC timestamps, `stp=cancel_newest`
- **Parity:** `canonical_match=True`, `sha256_match=True` (`83dad3a8f8af60ef11b5c7ea9070e63ddf8fa2eabf8edad4e96e8b843060586d`)

| Runner | Events | Elapsed (s) | Orders/sec | p50 (µs) | p99 (µs) | Fills |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pure Python (`bisect`/`deque`) | 50,000 | 0.0794 | 629,346.4 | 0.92 | 7.42 | 25,411 |
| Rust NDJSON CLI (`--batch`) | 50,000 | 0.1536 | 325,500.0 | n/a | avg 3.07 | 25,411 |
| Rust NDJSON CLI (interactive pipe RTT) | 5,000 | 0.0863 | 57,950.2 | 14.79 | 32.00 | sample |

- **End-to-end subprocess batch speedup vs pure Python:** `0.52x`

> **Methodology note:** The pure-Python baseline operates on pre-parsed in-memory dicts without JSON decoding/encoding, pipe IPC, session-calendar checks, or pre-trade risk guards. The Rust runner executes end-to-end through `subprocess.run` over pipes including process spawn, NDJSON parsing, NYSE DST calendar validation, risk checks, L3 matching, atomic ledger updates, and JSON response serialization.
