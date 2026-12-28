use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use crate::book::{BookSnapshot, OrderBook, SubmitOutcome};
use crate::calendar::Market;
use crate::decimal::FixedDec;
use crate::error::EngineError;
use crate::ledger::{sha256_hex, Ledger};
use crate::risk::{RiskConfig, RiskManager};
use crate::{Order, OrderKind, Side, StpPolicy, SymbolId};

/// Runtime configuration for the deterministic paper-only matching engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineConfig {
    pub market: Market,
    pub enforce_calendar: bool,
    pub enforce_monotonic_ts: bool,
    pub stp_policy: StpPolicy,
    pub default_initial_cash: FixedDec,
    pub risk: RiskConfig,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            market: Market::Nyse,
            enforce_calendar: true,
            enforce_monotonic_ts: true,
            stp_policy: StpPolicy::CancelNewest,
            default_initial_cash: FixedDec::from_i64(10_000_000).unwrap_or(FixedDec::ZERO),
            risk: RiskConfig::permissive(),
        }
    }
}

/// Complete deterministic snapshot of all books, accounts, and positions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineSnapshot {
    pub seq: u64,
    pub fill_count: u64,
    pub kill_switch: bool,
    pub books: Vec<BookSnapshot>,
    pub canonical_state: String,
    pub state_hash: String,
}

/// Orchestrates paper-only validation, session calendars, risk, matching, and ledger state.
#[derive(Clone, Debug)]
pub struct Engine {
    config: EngineConfig,
    risk: RiskManager,
    books: BTreeMap<SymbolId, OrderBook>,
    order_to_symbol: HashMap<u64, SymbolId>,
    ledger: Ledger,
    next_seq: u64,
    last_ts_ns: u64,
}

