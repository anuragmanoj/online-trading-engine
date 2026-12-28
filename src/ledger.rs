use std::collections::BTreeMap;

use crate::decimal::{mul_div_trunc, FixedDec, SCALE};
use crate::error::EngineError;
use crate::{Fill, Side, SymbolId};

/// Per-symbol inventory and VWAP cost basis tracked per account.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Position {
    pub qty: FixedDec,
    /// Signed cost basis in quote currency matching the sign of `qty`.
    pub cost_basis: FixedDec,
    pub realized_pnl: FixedDec,
}

impl Position {
    /// Returns the volume-weighted average entry price, or zero when flat.
    pub fn avg_cost(&self) -> Result<FixedDec, EngineError> {
        if self.qty.is_zero() {
            return Ok(FixedDec::ZERO);
        }
        self.cost_basis
            .checked_div(self.qty)
            .ok_or(EngineError::ArithmeticOverflow)
    }

    pub fn unrealized_pnl(&self, mark_price: FixedDec) -> Result<FixedDec, EngineError> {
        if self.qty.is_zero() {
            return Ok(FixedDec::ZERO);
        }
        let market_value = self
            .qty
            .checked_mul(mark_price)
            .ok_or(EngineError::ArithmeticOverflow)?;
        market_value
            .checked_sub(self.cost_basis)
            .ok_or(EngineError::ArithmeticOverflow)
    }
}

/// Cash, realized PnL, and symbol positions for a single simulation account.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccountState {
    pub initial_cash: FixedDec,
    pub cash: FixedDec,
    pub realized_pnl: FixedDec,
    pub positions: BTreeMap<SymbolId, Position>,
}

impl AccountState {
    pub fn new(initial_cash: FixedDec) -> Self {
        Self {
            initial_cash,
            cash: initial_cash,
            realized_pnl: FixedDec::ZERO,
            positions: BTreeMap::new(),
        }
    }

    /// Exact conservation check: `cash + sum(cost_basis) - realized_pnl == initial_cash`.
    pub fn conservation_holds(&self) -> Result<bool, EngineError> {
        let mut basis_sum = FixedDec::ZERO;
        for pos in self.positions.values() {
            basis_sum = basis_sum
                .checked_add(pos.cost_basis)
                .ok_or(EngineError::ArithmeticOverflow)?;
        }
        let equity_basis = self
            .cash
            .checked_add(basis_sum)
            .and_then(|v| v.checked_sub(self.realized_pnl))
            .ok_or(EngineError::ArithmeticOverflow)?;
        Ok(equity_basis == self.initial_cash)
    }

    pub fn total_pnl(&self, marks: &BTreeMap<SymbolId, FixedDec>) -> Result<FixedDec, EngineError> {
        let mut total = self.realized_pnl;
        for (sym, pos) in &self.positions {
            if let Some(mark) = marks.get(sym) {
                total = total
                    .checked_add(pos.unrealized_pnl(*mark)?)
                    .ok_or(EngineError::ArithmeticOverflow)?;
            }
        }
        Ok(total)
    }
}

/// Threshold above which a value triggers book backup before settlement.
const SAFE_LEDGER_MAG: u128 = (i128::MAX as u128) / 8;
/// Order magnitude threshold above which `qty * price` may exceed safe headroom.
pub(crate) const SAFE_ORDER_MAG: u128 = 1_000_000_000_000_000_000; // 10^18 raw (10^10 whole units)

/// Double-entry paper ledger maintaining cash, positions, VWAP cost basis, and PnL.
#[derive(Clone, Debug)]
pub struct Ledger {
    default_initial_cash: FixedDec,
    accounts: BTreeMap<u64, AccountState>,
    mark_prices: BTreeMap<SymbolId, FixedDec>,
    fill_count: u64,
    high_magnitude: bool,
}

struct LegSnapshot {
    cash: FixedDec,
    realized_pnl: FixedDec,
    pos: Option<Position>,
}

