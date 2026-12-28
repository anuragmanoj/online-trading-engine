use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::str::FromStr;

use crate::book::SubmitOutcome;
use crate::decimal::FixedDec;
use crate::engine::EngineSnapshot;
use crate::error::EngineError;
use crate::{Fill, Order, OrderKind, Side, SymbolId};

const MAX_DEPTH: usize = 32;
pub const MAX_JSON_BYTES: usize = 64 * 1024;
const MAX_STRING_LEN: usize = 4096;
const MAX_NUMBER_LEN: usize = 64;
const MAX_OBJECT_KEYS: usize = 64;
const MAX_ARRAY_LEN: usize = 1024;

/// Parsed JSON value storing numbers as exact raw text to avoid floating-point loss.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(String),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

/// NDJSON commands accepted by the streaming CLI.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Command {
    Submit(Order),
    Cancel { id: u64, ts_ns: Option<u64> },
    Snapshot,
    Reset,
    KillSwitch { enabled: bool },
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, EngineError> {
        self.skip_ws();
        let Some(b) = self.peek() else {
            return Err(EngineError::ProtocolError(
                "unexpected end of json".to_string(),
            ));
        };
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number().map(JsonValue::Number),
            other => Err(EngineError::ProtocolError(format!(
                "unexpected byte 0x{other:02x}"
            ))),
        }
    }

    fn expect_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, EngineError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(EngineError::ProtocolError(
                "invalid json literal".to_string(),
            ))
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, EngineError> {
        if self.depth >= MAX_DEPTH {
            return Err(EngineError::ProtocolError(
                "json nesting limit exceeded".to_string(),
            ));
        }
        self.depth += 1;
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            if map.len() >= MAX_OBJECT_KEYS {
                return Err(EngineError::ProtocolError(
                    "json object key limit exceeded".to_string(),
                ));
            }
            self.skip_ws();
            let key = self.parse_string()?;
            if map.contains_key(&key) {
                return Err(EngineError::ProtocolError(format!("duplicate key: {key}")));
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(EngineError::ProtocolError("expected ':'".to_string()));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => {
                    return Err(EngineError::ProtocolError(
                        "expected ',' or '}'".to_string(),
                    ))
                }
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonValue, EngineError> {
        if self.depth >= MAX_DEPTH {
            return Err(EngineError::ProtocolError(
                "json nesting limit exceeded".to_string(),
            ));
        }
        self.depth += 1;
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            if items.len() >= MAX_ARRAY_LEN {
                return Err(EngineError::ProtocolError(
                    "json array length limit exceeded".to_string(),
                ));
            }
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => {
                    return Err(EngineError::ProtocolError(
                        "expected ',' or ']'".to_string(),
                    ))
                }
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, EngineError> {
        if self.peek() != Some(b'"') {
            return Err(EngineError::ProtocolError("expected '\"'".to_string()));
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            if out.len() > MAX_STRING_LEN {
                return Err(EngineError::ProtocolError(
                    "json string length limit exceeded".to_string(),
                ));
            }
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let Some(esc) = self.peek() else {
                        return Err(EngineError::ProtocolError(
                            "unterminated escape".to_string(),
                        ));
                    };
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&code) {
                                if !self.bytes[self.pos..].starts_with(b"\\u") {
                                    return Err(EngineError::ProtocolError(
                                        "invalid surrogate pair".to_string(),
                                    ));
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(EngineError::ProtocolError(
                                        "invalid low surrogate".to_string(),
                                    ));
                                }
                                let combined = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                char::from_u32(combined).ok_or_else(|| {
                                    EngineError::ProtocolError("invalid unicode".to_string())
                                })?
                            } else {
                                char::from_u32(code as u32).ok_or_else(|| {
                                    EngineError::ProtocolError("invalid unicode".to_string())
                                })?
                            };
                            out.push(ch);
                        }
                        _ => {
                            return Err(EngineError::ProtocolError(
                                "invalid escape char".to_string(),
                            ))
                        }
                    }
                }
                0x00..=0x1F => {
                    return Err(EngineError::ProtocolError(
                        "unescaped control char".to_string(),
                    ))
                }
                0x20..=0x7F => out.push(b as char),
                _ => {
                    let start = self.pos - 1;
                    let width = if b & 0xE0 == 0xC0 {
                        2
                    } else if b & 0xF0 == 0xE0 {
                        3
                    } else if b & 0xF8 == 0xF0 {
                        4
                    } else {
                        return Err(EngineError::ProtocolError("invalid utf-8 byte".to_string()));
                    };
                    let end = start + width;
                    if end > self.bytes.len() {
                        return Err(EngineError::ProtocolError("truncated utf-8".to_string()));
                    }
                    let slice = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| EngineError::ProtocolError("invalid utf-8".to_string()))?;
                    out.push_str(slice);
                    self.pos = end;
                }
            }
        }
        Err(EngineError::ProtocolError(
            "unterminated string".to_string(),
        ))
    }

    fn parse_hex4(&mut self) -> Result<u16, EngineError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(EngineError::ProtocolError(
                "truncated unicode escape".to_string(),
            ));
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| EngineError::ProtocolError("invalid unicode escape".to_string()))?;
        self.pos += 4;
        u16::from_str_radix(s, 16)
            .map_err(|_| EngineError::ProtocolError("invalid hex escape".to_string()))
    }

    fn parse_number(&mut self) -> Result<String, EngineError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(EngineError::ProtocolError("invalid number".to_string())),
        }
        if self.peek() == Some(b'.') {
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(EngineError::ProtocolError(
                    "invalid fractional number".to_string(),
                ));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            return Err(EngineError::ProtocolError(
                "scientific notation is rejected for exact decimal fidelity".to_string(),
            ));
        }
        if self.pos - start > MAX_NUMBER_LEN {
            return Err(EngineError::ProtocolError(
                "json number token length limit exceeded".to_string(),
            ));
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| EngineError::ProtocolError("invalid number bytes".to_string()))?;
        Ok(s.to_string())
    }
}

