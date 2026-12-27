use std::str::FromStr;

use online_trading_engine::{
    sha256_hex, Engine, EngineConfig, EngineError, FixedDec, Ledger, Market, Order, OrderBook,
    OrderKind, Side, StpPolicy, SymbolId,
};

fn dec(s: &str) -> FixedDec {
    FixedDec::from_str(s).expect("valid decimal")
}

fn order(
    (id, account_id): (u64, u64),
    symbol: &str,
    side: Side,
    kind: OrderKind,
    price: &str,
    qty: &str,
    ts_ns: u64,
) -> Order {
    Order {
        id,
        account_id,
        symbol: SymbolId::new(symbol).expect("valid symbol"),
        side,
        kind,
        price: dec(price),
        qty: dec(qty),
        ts_ns,
        paper: true,
    }
}

#[test]
fn fifo_matching_and_partial_fills() {
    let sym = SymbolId::new("AAPL").unwrap();
    let mut book = OrderBook::new(sym);
    let mut seq = 1u64;

    assert!(book
        .submit(
            &order((1, 10), "AAPL", Side::Ask, OrderKind::Limit, "100", "5", 1),
            &mut seq
        )
        .unwrap()
        .is_empty());
    assert!(book
        .submit(
            &order((2, 11), "AAPL", Side::Ask, OrderKind::Limit, "100", "7", 2),
            &mut seq
        )
        .unwrap()
        .is_empty());
    let fills = book
        .submit(
            &order((3, 12), "AAPL", Side::Bid, OrderKind::Limit, "101", "8", 3),
            &mut seq,
        )
        .unwrap();

    assert_eq!(fills.len(), 2);
    assert_eq!(fills[0].maker_order_id, 1);
    assert_eq!(fills[0].qty, dec("5"));
    assert_eq!(fills[0].price, dec("100"));
    assert_eq!(fills[1].maker_order_id, 2);
    assert_eq!(fills[1].qty, dec("3"));
    assert_eq!(book.best_ask(), Some(dec("100")));
    assert_eq!(book.snapshot().asks[0].total_qty, dec("4"));
}

#[test]
fn market_ioc_and_fok_atomic_reject() {
    let sym = SymbolId::new("MSFT").unwrap();
    let mut book = OrderBook::new(sym);
    let mut seq = 1u64;

    assert_eq!(
        book.worst_matching_price(Side::Bid, dec("0"), dec("0")),
        None
    );
    assert_eq!(
        book.worst_matching_price(Side::Ask, dec("0"), dec("-1")),
        None
    );

    book.submit(
        &order((1, 1), "MSFT", Side::Ask, OrderKind::Limit, "200", "5", 1),
        &mut seq,
    )
    .unwrap();
    let before = book.snapshot();

    let err = book
        .submit(
            &order((2, 2), "MSFT", Side::Bid, OrderKind::Fok, "200", "6", 2),
            &mut seq,
        )
        .unwrap_err();
    assert_eq!(err, EngineError::FokRejected(2));
    assert_eq!(book.snapshot(), before);
    assert_eq!(seq, 1);

    let ioc_fills = book
        .submit(
            &order((3, 2), "MSFT", Side::Bid, OrderKind::Ioc, "200", "8", 3),
            &mut seq,
        )
        .unwrap();
    assert_eq!(ioc_fills.len(), 1);
    assert_eq!(ioc_fills[0].qty, dec("5"));
    assert_eq!(book.best_bid(), None);
    assert_eq!(book.best_ask(), None);

    book.submit(
        &order((4, 1), "MSFT", Side::Bid, OrderKind::Limit, "199", "3", 4),
        &mut seq,
    )
    .unwrap();
    let mkt = book
        .submit(
            &order((5, 2), "MSFT", Side::Ask, OrderKind::Market, "0", "10", 5),
            &mut seq,
        )
        .unwrap();
    assert_eq!(mkt.len(), 1);
    assert_eq!(mkt[0].qty, dec("3"));
    assert_eq!(book.active_orders(), 0);
}

