"""Reproducible L3 matching benchmark comparing pure-Python bisect/deque vs Rust NDJSON CLI."""
from __future__ import annotations

import argparse
import bisect
import hashlib
import json
import math
import platform
import random
import subprocess
import sys
import time
from collections import deque
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from engine_client import DEFAULT_BIN, EngineClient

SCALE = 100_000_000
SYMBOLS = ("AAPL", "MSFT", "NVDA", "SPY")
NYSE_OPEN_TS_NS = 1_781_532_000_000_000_000  # 2026-06-15T14:00:00Z (EDT 10:00)
DEFAULT_INITIAL_CASH = 10_000_000 * SCALE


def trunc_div(a: int, b: int) -> int:
    """Integer division truncating toward zero (matches Rust i128 `/` semantics)."""
    sign = -1 if (a < 0) ^ (b < 0) else 1
    return sign * (abs(a) // abs(b))


def dec_mul(a: int, b: int) -> int:
    return trunc_div(a * b, SCALE)


def dec_mul_div(a: int, b: int, den: int) -> int:
    return trunc_div(a * b, den)


def fmt_dec(raw: int) -> str:
    neg = raw < 0
    mag = -raw if neg else raw
    whole, frac = divmod(mag, SCALE)
    prefix = "-" if neg else ""
    if frac == 0:
        return f"{prefix}{whole}"
    frac_s = f"{frac:08d}".rstrip("0")
    return f"{prefix}{whole}.{frac_s}"


@dataclass
class PyOrder:
    order_id: int
    account_id: int
    side: str
    price: int
    qty: int
    active: bool = True


@dataclass
class PyLevel:
    total_qty: int = 0
    queue: deque[PyOrder] = field(default_factory=deque)


@dataclass
class PyPosition:
    qty: int = 0
    cost_basis: int = 0
    realized_pnl: int = 0


@dataclass
class PyAccount:
    initial_cash: int
    cash: int
    realized_pnl: int = 0
    positions: dict[str, PyPosition] = field(default_factory=dict)


class PyBook:
    """Pure-Python L3 FIFO book using `bisect` sorted price keys and `deque` queues."""

    def __init__(self, symbol: str) -> None:
        self.symbol = symbol
        self.bid_prices: list[int] = []  # ascending; best bid is last element
        self.ask_prices: list[int] = []  # ascending; best ask is index 0
        self.bids: dict[int, PyLevel] = {}
        self.asks: dict[int, PyLevel] = {}
        self.orders: dict[int, PyOrder] = {}

    def _insert_level(self, side: str, price: int) -> PyLevel:
        if side == "bid":
            lvl = self.bids.get(price)
            if lvl is None:
                lvl = PyLevel()
                self.bids[price] = lvl
                bisect.insort(self.bid_prices, price)
            return lvl
        lvl = self.asks.get(price)
        if lvl is None:
            lvl = PyLevel()
            self.asks[price] = lvl
            bisect.insort(self.ask_prices, price)
        return lvl

    def _remove_level(self, side: str, price: int) -> None:
        if side == "bid":
            self.bids.pop(price, None)
            idx = bisect.bisect_left(self.bid_prices, price)
            if idx < len(self.bid_prices) and self.bid_prices[idx] == price:
                self.bid_prices.pop(idx)
        else:
            self.asks.pop(price, None)
            idx = bisect.bisect_left(self.ask_prices, price)
            if idx < len(self.ask_prices) and self.ask_prices[idx] == price:
                self.ask_prices.pop(idx)

    @staticmethod
    def _crosses(side: str, kind: str, limit_price: int, resting_price: int) -> bool:
        if kind == "market" and limit_price == 0:
            return True
        return resting_price <= limit_price if side == "bid" else resting_price >= limit_price

    def cancel(self, order_id: int) -> int:
        o = self.orders.pop(order_id, None)
        if o is None:
            return -1
        canceled = o.qty
        o.active = False
        o.qty = 0
        levels = self.bids if o.side == "bid" else self.asks
        lvl = levels.get(o.price)
        if lvl is not None:
            lvl.total_qty -= canceled
            while lvl.queue and not lvl.queue[0].active:
                lvl.queue.popleft()
            if lvl.total_qty == 0 or not lvl.queue:
                self._remove_level(o.side, o.price)
        return canceled

    def submit(
        self,
        order_id: int,
        account_id: int,
        side: str,
        kind: str,
        price: int,
        qty: int,
        seq_ref: list[int],
    ) -> tuple[list[tuple[int, int, str, int, int]], list[int]]:
        remaining = qty
        fills: list[tuple[int, int, str, int, int]] = []
        exhausted_ids: list[int] = []
        cancel_incoming = False
        opp_side = "ask" if side == "bid" else "bid"
        opp_prices = self.ask_prices if side == "bid" else self.bid_prices
        opp_levels = self.asks if side == "bid" else self.bids

        while remaining > 0 and opp_prices:
            resting_price = opp_prices[0] if side == "bid" else opp_prices[-1]
            if not self._crosses(side, kind, price, resting_price):
                break
            lvl = opp_levels[resting_price]
            while lvl.queue and not lvl.queue[0].active:
                lvl.queue.popleft()
            if not lvl.queue:
                self._remove_level(opp_side, resting_price)
                continue
            maker = lvl.queue[0]
            if maker.account_id == account_id:
                cancel_incoming = True
                break
            fill_qty = remaining if remaining < maker.qty else maker.qty
            remaining -= fill_qty
            maker.qty -= fill_qty
            lvl.total_qty -= fill_qty
            seq_ref[0] += 1
            fills.append((maker.account_id, account_id, side, resting_price, fill_qty))
            if maker.qty == 0:
                maker.active = False
                lvl.queue.popleft()
                self.orders.pop(maker.order_id, None)
                exhausted_ids.append(maker.order_id)
            if lvl.total_qty == 0 or not lvl.queue:
                self._remove_level(opp_side, resting_price)

        if not cancel_incoming and remaining > 0 and kind == "limit":
            new_o = PyOrder(order_id, account_id, side, price, remaining, True)
            self.orders[order_id] = new_o
            lvl = self._insert_level(side, price)
            lvl.total_qty += remaining
            lvl.queue.append(new_o)
        return fills, exhausted_ids


class PyEngine:
    """Reference pure-Python engine matching Rust's STP `cancel_newest`, ledger, and hash."""

    def __init__(self, initial_cash: int = DEFAULT_INITIAL_CASH) -> None:
        self.initial_cash = initial_cash
        self.books: dict[str, PyBook] = {}
        self.order_to_symbol: dict[int, str] = {}
        self.accounts: dict[int, PyAccount] = {}
        self.mark_prices: dict[str, int] = {}
        self.seq_ref = [0]
        self.fill_count = 0

    def _apply_leg(self, account_id: int, symbol: str, side: str, qty: int, price: int) -> None:
        acct = self.accounts.get(account_id)
        if acct is None:
            acct = PyAccount(self.initial_cash, self.initial_cash)
            self.accounts[account_id] = acct
        pos = acct.positions.get(symbol)
        if pos is None:
            pos = PyPosition()
            acct.positions[symbol] = pos

        signed_qty = qty if side == "bid" else -qty
        same_dir = pos.qty == 0 or ((pos.qty > 0) == (signed_qty > 0))
        if same_dir:
            leg_notional = dec_mul(qty, price)
            signed_notional = leg_notional if side == "bid" else -leg_notional
            acct.cash -= signed_notional
            pos.qty += signed_qty
            pos.cost_basis += signed_notional
            return

        abs_pos = abs(pos.qty)
        close_qty = qty if qty < abs_pos else abs_pos
        open_qty = qty - close_qty
        close_notional = dec_mul(close_qty, price)
        if close_qty == abs_pos:
            released = pos.cost_basis
        else:
            released = dec_mul_div(pos.cost_basis, close_qty, abs_pos)

        if side == "bid":
            cash_delta = -close_notional
            realized_delta = -close_notional - released
            qty_delta = close_qty
        else:
            cash_delta = close_notional
            realized_delta = close_notional - released
            qty_delta = -close_qty

        acct.cash += cash_delta
        acct.realized_pnl += realized_delta
        pos.realized_pnl += realized_delta
        pos.cost_basis -= released
        pos.qty += qty_delta

        if open_qty > 0:
            open_notional = dec_mul(open_qty, price)
            if side == "bid":
                acct.cash -= open_notional
                pos.qty = open_qty
                pos.cost_basis = open_notional
            else:
                acct.cash += open_notional
                pos.qty = -open_qty
                pos.cost_basis = -open_notional

    def process(self, event: dict[str, Any]) -> None:
        cmd = event["cmd"]
        if cmd == "cancel":
            oid = event["id"]
            sym = self.order_to_symbol.pop(oid, None)
            if sym is not None:
                self.books[sym].cancel(oid)
            return
        if cmd != "submit":
            return
        sym = event["symbol"]
        book = self.books.get(sym)
        if book is None:
            book = PyBook(sym)
            self.books[sym] = book
        oid = event["id"]
        price_raw = event["_price_raw"]
        qty_raw = event["_qty_raw"]
        fills, exhausted_ids = book.submit(
            oid, event["account_id"], event["side"], event["kind"], price_raw, qty_raw, self.seq_ref
        )
        for maker_acct, taker_acct, taker_side, f_price, f_qty in fills:
            buy_acct, sell_acct = (
                (taker_acct, maker_acct) if taker_side == "bid" else (maker_acct, taker_acct)
            )
            self._apply_leg(buy_acct, sym, "bid", f_qty, f_price)
            self._apply_leg(sell_acct, sym, "ask", f_qty, f_price)
            self.mark_prices[sym] = f_price
            self.fill_count += 1
        for dead_id in exhausted_ids:
            self.order_to_symbol.pop(dead_id, None)
        if oid in book.orders:
            self.order_to_symbol[oid] = sym

    def canonical_state(self) -> str:
        lines = [f"seq={self.seq_ref[0]}|fills={self.fill_count}|cash_default={self.initial_cash}"]
        for sym in sorted(self.books):
            book = self.books[sym]
            last_raw = self.mark_prices.get(sym)
            lines.append(f"SYM:{sym}|last={'none' if last_raw is None else last_raw}")
            for p in reversed(book.bid_prices):
                lvl = book.bids[p]
                live = [o for o in lvl.queue if o.active]
                if live:
                    items = ",".join(f"{o.order_id}:{o.account_id}:{o.qty}" for o in live)
                    lines.append(f"BID:{p}:{lvl.total_qty}:[{items}]")
            for p in book.ask_prices:
                lvl = book.asks[p]
                live = [o for o in lvl.queue if o.active]
                if live:
                    items = ",".join(f"{o.order_id}:{o.account_id}:{o.qty}" for o in live)
                    lines.append(f"ASK:{p}:{lvl.total_qty}:[{items}]")
        for acct_id in sorted(self.accounts):
            acct = self.accounts[acct_id]
            lines.append(f"ACCT:{acct_id}|cash={acct.cash}|realized={acct.realized_pnl}")
            for sym in sorted(acct.positions):
                pos = acct.positions[sym]
                lines.append(f"POS:{sym}:{pos.qty}:{pos.cost_basis}:{pos.realized_pnl}")
        return "\n".join(lines) + "\n"


def generate_events(n_events: int, seed: int = 42) -> list[dict[str, Any]]:
    rng = random.Random(seed)
    events: list[dict[str, Any]] = []
    live_ids: list[int] = []
    next_id = 1
    base_prices = {"AAPL": 18500, "MSFT": 42000, "NVDA": 12500, "SPY": 54000}

    for i in range(n_events):
        ts_ns = NYSE_OPEN_TS_NS + i * 1_000
        roll = rng.random()
        if live_ids and roll < 0.22:
            pick = rng.randrange(len(live_ids))
            oid = live_ids.pop(pick)
            events.append({"cmd": "cancel", "id": oid, "ts_ns": ts_ns})
            continue
        sym = SYMBOLS[rng.randrange(len(SYMBOLS))]
        acct = 1 + rng.randrange(8)
        side = "bid" if rng.random() < 0.5 else "ask"
        cents = base_prices[sym] + rng.randint(-40, 40)
        price_raw = cents * (SCALE // 100)
        qty_raw = rng.randint(1, 25) * SCALE
        kind = "limit"
        if roll > 0.94:
            kind = "market"
            price_raw = 0
        elif roll > 0.86:
            kind = "ioc"
        oid = next_id
        next_id += 1
        if kind == "limit":
            live_ids.append(oid)
            if len(live_ids) > 2000:
                live_ids.pop(0)
        events.append(
            {
                "cmd": "submit",
                "id": oid,
                "account_id": acct,
                "symbol": sym,
                "side": side,
                "kind": kind,
                "price": fmt_dec(price_raw),
                "qty": fmt_dec(qty_raw),
                "ts_ns": ts_ns,
                "paper": True,
                "_price_raw": price_raw,
                "_qty_raw": qty_raw,
            }
        )
    return events


def to_ndjson(events: list[dict[str, Any]]) -> str:
    lines: list[str] = []
    for ev in events:
        if ev["cmd"] == "cancel":
            lines.append(json.dumps(ev, separators=(",", ":")))
        else:
            pub = {k: v for k, v in ev.items() if not k.startswith("_")}
            lines.append(json.dumps(pub, separators=(",", ":")))
    lines.append('{"cmd":"snapshot"}')
    return "\n".join(lines) + "\n"


def pct(sorted_vals: list[float], p: float) -> float:
    if not sorted_vals:
        return 0.0
    idx = min(len(sorted_vals) - 1, math.ceil((p / 100.0) * len(sorted_vals)) - 1)
    return round(sorted_vals[max(0, idx)], 2)


def run_python_baseline(events: list[dict[str, Any]]) -> tuple[dict[str, Any], str, str]:
    eng = PyEngine()
    lat_us: list[float] = []
    t0 = time.perf_counter()
    for ev in events:
        s = time.perf_counter()
        eng.process(ev)
        lat_us.append((time.perf_counter() - s) * 1_000_000.0)
    elapsed_s = time.perf_counter() - t0
    lat_us.sort()
    canon = eng.canonical_state()
    digest = hashlib.sha256(canon.encode("utf-8")).hexdigest()
    metrics = {
        "events": len(events),
        "elapsed_s": round(elapsed_s, 4),
        "orders_per_sec": round(len(events) / elapsed_s, 1),
        "fills": eng.fill_count,
        "p50_us": pct(lat_us, 50),
        "p95_us": pct(lat_us, 95),
        "p99_us": pct(lat_us, 99),
        "max_us": pct(lat_us, 100),
        "state_hash": digest,
    }
    return metrics, canon, digest


def run_rust_batch(ndjson: str, n_events: int, binary: Path) -> tuple[dict[str, Any], str, str]:
    cmd = [
        str(binary),
        "--market",
        "NYSE",
        "--stp",
        "cancel_newest",
        "--initial-cash",
        "10000000",
        "--batch",
    ]
    t0 = time.perf_counter()
    proc = subprocess.run(cmd, input=ndjson, text=True, capture_output=True, timeout=60.0, check=True)
    elapsed_s = time.perf_counter() - t0
    lines = proc.stdout.splitlines()
    snap = json.loads(lines[-1])
    canon = snap["canonical"]
    digest = snap["state_hash"]
    metrics = {
        "events": n_events,
        "elapsed_s": round(elapsed_s, 4),
        "orders_per_sec": round(n_events / elapsed_s, 1),
        "fills": snap["fill_count"],
        "avg_us_per_event": round((elapsed_s / n_events) * 1_000_000.0, 2),
        "state_hash": digest,
    }
    return metrics, canon, digest


def run_rust_interactive_rtt(events: list[dict[str, Any]], binary: Path) -> dict[str, Any]:
    lat_us: list[float] = []
    with EngineClient(binary, market="NYSE", stp="cancel_newest", initial_cash="10000000") as cli:
        t0 = time.perf_counter()
        for ev in events:
            payload = {k: v for k, v in ev.items() if not k.startswith("_")}
            s = time.perf_counter()
            resp = cli.send_raw(payload)
            lat_us.append((time.perf_counter() - s) * 1_000_000.0)
            if not resp.get("ok") and resp.get("error") != "OrderNotFound":
                raise RuntimeError(f"unexpected interactive error: {resp}")
        elapsed_s = time.perf_counter() - t0
    lat_us.sort()
    return {
        "events": len(events),
        "elapsed_s": round(elapsed_s, 4),
        "orders_per_sec": round(len(events) / elapsed_s, 1),
        "p50_us": pct(lat_us, 50),
        "p95_us": pct(lat_us, 95),
        "p99_us": pct(lat_us, 99),
        "max_us": pct(lat_us, 100),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Benchmark Python L3 baseline vs Rust NDJSON CLI.")
    parser.add_argument("--orders", type=int, default=50000)
    parser.add_argument("--rtt-sample", type=int, default=5000)
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--binary", type=Path, default=DEFAULT_BIN)
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--write-results", action="store_true")
    args = parser.parse_args()

    if not args.binary.exists():
        print(f"error: release binary not found at {args.binary}; run `cargo build --release`", file=sys.stderr)
        sys.exit(2)

    events = generate_events(args.orders, seed=args.seed)
    ndjson = to_ndjson(events)

    py_metrics, py_canon, py_hash = run_python_baseline(events)
    rs_metrics, rs_canon, rs_hash = run_rust_batch(ndjson, args.orders, args.binary)
    rtt_sample = events[: min(args.rtt_sample, len(events))]
    rs_rtt = run_rust_interactive_rtt(rtt_sample, args.binary)

    speedup = round(rs_metrics["orders_per_sec"] / py_metrics["orders_per_sec"], 2)
    exact_match = (py_canon == rs_canon) and (py_hash == rs_hash)

    report = {
        "orders": args.orders,
        "seed": args.seed,
        "stp": "cancel_newest",
        "market": "NYSE",
        "environment": {
            "os": platform.platform(),
            "python": platform.python_version(),
        },
        "python_baseline": py_metrics,
        "rust_batch_subprocess": rs_metrics,
        "rust_interactive_rtt_sample": rs_rtt,
        "batch_speedup_vs_python": speedup,
        "canonical_match": py_canon == rs_canon,
        "sha256_match": py_hash == rs_hash,
    }

    print(json.dumps(report, indent=2))

    if args.verify and not exact_match:
        py_lines = py_canon.splitlines()
        rs_lines = rs_canon.splitlines()
        for idx, (a, b) in enumerate(zip(py_lines, rs_lines)):
            if a != b:
                print(f"Mismatch at line {idx}:\n  py: {a}\n  rs: {b}", file=sys.stderr)
                break
        print(f"Hash mismatch: py={py_hash} rs={rs_hash}", file=sys.stderr)
        sys.exit(1)

    if args.write_results:
        out_dir = Path(__file__).resolve().parent / "results"
        out_dir.mkdir(parents=True, exist_ok=True)
        (out_dir / "latest.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        md = (
            f"# Benchmark Results ({args.orders:,} Synthetic L3 Events)\n\n"
            f"- **Environment:** `{report['environment']['os']}`, Python `{report['environment']['python']}`\n"
            f"- **Workload:** seed `{args.seed}`, 4 symbols (`AAPL`, `MSFT`, `NVDA`, `SPY`), 8 accounts, NYSE open UTC timestamps, `stp=cancel_newest`\n"
            f"- **Parity:** `canonical_match={report['canonical_match']}`, `sha256_match={report['sha256_match']}` (`{rs_hash}`)\n\n"
            "| Runner | Events | Elapsed (s) | Orders/sec | Mean (µs) | p50 (µs) | p99 (µs) | Fills |\n"
            "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n"
            f"| Pure Python (`bisect`/`deque`) | {py_metrics['events']:,} | {py_metrics['elapsed_s']:.4f} | {py_metrics['orders_per_sec']:,.1f} | {round((py_metrics['elapsed_s'] / py_metrics['events']) * 1_000_000.0, 2):.2f} | {py_metrics['p50_us']:.2f} | {py_metrics['p99_us']:.2f} | {py_metrics['fills']:,} |\n"
            f"| Rust NDJSON CLI (`--batch`) | {rs_metrics['events']:,} | {rs_metrics['elapsed_s']:.4f} | {rs_metrics['orders_per_sec']:,.1f} | {rs_metrics['avg_us_per_event']:.2f} | n/a | n/a | {rs_metrics['fills']:,} |\n"
            f"| Rust NDJSON CLI (interactive pipe RTT) | {rs_rtt['events']:,} | {rs_rtt['elapsed_s']:.4f} | {rs_rtt['orders_per_sec']:,.1f} | {round((rs_rtt['elapsed_s'] / rs_rtt['events']) * 1_000_000.0, 2):.2f} | {rs_rtt['p50_us']:.2f} | {rs_rtt['p99_us']:.2f} | sample |\n\n"
            f"- **End-to-end subprocess batch speedup vs pure Python:** `{speedup}x`\n\n"
            "> **Methodology note:** The pure-Python baseline operates on pre-parsed in-memory dicts without JSON decoding/encoding, pipe IPC, session-calendar checks, or pre-trade risk guards. The Rust runner executes end-to-end through `subprocess.run` over pipes including process spawn, NDJSON parsing, NYSE DST calendar validation, risk checks, L3 matching, atomic ledger updates, and JSON response serialization.\n"
        )
        (out_dir / "latest.md").write_text(md, encoding="utf-8")


if __name__ == "__main__":
    main()