impl Ledger {
    pub fn new(default_initial_cash: FixedDec) -> Self {
        let high_magnitude = default_initial_cash.raw().unsigned_abs() > SAFE_LEDGER_MAG;
        Self {
            default_initial_cash,
            accounts: BTreeMap::new(),
            mark_prices: BTreeMap::new(),
            fill_count: 0,
            high_magnitude,
        }
    }

    /// Returns true if settlement could overflow and the caller should snapshot the book.
    pub fn needs_book_backup(&self, max_new_fills: usize, qty: FixedDec, price: FixedDec) -> bool {
        self.high_magnitude
            || u64::MAX - self.fill_count < max_new_fills as u64
            || qty.raw().unsigned_abs() > SAFE_ORDER_MAG
            || price.raw().unsigned_abs() > SAFE_ORDER_MAG
    }

    /// Seeds an account state directly while keeping overflow tracking accurate.
    pub fn seed_account(&mut self, account_id: u64, state: AccountState) {
        if state.cash.raw().unsigned_abs() > SAFE_LEDGER_MAG
            || state.realized_pnl.raw().unsigned_abs() > SAFE_LEDGER_MAG
            || state.positions.values().any(|p| {
                p.qty.raw().unsigned_abs() > SAFE_LEDGER_MAG
                    || p.cost_basis.raw().unsigned_abs() > SAFE_LEDGER_MAG
                    || p.realized_pnl.raw().unsigned_abs() > SAFE_LEDGER_MAG
            })
        {
            self.high_magnitude = true;
        }
        self.accounts.insert(account_id, state);
    }

    /// Overrides `fill_count` for boundary testing.
    pub fn set_fill_count(&mut self, count: u64) {
        self.fill_count = count;
    }

    pub fn default_initial_cash(&self) -> FixedDec {
        self.default_initial_cash
    }

    pub fn fill_count(&self) -> u64 {
        self.fill_count
    }

    pub fn accounts(&self) -> &BTreeMap<u64, AccountState> {
        &self.accounts
    }

    pub fn mark_prices(&self) -> &BTreeMap<SymbolId, FixedDec> {
        &self.mark_prices
    }

    pub fn position_qty(&self, account_id: u64, symbol: &SymbolId) -> FixedDec {
        self.accounts
            .get(&account_id)
            .and_then(|a| a.positions.get(symbol))
            .map_or(FixedDec::ZERO, |p| p.qty)
    }

    pub fn account_total_pnl(&self, account_id: u64) -> Result<FixedDec, EngineError> {
        match self.accounts.get(&account_id) {
            Some(acct) => acct.total_pnl(&self.mark_prices),
            None => Ok(FixedDec::ZERO),
        }
    }

