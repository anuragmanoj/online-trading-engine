#![forbid(unsafe_code)]

use std::env;
use std::io::{self, BufRead, BufWriter, Write};
use std::process;
use std::str::FromStr;

use online_trading_engine::json::{
    format_cancel_ok, format_error, format_kill_switch_ok, format_reset_ok, format_snapshot_ok,
    format_submit_ok, parse_command, Command,
};
use online_trading_engine::{Engine, EngineConfig, FixedDec, Market, RiskConfig, StpPolicy};

fn parse_args() -> Result<(EngineConfig, bool), String> {
    let mut cfg = EngineConfig::default();
    let mut batch = false;
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--market" => {
                let val = args.next().ok_or("missing value for --market")?;
                cfg.market = Market::parse_str(&val).map_err(|e| e.to_string())?;
            }
            "--stp" => {
                let val = args.next().ok_or("missing value for --stp")?;
                cfg.stp_policy = StpPolicy::parse_str(&val).map_err(|e| e.to_string())?;
            }
            "--initial-cash" => {
                let val = args.next().ok_or("missing value for --initial-cash")?;
                cfg.default_initial_cash = FixedDec::from_str(&val).map_err(|e| e.to_string())?;
            }
            "--max-order-notional" => {
                let val = args
                    .next()
                    .ok_or("missing value for --max-order-notional")?;
                cfg.risk.max_order_notional =
                    FixedDec::from_str(&val).map_err(|e| e.to_string())?;
            }
            "--max-symbol-position" => {
                let val = args
                    .next()
                    .ok_or("missing value for --max-symbol-position")?;
                cfg.risk.max_symbol_position =
                    FixedDec::from_str(&val).map_err(|e| e.to_string())?;
            }
            "--daily-loss-limit" => {
                let val = args.next().ok_or("missing value for --daily-loss-limit")?;
                cfg.risk.daily_loss_limit = FixedDec::from_str(&val).map_err(|e| e.to_string())?;
            }
            "--no-calendar" => cfg.enforce_calendar = false,
            "--allow-non-monotonic-ts" => cfg.enforce_monotonic_ts = false,
            "--batch" => batch = true,
            "--help" | "-h" => {
                eprintln!(
                    "online-trading-engine (paper/simulation only)\n\
                     Flags: --market NYSE|NASDAQ|NSE|BSE --stp none|cancel_newest|cancel_oldest \
                     --initial-cash DEC --max-order-notional DEC --max-symbol-position DEC \
                     --daily-loss-limit DEC --no-calendar --allow-non-monotonic-ts --batch"
                );
                process::exit(0);
            }
            other => return Err(format!("unknown flag: {other}")),
        }
    }
    cfg.risk = RiskConfig::new(
        cfg.risk.max_order_notional,
        cfg.risk.max_symbol_position,
        cfg.risk.daily_loss_limit,
    )
    .map_err(|e| e.to_string())?;
    Ok((cfg, batch))
}

fn main() {
    let (cfg, batch) = match parse_args() {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("error: {msg}");
            process::exit(2);
        }
    };

    let mut engine = Engine::new(cfg);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = BufWriter::with_capacity(64 * 1024, stdout.lock());
    let mut line = String::new();

    loop {
        line.clear();
        let bytes = match reader.read_line(&mut line) {
            Ok(n) => n,
            Err(e) => {
                eprintln!("stdin read error: {e}");
                process::exit(1);
            }
        };
        if bytes == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let mut should_flush = !batch;
        let response = match parse_command(trimmed) {
            Ok(Command::Submit(order)) => match engine.submit(&order) {
                Ok(outcome) => format_submit_ok(&outcome, engine.seq()),
                Err(err) => format_error(&err),
            },
            Ok(Command::Cancel { id, ts_ns }) => match engine.cancel(id, ts_ns) {
                Ok(qty) => format_cancel_ok(id, qty),
                Err(err) => format_error(&err),
            },
            Ok(Command::Snapshot) => {
                should_flush = true;
                format_snapshot_ok(&engine.snapshot())
            }
            Ok(Command::Reset) => {
                engine.reset();
                format_reset_ok(engine.risk().is_kill_switch_active())
            }
            Ok(Command::KillSwitch { enabled }) => {
                engine.set_kill_switch(enabled);
                format_kill_switch_ok(enabled)
            }
            Err(err) => format_error(&err),
        };

        if let Err(e) = writeln!(writer, "{response}") {
            eprintln!("stdout write error: {e}");
            process::exit(1);
        }
        if should_flush {
            if let Err(e) = writer.flush() {
                eprintln!("stdout flush error: {e}");
                process::exit(1);
            }
        }
    }
    let _ = writer.flush();
}
