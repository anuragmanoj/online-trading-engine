use std::io::{self, Read, Write};

use crate::decimal::FixedDec;
use crate::error::EngineError;
use crate::json::Command;
use crate::{Order, OrderKind, Side, SymbolId};

pub const MAGIC: [u8; 4] = *b"OTEB";
pub const VERSION: u16 = 1;
pub const HEADER_SIZE: usize = 8;
pub const FRAME_SIZE: usize = 80;

pub const TAG_SUBMIT: u8 = 1;
pub const TAG_CANCEL: u8 = 2;
pub const TAG_SNAPSHOT: u8 = 3;
pub const TAG_RESET: u8 = 4;
pub const TAG_KILL_SWITCH: u8 = 5;

fn proto(msg: impl Into<String>) -> EngineError {
    EngineError::ProtocolError(msg.into())
}

pub fn encode_header() -> [u8; HEADER_SIZE] {
    let mut buf = [0u8; HEADER_SIZE];
    buf[0..4].copy_from_slice(&MAGIC);
    buf[4..6].copy_from_slice(&VERSION.to_le_bytes());
    buf[6..8].copy_from_slice(&(FRAME_SIZE as u16).to_le_bytes());
    buf
}

pub fn decode_header(header: &[u8; HEADER_SIZE]) -> Result<(), EngineError> {
    if header[0..4] != MAGIC {
        return Err(proto("invalid binary stream magic"));
    }
    let version = u16::from_le_bytes([header[4], header[5]]);
    if version != VERSION {
        return Err(proto(format!("unsupported binary wire version: {version}")));
    }
    let frame_size = u16::from_le_bytes([header[6], header[7]]);
    if usize::from(frame_size) != FRAME_SIZE {
        return Err(proto(format!("unexpected binary frame size: {frame_size}")));
    }
    Ok(())
}

pub fn encode_frame(cmd: &Command) -> Result<[u8; FRAME_SIZE], EngineError> {
    let mut buf = [0u8; FRAME_SIZE];
    match cmd {
        Command::Submit(order) => {
            order.validate()?;
            let _ = SymbolId::new(order.symbol.as_str())?;
            let sym = order.symbol.as_str().as_bytes();
            if sym.is_empty() || sym.len() > 16 {
                return Err(EngineError::InvalidOrder(format!(
                    "invalid binary symbol length: {}",
                    sym.len()
                )));
            }
            buf[0] = TAG_SUBMIT;
            buf[1] = 1;
            buf[2] = u8::from(order.side == Side::Ask);
            buf[3] = match order.kind {
                OrderKind::Limit => 0,
                OrderKind::Market => 1,
                OrderKind::Ioc => 2,
                OrderKind::Fok => 3,
            };
            buf[5] = sym.len() as u8;
            buf[8..16].copy_from_slice(&order.id.to_le_bytes());
            buf[16..24].copy_from_slice(&order.account_id.to_le_bytes());
            buf[24..32].copy_from_slice(&order.ts_ns.to_le_bytes());
            buf[32..48].copy_from_slice(&order.price.raw().to_le_bytes());
            buf[48..64].copy_from_slice(&order.qty.raw().to_le_bytes());
            buf[64..64 + sym.len()].copy_from_slice(sym);
        }
        Command::Cancel { id, ts_ns } => {
            buf[0] = TAG_CANCEL;
            buf[8..16].copy_from_slice(&id.to_le_bytes());
            if let Some(ts) = ts_ns {
                buf[4] = 1;
                buf[24..32].copy_from_slice(&ts.to_le_bytes());
            }
        }
        Command::Snapshot => buf[0] = TAG_SNAPSHOT,
        Command::Reset => buf[0] = TAG_RESET,
        Command::KillSwitch { enabled } => {
            buf[0] = TAG_KILL_SWITCH;
            buf[4] = u8::from(*enabled);
        }
    }
    Ok(buf)
}

/// Decodes a fixed 80-byte little-endian frame, failing closed on any invalid field.
/// Any submit frame with `paper != 1` fails closed with `LiveExecutionForbiddenError`.
pub fn decode_frame(frame: &[u8; FRAME_SIZE]) -> Result<Command, EngineError> {
    match frame[0] {
        TAG_SUBMIT => decode_submit(frame),
        TAG_CANCEL => decode_cancel(frame),
        TAG_SNAPSHOT => ensure_zero(&frame[1..], "snapshot").map(|()| Command::Snapshot),
        TAG_RESET => ensure_zero(&frame[1..], "reset").map(|()| Command::Reset),
        TAG_KILL_SWITCH => {
            let enabled = match frame[4] {
                0 => false,
                1 => true,
                other => return Err(proto(format!("invalid kill_switch flag: {other}"))),
            };
            ensure_zero(&frame[1..4], "kill_switch")?;
            ensure_zero(&frame[5..], "kill_switch")?;
            Ok(Command::KillSwitch { enabled })
        }
        other => Err(proto(format!("unknown binary command tag: {other}"))),
    }
}