/// Parses a single JSON line strictly rejecting trailing garbage.
pub fn parse_json(line: &str) -> Result<JsonValue, EngineError> {
    if line.len() > MAX_JSON_BYTES {
        return Err(EngineError::ProtocolError(
            "json payload exceeds maximum byte length".to_string(),
        ));
    }
    let mut parser = Parser::new(line);
    let val = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(EngineError::ProtocolError(
            "trailing data after json value".to_string(),
        ));
    }
    Ok(val)
}

fn req_str<'a>(obj: &'a BTreeMap<String, JsonValue>, key: &str) -> Result<&'a str, EngineError> {
    match obj.get(key) {
        Some(JsonValue::String(s)) => Ok(s.as_str()),
        _ => Err(EngineError::ProtocolError(format!(
            "missing or invalid string field '{key}'"
        ))),
    }
}

fn req_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<u64, EngineError> {
    match obj.get(key) {
        Some(JsonValue::Number(s)) if !s.contains('.') && !s.starts_with('-') => s
            .parse::<u64>()
            .map_err(|_| EngineError::ProtocolError(format!("invalid u64 field '{key}'"))),
        _ => Err(EngineError::ProtocolError(format!(
            "missing or invalid integer field '{key}'"
        ))),
    }
}

fn opt_u64(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<Option<u64>, EngineError> {
    match obj.get(key) {
        None | Some(JsonValue::Null) => Ok(None),
        Some(JsonValue::Number(s)) if !s.contains('.') && !s.starts_with('-') => s
            .parse::<u64>()
            .map(Some)
            .map_err(|_| EngineError::ProtocolError(format!("invalid u64 field '{key}'"))),
        _ => Err(EngineError::ProtocolError(format!(
            "invalid optional integer field '{key}'"
        ))),
    }
}

fn req_dec(obj: &BTreeMap<String, JsonValue>, key: &str) -> Result<FixedDec, EngineError> {
    match obj.get(key) {
        Some(JsonValue::String(s)) | Some(JsonValue::Number(s)) => FixedDec::from_str(s),
        _ => Err(EngineError::ProtocolError(format!(
            "missing or invalid decimal field '{key}'"
        ))),
    }
}

/// Parses an NDJSON command line. Fails closed with `LiveExecutionForbiddenError` if
/// `paper` is missing, non-boolean, or `false` on a `submit` command.
pub fn parse_command(line: &str) -> Result<Command, EngineError> {
    let JsonValue::Object(obj) = parse_json(line)? else {
        return Err(EngineError::ProtocolError(
            "command must be a json object".to_string(),
        ));
    };
    let cmd = req_str(&obj, "cmd")?;
    match cmd {
        "submit" => {
            match obj.get("paper") {
                Some(JsonValue::Bool(true)) => {}
                _ => return Err(EngineError::LiveExecutionForbiddenError),
            }
            let id = req_u64(&obj, "id")?;
            let account_id = opt_u64(&obj, "account_id")?.unwrap_or(1);
            let symbol = SymbolId::new(req_str(&obj, "symbol")?)?;
            let side = Side::parse_str(req_str(&obj, "side")?)?;
            let kind = OrderKind::parse_str(req_str(&obj, "kind")?)?;
            let price = match obj.get("price") {
                None | Some(JsonValue::Null) if kind == OrderKind::Market => FixedDec::ZERO,
                _ => req_dec(&obj, "price")?,
            };
            let qty = req_dec(&obj, "qty")?;
            let ts_ns = req_u64(&obj, "ts_ns")?;
            let order = Order {
                id,
                account_id,
                symbol,
                side,
                kind,
                price,
                qty,
                ts_ns,
                paper: true,
            };
            order.validate()?;
            Ok(Command::Submit(order))
        }
        "cancel" => Ok(Command::Cancel {
            id: req_u64(&obj, "id")?,
            ts_ns: opt_u64(&obj, "ts_ns")?,
        }),
        "snapshot" => Ok(Command::Snapshot),
        "reset" => Ok(Command::Reset),
        "kill_switch" => match obj.get("enabled") {
            Some(JsonValue::Bool(enabled)) => Ok(Command::KillSwitch { enabled: *enabled }),
            _ => Err(EngineError::ProtocolError(
                "missing or invalid bool field 'enabled'".to_string(),
            )),
        },
        other => Err(EngineError::ProtocolError(format!("unknown cmd: {other}"))),
    }
}

pub fn json_escape(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_fill(fill: &Fill, out: &mut String) {
    out.push_str("{\"seq\":");
    let _ = write!(out, "{},\"symbol\":", fill.seq);
    json_escape(fill.symbol.as_str(), out);
    let _ = write!(
        out,
        ",\"maker_order_id\":{},\"taker_order_id\":{},\"maker_account_id\":{},\"taker_account_id\":{},\"taker_side\":\"{}\",\"price\":\"{}\",\"qty\":\"{}\",\"ts_ns\":{}}}",
        fill.maker_order_id,
        fill.taker_order_id,
        fill.maker_account_id,
        fill.taker_account_id,
        fill.taker_side.as_str(),
        fill.price,
        fill.qty,
        fill.ts_ns
    );
}

pub fn format_error(err: &EngineError) -> String {
    let mut out = String::from("{\"ok\":false,\"error\":");
    json_escape(err.code(), &mut out);
    out.push_str(",\"message\":");
    json_escape(&err.to_string(), &mut out);
    out.push('}');
    out
}

pub fn format_submit_ok(outcome: &SubmitOutcome, seq: u64) -> String {
    let mut out = format!(
        "{{\"ok\":true,\"cmd\":\"submit\",\"seq\":{seq},\"rested_qty\":\"{}\",\"canceled_orders\":[",
        outcome.rested_qty
    );
    for (i, id) in outcome.canceled_orders.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{id}");
    }
    out.push_str("],\"fills\":[");
    for (i, fill) in outcome.fills.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_fill(fill, &mut out);
    }
    out.push_str("]}");
    out
}

