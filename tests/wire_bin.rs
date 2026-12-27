use std::io::{self, Cursor, Read, Write};
use std::process::{Command as ProcCommand, Output, Stdio};

use online_trading_engine::json::{parse_json, Command, JsonValue};
use online_trading_engine::wire_bin::{
    decode_frame, decode_header, encode_frame, encode_header, read_frame, read_header,
    write_stream, FRAME_SIZE, HEADER_SIZE, TAG_CANCEL, TAG_KILL_SWITCH, TAG_RESET, TAG_SNAPSHOT,
    TAG_SUBMIT,
};
use online_trading_engine::{EngineError, FixedDec, Order, OrderKind, Side, SymbolId};

const TS0: u64 = 1_781_532_000_000_000_000; // 2026-06-15T14:00:00Z (NYSE open)

struct ChunkedReader<'a> {
    data: &'a [u8],
    pos: usize,
    chunk: usize,
    interrupt_next: bool,
}

impl<'a> Read for ChunkedReader<'a> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.interrupt_next {
            self.interrupt_next = false;
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "simulated eintr",
            ));
        }
        self.interrupt_next = true;
        let rem = self.data.len() - self.pos;
        if rem == 0 {
            return Ok(0);
        }
        let n = rem.min(buf.len()).min(self.chunk);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
}

fn sample_order(id: u64, account_id: u64, sym: &str, side: Side, kind: OrderKind) -> Order {
    Order {
        id,
        account_id,
        symbol: SymbolId::new(sym).unwrap(),
        side,
        kind,
        price: if kind == OrderKind::Market {
            FixedDec::ZERO
        } else {
            FixedDec::from_raw(150_2500_0000)
        },
        qty: FixedDec::from_raw(5_0000_0000),
        ts_ns: TS0 + id,
        paper: true,
    }
}

fn run_cli_bytes(args: &[&str], input: &[u8]) -> Output {
    let bin = env!("CARGO_BIN_EXE_online-trading-engine");
    let mut child = ProcCommand::new(bin)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cli binary");
    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(input)
        .expect("write stdin");
    child.wait_with_output().expect("wait cli")
}

#[test]
fn binary_codec_roundtrips_all_commands_with_chunked_reads() {
    let cmds = vec![
        Command::Submit(sample_order(1, 10, "AAPL", Side::Ask, OrderKind::Limit)),
        Command::Submit(sample_order(
            2,
            11,
            "BRK.B-CLASS12345",
            Side::Bid,
            OrderKind::Market,
        )),
        Command::Submit(sample_order(3, 12, "MSFT", Side::Bid, OrderKind::Ioc)),
        Command::Submit(sample_order(4, 13, "NVDA", Side::Ask, OrderKind::Fok)),
        Command::Cancel {
            id: 1,
            ts_ns: Some(TS0 + 10),
        },
        Command::Cancel { id: 2, ts_ns: None },
        Command::Cancel {
            id: 3,
            ts_ns: Some(0),
        },
        Command::KillSwitch { enabled: true },
        Command::KillSwitch { enabled: false },
        Command::Snapshot,
        Command::Reset,
    ];
    let mut wire = Vec::new();
    write_stream(&mut wire, &cmds).unwrap();
    assert_eq!(wire.len(), HEADER_SIZE + cmds.len() * FRAME_SIZE);

    let mut reader = ChunkedReader {
        data: &wire,
        pos: 0,
        chunk: 7,
        interrupt_next: true,
    };
    read_header(&mut reader).unwrap();
    let mut decoded = Vec::new();
    while let Some(cmd) = read_frame(&mut reader).unwrap() {
        decoded.push(cmd);
    }
    assert_eq!(decoded, cmds);
}

