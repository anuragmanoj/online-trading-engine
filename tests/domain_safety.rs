use std::str::FromStr;

use online_trading_engine::calendar::is_us_dst;
use online_trading_engine::{
    Engine, EngineConfig, EngineError, FixedDec, Market, Order, OrderKind, RiskConfig, RiskManager,
    RiskViolation, Side, SymbolId,
};

fn dec(s: &str) -> FixedDec {
    FixedDec::from_str(s).expect("valid decimal")
}

fn ns(sec: u64) -> u64 {
    sec * 1_000_000_000
}

#[test]
fn fixed_dec_parse_arithmetic_and_overflow() {
    assert_eq!(dec("100.5").to_string(), "100.5");
    assert_eq!(dec("-0.00000001").to_string(), "-0.00000001");
    assert_eq!(dec("0.00000000").to_string(), "0");
    assert_eq!(dec("1.5").checked_mul(dec("-2.25")), Some(dec("-3.375")));
    assert_eq!(dec("10").checked_div(dec("4")), Some(dec("2.5")));
    assert_eq!(dec("1").checked_div(dec("3")), Some(dec("0.33333333")));
    assert_eq!(dec("-1").checked_div(dec("3")), Some(dec("-0.33333333")));
    assert_eq!(dec("10").checked_div(dec("0")), None);

    // Wide intermediate product exceeding i128::MAX without spurious overflow.
    let big = FixedDec::from_raw(i128::MAX / 2);
    assert_eq!(big.checked_mul_div(dec("10"), dec("10")), Some(big));

    // Strict overflow detection and >8 fractional digit rejection.
    assert_eq!(
        FixedDec::from_raw(i128::MAX).checked_add(FixedDec::from_raw(1)),
        None
    );
    assert_eq!(
        FixedDec::from_raw(i128::MIN).checked_sub(FixedDec::from_raw(1)),
        None
    );
    assert!(matches!(
        FixedDec::from_str("1.123456789"),
        Err(EngineError::InvalidDecimal(_))
    ));
    assert!(matches!(
        FixedDec::from_str(""),
        Err(EngineError::InvalidDecimal(_))
    ));
    assert!(matches!(
        FixedDec::from_str("1."),
        Err(EngineError::InvalidDecimal(_))
    ));
}

#[test]
fn paper_false_fails_closed_at_submit() {
    let mut engine = Engine::new(EngineConfig {
        enforce_calendar: false,
        ..EngineConfig::default()
    });
    let live_order = Order {
        id: 1,
        account_id: 1,
        symbol: SymbolId::new("AAPL").unwrap(),
        side: Side::Bid,
        kind: OrderKind::Limit,
        price: dec("100"),
        qty: dec("1"),
        ts_ns: 1,
        paper: false,
    };
    assert_eq!(
        live_order.validate().unwrap_err(),
        EngineError::LiveExecutionForbiddenError
    );
    assert_eq!(
        engine.submit(&live_order).unwrap_err(),
        EngineError::LiveExecutionForbiddenError
    );
    assert_eq!(engine.seq(), 0);
}

