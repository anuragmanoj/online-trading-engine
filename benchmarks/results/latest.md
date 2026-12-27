# Benchmark Results (50,000 Synthetic L3 Events)

- **Environment:** `macOS-27.2.1-arm64-arm-64bit`, Python `3.12.7`
- **Workload:** seed `42`, 4 symbols (`AAPL`, `MSFT`, `NVDA`, `SPY`), 8 accounts, NYSE open UTC timestamps, `stp=cancel_newest`
- **Parity:** `canonical_match=True`, `sha256_match=True` (`83dad3a8f8af60ef11b5c7ea9070e63ddf8fa2eabf8edad4e96e8b843060586d`)

| Runner | Events | Elapsed (s) | Orders/sec | Mean (µs) | p50 (µs) | p99 (µs) | Fills |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Pure Python (`bisect`/`deque`, in-memory) | 50,000 | 0.0885 | 565,178.0 | 1.77 | 0.96 | 8.08 | 25,411 |
| Rust NDJSON CLI (`--batch`, subprocess) | 50,000 | 0.1522 | 328,493.6 | 3.04 | n/a | n/a | 25,411 |
| Rust Binary CLI (`--binary --batch`, subprocess) | 50,000 | 0.0496 | 1,008,423.7 | 0.99 | n/a | n/a | 25,411 |
| Rust Binary CLI (`--binary --bench-native`, subprocess wall) | 50,000 | 0.0441 | 1,134,928.9 | 0.88 | n/a | n/a | 25,411 |
| Rust In-Engine (`--binary --bench-native`, engine timer) | 50,000 | 0.01747 | 2,861,946.8 | 0.349 | n/a | n/a | 25,411 |
| Rust NDJSON CLI (interactive pipe RTT) | 5,000 | 0.0749 | 66,712.8 | 14.98 | 12.46 | 30.25 | sample |

- **Speedups vs pure Python (in-memory):** NDJSON `--batch` `0.58x` | Binary `--binary --batch` `1.78x` | Binary `--bench-native` subprocess `2.01x` | Rust in-engine matching `5.06x`

> **Methodology note:** The pure-Python baseline operates on pre-parsed in-memory dicts without wire decoding, pipe IPC, session-calendar checks, or pre-trade risk guards. All Rust modes enforce the NYSE DST session calendar, pre-trade risk checks, STP `cancel_newest`, and atomic ledger accounting, and produce byte-identical canonical state and SHA-256 digests. `--binary --bench-native` separates wire decoding (`decode_ns`) and process/pipe wall time from pure in-engine matching (`engine_elapsed_ns`).