fn decode_submit(frame: &[u8; FRAME_SIZE]) -> Result<Command, EngineError> {
    if frame[1] != 1 {
        return Err(EngineError::LiveExecutionForbiddenError);
    }
    if frame[4] != 0 || frame[6] != 0 || frame[7] != 0 {
        return Err(proto("non-zero reserved or flag bytes in submit frame"));
    }
    let side = match frame[2] {
        0 => Side::Bid,
        1 => Side::Ask,
        other => return Err(proto(format!("invalid binary side code: {other}"))),
    };
    let kind = match frame[3] {
        0 => OrderKind::Limit,
        1 => OrderKind::Market,
        2 => OrderKind::Ioc,
        3 => OrderKind::Fok,
        other => return Err(proto(format!("invalid binary order kind code: {other}"))),
    };
    let sym_len = usize::from(frame[5]);
    if sym_len > 16 {
        return Err(proto(format!(
            "binary symbol length exceeds 16-byte slot: {sym_len}"
        )));
    }
    if sym_len == 0 {
        return Err(EngineError::InvalidOrder(
            "invalid binary symbol length: 0".to_string(),
        ));
    }
    ensure_zero(&frame[64 + sym_len..FRAME_SIZE], "submit symbol padding")?;
    let sym_str = std::str::from_utf8(&frame[64..64 + sym_len])
        .map_err(|_| proto("invalid utf-8 in binary symbol"))?;
    let order = Order {
        id: u64_le(&frame[8..16])?,
        account_id: u64_le(&frame[16..24])?,
        symbol: SymbolId::new(sym_str)?,
        side,
        kind,
        price: dec_le(&frame[32..48], "price")?,
        qty: dec_le(&frame[48..64], "qty")?,
        ts_ns: u64_le(&frame[24..32])?,
        paper: true,
    };
    order.validate()?;
    Ok(Command::Submit(order))
}

fn decode_cancel(frame: &[u8; FRAME_SIZE]) -> Result<Command, EngineError> {
    let has_ts = match frame[4] {
        0 => false,
        1 => true,
        other => return Err(proto(format!("invalid binary cancel flags: {other}"))),
    };
    ensure_zero(&frame[1..4], "cancel")?;
    ensure_zero(&frame[5..8], "cancel")?;
    ensure_zero(&frame[16..24], "cancel")?;
    ensure_zero(&frame[32..], "cancel")?;
    let ts_ns = if has_ts {
        Some(u64_le(&frame[24..32])?)
    } else {
        ensure_zero(&frame[24..32], "cancel")?;
        None
    };
    Ok(Command::Cancel {
        id: u64_le(&frame[8..16])?,
        ts_ns,
    })
}

fn ensure_zero(slice: &[u8], ctx: &'static str) -> Result<(), EngineError> {
    if slice.iter().any(|&b| b != 0) {
        return Err(proto(format!("non-zero unused bytes in {ctx} frame")));
    }
    Ok(())
}

fn u64_le(slice: &[u8]) -> Result<u64, EngineError> {
    slice
        .try_into()
        .map(u64::from_le_bytes)
        .map_err(|_| proto("truncated u64 field"))
}

fn dec_le(slice: &[u8], field: &'static str) -> Result<FixedDec, EngineError> {
    let raw = slice
        .try_into()
        .map(i128::from_le_bytes)
        .map_err(|_| proto(format!("truncated i128 field '{field}'")))?;
    if raw.checked_neg().is_none() {
        return Err(EngineError::InvalidDecimal(format!(
            "{field} raw i128 out of checked range"
        )));
    }
    Ok(FixedDec::from_raw(raw))
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

pub fn read_header<R: Read>(reader: &mut R) -> Result<(), EngineError> {
    let mut buf = [0u8; HEADER_SIZE];
    let n = read_exact_or_eof(reader, &mut buf)
        .map_err(|e| proto(format!("binary header read error: {e}")))?;
    if n < HEADER_SIZE {
        return Err(proto(format!(
            "truncated binary header: expected {HEADER_SIZE} bytes, got {n}"
        )));
    }
    decode_header(&buf)
}

pub fn read_raw_frame<R: Read>(reader: &mut R) -> Result<Option<[u8; FRAME_SIZE]>, EngineError> {
    let mut buf = [0u8; FRAME_SIZE];
    let n = read_exact_or_eof(reader, &mut buf)
        .map_err(|e| proto(format!("binary frame read error: {e}")))?;
    match n {
        0 => Ok(None),
        FRAME_SIZE => Ok(Some(buf)),
        _ => Err(proto(format!(
            "truncated binary frame: expected {FRAME_SIZE} bytes, got {n}"
        ))),
    }
}

pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Command>, EngineError> {
    match read_raw_frame(reader)? {
        Some(raw) => decode_frame(&raw).map(Some),
        None => Ok(None),
    }
}

pub fn write_stream<W: Write>(writer: &mut W, commands: &[Command]) -> Result<(), EngineError> {
    writer
        .write_all(&encode_header())
        .map_err(|e| proto(format!("binary header write error: {e}")))?;
    for cmd in commands {
        let frame = encode_frame(cmd)?;
        writer
            .write_all(&frame)
            .map_err(|e| proto(format!("binary frame write error: {e}")))?;
    }
    Ok(())
}
