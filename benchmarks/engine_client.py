"""Thin zero-dependency Python subprocess client for the NDJSON trading engine CLI."""
from __future__ import annotations

import json
import subprocess
from pathlib import Path
from typing import Any


DEFAULT_BIN = Path(__file__).resolve().parent.parent / "target" / "release" / "online-trading-engine"


class EngineClient:
    """Manages an interactive paper-only `online-trading-engine` subprocess over pipes."""

    def __init__(
        self,
        binary: Path | str = DEFAULT_BIN,
        *,
        market: str = "NYSE",
        stp: str = "cancel_newest",
        initial_cash: str = "10000000",
        max_order_notional: str | None = None,
        max_symbol_position: str | None = None,
        daily_loss_limit: str | None = None,
        enforce_calendar: bool = True,
        batch: bool = False,
    ) -> None:
        self.binary = Path(binary)
        self.args = [
            str(self.binary),
            "--market",
            market,
            "--stp",
            stp,
            "--initial-cash",
            initial_cash,
        ]
        if max_order_notional is not None:
            self.args.extend(["--max-order-notional", max_order_notional])
        if max_symbol_position is not None:
            self.args.extend(["--max-symbol-position", max_symbol_position])
        if daily_loss_limit is not None:
            self.args.extend(["--daily-loss-limit", daily_loss_limit])
        if not enforce_calendar:
            self.args.append("--no-calendar")
        if batch:
            self.args.append("--batch")
        self._proc: subprocess.Popen[str] | None = None

    def __enter__(self) -> EngineClient:
        self._proc = subprocess.Popen(
            self.args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def close(self) -> None:
        if self._proc is None:
            return
        if self._proc.stdin is not None and not self._proc.stdin.closed:
            self._proc.stdin.close()
        self._proc.wait(timeout=10)
        self._proc = None

    def send_raw(self, payload: dict[str, Any]) -> dict[str, Any]:
        if self._proc is None or self._proc.stdin is None or self._proc.stdout is None:
            raise RuntimeError("EngineClient is not started")
        self._proc.stdin.write(json.dumps(payload, separators=(",", ":")) + "\n")
        self._proc.stdin.flush()
        line = self._proc.stdout.readline()
        if not line:
            stderr = self._proc.stderr.read() if self._proc.stderr else ""
            raise RuntimeError(f"engine exited unexpectedly: {stderr.strip()}")
        return json.loads(line)

    def submit(
        self,
        *,
        order_id: int,
        account_id: int = 1,
        symbol: str,
        side: str,
        kind: str = "limit",
        price: str,
        qty: str,
        ts_ns: int,
        paper: bool = True,
    ) -> dict[str, Any]:
        return self.send_raw(
            {
                "cmd": "submit",
                "id": order_id,
                "account_id": account_id,
                "symbol": symbol,
                "side": side,
                "kind": kind,
                "price": price,
                "qty": qty,
                "ts_ns": ts_ns,
                "paper": paper,
            }
        )

    def cancel(self, order_id: int, ts_ns: int | None = None) -> dict[str, Any]:
        msg: dict[str, Any] = {"cmd": "cancel", "id": order_id}
        if ts_ns is not None:
            msg["ts_ns"] = ts_ns
        return self.send_raw(msg)

    def snapshot(self) -> dict[str, Any]:
        return self.send_raw({"cmd": "snapshot"})

    def reset(self) -> dict[str, Any]:
        return self.send_raw({"cmd": "reset"})

    def kill_switch(self, enabled: bool) -> dict[str, Any]:
        return self.send_raw({"cmd": "kill_switch", "enabled": enabled})


def run_batch(
    commands_ndjson: str,
    *,
    binary: Path | str = DEFAULT_BIN,
    market: str = "NYSE",
    stp: str = "none",
    initial_cash: str = "10000000",
    enforce_calendar: bool = True,
) -> list[str]:
    """Runs an entire NDJSON stream through the CLI binary in batch mode."""
    cmd = [
        str(binary),
        "--market",
        market,
        "--stp",
        stp,
        "--initial-cash",
        initial_cash,
        "--batch",
    ]
    if not enforce_calendar:
        cmd.append("--no-calendar")
    proc = subprocess.run(
        cmd,
        input=commands_ndjson,
        text=True,
        capture_output=True,
        check=True,
    )
    return proc.stdout.splitlines()
