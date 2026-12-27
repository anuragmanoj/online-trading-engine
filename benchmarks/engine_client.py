"""Thin zero-dependency Python subprocess client for the NDJSON trading engine CLI."""
from __future__ import annotations

import json
import os
import select
import subprocess
import threading
import time
from collections import deque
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
        timeout_s: float = 10.0,
    ) -> None:
        self.binary = Path(binary)
        self.timeout_s = timeout_s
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
        self._proc: subprocess.Popen[bytes] | None = None
        self._stdout_buf = bytearray()
        self._stderr_tail: deque[bytes] = deque(maxlen=64)
        self._stderr_thread: threading.Thread | None = None

    def __enter__(self) -> EngineClient:
        self._stdout_buf.clear()
        self._stderr_tail.clear()
        self._proc = subprocess.Popen(
            self.args,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
        )
        if self._proc.stderr is not None:
            stderr_pipe = self._proc.stderr

            def _drain_stderr() -> None:
                while True:
                    chunk = stderr_pipe.read(4096)
                    if not chunk:
                        break
                    self._stderr_tail.append(chunk)

            self._stderr_thread = threading.Thread(target=_drain_stderr, daemon=True)
            self._stderr_thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

    def _stderr_text(self) -> str:
        return b"".join(self._stderr_tail).decode("utf-8", errors="replace").strip()

    def close(self) -> None:
        proc = self._proc
        if proc is None:
            return
        try:
            if proc.stdin is not None and not proc.stdin.closed:
                proc.stdin.close()
            try:
                proc.wait(timeout=min(self.timeout_s, 10.0))
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5.0)
        finally:
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                if stream is not None and not stream.closed:
                    stream.close()
            if self._stderr_thread is not None:
                self._stderr_thread.join(timeout=1.0)
                self._stderr_thread = None
            self._proc = None

    def _read_line_timeout(self) -> bytes:
        proc = self._proc
        if proc is None or proc.stdout is None:
            raise RuntimeError("EngineClient is not started")
        fd = proc.stdout.fileno()
        deadline = time.monotonic() + self.timeout_s
        while True:
            nl = self._stdout_buf.find(b"\n")
            if nl != -1:
                line = bytes(self._stdout_buf[: nl + 1])
                del self._stdout_buf[: nl + 1]
                return line
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                self.close()
                raise TimeoutError(f"engine response timed out after {self.timeout_s}s")
            ready, _, _ = select.select([fd], [], [], remaining)
            if not ready:
                self.close()
                raise TimeoutError(f"engine response timed out after {self.timeout_s}s")
            chunk = os.read(fd, 65536)
            if not chunk:
                return b""
            self._stdout_buf.extend(chunk)

    def send_raw(self, payload: dict[str, Any]) -> dict[str, Any]:
        proc = self._proc
        if proc is None or proc.stdin is None or proc.stdout is None:
            raise RuntimeError("EngineClient is not started")
        data = (json.dumps(payload, separators=(",", ":")) + "\n").encode("utf-8")
        proc.stdin.write(data)
        proc.stdin.flush()
        line = self._read_line_timeout()
        if not line:
            raise RuntimeError(f"engine exited unexpectedly: {self._stderr_text()}")
        return json.loads(line.decode("utf-8"))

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
    timeout_s: float = 60.0,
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
        timeout=timeout_s,
        check=True,
    )
    return proc.stdout.splitlines()