#[test]
fn us_and_india_session_calendars_and_dst() {
    // Winter EST: 2026-01-15 14:30-21:00 UTC
    assert!(!Market::Nyse.is_open(ns(1_768_487_399)));
    assert!(Market::Nyse.is_open(ns(1_768_487_400)));
    assert!(Market::Nasdaq.is_open(ns(1_768_510_799)));
    assert!(!Market::Nasdaq.is_open(ns(1_768_510_800)));

    // Summer EDT: 2026-06-15 13:30-20:00 UTC
    assert!(!Market::Nyse.is_open(ns(1_781_530_199)));
    assert!(Market::Nyse.is_open(ns(1_781_530_200)));
    assert!(Market::Nyse.is_open(ns(1_781_553_599)));
    assert!(!Market::Nyse.is_open(ns(1_781_553_600)));

    // Exact 2026 DST transition boundaries
    assert_eq!(is_us_dst(1_772_953_199), Some(false));
    assert_eq!(is_us_dst(1_772_953_200), Some(true));
    assert_eq!(is_us_dst(1_793_512_799), Some(true));
    assert_eq!(is_us_dst(1_793_512_800), Some(false));

    // Pre-2007 DST rule: 2006-03-20 13:30 UTC is 08:30 EST (closed), 14:30 UTC is 09:30 EST (open).
    assert_eq!(is_us_dst(1_142_861_400), Some(false));
    assert!(!Market::Nyse.is_open(ns(1_142_861_400)));
    assert!(Market::Nyse.is_open(ns(1_142_865_000)));

    // Christmas closed, Black Friday 13:00 ET early close, Saturday closed.
    assert!(!Market::Nyse.is_open(ns(1_798_210_800)));
    assert!(Market::Nyse.is_open(ns(1_795_802_399)));
    assert!(!Market::Nyse.is_open(ns(1_795_802_400)));
    assert!(!Market::Nyse.is_open(ns(1_781_362_800)));

    // Out-of-range timestamps fail closed.
    assert_eq!(is_us_dst(i64::MAX), None);
    assert!(!Market::Nyse.is_open(u64::MAX));
    assert!(!Market::Nse.is_open(u64::MAX));

    // India NSE/BSE: 09:15-15:30 IST (03:45-10:00 UTC) and Republic Day holiday.
    assert!(!Market::Nse.is_open(ns(1_781_495_099)));
    assert!(Market::Nse.is_open(ns(1_781_495_100)));
    assert!(Market::Bse.is_open(ns(1_781_517_599)));
    assert!(!Market::Bse.is_open(ns(1_781_517_600)));
    assert!(!Market::Nse.is_open(ns(1_769_403_600)));
}

#[test]
fn risk_caps_and_persistent_kill_switch() {
    let cfg = RiskConfig::new(dec("1000"), dec("10"), dec("200")).unwrap();
    let rm = RiskManager::new(cfg);

    assert!(rm.check_order(dec("1000"), dec("10"), dec("-200")).is_ok());
    assert_eq!(
        rm.check_order(dec("1000.01"), dec("1"), dec("0"))
            .unwrap_err(),
        EngineError::RiskViolation(RiskViolation::MaxOrderNotionalExceeded {
            notional: dec("1000.01"),
            limit: dec("1000"),
        })
    );
    assert_eq!(
        rm.check_order(dec("100"), dec("10.01"), dec("0"))
            .unwrap_err(),
        EngineError::RiskViolation(RiskViolation::MaxSymbolPositionExceeded {
            projected: dec("10.01"),
            limit: dec("10"),
        })
    );
    assert_eq!(
        rm.check_order(dec("100"), dec("1"), dec("-200.01"))
            .unwrap_err(),
        EngineError::RiskViolation(RiskViolation::DailyLossLimitExceeded {
            pnl: dec("-200.01"),
            limit: dec("200"),
        })
    );

    let mut engine = Engine::new(EngineConfig {
        enforce_calendar: false,
        risk: cfg,
        ..EngineConfig::default()
    });
    let rest = Order {
        id: 1,
        account_id: 1,
        symbol: SymbolId::new("AAPL").unwrap(),
        side: Side::Bid,
        kind: OrderKind::Limit,
        price: dec("100"),
        qty: dec("5"),
        ts_ns: 1,
        paper: true,
    };
    engine.submit(&rest).unwrap();
    engine.set_kill_switch(true);

    let blocked = Order {
        id: 2,
        ts_ns: 2,
        ..rest.clone()
    };
    assert_eq!(
        engine.submit(&blocked).unwrap_err(),
        EngineError::RiskViolation(RiskViolation::KillSwitchActive)
    );
    // Cancel stays allowed while kill switch is active.
    assert_eq!(engine.cancel(1, Some(3)).unwrap(), dec("5"));
    // Reset preserves persistent kill switch.
    engine.reset();
    assert!(engine.risk().is_kill_switch_active());
    assert_eq!(
        engine.submit(&blocked).unwrap_err(),
        EngineError::RiskViolation(RiskViolation::KillSwitchActive)
    );
}
