use std::io::Write;
use std::process::{Command as ProcCommand, Stdio};
use std::str::FromStr;

use online_trading_engine::json::{parse_command, parse_json, Command, MAX_JSON_BYTES};
use online_trading_engine::wire_bin::{decode_frame, encode_frame, FRAME_SIZE, TAG_SUBMIT};
use online_trading_engine::{
    Engine, EngineConfig, EngineError, FixedDec, Order, OrderKind, RiskConfig, RiskViolation, Side,
    SymbolId, SCALE,
};

fn dec(s: &str) -> FixedDec {
    FixedDec::from_str(s).expect("valid decimal")
}

#[test]
fn fixed_dec_boundary_and_overflow_stress() {
    let edges = [
        FixedDec::from_raw(i128::MIN),
        FixedDec::from_raw(i128::MIN + 1),
        FixedDec::from_raw(-SCALE),
        FixedDec::from_raw(-1),
        FixedDec::ZERO,
        FixedDec::from_raw(1),
        FixedDec::ONE,
        FixedDec::from_raw(i128::MAX - 1),
        FixedDec::from_raw(i128::MAX),
    ];

    for &a in &edges {
        let _ = a.checked_neg();
        let _ = a.checked_abs();
        for &b in &edges {
            let _ = a.checked_add(b);
            let _ = a.checked_sub(b);
            let _ = a.checked_mul(b);
            let _ = a.checked_div(b);
            let _ = a.checked_mul_div(b, FixedDec::ONE);
            let _ = a.checked_mul_div(b, FixedDec::ZERO);
            let _ = a.checked_mul_div(b, FixedDec::from_raw(1));
        }
    }

    let min = FixedDec::from_raw(i128::MIN);
    let max = FixedDec::from_raw(i128::MAX);
    assert_eq!(min.checked_neg(), None);
    assert_eq!(min.checked_abs(), None);
    assert_eq!(min.checked_mul(FixedDec::from_raw(-SCALE)), None);
    assert_eq!(max.checked_mul(max), None);
    assert_eq!(max.checked_div(FixedDec::ZERO), None);
    assert_eq!(min.checked_div(FixedDec::from_raw(-SCALE)), None);
    assert_eq!(max.checked_div(FixedDec::from_raw(1)), None);
    assert_eq!(max.checked_mul_div(max, FixedDec::from_raw(1)), None);
    assert_eq!(min.checked_mul_div(FixedDec::ONE, FixedDec::ZERO), None);
    assert_eq!(min.checked_mul_div(FixedDec::ONE, FixedDec::ONE), Some(min));
}