    pub fn all_conservation_hold(&self) -> Result<bool, EngineError> {
        for acct in self.accounts.values() {
            if !acct.conservation_holds()? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Applies a batch of fills atomically using a per-leg undo log (no full-ledger clone).
    pub fn apply_fills_atomic(&mut self, fills: &[Fill]) -> Result<(), EngineError> {
        let orig_fill_count = self.fill_count;
        let mut leg_undo: Vec<(u64, SymbolId, Option<LegSnapshot>)> =
            Vec::with_capacity(fills.len() * 2);
        let mut mark_undo: Vec<(SymbolId, Option<FixedDec>)> = Vec::with_capacity(fills.len());

        let mut res = Ok(());
        for fill in fills {
            let (buy_acct, sell_acct) = match fill.taker_side {
                Side::Bid => (fill.taker_account_id, fill.maker_account_id),
                Side::Ask => (fill.maker_account_id, fill.taker_account_id),
            };
            let prev_buy = self.snapshot_leg(buy_acct, &fill.symbol);
            if let Err(err) =
                self.apply_leg(buy_acct, &fill.symbol, Side::Bid, fill.qty, fill.price)
            {
                leg_undo.push((buy_acct, fill.symbol.clone(), prev_buy));
                res = Err(err);
                break;
            }
            leg_undo.push((buy_acct, fill.symbol.clone(), prev_buy));

            let prev_sell = self.snapshot_leg(sell_acct, &fill.symbol);
            if let Err(err) =
                self.apply_leg(sell_acct, &fill.symbol, Side::Ask, fill.qty, fill.price)
            {
                leg_undo.push((sell_acct, fill.symbol.clone(), prev_sell));
                res = Err(err);
                break;
            }
            leg_undo.push((sell_acct, fill.symbol.clone(), prev_sell));

            let prev_mark = self.mark_prices.insert(fill.symbol.clone(), fill.price);
            mark_undo.push((fill.symbol.clone(), prev_mark));
            match self.fill_count.checked_add(1) {
                Some(n) => self.fill_count = n,
                None => {
                    res = Err(EngineError::ArithmeticOverflow);
                    break;
                }
            }
        }

        if res.is_err() {
            self.fill_count = orig_fill_count;
            for (sym, prev_mark) in mark_undo.into_iter().rev() {
                match prev_mark {
                    Some(p) => {
                        self.mark_prices.insert(sym, p);
                    }
                    None => {
                        self.mark_prices.remove(&sym);
                    }
                }
            }
            for (acct_id, sym, prev_leg) in leg_undo.into_iter().rev() {
                match prev_leg {
                    None => {
                        self.accounts.remove(&acct_id);
                    }
                    Some(prev) => {
                        if let Some(acct) = self.accounts.get_mut(&acct_id) {
                            acct.cash = prev.cash;
                            acct.realized_pnl = prev.realized_pnl;
                            match prev.pos {
                                Some(p) => {
                                    acct.positions.insert(sym, p);
                                }
                                None => {
                                    acct.positions.remove(&sym);
                                }
                            }
                        }
                    }
                }
            }
        }
        res
    }

    fn snapshot_leg(&self, account_id: u64, symbol: &SymbolId) -> Option<LegSnapshot> {
        self.accounts.get(&account_id).map(|acct| LegSnapshot {
            cash: acct.cash,
            realized_pnl: acct.realized_pnl,
            pos: acct.positions.get(symbol).cloned(),
        })
    }

    /// Applies both maker and taker legs of a fill atomically and updates the mark price.
    pub fn apply_fill(&mut self, fill: &Fill) -> Result<(), EngineError> {
        self.apply_fills_atomic(std::slice::from_ref(fill))
    }

    fn apply_leg(
        &mut self,
        account_id: u64,
        symbol: &SymbolId,
        side: Side,
        qty: FixedDec,
        price: FixedDec,
    ) -> Result<(), EngineError> {
        let default_cash = self.default_initial_cash;
        let acct = self
            .accounts
            .entry(account_id)
            .or_insert_with(|| AccountState::new(default_cash));
        let pos = acct.positions.entry(symbol.clone()).or_default();

        let signed_qty = match side {
            Side::Bid => qty,
            Side::Ask => qty.checked_neg().ok_or(EngineError::ArithmeticOverflow)?,
        };

        let pos_qty = pos.qty;
        let same_dir = pos_qty.is_zero() || (pos_qty.is_positive() == signed_qty.is_positive());

        if same_dir {
            let leg_notional = qty
                .checked_mul(price)
                .ok_or(EngineError::ArithmeticOverflow)?;
            let signed_notional = match side {
                Side::Bid => leg_notional,
                Side::Ask => leg_notional
                    .checked_neg()
                    .ok_or(EngineError::ArithmeticOverflow)?,
            };
            acct.cash = acct
                .cash
                .checked_sub(signed_notional)
                .ok_or(EngineError::ArithmeticOverflow)?;
            pos.qty = pos
                .qty
                .checked_add(signed_qty)
                .ok_or(EngineError::ArithmeticOverflow)?;
            pos.cost_basis = pos
                .cost_basis
                .checked_add(signed_notional)
                .ok_or(EngineError::ArithmeticOverflow)?;
            let hi = Self::is_high_magnitude(acct.cash, acct.realized_pnl, pos);
            self.high_magnitude |= hi;
            return Ok(());
        }

        // Closing part or all of an existing position, and possibly flipping direction.
        let abs_pos = pos_qty
            .checked_abs()
            .ok_or(EngineError::ArithmeticOverflow)?;
        let close_qty = qty.min(abs_pos);
        let open_qty = qty
            .checked_sub(close_qty)
            .ok_or(EngineError::ArithmeticOverflow)?;

        let close_notional = close_qty
            .checked_mul(price)
            .ok_or(EngineError::ArithmeticOverflow)?;
        let released_basis = if close_qty == abs_pos {
            pos.cost_basis
        } else {
            let raw = mul_div_trunc(pos.cost_basis.raw(), close_qty.raw(), abs_pos.raw() as u128)
                .ok_or(EngineError::ArithmeticOverflow)?;
            FixedDec::from_raw(raw)
        };

        let (cash_delta, realized_delta, qty_delta) = match side {
            // Buying closes a short (negative cost basis).
            Side::Bid => (
                close_notional
                    .checked_neg()
                    .ok_or(EngineError::ArithmeticOverflow)?,
                close_notional
                    .checked_neg()
                    .and_then(|v| v.checked_sub(released_basis))
                    .ok_or(EngineError::ArithmeticOverflow)?,
                close_qty,
            ),
            // Selling closes a long (positive cost basis).
            Side::Ask => (
                close_notional,
                close_notional
                    .checked_sub(released_basis)
                    .ok_or(EngineError::ArithmeticOverflow)?,
                close_qty
                    .checked_neg()
                    .ok_or(EngineError::ArithmeticOverflow)?,
            ),
        };

        acct.cash = acct
            .cash
            .checked_add(cash_delta)
            .ok_or(EngineError::ArithmeticOverflow)?;
        acct.realized_pnl = acct
            .realized_pnl
            .checked_add(realized_delta)
            .ok_or(EngineError::ArithmeticOverflow)?;
        pos.realized_pnl = pos
            .realized_pnl
            .checked_add(realized_delta)
            .ok_or(EngineError::ArithmeticOverflow)?;
        pos.cost_basis = pos
            .cost_basis
            .checked_sub(released_basis)
            .ok_or(EngineError::ArithmeticOverflow)?;
        pos.qty = pos
            .qty
            .checked_add(qty_delta)
            .ok_or(EngineError::ArithmeticOverflow)?;

        if open_qty.is_positive() {
            let open_notional = open_qty
                .checked_mul(price)
                .ok_or(EngineError::ArithmeticOverflow)?;
            let (open_signed_qty, open_signed_notional) = match side {
                Side::Bid => (open_qty, open_notional),
                Side::Ask => (
                    open_qty
                        .checked_neg()
                        .ok_or(EngineError::ArithmeticOverflow)?,
                    open_notional
                        .checked_neg()
                        .ok_or(EngineError::ArithmeticOverflow)?,
                ),
            };
            acct.cash = acct
                .cash
                .checked_sub(open_signed_notional)
                .ok_or(EngineError::ArithmeticOverflow)?;
            pos.qty = open_signed_qty;
            pos.cost_basis = open_signed_notional;
        }
        let hi = Self::is_high_magnitude(acct.cash, acct.realized_pnl, pos);
        self.high_magnitude |= hi;
        Ok(())
    }

    fn is_high_magnitude(cash: FixedDec, realized: FixedDec, pos: &Position) -> bool {
        cash.raw().unsigned_abs() > SAFE_LEDGER_MAG
            || realized.raw().unsigned_abs() > SAFE_LEDGER_MAG
            || pos.qty.raw().unsigned_abs() > SAFE_LEDGER_MAG
            || pos.cost_basis.raw().unsigned_abs() > SAFE_LEDGER_MAG
            || pos.realized_pnl.raw().unsigned_abs() > SAFE_LEDGER_MAG
    }

    pub fn reset(&mut self) {
        self.accounts.clear();
        self.mark_prices.clear();
        self.fill_count = 0;
        self.high_magnitude = self.default_initial_cash.raw().unsigned_abs() > SAFE_LEDGER_MAG;
    }

    /// Unused constant check helper exposed for clarity.
    pub const fn scale() -> i128 {
        SCALE
    }
}

/// FIPS 180-4 SHA-256 hex digest implemented with pure Rust standard library code.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.as_chunks::<64>().0 {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}