#[test]
fn fok_scan_does_not_overflow_combined_large_qty() {
    let sym = SymbolId::new("BIG").unwrap();
    let mut book = OrderBook::new(sym.clone());
    let mut seq = 1u64;
    let half_max = FixedDec::from_raw(i128::MAX / 2 + 10);

    let o1 = Order {
        id: 1,
        account_id: 1,
        symbol: sym.clone(),
        side: Side::Ask,
        kind: OrderKind::Limit,
        price: dec("10"),
        qty: half_max,
        ts_ns: 1,
        paper: true,
    };
    let o2 = Order {
        id: 2,
        account_id: 2,
        symbol: sym.clone(),
        side: Side::Ask,
        kind: OrderKind::Limit,
        price: dec("11"),
        qty: half_max,
        ts_ns: 2,
        paper: true,
    };
    book.submit(&o1, &mut seq).unwrap();
    book.submit(&o2, &mut seq).unwrap();

    let fok = Order {
        id: 3,
        account_id: 3,
        symbol: sym,
        side: Side::Bid,
        kind: OrderKind::Fok,
        price: dec("12"),
        qty: FixedDec::from_raw(i128::MAX),
        ts_ns: 3,
        paper: true,
    };
    let avail = book.available_qty_for(&fok).unwrap();
    assert_eq!(avail, FixedDec::from_raw(i128::MAX));
}

#[test]
fn stp_cancel_newest_and_cancel_oldest() {
    let sym = SymbolId::new("NVDA").unwrap();
    let mut book = OrderBook::new(sym);
    let mut seq = 1u64;

    book.submit_with_stp(
        &order((1, 7), "NVDA", Side::Ask, OrderKind::Limit, "50", "5", 1),
        StpPolicy::CancelNewest,
        &mut seq,
    )
    .unwrap();
    let out_new = book
        .submit_with_stp(
            &order((2, 7), "NVDA", Side::Bid, OrderKind::Limit, "50", "10", 2),
            StpPolicy::CancelNewest,
            &mut seq,
        )
        .unwrap();
    assert!(out_new.fills.is_empty());
    assert_eq!(out_new.canceled_orders, vec![2]);
    assert_eq!(out_new.rested_qty, dec("0"));
    assert_eq!(book.best_ask(), Some(dec("50")));

    book.submit_with_stp(
        &order((3, 8), "NVDA", Side::Ask, OrderKind::Limit, "50", "4", 3),
        StpPolicy::CancelOldest,
        &mut seq,
    )
    .unwrap();
    let out_old = book
        .submit_with_stp(
            &order((4, 7), "NVDA", Side::Bid, OrderKind::Limit, "50", "6", 4),
            StpPolicy::CancelOldest,
            &mut seq,
        )
        .unwrap();
    assert_eq!(out_old.canceled_orders, vec![1]);
    assert_eq!(out_old.fills.len(), 1);
    assert_eq!(out_old.fills[0].maker_order_id, 3);
    assert_eq!(out_old.fills[0].qty, dec("4"));
    assert_eq!(out_old.rested_qty, dec("2"));
}

#[test]
fn symbol_mismatch_and_seq_overflow_are_atomic() {
    let sym = SymbolId::new("AAPL").unwrap();
    let mut book = OrderBook::new(sym);
    let mut seq = 1u64;

    // Crossing and non-crossing symbol mismatch rejected before mutation.
    book.submit(
        &order((1, 1), "AAPL", Side::Ask, OrderKind::Limit, "100", "2", 1),
        &mut seq,
    )
    .unwrap();
    assert!(matches!(
        book.submit(
            &order((2, 2), "GOOG", Side::Bid, OrderKind::Limit, "100", "2", 2),
            &mut seq
        ),
        Err(EngineError::InvalidOrder(_))
    ));
    assert!(matches!(
        book.submit(
            &order((3, 2), "GOOG", Side::Bid, OrderKind::Limit, "90", "2", 3),
            &mut seq
        ),
        Err(EngineError::InvalidOrder(_))
    ));

    // Near u64::MAX with CancelOldest skipping a self-order before 2 smaller fills.
    book.submit(
        &order((10, 99), "AAPL", Side::Ask, OrderKind::Limit, "99", "50", 4),
        &mut seq,
    )
    .unwrap();
    book.submit(
        &order((11, 2), "AAPL", Side::Ask, OrderKind::Limit, "100", "1", 5),
        &mut seq,
    )
    .unwrap();
    let snap_before = book.snapshot();
    let mut near_max = u64::MAX - 1;
    let err = book
        .submit_with_stp(
            &order((12, 99), "AAPL", Side::Bid, OrderKind::Limit, "101", "5", 6),
            StpPolicy::CancelOldest,
            &mut near_max,
        )
        .unwrap_err();
    assert_eq!(err, EngineError::ArithmeticOverflow);
    assert_eq!(book.snapshot(), snap_before);
    assert_eq!(near_max, u64::MAX - 1);
    assert_eq!(book.last_trade_price(), None);
}