pub fn format_cancel_ok(order_id: u64, canceled_qty: FixedDec) -> String {
    format!(
        "{{\"ok\":true,\"cmd\":\"cancel\",\"id\":{order_id},\"canceled_qty\":\"{canceled_qty}\"}}"
    )
}

pub fn format_reset_ok(kill_switch: bool) -> String {
    format!("{{\"ok\":true,\"cmd\":\"reset\",\"kill_switch\":{kill_switch}}}")
}

pub fn format_kill_switch_ok(enabled: bool) -> String {
    format!("{{\"ok\":true,\"cmd\":\"kill_switch\",\"kill_switch\":{enabled}}}")
}

pub fn format_snapshot_ok(snap: &EngineSnapshot) -> String {
    let mut out = format!(
        "{{\"ok\":true,\"cmd\":\"snapshot\",\"seq\":{},\"fill_count\":{},\"kill_switch\":{},\"state_hash\":\"{}\",\"canonical\":",
        snap.seq, snap.fill_count, snap.kill_switch, snap.state_hash
    );
    json_escape(&snap.canonical_state, &mut out);
    out.push_str(",\"books\":[");
    for (bi, book) in snap.books.iter().enumerate() {
        if bi > 0 {
            out.push(',');
        }
        out.push_str("{\"symbol\":");
        json_escape(book.symbol.as_str(), &mut out);
        out.push_str(",\"bids\":[");
        write_levels(&book.bids, &mut out);
        out.push_str("],\"asks\":[");
        write_levels(&book.asks, &mut out);
        out.push_str("]}");
    }
    out.push_str("]}");
    out
}

fn write_levels(levels: &[crate::book::LevelSnapshot], out: &mut String) {
    for (li, lvl) in levels.iter().enumerate() {
        if li > 0 {
            out.push(',');
        }
        let _ = write!(
            out,
            "{{\"price\":\"{}\",\"total_qty\":\"{}\",\"orders\":[",
            lvl.price, lvl.total_qty
        );
        for (oi, o) in lvl.orders.iter().enumerate() {
            if oi > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"id\":{},\"account_id\":{},\"qty\":\"{}\"}}",
                o.order_id, o.account_id, o.qty
            );
        }
        out.push_str("]}");
    }
}