#[test]
fn binary_codec_enforces_paper_only_invariant() {
    let mut live_order = sample_order(1, 10, "AAPL", Side::Bid, OrderKind::Limit);
    live_order.paper = false;
    assert_eq!(
        encode_frame(&Command::Submit(live_order)).unwrap_err(),
        EngineError::LiveExecutionForbiddenError
    );

    let base = encode_frame(&Command::Submit(sample_order(
        1,
        10,
        "AAPL",
        Side::Bid,
        OrderKind::Limit,
    )))
    .unwrap();
    for bad_paper in [0u8, 2u8, 255u8] {
        let mut frame = base;
        frame[1] = bad_paper;
        assert_eq!(
            decode_frame(&frame).unwrap_err(),
            EngineError::LiveExecutionForbiddenError
        );
    }
    let mut paper_zero_dirty = base;
    paper_zero_dirty[1] = 0;
    paper_zero_dirty[6] = 0xFF;
    assert_eq!(
        decode_frame(&paper_zero_dirty).unwrap_err(),
        EngineError::LiveExecutionForbiddenError
    );
}

#[test]
fn binary_codec_rejects_malformed_headers_frames_and_i128_min() {
    let mut bad_magic = encode_header();
    bad_magic[0] = b'X';
    assert!(matches!(
        decode_header(&bad_magic),
        Err(EngineError::ProtocolError(_))
    ));
    let mut bad_ver = encode_header();
    bad_ver[4..6].copy_from_slice(&2u16.to_le_bytes());
    assert!(matches!(
        decode_header(&bad_ver),
        Err(EngineError::ProtocolError(_))
    ));
    let mut bad_size = encode_header();
    bad_size[6..8].copy_from_slice(&64u16.to_le_bytes());
    assert!(matches!(
        decode_header(&bad_size),
        Err(EngineError::ProtocolError(_))
    ));
    assert!(matches!(
        read_header(&mut Cursor::new(&encode_header()[..4])),
        Err(EngineError::ProtocolError(_))
    ));

    let mut truncated = Vec::from(encode_header());
    truncated.extend_from_slice(&[0u8; 19]);
    let mut cur = Cursor::new(&truncated);
    read_header(&mut cur).unwrap();
    assert!(matches!(
        read_frame(&mut cur),
        Err(EngineError::ProtocolError(_))
    ));

    let base = encode_frame(&Command::Submit(sample_order(
        1,
        10,
        "AAPL",
        Side::Bid,
        OrderKind::Limit,
    )))
    .unwrap();
    let mut cases: Vec<[u8; FRAME_SIZE]> = Vec::new();
    for (idx, val) in [
        (0, 99),
        (2, 2),
        (3, 4),
        (4, 1),
        (5, 17),
        (6, 1),
        (79, 1),
        (64, 0xFF),
    ] {
        let mut f = base;
        f[idx] = val;
        cases.push(f);
    }
    let mut bad_cancel = [0u8; FRAME_SIZE];
    bad_cancel[0] = TAG_CANCEL;
    bad_cancel[24] = 1; // ts_ns set while flags == 0
    cases.push(bad_cancel);
    let mut bad_snap = [0u8; FRAME_SIZE];
    bad_snap[0] = TAG_SNAPSHOT;
    bad_snap[1] = 1;
    cases.push(bad_snap);
    let mut bad_reset = [0u8; FRAME_SIZE];
    bad_reset[0] = TAG_RESET;
    bad_reset[79] = 1;
    cases.push(bad_reset);
    let mut bad_ks = [0u8; FRAME_SIZE];
    bad_ks[0] = TAG_KILL_SWITCH;
    bad_ks[4] = 2;
    cases.push(bad_ks);

    for frame in cases {
        assert!(matches!(
            decode_frame(&frame),
            Err(EngineError::ProtocolError(_))
        ));
    }

    let mut min_price = base;
    min_price[32..48].copy_from_slice(&i128::MIN.to_le_bytes());
    assert!(matches!(
        decode_frame(&min_price),
        Err(EngineError::InvalidDecimal(_))
    ));
    let mut min_qty = base;
    min_qty[48..64].copy_from_slice(&i128::MIN.to_le_bytes());
    assert!(matches!(
        decode_frame(&min_qty),
        Err(EngineError::InvalidDecimal(_))
    ));
    let mut zero_sym = base;
    zero_sym[5] = 0;
    assert!(matches!(
        decode_frame(&zero_sym),
        Err(EngineError::InvalidOrder(_))
    ));
    assert_eq!(base[0], TAG_SUBMIT);
}