#[test]
fn free_list_recycles_slots_without_aliasing() {
    let sym = SymbolId::new("IBM").unwrap();
    let mut book = OrderBook::new(sym);
    let mut seq = 1u64;

    for i in 1..=50u64 {
        book.submit(
            &order((i, 1), "IBM", Side::Bid, OrderKind::Limit, "100", "1", i),
            &mut seq,
        )
        .unwrap();
        book.cancel(i).unwrap();
    }
    assert_eq!(book.active_orders(), 0);
    assert_eq!(book.arena_len(), 1);
    assert_eq!(book.free_list_len(), 1);

    // Reusing an order ID after cancel must not alias stale tombstones.
    book.submit(
        &order((1, 1), "IBM", Side::Bid, OrderKind::Limit, "100", "3", 51),
        &mut seq,
    )
    .unwrap();
    book.submit(
        &order((2, 1), "IBM", Side::Bid, OrderKind::Limit, "100", "4", 52),
        &mut seq,
    )
    .unwrap();
    book.cancel(1).unwrap();
    book.submit(
        &order((1, 2), "IBM", Side::Bid, OrderKind::Limit, "100", "2", 53),
        &mut seq,
    )
    .unwrap();
    assert_eq!(book.snapshot().bids[0].total_qty, dec("6"));
}

#[test]
fn ledger_conservation_vwap_flip_and_monotonic_engine() {
    let mut engine = Engine::new(EngineConfig {
        enforce_calendar: false,
        stp_policy: StpPolicy::CancelNewest,
        ..EngineConfig::default()
    });

    // Long 10 @ 100, then long 10 @ 120 => avg 110; sell 30 @ 130 => close 20 (+400), short 10 @ 130.
    engine
        .submit(&order(
            (1, 2),
            "SPY",
            Side::Ask,
            OrderKind::Limit,
            "100",
            "10",
            10,
        ))
        .unwrap();
    engine
        .submit(&order(
            (2, 1),
            "SPY",
            Side::Bid,
            OrderKind::Limit,
            "100",
            "10",
            11,
        ))
        .unwrap();
    engine
        .submit(&order(
            (3, 2),
            "SPY",
            Side::Ask,
            OrderKind::Limit,
            "120",
            "10",
            12,
        ))
        .unwrap();
    engine
        .submit(&order(
            (4, 1),
            "SPY",
            Side::Bid,
            OrderKind::Limit,
            "120",
            "10",
            13,
        ))
        .unwrap();

    let sym = SymbolId::new("SPY").unwrap();
    let pos1 = &engine.ledger().accounts()[&1].positions[&sym];
    assert_eq!(pos1.avg_cost().unwrap(), dec("110"));

    engine
        .submit(&order(
            (5, 2),
            "SPY",
            Side::Bid,
            OrderKind::Limit,
            "130",
            "30",
            14,
        ))
        .unwrap();
    engine
        .submit(&order(
            (6, 1),
            "SPY",
            Side::Ask,
            OrderKind::Limit,
            "130",
            "30",
            15,
        ))
        .unwrap();

    let acct1 = &engine.ledger().accounts()[&1];
    assert_eq!(acct1.positions[&sym].qty, dec("-10"));
    assert_eq!(acct1.positions[&sym].avg_cost().unwrap(), dec("130"));
    assert_eq!(acct1.realized_pnl, dec("400"));
    assert!(engine.ledger().all_conservation_hold().unwrap());

    // Monotonic timestamp guard.
    assert!(matches!(
        engine.submit(&order(
            (7, 1),
            "SPY",
            Side::Bid,
            OrderKind::Limit,
            "125",
            "1",
            14
        )),
        Err(EngineError::NonMonotonicTimestamp {
            prev_ns: 15,
            got_ns: 14
        })
    ));

    // Confirm Market::Nyse and Ledger::scale compile cleanly as public API.
    assert_eq!(Market::Nyse.as_str(), "NYSE");
    assert_eq!(Ledger::scale(), 100_000_000);
}

