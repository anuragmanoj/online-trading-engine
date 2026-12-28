#![forbid(unsafe_code)]

use std::env;
use std::io::{self, BufRead, BufReader, BufWriter, Cursor, Read, Write};
use std::process;
use std::str::FromStr;
use std::time::Instant;

use online_trading_engine::json::{
    format_cancel_ok, format_error, format_kill_switch_ok, format_reset_ok, format_snapshot_ok,
    format_submit_ok, json_escape, parse_command, Command, MAX_JSON_BYTES,
};
use online_trading_engine::wire_bin;
use online_trading_engine::{
    Engine, EngineConfig, EngineError, EngineSnapshot, FixedDec, Market, RiskConfig, StpPolicy,
};

struct CliOptions {
    cfg: EngineConfig,
    batch: bool,
    binary: bool,
    bench_native: bool,
}

fn parse_args() -> Result<CliOptions, String> {
    let mut cfg = EngineConfig::default();
    let mut batch = false;
    let mut binary = false;
    let mut bench_native = false;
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
            "--binary" => binary = true,
            "--bench-native" => bench_native = true,
            "--help" | "-h" => {
                eprintln!(
                    "online-trading-engine (paper/simulation only)\n\
                     Flags: --market NYSE|NASDAQ|NSE|BSE --stp none|cancel_newest|cancel_oldest \
                     --initial-cash DEC --max-order-notional DEC --max-symbol-position DEC \
                     --daily-loss-limit DEC --no-calendar --allow-non-monotonic-ts --batch \
                     --binary --bench-native"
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
    Ok(CliOptions {
        cfg,
        batch,
        binary,
        bench_native,
    })
}

fn dispatch_command(engine: &mut Engine, cmd: Command) -> (String, bool) {
    match cmd {
        Command::Submit(order) => {
            let resp = match engine.submit(&order) {
                Ok(outcome) => format_submit_ok(&outcome, engine.seq()),
                Err(err) => format_error(&err),
            };
            (resp, false)
        }
        Command::Cancel { id, ts_ns } => {
            let resp = match engine.cancel(id, ts_ns) {
                Ok(qty) => format_cancel_ok(id, qty),
                Err(err) => format_error(&err),
            };
            (resp, false)
        }
        Command::Snapshot => (format_snapshot_ok(&engine.snapshot()), true),
        Command::Reset => {
            engine.reset();
            (
                format_reset_ok(engine.risk().is_kill_switch_active()),
                false,
            )
        }
        Command::KillSwitch { enabled } => {
            engine.set_kill_switch(enabled);
            (format_kill_switch_ok(enabled), false)
        }
    }
}

fn write_line_io(writer: &mut impl Write, line: &str, flush: bool) -> io::Result<()> {
    writeln!(writer, "{line}")?;
    if flush {
        writer.flush()?;
    }
    Ok(())
}

fn write_line(writer: &mut impl Write, line: &str, flush: bool) {
    if let Err(e) = write_line_io(writer, line, flush) {
        eprintln!("stdout write/flush error: {e}");
        process::exit(1);
    }
}

fn fail_closed(writer: &mut impl Write, err: &EngineError) -> ! {
    write_line(writer, &format_error(err), true);
    process::exit(1);
}

enum BoundedLine {
    Eof,
    Line,
    TooLong,
}

fn read_bounded_line(
    reader: &mut impl BufRead,
    buf: &mut Vec<u8>,
    max_bytes: usize,
) -> io::Result<BoundedLine> {
    buf.clear();
    let mut oversized = false;
    loop {
        let available = match reader.fill_buf() {
            Ok(slice) => slice,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if available.is_empty() {
            if oversized {
                return Ok(BoundedLine::TooLong);
            }
            return Ok(if buf.is_empty() {
                BoundedLine::Eof
            } else {
                BoundedLine::Line
            });
        }
        let newline_pos = available.iter().position(|&b| b == b'\n');
        let take = newline_pos.map_or(available.len(), |i| i + 1);
        if !oversized {
            if buf.len() + take > max_bytes {
                oversized = true;
                buf.clear();
            } else {
                buf.extend_from_slice(&available[..take]);
            }
        }
        reader.consume(take);
        if newline_pos.is_some() {
            return Ok(if oversized {
                BoundedLine::TooLong
            } else {
                BoundedLine::Line
            });
        }
    }
}

fn run_ndjson_stream_io(
    engine: &mut Engine,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    batch: bool,
) -> io::Result<()> {
    let mut raw_line = Vec::new();
    loop {
        match read_bounded_line(reader, &mut raw_line, MAX_JSON_BYTES + 2)? {
            BoundedLine::Eof => break,
            BoundedLine::TooLong => {
                let err =
                    EngineError::ProtocolError("ndjson line exceeds maximum byte size".to_string());
                write_line_io(writer, &format_error(&err), !batch)?;
                continue;
            }
            BoundedLine::Line => {}
        }
        let line = match std::str::from_utf8(&raw_line) {
            Ok(s) => s,
            Err(_) => {
                let err = EngineError::ProtocolError("invalid utf-8 in ndjson line".to_string());
                write_line_io(writer, &format_error(&err), !batch)?;
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (response, is_snapshot) = match parse_command(trimmed) {
            Ok(cmd) => dispatch_command(engine, cmd),
            Err(err) => (format_error(&err), false),
        };
        write_line_io(writer, &response, !batch || is_snapshot)?;
    }
    writer.flush()
}

fn run_ndjson_stream(
    engine: &mut Engine,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    batch: bool,
) {
    if let Err(e) = run_ndjson_stream_io(engine, reader, writer, batch) {
        eprintln!("ndjson stream I/O error: {e}");
        process::exit(1);
    }
}

enum BinaryStreamError {
    Protocol(EngineError),
    Io(io::Error),
}

fn run_binary_stream_io(
    engine: &mut Engine,
    reader: &mut impl Read,
    writer: &mut impl Write,
    batch: bool,
) -> Result<(), BinaryStreamError> {
    wire_bin::read_header(reader).map_err(BinaryStreamError::Protocol)?;
    while let Some(raw) = wire_bin::read_raw_frame(reader).map_err(BinaryStreamError::Protocol)? {
        match wire_bin::decode_frame(&raw) {
            Ok(cmd) => {
                let (response, is_snapshot) = dispatch_command(engine, cmd);
                write_line_io(writer, &response, !batch || is_snapshot)
                    .map_err(BinaryStreamError::Io)?;
            }
            Err(err @ EngineError::ProtocolError(_)) => {
                return Err(BinaryStreamError::Protocol(err))
            }
            Err(err) => {
                write_line_io(writer, &format_error(&err), !batch).map_err(BinaryStreamError::Io)?
            }
        }
    }
    writer.flush().map_err(BinaryStreamError::Io)
}

fn run_binary_stream(
    engine: &mut Engine,
    reader: &mut impl Read,
    writer: &mut impl Write,
    batch: bool,
) {
    match run_binary_stream_io(engine, reader, writer, batch) {
        Ok(()) => {}
        Err(BinaryStreamError::Protocol(err)) => fail_closed(writer, &err),
        Err(BinaryStreamError::Io(e)) => {
            eprintln!("binary stream I/O error: {e}");
            process::exit(1);
        }
    }
}

struct BenchStats {
    wire: &'static str,
    events: u64,
    ok_count: u64,
    order_not_found_count: u64,
    error_count: u64,
    decode_ns: u128,
    engine_elapsed_ns: u128,
}

fn format_bench_native_ok(stats: &BenchStats, snap: &EngineSnapshot) -> String {
    let mut out = format!(
        "{{\"ok\":true,\"cmd\":\"bench_native\",\"wire\":\"{}\",\"events\":{},\"ok_count\":{},\"order_not_found_count\":{},\"error_count\":{},\"decode_ns\":{},\"engine_elapsed_ns\":{},\"seq\":{},\"fill_count\":{},\"kill_switch\":{},\"state_hash\":\"{}\",\"canonical\":",
        stats.wire,
        stats.events,
        stats.ok_count,
        stats.order_not_found_count,
        stats.error_count,
        stats.decode_ns,
        stats.engine_elapsed_ns,
        snap.seq,
        snap.fill_count,
        snap.kill_switch,
        snap.state_hash
    );
    json_escape(&snap.canonical_state, &mut out);
    out.push('}');
    out
}

fn run_bench_native(
    engine: &mut Engine,
    reader: &mut impl Read,
    writer: &mut impl Write,
    binary: bool,
) {
    let mut raw_input = Vec::new();
    if let Err(e) = reader.read_to_end(&mut raw_input) {
        eprintln!("stdin read error: {e}");
        process::exit(1);
    }

    let decode_start = Instant::now();
    let mut commands = Vec::new();
    if binary {
        let mut cursor = Cursor::new(raw_input.as_slice());
        if let Err(err) = wire_bin::read_header(&mut cursor) {
            fail_closed(writer, &err);
        }
        loop {
            match wire_bin::read_frame(&mut cursor) {
                Ok(Some(cmd)) => commands.push(cmd),
                Ok(None) => break,
                Err(err) => fail_closed(writer, &err),
            }
        }
    } else {
        let mut cursor = Cursor::new(raw_input.as_slice());
        let mut line = String::new();
        loop {
            line.clear();
            let bytes = match cursor.read_line(&mut line) {
                Ok(n) => n,
                Err(e) => {
                    fail_closed(
                        writer,
                        &EngineError::ProtocolError(format!("invalid utf-8 ndjson input: {e}")),
                    );
                }
            };
            if bytes == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            match parse_command(trimmed) {
                Ok(cmd) => commands.push(cmd),
                Err(err) => fail_closed(writer, &err),
            }
        }
    }
    let decode_ns = decode_start.elapsed().as_nanos();

    let mut stats = BenchStats {
        wire: if binary { "binary" } else { "ndjson" },
        events: 0,
        ok_count: 0,
        order_not_found_count: 0,
        error_count: 0,
        decode_ns,
        engine_elapsed_ns: 0,
    };

    let run_start = Instant::now();
    for cmd in &commands {
        match cmd {
            Command::Submit(order) => {
                stats.events += 1;
                match engine.submit(order) {
                    Ok(_) => stats.ok_count += 1,
                    Err(err @ EngineError::LiveExecutionForbiddenError) => {
                        fail_closed(writer, &err);
                    }
                    Err(_) => stats.error_count += 1,
                }
            }
            Command::Cancel { id, ts_ns } => {
                stats.events += 1;
                match engine.cancel(*id, *ts_ns) {
                    Ok(_) => stats.ok_count += 1,
                    Err(EngineError::OrderNotFound(_)) => stats.order_not_found_count += 1,
                    Err(_) => stats.error_count += 1,
                }
            }
            Command::Reset => {
                stats.events += 1;
                engine.reset();
                stats.ok_count += 1;
            }
            Command::KillSwitch { enabled } => {
                stats.events += 1;
                engine.set_kill_switch(*enabled);
                stats.ok_count += 1;
            }
            Command::Snapshot => {}
        }
    }
    stats.engine_elapsed_ns = run_start.elapsed().as_nanos();

    let snap = engine.snapshot();
    write_line(writer, &format_bench_native_ok(&stats, &snap), true);
}

fn main() {
    let opts = match parse_args() {
        Ok(v) => v,
        Err(msg) => {
            eprintln!("error: {msg}");
            process::exit(2);
        }
    };

    let mut engine = Engine::new(opts.cfg);
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = BufReader::with_capacity(256 * 1024, stdin.lock());
    let mut writer = BufWriter::with_capacity(64 * 1024, stdout.lock());

    if opts.bench_native {
        run_bench_native(&mut engine, &mut reader, &mut writer, opts.binary);
    } else if opts.binary {
        run_binary_stream(&mut engine, &mut reader, &mut writer, opts.batch);
    } else {
        run_ndjson_stream(&mut engine, &mut reader, &mut writer, opts.batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailFlushWriter {
        buf: Vec<u8>,
    }

    impl Write for FailFlushWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.buf.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "simulated flush failure",
            ))
        }
    }

    #[test]
    fn batch_streams_surface_final_flush_errors() {
        let mut engine_json = Engine::new(EngineConfig::default());
        let mut ndjson_in = Cursor::new(b"{\"cmd\":\"reset\"}\n".as_slice());
        let mut w_json = FailFlushWriter { buf: Vec::new() };
        let err =
            run_ndjson_stream_io(&mut engine_json, &mut ndjson_in, &mut w_json, true).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

        let mut engine_bin = Engine::new(EngineConfig::default());
        let mut wire = Vec::new();
        wire_bin::write_stream(&mut wire, &[Command::Reset]).unwrap();
        let mut bin_in = Cursor::new(wire.as_slice());
        let mut w_bin = FailFlushWriter { buf: Vec::new() };
        let err = run_binary_stream_io(&mut engine_bin, &mut bin_in, &mut w_bin, true).unwrap_err();
        assert!(matches!(
            err,
            BinaryStreamError::Io(ref e) if e.kind() == io::ErrorKind::BrokenPipe
        ));
    }
}