impl Engine {
    pub fn new(config: EngineConfig) -> Self {
        let risk = RiskManager::new(config.risk);
        let ledger = Ledger::new(config.default_initial_cash);
        Self {
            config,
            risk,
            books: BTreeMap::new(),
            order_to_symbol: HashMap::new(),
            ledger,
            next_seq: 1,
            last_ts_ns: 0,
        }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    pub fn risk(&self) -> &RiskManager {
        &self.risk
    }

    pub fn ledger(&self) -> &Ledger {
        &self.ledger
    }

    pub fn ledger_mut(&mut self) -> &mut Ledger {
        &mut self.ledger
    }

    pub fn book(&self, symbol: &SymbolId) -> Option<&OrderBook> {
        self.books.get(symbol)
    }

    pub fn last_ts_ns(&self) -> u64 {
        self.last_ts_ns
    }

    pub fn seq(&self) -> u64 {
        self.next_seq - 1
    }

    /// Sets the persistent kill switch. Active kill switch blocks new orders while allowing cancels.
    pub fn set_kill_switch(&mut self, active: bool) {
        self.risk.set_kill_switch(active);
    }

    /// Submits a paper-only order with calendar, monotonicity, risk, STP, and ledger checks.
    pub fn submit(&mut self, order: &Order) -> Result<SubmitOutcome, EngineError> {
        order.validate()?;
        if self.config.enforce_monotonic_ts && order.ts_ns < self.last_ts_ns {
            return Err(EngineError::NonMonotonicTimestamp {
                prev_ns: self.last_ts_ns,
                got_ns: order.ts_ns,
            });
        }
        if self.config.enforce_calendar {
            self.config.market.check_open(order.ts_ns)?;
        }
        if self.order_to_symbol.contains_key(&order.id) {
            return Err(EngineError::DuplicateOrderId(order.id));
        }

        let notional = self.estimate_notional(order)?;
        let current_pos = self.ledger.position_qty(order.account_id, &order.symbol);
        let signed_qty = match order.side {
            Side::Bid => order.qty,
            Side::Ask => order
                .qty
                .checked_neg()
                .ok_or(EngineError::ArithmeticOverflow)?,
        };
        let projected_abs_pos = current_pos
            .checked_add(signed_qty)
            .and_then(|v| v.checked_abs())
            .ok_or(EngineError::ArithmeticOverflow)?;
        let total_pnl = self.ledger.account_total_pnl(order.account_id)?;
        self.risk
            .check_order(notional, projected_abs_pos, total_pnl)?;

        let book_existed = self.books.contains_key(&order.symbol);
        let (active_upper, book_high_mag) = self
            .books
            .get(&order.symbol)
            .map_or((0, false), |b| (b.active_orders(), b.has_high_magnitude()));
        let book_backup = if book_high_mag
            || self
                .ledger
                .needs_book_backup(active_upper, order.qty, order.price)
        {
            self.books.get(&order.symbol).cloned()
        } else {
            None
        };
        let book = self
            .books
            .entry(order.symbol.clone())
            .or_insert_with(|| OrderBook::new(order.symbol.clone()));
        let mut seq_cursor = self.next_seq;
        let outcome = match book.submit_with_stp(order, self.config.stp_policy, &mut seq_cursor) {
            Ok(outcome) => outcome,
            Err(err) => {
                if let Some(prev_book) = book_backup {
                    self.books.insert(order.symbol.clone(), prev_book);
                } else if !book_existed {
                    self.books.remove(&order.symbol);
                }
                return Err(err);
            }
        };

        if !outcome.fills.is_empty() {
            if let Err(err) = self.ledger.apply_fills_atomic(&outcome.fills) {
                if let Some(prev_book) = book_backup {
                    self.books.insert(order.symbol.clone(), prev_book);
                } else if !book_existed {
                    self.books.remove(&order.symbol);
                }
                return Err(err);
            }
        }
        self.next_seq = seq_cursor;
        if self.config.enforce_monotonic_ts {
            self.last_ts_ns = order.ts_ns;
        }

        for fill in &outcome.fills {
            if !book.is_order_active(fill.maker_order_id) {
                self.order_to_symbol.remove(&fill.maker_order_id);
            }
        }
        for canceled in &outcome.canceled_orders {
            self.order_to_symbol.remove(canceled);
        }
        if outcome.rested_qty.is_positive() {
            self.order_to_symbol.insert(order.id, order.symbol.clone());
        }
        Ok(outcome)
    }

    /// Cancels an active resting order. Allowed even when the kill switch is active.
    pub fn cancel(&mut self, order_id: u64, ts_ns: Option<u64>) -> Result<FixedDec, EngineError> {
        if let Some(ts) = ts_ns {
            if self.config.enforce_monotonic_ts && ts < self.last_ts_ns {
                return Err(EngineError::NonMonotonicTimestamp {
                    prev_ns: self.last_ts_ns,
                    got_ns: ts,
                });
            }
        }
        let Some(sym) = self.order_to_symbol.get(&order_id).cloned() else {
            return Err(EngineError::OrderNotFound(order_id));
        };
        let Some(book) = self.books.get_mut(&sym) else {
            return Err(EngineError::OrderNotFound(order_id));
        };
        let canceled_qty = book.cancel(order_id)?;
        self.order_to_symbol.remove(&order_id);
        if let Some(ts) = ts_ns {
            if self.config.enforce_monotonic_ts {
                self.last_ts_ns = ts;
            }
        }
        Ok(canceled_qty)
    }

    /// Resets books, ledger, and sequence counters while preserving the persistent kill switch.
    pub fn reset(&mut self) {
        self.books.clear();
        self.order_to_symbol.clear();
        self.ledger.reset();
        self.next_seq = 1;
        self.last_ts_ns = 0;
    }

    /// Emits a deterministic canonical text snapshot and its FIPS 180-4 SHA-256 hex digest.
    pub fn snapshot(&self) -> EngineSnapshot {
        let mut books = Vec::with_capacity(self.books.len());
        let mut canonical = String::new();
        let seq = self.seq();
        let fill_count = self.ledger.fill_count();
        let _ = writeln!(
            canonical,
            "seq={seq}|fills={fill_count}|cash_default={}",
            self.ledger.default_initial_cash().raw()
        );
        for (sym, book) in &self.books {
            let snap = book.snapshot();
            let last_raw = self
                .ledger
                .mark_prices()
                .get(sym)
                .map_or_else(|| "none".to_string(), |p| p.raw().to_string());
            let _ = writeln!(canonical, "SYM:{sym}|last={last_raw}");
            for lvl in &snap.bids {
                let _ = write!(
                    canonical,
                    "BID:{}:{}:[",
                    lvl.price.raw(),
                    lvl.total_qty.raw()
                );
                for (i, o) in lvl.orders.iter().enumerate() {
                    if i > 0 {
                        canonical.push(',');
                    }
                    let _ = write!(canonical, "{}:{}:{}", o.order_id, o.account_id, o.qty.raw());
                }
                canonical.push_str("]\n");
            }
            for lvl in &snap.asks {
                let _ = write!(
                    canonical,
                    "ASK:{}:{}:[",
                    lvl.price.raw(),
                    lvl.total_qty.raw()
                );
                for (i, o) in lvl.orders.iter().enumerate() {
                    if i > 0 {
                        canonical.push(',');
                    }
                    let _ = write!(canonical, "{}:{}:{}", o.order_id, o.account_id, o.qty.raw());
                }
                canonical.push_str("]\n");
            }
            books.push(snap);
        }
        for (acct_id, acct) in self.ledger.accounts() {
            let _ = writeln!(
                canonical,
                "ACCT:{acct_id}|cash={}|realized={}",
                acct.cash.raw(),
                acct.realized_pnl.raw()
            );
            for (sym, pos) in &acct.positions {
                let _ = writeln!(
                    canonical,
                    "POS:{sym}:{}:{}:{}",
                    pos.qty.raw(),
                    pos.cost_basis.raw(),
                    pos.realized_pnl.raw()
                );
            }
        }
        let state_hash = sha256_hex(canonical.as_bytes());
        EngineSnapshot {
            seq,
            fill_count,
            kill_switch: self.risk.is_kill_switch_active(),
            books,
            canonical_state: canonical,
            state_hash,
        }
    }

    fn estimate_notional(&self, order: &Order) -> Result<FixedDec, EngineError> {
        let ref_price = if order.kind == OrderKind::Market && order.price.is_zero() {
            self.books
                .get(&order.symbol)
                .and_then(|b| b.worst_matching_price(order.side, order.price, order.qty))
                .or_else(|| self.ledger.mark_prices().get(&order.symbol).copied())
                .unwrap_or(FixedDec::ZERO)
        } else {
            order.price
        };
        order
            .qty
            .checked_mul(ref_price)
            .ok_or(EngineError::ArithmeticOverflow)
    }
}