#[test]
fn sha256_matches_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn ledger_and_engine_roll_back_atomically_on_settlement_overflow() {
    use online_trading_engine::{AccountState, Fill};

    let sym = SymbolId::new("TEST").unwrap();
    let mut ledger = Ledger::new(dec("1000"));
    ledger.seed_account(2, AccountState::new(FixedDec::from_raw(i128::MAX - 10)));
    let acct_before = ledger.accounts().clone();
    let marks_before = ledger.mark_prices().clone();

    // Second-leg (seller cash + notional) overflow rolls back buyer leg too.
    let fill_sell_ovf = Fill {
        seq: 1,
        symbol: sym.clone(),
        maker_order_id: 1,
        taker_order_id: 2,
        maker_account_id: 2,
        taker_account_id: 1,
        taker_side: Side::Bid,
        price: dec("10"),
        qty: dec("5"),
        ts_ns: 1,
    };
    assert_eq!(
        ledger.apply_fills_atomic(&[fill_sell_ovf]).unwrap_err(),
        EngineError::ArithmeticOverflow
    );
    assert_eq!(ledger.accounts(), &acct_before);
    assert_eq!(ledger.mark_prices(), &marks_before);
    assert_eq!(ledger.fill_count(), 0);

    // Later-fill failure in a multi-fill batch restores fill 1 completely.
    let f1 = Fill {
        seq: 1,
        symbol: sym.clone(),
        maker_order_id: 10,
        taker_order_id: 11,
        maker_account_id: 3,
        taker_account_id: 1,
        taker_side: Side::Bid,
        price: dec("10"),
        qty: dec("2"),
        ts_ns: 2,
    };
    let f2 = Fill {
        seq: 2,
        symbol: sym.clone(),
        maker_order_id: 12,
        taker_order_id: 11,
        maker_account_id: 2,
        taker_account_id: 1,
        taker_side: Side::Bid,
        price: dec("10"),
        qty: dec("2"),
        ts_ns: 2,
    };
    assert_eq!(
        ledger.apply_fills_atomic(&[f1.clone(), f2]).unwrap_err(),
        EngineError::ArithmeticOverflow
    );
    assert_eq!(ledger.accounts(), &acct_before);
    assert_eq!(ledger.mark_prices(), &marks_before);
    assert_eq!(ledger.fill_count(), 0);

    // fill_count == u64::MAX rolls back both legs and marks cleanly.
    ledger.set_fill_count(u64::MAX);
    assert_eq!(
        ledger.apply_fills_atomic(&[f1]).unwrap_err(),
        EngineError::ArithmeticOverflow
    );
    assert_eq!(ledger.accounts(), &acct_before);
    assert_eq!(ledger.mark_prices(), &marks_before);
    assert_eq!(ledger.fill_count(), u64::MAX);

    // Engine::submit rolls back book resting order and sequence when settlement fails.
    let mut engine = Engine::new(EngineConfig {
        enforce_calendar: false,
        ..EngineConfig::default()
    });
    engine
        .ledger_mut()
        .seed_account(2, AccountState::new(FixedDec::from_raw(i128::MAX - 1)));
    engine
        .submit(&order(
            (1, 2),
            "TEST",
            Side::Ask,
            OrderKind::Limit,
            "10",
            "5",
            1,
        ))
        .unwrap();
    let snap_before = engine.snapshot();
    let err = engine
        .submit(&order(
            (2, 1),
            "TEST",
            Side::Bid,
            OrderKind::Limit,
            "10",
            "5",
            2,
        ))
        .unwrap_err();
    assert_eq!(err, EngineError::ArithmeticOverflow);
    assert_eq!(engine.snapshot(), snap_before);
    assert_eq!(engine.seq(), 0);
}