#[test]
fn json_dos_depth_size_and_malformed_payloads() {
    let depth_33 = format!("{}{}", "[".repeat(33), "]".repeat(33));
    assert!(matches!(
        parse_json(&depth_33),
        Err(EngineError::ProtocolError(_))
    ));
    let depth_10k = format!("{}{}", "[".repeat(10_000), "]".repeat(10_000));
    assert!(matches!(
        parse_json(&depth_10k),
        Err(EngineError::ProtocolError(_))
    ));

    let huge_payload = format!(
        r#"{{"cmd":"snapshot","pad":"{}"}}"#,
        "a".repeat(MAX_JSON_BYTES)
    );
    assert!(matches!(
        parse_command(&huge_payload),
        Err(EngineError::ProtocolError(_))
    ));

    let long_string = format!(r#"{{"cmd":"snapshot","s":"{}"}}"#, "x".repeat(4097));
    assert!(matches!(
        parse_json(&long_string),
        Err(EngineError::ProtocolError(_))
    ));

    let huge_num = format!(r#"{{"cmd":"snapshot","n":{}}}"#, "9".repeat(80));
    assert!(matches!(
        parse_json(&huge_num),
        Err(EngineError::ProtocolError(_))
    ));

    let mut many_keys = String::from("{");
    for i in 0..70 {
        if i > 0 {
            many_keys.push(',');
        }
        many_keys.push_str(&format!(r#""k{i}":1"#));
    }
    many_keys.push('}');
    assert!(matches!(
        parse_json(&many_keys),
        Err(EngineError::ProtocolError(_))
    ));

    let many_items = format!("[{}]", vec!["0"; 1025].join(","));
    assert!(matches!(
        parse_json(&many_items),
        Err(EngineError::ProtocolError(_))
    ));

    for bad in [
        "",
        "   ",
        r#"{"cmd":"snapshot""#,
        r#"{"cmd":"snap\uD800"}"#,
        r#"{"cmd":"snap\uDC00"}"#,
        "{\"cmd\":\"snap\x01\"}",
        r#"{"cmd":"snapshot"} trailing"#,
        r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":1.2e3,"qty":1,"ts_ns":1,"paper":true}"#,
    ] {
        assert!(matches!(
            parse_command(bad),
            Err(EngineError::ProtocolError(_))
        ));
    }

    // CLI bounded line reader rejects oversized and invalid-UTF-8 lines without crashing.
    let bin = env!("CARGO_BIN_EXE_online-trading-engine");
    let mut child = ProcCommand::new(bin)
        .args(["--no-calendar", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cli");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        let mut oversized = vec![b'a'; MAX_JSON_BYTES + 128];
        oversized.push(b'\n');
        stdin.write_all(&oversized).unwrap();
        stdin.write_all(&[0xFF, 0xFE, b'\n']).unwrap();
        stdin.write_all(b"{\"cmd\":\"snapshot\"}\n").unwrap();
    }
    let out = child.wait_with_output().expect("wait cli");
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).expect("utf8 stdout");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 3);
    assert!(lines[0].contains(r#""error":"ProtocolError""#));
    assert!(lines[1].contains(r#""error":"ProtocolError""#));
    assert!(lines[2].contains(r#""ok":true,"cmd":"snapshot""#));
}

#[test]
fn hostile_binary_and_ndjson_paper_only_enforcement() {
    for bad_ndjson in [
        r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1,"paper":false}"#,
        r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1,"paper":null}"#,
        r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1,"paper":1}"#,
        r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1,"paper":"true"}"#,
        r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1}"#,
    ] {
        assert_eq!(
            parse_command(bad_ndjson).unwrap_err(),
            EngineError::LiveExecutionForbiddenError
        );
    }

    let valid_submit = encode_frame(&Command::Submit(Order {
        id: 1,
        account_id: 10,
        symbol: SymbolId::new("AAPL").unwrap(),
        side: Side::Bid,
        kind: OrderKind::Limit,
        price: dec("100"),
        qty: dec("1"),
        ts_ns: 1,
        paper: true,
    }))
    .unwrap();

    // Deterministic xorshift64 fuzzing of 512 binary frames: zero panics, strict paper guard.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    for i in 0..512u32 {
        let mut frame = if i % 4 == 0 {
            valid_submit
        } else {
            [0u8; FRAME_SIZE]
        };
        for byte in &mut frame {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            if i % 4 != 0 || (state & 7) == 0 {
                *byte = (state & 0xFF) as u8;
            }
        }
        if i % 8 == 0 {
            frame[0] = TAG_SUBMIT;
            frame[1] = if i % 16 == 0 { 0 } else { 2 };
        }
        let res = decode_frame(&frame);
        if frame[0] == TAG_SUBMIT && frame[1] != 1 {
            assert_eq!(res.unwrap_err(), EngineError::LiveExecutionForbiddenError);
        }
    }
}

#[test]
fn engine_determinism_overflow_rollback_and_kill_switch_invariants() {
    let run_script = || {
        let mut engine = Engine::new(EngineConfig {
            enforce_calendar: false,
            ..EngineConfig::default()
        });
        let base = Order {
            id: 1,
            account_id: 10,
            symbol: SymbolId::new("AAPL").unwrap(),
            side: Side::Ask,
            kind: OrderKind::Limit,
            price: dec("150"),
            qty: dec("5"),
            ts_ns: 100,
            paper: true,
        };
        engine.submit(&base).unwrap();

        // Duplicate order id rejected.
        assert_eq!(
            engine.submit(&base).unwrap_err(),
            EngineError::DuplicateOrderId(1)
        );
        // Non-monotonic timestamp rejected.
        assert_eq!(
            engine
                .submit(&Order {
                    id: 2,
                    ts_ns: 99,
                    ..base.clone()
                })
                .unwrap_err(),
            EngineError::NonMonotonicTimestamp {
                prev_ns: 100,
                got_ns: 99,
            }
        );
        // Kill switch blocks new orders while allowing cancels even at u64::MAX.
        engine.set_kill_switch(true);
        assert_eq!(
            engine
                .submit(&Order {
                    id: 3,
                    ts_ns: u64::MAX,
                    ..base.clone()
                })
                .unwrap_err(),
            EngineError::RiskViolation(RiskViolation::KillSwitchActive)
        );
        assert_eq!(engine.cancel(1, Some(u64::MAX)).unwrap(), dec("5"));
        engine.snapshot().state_hash
    };
    assert_eq!(run_script(), run_script());

    // High-magnitude resting ask + crossing Market buy (price=0, qty=1) whose settlement
    // overflows seller cash in the ledger must roll back the order book cleanly.
    let mut engine = Engine::new(EngineConfig {
        enforce_calendar: false,
        risk: RiskConfig::new(
            FixedDec::from_raw(i128::MAX),
            FixedDec::from_raw(i128::MAX),
            FixedDec::from_raw(i128::MAX),
        )
        .unwrap(),
        ..EngineConfig::default()
    });
    let huge_ask = Order {
        id: 10,
        account_id: 1,
        symbol: SymbolId::new("AAPL").unwrap(),
        side: Side::Ask,
        kind: OrderKind::Limit,
        price: FixedDec::from_raw(i128::MAX - 1000),
        qty: FixedDec::ONE,
        ts_ns: 1,
        paper: true,
    };
    engine.submit(&huge_ask).unwrap();
    let hash_before = engine.snapshot().state_hash;

    let overflow_mkt_bid = Order {
        id: 11,
        account_id: 2,
        symbol: SymbolId::new("AAPL").unwrap(),
        side: Side::Bid,
        kind: OrderKind::Market,
        price: FixedDec::ZERO,
        qty: FixedDec::ONE,
        ts_ns: 2,
        paper: true,
    };
    assert_eq!(
        engine.submit(&overflow_mkt_bid).unwrap_err(),
        EngineError::ArithmeticOverflow
    );
    let sym = SymbolId::new("AAPL").unwrap();
    assert_eq!(engine.snapshot().state_hash, hash_before);
    assert!(engine.book(&sym).unwrap().is_order_active(10));
    assert!(engine.book(&sym).unwrap().has_high_magnitude());

    // Canceling the last high-magnitude resting order restores the fast path.
    assert_eq!(engine.cancel(10, Some(3)).unwrap(), FixedDec::ONE);
    assert!(!engine.book(&sym).unwrap().has_high_magnitude());
}