#[test]
fn cli_binary_and_bench_native_match_ndjson_snapshot_and_hash() {
    let cmds = vec![
        Command::Submit(sample_order(1, 10, "AAPL", Side::Ask, OrderKind::Limit)),
        Command::Submit(Order {
            id: 2,
            account_id: 11,
            symbol: SymbolId::new("AAPL").unwrap(),
            side: Side::Bid,
            kind: OrderKind::Limit,
            price: FixedDec::from_raw(150_2500_0000),
            qty: FixedDec::from_raw(2_0000_0000),
            ts_ns: TS0 + 2,
            paper: true,
        }),
        Command::Submit(sample_order(3, 12, "AAPL", Side::Bid, OrderKind::Fok)),
        Command::Submit(sample_order(4, 13, "MSFT", Side::Ask, OrderKind::Limit)),
        Command::Submit(sample_order(5, 14, "MSFT", Side::Bid, OrderKind::Market)),
        Command::Cancel {
            id: 1,
            ts_ns: Some(TS0 + 6),
        },
        Command::Cancel {
            id: 999,
            ts_ns: Some(TS0 + 7),
        },
        Command::KillSwitch { enabled: true },
        Command::Submit(sample_order(6, 15, "AAPL", Side::Bid, OrderKind::Limit)),
        Command::Snapshot,
    ];
    let ndjson = [
        format!(r#"{{"cmd":"submit","id":1,"account_id":10,"symbol":"AAPL","side":"ask","kind":"limit","price":"150.25","qty":"5","ts_ns":{},"paper":true}}"#, TS0 + 1),
        format!(r#"{{"cmd":"submit","id":2,"account_id":11,"symbol":"AAPL","side":"bid","kind":"limit","price":"150.25","qty":"2","ts_ns":{},"paper":true}}"#, TS0 + 2),
        format!(r#"{{"cmd":"submit","id":3,"account_id":12,"symbol":"AAPL","side":"bid","kind":"fok","price":"150.25","qty":"5","ts_ns":{},"paper":true}}"#, TS0 + 3),
        format!(r#"{{"cmd":"submit","id":4,"account_id":13,"symbol":"MSFT","side":"ask","kind":"limit","price":"150.25","qty":"5","ts_ns":{},"paper":true}}"#, TS0 + 4),
        format!(r#"{{"cmd":"submit","id":5,"account_id":14,"symbol":"MSFT","side":"bid","kind":"market","price":"0","qty":"5","ts_ns":{},"paper":true}}"#, TS0 + 5),
        format!(r#"{{"cmd":"cancel","id":1,"ts_ns":{}}}"#, TS0 + 6),
        format!(r#"{{"cmd":"cancel","id":999,"ts_ns":{}}}"#, TS0 + 7),
        r#"{"cmd":"kill_switch","enabled":true}"#.to_string(),
        format!(r#"{{"cmd":"submit","id":6,"account_id":15,"symbol":"AAPL","side":"bid","kind":"limit","price":"150.25","qty":"5","ts_ns":{},"paper":true}}"#, TS0 + 6),
        r#"{"cmd":"snapshot"}"#.to_string(),
    ]
    .join("\n")
        + "\n";

    let mut bin_stream = Vec::new();
    write_stream(&mut bin_stream, &cmds).unwrap();

    let base_args = [
        "--market",
        "NYSE",
        "--stp",
        "cancel_newest",
        "--initial-cash",
        "1000000",
    ];
    let out_ndjson = run_cli_bytes(
        &[base_args.as_slice(), &["--batch"]].concat(),
        ndjson.as_bytes(),
    );
    let out_bin = run_cli_bytes(
        &[base_args.as_slice(), &["--binary", "--batch"]].concat(),
        &bin_stream,
    );
    assert!(out_ndjson.status.success());
    assert!(out_bin.status.success());
    assert_eq!(out_ndjson.stdout, out_bin.stdout);

    let ndjson_text = String::from_utf8(out_ndjson.stdout).unwrap();
    let JsonValue::Object(snap_obj) = parse_json(ndjson_text.lines().last().unwrap()).unwrap()
    else {
        panic!("expected json object");
    };

    for (extra, payload, expected_wire) in [
        (
            &["--binary", "--bench-native"][..],
            bin_stream.as_slice(),
            "binary",
        ),
        (&["--bench-native"][..], ndjson.as_bytes(), "ndjson"),
    ] {
        let out = run_cli_bytes(&[base_args.as_slice(), extra].concat(), payload);
        assert!(out.status.success());
        let text = String::from_utf8(out.stdout).unwrap();
        let JsonValue::Object(bench_obj) = parse_json(text.trim()).unwrap() else {
            panic!("expected bench json object");
        };
        assert_eq!(
            bench_obj.get("wire"),
            Some(&JsonValue::String(expected_wire.to_string()))
        );
        assert_eq!(
            bench_obj.get("events"),
            Some(&JsonValue::Number("9".to_string()))
        );
        assert_eq!(
            bench_obj.get("order_not_found_count"),
            Some(&JsonValue::Number("1".to_string()))
        );
        assert_eq!(
            bench_obj.get("error_count"),
            Some(&JsonValue::Number("2".to_string()))
        );
        assert_eq!(bench_obj.get("state_hash"), snap_obj.get("state_hash"));
        assert_eq!(bench_obj.get("canonical"), snap_obj.get("canonical"));
        assert_eq!(bench_obj.get("fill_count"), snap_obj.get("fill_count"));
    }
}

#[test]
fn cli_binary_fails_closed_on_malformed_input_and_paper_zero() {
    let args = ["--market", "NYSE", "--binary"];

    let bad_hdr = run_cli_bytes(&args, b"NOPE");
    assert!(!bad_hdr.status.success());
    assert!(String::from_utf8_lossy(&bad_hdr.stdout).contains(r#""error":"ProtocolError""#));

    let mut trunc = Vec::from(encode_header());
    trunc.extend_from_slice(&[0u8; 12]);
    let bad_trunc = run_cli_bytes(&args, &trunc);
    assert!(!bad_trunc.status.success());
    assert!(String::from_utf8_lossy(&bad_trunc.stdout).contains(r#""error":"ProtocolError""#));

    let mut bad_tag_stream = Vec::from(encode_header());
    let mut bad_tag = [0u8; FRAME_SIZE];
    bad_tag[0] = 77;
    bad_tag_stream.extend_from_slice(&bad_tag);
    let out_tag = run_cli_bytes(&args, &bad_tag_stream);
    assert!(!out_tag.status.success());
    assert!(String::from_utf8_lossy(&out_tag.stdout).contains(r#""error":"ProtocolError""#));

    let mut paper_zero = encode_frame(&Command::Submit(sample_order(
        1,
        10,
        "AAPL",
        Side::Bid,
        OrderKind::Limit,
    )))
    .unwrap();
    paper_zero[1] = 0;

    let mut stream = Vec::from(encode_header());
    stream.extend_from_slice(&paper_zero);
    stream.extend_from_slice(&encode_frame(&Command::Snapshot).unwrap());

    let out_stream = run_cli_bytes(&["--market", "NYSE", "--binary", "--batch"], &stream);
    assert!(out_stream.status.success());
    let s = String::from_utf8(out_stream.stdout).unwrap();
    let lines: Vec<&str> = s.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains(r#""error":"LiveExecutionForbiddenError""#));
    assert!(lines[1].contains(r#""seq":0,"fill_count":0"#));

    let out_native = run_cli_bytes(&["--market", "NYSE", "--binary", "--bench-native"], &stream);
    assert!(!out_native.status.success());
    assert!(String::from_utf8_lossy(&out_native.stdout)
        .contains(r#""error":"LiveExecutionForbiddenError""#));
}
