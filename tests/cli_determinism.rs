use std::io::Write;
use std::process::{Command, Stdio};

use online_trading_engine::{parse_command, EngineError};

fn run_cli(input: &str) -> String {
    let bin = env!("CARGO_BIN_EXE_online-trading-engine");
    let mut child = Command::new(bin)
        .args([
            "--market",
            "NYSE",
            "--stp",
            "cancel_newest",
            "--initial-cash",
            "1000000",
            "--batch",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn cli binary");

    child
        .stdin
        .take()
        .expect("stdin pipe")
        .write_all(input.as_bytes())
        .expect("write stdin");

    let output = child.wait_with_output().expect("wait cli");
    assert!(
        output.status.success(),
        "cli failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf8 stdout")
}

#[test]
fn json_parser_guards_paper_flag_and_nesting() {
    assert_eq!(
        parse_command(
            r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1781532000000000000,"paper":false}"#
        )
        .unwrap_err(),
        EngineError::LiveExecutionForbiddenError
    );
    assert_eq!(
        parse_command(
            r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1781532000000000000}"#
        )
        .unwrap_err(),
        EngineError::LiveExecutionForbiddenError
    );
    assert_eq!(
        parse_command(
            r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":"100","qty":"1","ts_ns":1781532000000000000,"paper":"true"}"#
        )
        .unwrap_err(),
        EngineError::LiveExecutionForbiddenError
    );
    assert!(matches!(
        parse_command(r#"{"cmd":"snapshot","cmd":"snapshot"}"#),
        Err(EngineError::ProtocolError(_))
    ));
    let nested = format!(
        r#"{{"cmd":"snapshot","x":{}{}}}"#,
        "[".repeat(40),
        "]".repeat(40)
    );
    assert!(matches!(
        parse_command(&nested),
        Err(EngineError::ProtocolError(ref msg)) if msg.contains("nesting limit")
    ));
    assert!(matches!(
        parse_command(
            r#"{"cmd":"submit","id":1,"symbol":"AAPL","side":"bid","kind":"limit","price":1e2,"qty":1,"ts_ns":1781532000000000000,"paper":true}"#
        ),
        Err(EngineError::ProtocolError(_))
    ));
}

#[test]
fn ndjson_replay_is_byte_identical_and_kill_switch_persists() {
    let ts0: u64 = 1_781_532_000_000_000_000; // 2026-06-15 14:00:00 UTC (NYSE open)
    let stream = [
        format!(
            r#"{{"cmd":"submit","id":1,"account_id":10,"symbol":"AAPL","side":"ask","kind":"limit","price":"150.25","qty":"10","ts_ns":{ts0},"paper":true}}"#
        ),
        format!(
            r#"{{"cmd":"submit","id":2,"account_id":11,"symbol":"AAPL","side":"bid","kind":"limit","price":"150.25","qty":"4","ts_ns":{},"paper":true}}"#,
            ts0 + 1
        ),
        format!(
            r#"{{"cmd":"submit","id":3,"account_id":12,"symbol":"AAPL","side":"bid","kind":"fok","price":"150.25","qty":"20","ts_ns":{},"paper":true}}"#,
            ts0 + 2
        ),
        format!(
            r#"{{"cmd":"submit","id":4,"account_id":12,"symbol":"AAPL","side":"bid","kind":"limit","price":"150.25","qty":"1","ts_ns":{},"paper":false}}"#,
            ts0 + 3
        ),
        r#"{"cmd":"kill_switch","enabled":true}"#.to_string(),
        format!(
            r#"{{"cmd":"submit","id":5,"account_id":12,"symbol":"AAPL","side":"bid","kind":"limit","price":"149","qty":"1","ts_ns":{},"paper":true}}"#,
            ts0 + 4
        ),
        format!(r#"{{"cmd":"cancel","id":1,"ts_ns":{}}}"#, ts0 + 5),
        r#"{"cmd":"snapshot"}"#.to_string(),
        r#"{"cmd":"reset"}"#.to_string(),
        r#"{"cmd":"snapshot"}"#.to_string(),
    ]
    .join("\n")
        + "\n";

    let out_a = run_cli(&stream);
    let out_b = run_cli(&stream);
    assert_eq!(out_a, out_b);

    let lines: Vec<&str> = out_a.lines().collect();
    assert_eq!(lines.len(), 10);
    assert!(lines[2].contains(r#""error":"FokRejected""#));
    assert!(lines[3].contains(r#""error":"LiveExecutionForbiddenError""#));
    assert!(lines[5].contains(r#""error":"RiskViolation""#));
    assert!(lines[6].contains(r#""cmd":"cancel""#));
    assert!(lines[6].contains(r#""canceled_qty":"6""#));
    assert!(lines[8].contains(r#""kill_switch":true"#));
    assert!(lines[9].contains(r#""kill_switch":true"#));
}
