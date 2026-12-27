# Benchmark Results (50,000 Synthetic L3 Events)

- **Environment:** `macOS-27.2.1-arm64-arm-64bit`, Python `3.12.7`
- **Workload:** seed `42`, 4 symbols (`AAPL`, `MSFT`, `NVDA`, `SPY`), 8 accounts, NYSE open UTC timestamps, `stp=cancel_newest`
- **Parity:** `canonical_match=True`, `sha256_match=True` (`83dad3a8f8af60ef11b5c7ea9070e63ddf8fa2eabf8edad4e96e8b843060586d`)

| Runner | Events | Elapsed (s) | Orders/sec | Mean (µs) | p50 (µs) | p99 (µs) | Fills |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Pure Python (`bisect`/`deque`, in-memory) | 50,000 | 0.0908 | 550,956.1 | 1.82 | 0.96 | 8.79 | 25,411 |
| Rust NDJSON CLI (`--batch`, subprocess) | 50,000 | 0.0887 | 563,414.4 | 1.77 | n/a | n/a | 25,411 |
| Rust Binary CLI (`--binary --batch`, subprocess) | 50,000 | 0.0391 | 1,278,702.9 | 0.78 | n/a | n/a | 25,411 |
| Rust Binary CLI (`--binary --bench-native`, subprocess wall) | 50,000 | 0.0382 | 1,309,250.4 | 0.76 | n/a | n/a | 25,411 |
| Rust In-Engine (`--binary --bench-native`, engine timer) | 50,000 | 0.01801 | 2,776,209.8 | 0.360 | n/a | n/a | 25,411 |
| Rust NDJSON CLI (interactive pipe RTT) | 5,000 | 0.0786 | 63,588.3 | 15.72 | 12.75 | 35.71 | sample |

- **Speedups vs pure Python (in-memory):** NDJSON `--batch` `1.02x` | Binary `--binary --batch` `2.32x` | Binary `--bench-native` subprocess `2.38x` | Rust in-engine matching `5.04x`

> **Methodology note:** The pure-Python baseline operates on pre-parsed in-memory dicts without wire decoding, pipe IPC, session-calendar checks, or pre-trade risk guards. All Rust modes enforce the NYSE DST session calendar, pre-trade risk checks, STP `cancel_newest`, and atomic ledger accounting, and produce byte-identical canonical state and SHA-256 digests. `--binary --bench-native` separates wire decoding (`decode_ns`) and process/pipe wall time from pure in-engine matching (`engine_elapsed_ns`).
