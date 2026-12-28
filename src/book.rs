use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::decimal::FixedDec;
use crate::error::EngineError;
use crate::ledger::SAFE_ORDER_MAG;
use crate::{Fill, Order, OrderKind, Side, StpPolicy, SymbolId};

/// Contiguous arena entry representing a single resting order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OrderSlot {
    pub order_id: u64,
    pub account_id: u64,
    pub side: Side,
    pub price: FixedDec,
    pub qty: FixedDec,
    pub ts_ns: u64,
    pub generation: u64,
    pub active: bool,
}

/// Queue entry linking FIFO order position to an arena slot and generation tag.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct QueueEntry {
    pub order_id: u64,
    pub slot_idx: usize,
    pub generation: u64,
}

/// FIFO queue and aggregated live quantity at a single price level.
#[derive(Clone, Debug, Default)]
pub struct PriceLevel {
    pub total_qty: FixedDec,
    pub(crate) queue: VecDeque<QueueEntry>,
}

/// Snapshot view of a single resting order for deterministic serialization.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestingOrderView {
    pub order_id: u64,
    pub account_id: u64,
    pub qty: FixedDec,
}

/// Snapshot view of a single price level.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LevelSnapshot {
    pub price: FixedDec,
    pub total_qty: FixedDec,
    pub orders: Vec<RestingOrderView>,
}

/// Snapshot view of a symbol's entire L3 order book.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BookSnapshot {
    pub symbol: SymbolId,
    pub bids: Vec<LevelSnapshot>,
    pub asks: Vec<LevelSnapshot>,
}

/// L3 price-time priority order book backed by `BTreeMap` levels and an `OrderSlot` arena.
#[derive(Clone, Debug)]
pub struct OrderBook {
    symbol: SymbolId,
    bids: BTreeMap<Reverse<FixedDec>, PriceLevel>,
    asks: BTreeMap<FixedDec, PriceLevel>,
    arena: Vec<OrderSlot>,
    free_list: Vec<usize>,
    id_to_slot: HashMap<u64, usize>,
    next_generation: u64,
    last_trade_price: Option<FixedDec>,
    high_mag_orders: usize,
    high_mag_levels: usize,
}

impl OrderBook {
    pub fn new(symbol: SymbolId) -> Self {
        Self {
            symbol,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            arena: Vec::new(),
            free_list: Vec::new(),
            id_to_slot: HashMap::new(),
            next_generation: 1,
            last_trade_price: None,
            high_mag_orders: 0,
            high_mag_levels: 0,
        }
    }

    #[inline]
    fn is_high_mag_val(v: FixedDec) -> bool {
        v.raw().unsigned_abs() > SAFE_ORDER_MAG
    }

    #[inline]
    fn is_high_mag_order(price: FixedDec, qty: FixedDec) -> bool {
        Self::is_high_mag_val(price) || Self::is_high_mag_val(qty)
    }

    pub fn has_high_magnitude(&self) -> bool {
        self.high_mag_orders > 0 || self.high_mag_levels > 0
    }

    pub fn symbol(&self) -> &SymbolId {
        &self.symbol
    }

    pub fn last_trade_price(&self) -> Option<FixedDec> {
        self.last_trade_price
    }

    pub fn active_orders(&self) -> usize {
        self.id_to_slot.len()
    }

    pub fn arena_len(&self) -> usize {
        self.arena.len()
    }

    pub fn free_list_len(&self) -> usize {
        self.free_list.len()
    }

    pub fn is_order_active(&self, order_id: u64) -> bool {
        self.id_to_slot.contains_key(&order_id)
    }

    pub fn worst_matching_price(
        &self,
        side: Side,
        limit_price: FixedDec,
        qty: FixedDec,
    ) -> Option<FixedDec> {
        if !qty.is_positive() {
            return None;
        }
        let mut rem = qty;
        let mut worst = None;
        match side {
            Side::Bid => {
                for (price, lvl) in &self.asks {
                    if !limit_price.is_zero() && *price > limit_price {
                        break;
                    }
                    worst = Some(*price);
                    rem = FixedDec::from_raw(rem.raw().saturating_sub(lvl.total_qty.raw()));
                    if !rem.is_positive() {
                        break;
                    }
                }
            }
            Side::Ask => {
                for (Reverse(price), lvl) in &self.bids {
                    if !limit_price.is_zero() && *price < limit_price {
                        break;
                    }
                    worst = Some(*price);
                    rem = FixedDec::from_raw(rem.raw().saturating_sub(lvl.total_qty.raw()));
                    if !rem.is_positive() {
                        break;
                    }
                }
            }
        }
        worst
    }

    pub fn best_bid(&self) -> Option<FixedDec> {
        self.bids.keys().next().map(|Reverse(p)| *p)
    }

    pub fn best_ask(&self) -> Option<FixedDec> {
        self.asks.keys().next().copied()
    }

    pub(crate) fn entry_live(arena: &[OrderSlot], entry: QueueEntry) -> bool {
        if let Some(slot) = arena.get(entry.slot_idx) {
            slot.active && slot.order_id == entry.order_id && slot.generation == entry.generation
        } else {
            false
        }
    }

    pub(crate) fn is_entry_live(&self, entry: QueueEntry) -> bool {
        Self::entry_live(&self.arena, entry)
    }

    pub(crate) fn rest_order(&mut self, order: &Order, qty: FixedDec) -> Result<(), EngineError> {
        if order.symbol != self.symbol {
            return Err(EngineError::InvalidOrder(format!(
                "order symbol {} does not match book {}",
                order.symbol, self.symbol
            )));
        }
        if self.id_to_slot.contains_key(&order.id) {
            return Err(EngineError::DuplicateOrderId(order.id));
        }
        let next_gen = self
            .next_generation
            .checked_add(1)
            .ok_or(EngineError::ArithmeticOverflow)?;
        let current_total = match order.side {
            Side::Bid => self
                .bids
                .get(&Reverse(order.price))
                .map_or(FixedDec::ZERO, |l| l.total_qty),
            Side::Ask => self
                .asks
                .get(&order.price)
                .map_or(FixedDec::ZERO, |l| l.total_qty),
        };
        let new_total = current_total
            .checked_add(qty)
            .ok_or(EngineError::ArithmeticOverflow)?;

        let gen = self.next_generation;
        self.next_generation = next_gen;
        let new_slot = OrderSlot {
            order_id: order.id,
            account_id: order.account_id,
            side: order.side,
            price: order.price,
            qty,
            ts_ns: order.ts_ns,
            generation: gen,
            active: true,
        };
        let slot_idx = if let Some(idx) = self.free_list.pop() {
            self.arena[idx] = new_slot;
            idx
        } else {
            let idx = self.arena.len();
            self.arena.push(new_slot);
            idx
        };
        self.id_to_slot.insert(order.id, slot_idx);
        let entry = QueueEntry {
            order_id: order.id,
            slot_idx,
            generation: gen,
        };
        let level = match order.side {
            Side::Bid => self.bids.entry(Reverse(order.price)).or_default(),
            Side::Ask => self.asks.entry(order.price).or_default(),
        };
        level.total_qty = new_total;
        level.queue.push_back(entry);
        if Self::is_high_mag_order(order.price, qty) {
            self.high_mag_orders += 1;
        }
        if !Self::is_high_mag_val(current_total) && Self::is_high_mag_val(new_total) {
            self.high_mag_levels += 1;
        }
        Ok(())
    }

    pub fn snapshot(&self) -> BookSnapshot {
        let bids = self
            .bids
            .iter()
            .filter_map(|(Reverse(price), level)| {
                let orders: Vec<RestingOrderView> = level
                    .queue
                    .iter()
                    .copied()
                    .filter(|e| self.is_entry_live(*e))
                    .map(|e| {
                        let slot = &self.arena[e.slot_idx];
                        RestingOrderView {
                            order_id: slot.order_id,
                            account_id: slot.account_id,
                            qty: slot.qty,
                        }
                    })
                    .collect();
                if orders.is_empty() {
                    None
                } else {
                    Some(LevelSnapshot {
                        price: *price,
                        total_qty: level.total_qty,
                        orders,
                    })
                }
            })
            .collect();

        let asks = self
            .asks
            .iter()
            .filter_map(|(price, level)| {
                let orders: Vec<RestingOrderView> = level
                    .queue
                    .iter()
                    .copied()
                    .filter(|e| self.is_entry_live(*e))
                    .map(|e| {
                        let slot = &self.arena[e.slot_idx];
                        RestingOrderView {
                            order_id: slot.order_id,
                            account_id: slot.account_id,
                            qty: slot.qty,
                        }
                    })
                    .collect();
                if orders.is_empty() {
                    None
                } else {
                    Some(LevelSnapshot {
                        price: *price,
                        total_qty: level.total_qty,
                        orders,
                    })
                }
            })
            .collect();

        BookSnapshot {
            symbol: self.symbol.clone(),
            bids,
            asks,
        }
    }
}

impl OrderBook {
    pub(crate) fn price_crosses(
        side: Side,
        kind: OrderKind,
        limit_price: FixedDec,
        resting_price: FixedDec,
    ) -> bool {
        if kind == OrderKind::Market && limit_price.is_zero() {
            return true;
        }
        match side {
            Side::Bid => resting_price <= limit_price,
            Side::Ask => resting_price >= limit_price,
        }
    }

    fn preflight_seq(
        &self,
        order: &Order,
        stp: StpPolicy,
        next_seq: u64,
    ) -> Result<(), EngineError> {
        let active_upper = self.id_to_slot.len() as u64;
        if u64::MAX - next_seq >= active_upper {
            return Ok(());
        }
        let mut remaining = order.qty;
        let mut fills_needed: u64 = 0;
        let mut count_level = |price: FixedDec, lvl: &PriceLevel| -> Result<bool, EngineError> {
            if !Self::price_crosses(order.side, order.kind, order.price, price) {
                return Ok(false);
            }
            for entry in lvl.queue.iter().copied() {
                if !self.is_entry_live(entry) {
                    continue;
                }
                if remaining.is_zero() {
                    return Ok(false);
                }
                let slot = &self.arena[entry.slot_idx];
                if slot.account_id == order.account_id {
                    match stp {
                        StpPolicy::None => {}
                        StpPolicy::CancelNewest => return Ok(false),
                        StpPolicy::CancelOldest => continue,
                    }
                }
                let fq = remaining.min(slot.qty);
                remaining = remaining
                    .checked_sub(fq)
                    .ok_or(EngineError::ArithmeticOverflow)?;
                fills_needed = fills_needed
                    .checked_add(1)
                    .ok_or(EngineError::ArithmeticOverflow)?;
            }
            Ok(remaining.is_positive())
        };
        match order.side {
            Side::Bid => {
                for (price, lvl) in &self.asks {
                    if !count_level(*price, lvl)? {
                        break;
                    }
                }
            }
            Side::Ask => {
                for (Reverse(price), lvl) in &self.bids {
                    if !count_level(*price, lvl)? {
                        break;
                    }
                }
            }
        }
        next_seq
            .checked_add(fills_needed)
            .ok_or(EngineError::ArithmeticOverflow)?;
        Ok(())
    }

    /// Matches a validated Limit or Market order in FIFO price-time priority.
    pub fn submit_basic(
        &mut self,
        order: &Order,
        next_seq: &mut u64,
    ) -> Result<Vec<Fill>, EngineError> {
        order.validate()?;
        if order.symbol != self.symbol {
            return Err(EngineError::InvalidOrder(format!(
                "order symbol {} does not match book {}",
                order.symbol, self.symbol
            )));
        }
        if self.id_to_slot.contains_key(&order.id) {
            return Err(EngineError::DuplicateOrderId(order.id));
        }
        self.preflight_seq(order, StpPolicy::None, *next_seq)?;
        let mut remaining = order.qty;
        let mut fills = Vec::new();
        self.match_against_opposite(order, &mut remaining, next_seq, &mut fills)?;

        if remaining.is_positive() && order.kind == OrderKind::Limit {
            self.rest_order(order, remaining)?;
        }
        Ok(fills)
    }

    fn match_against_opposite(
        &mut self,
        order: &Order,
        remaining: &mut FixedDec,
        next_seq: &mut u64,
        fills: &mut Vec<Fill>,
    ) -> Result<(), EngineError> {
        while remaining.is_positive() {
            let best_price = match order.side {
                Side::Bid => self.asks.keys().next().copied(),
                Side::Ask => self.bids.keys().next().map(|Reverse(p)| *p),
            };
            let Some(resting_price) = best_price else {
                break;
            };
            if !Self::price_crosses(order.side, order.kind, order.price, resting_price) {
                break;
            }

            let entry = {
                let arena = &self.arena;
                let level = match order.side {
                    Side::Bid => self.asks.get_mut(&resting_price),
                    Side::Ask => self.bids.get_mut(&Reverse(resting_price)),
                };
                let Some(lvl) = level else { break };
                let mut found = None;
                while let Some(front) = lvl.queue.front().copied() {
                    if Self::entry_live(arena, front) {
                        found = Some(front);
                        break;
                    }
                    lvl.queue.pop_front();
                }
                found
            };

            let Some(front) = entry else {
                match order.side {
                    Side::Bid => {
                        self.asks.remove(&resting_price);
                    }
                    Side::Ask => {
                        self.bids.remove(&Reverse(resting_price));
                    }
                }
                continue;
            };

            let (maker_order_id, maker_account_id, maker_qty) = {
                let slot = &self.arena[front.slot_idx];
                (slot.order_id, slot.account_id, slot.qty)
            };
            let fill_qty = (*remaining).min(maker_qty);
            *remaining = remaining
                .checked_sub(fill_qty)
                .ok_or(EngineError::ArithmeticOverflow)?;

            let seq = *next_seq;
            *next_seq = next_seq
                .checked_add(1)
                .ok_or(EngineError::ArithmeticOverflow)?;
            self.last_trade_price = Some(resting_price);

            fills.push(Fill {
                seq,
                symbol: self.symbol.clone(),
                maker_order_id,
                taker_order_id: order.id,
                maker_account_id,
                taker_account_id: order.account_id,
                taker_side: order.side,
                price: resting_price,
                qty: fill_qty,
                ts_ns: order.ts_ns,
            });

            let (exhausted, dropped_hi_order) = {
                let slot = &mut self.arena[front.slot_idx];
                let was_hi = Self::is_high_mag_order(resting_price, slot.qty);
                slot.qty = slot
                    .qty
                    .checked_sub(fill_qty)
                    .ok_or(EngineError::ArithmeticOverflow)?;
                let ex = if slot.qty.is_zero() {
                    slot.active = false;
                    true
                } else {
                    false
                };
                let now_hi = !ex && Self::is_high_mag_order(resting_price, slot.qty);
                (ex, was_hi && !now_hi)
            };
            if dropped_hi_order {
                self.high_mag_orders = self.high_mag_orders.saturating_sub(1);
            }

            let (remove_level, dropped_hi_level) = {
                let lvl = match order.side {
                    Side::Bid => self.asks.get_mut(&resting_price),
                    Side::Ask => self.bids.get_mut(&Reverse(resting_price)),
                };
                if let Some(lvl) = lvl {
                    let was_hi = Self::is_high_mag_val(lvl.total_qty);
                    lvl.total_qty = lvl
                        .total_qty
                        .checked_sub(fill_qty)
                        .ok_or(EngineError::ArithmeticOverflow)?;
                    let dropped = was_hi && !Self::is_high_mag_val(lvl.total_qty);
                    if exhausted {
                        lvl.queue.pop_front();
                    }
                    (lvl.total_qty.is_zero() || lvl.queue.is_empty(), dropped)
                } else {
                    (false, false)
                }
            };
            if dropped_hi_level {
                self.high_mag_levels = self.high_mag_levels.saturating_sub(1);
            }

            if exhausted {
                self.id_to_slot.remove(&maker_order_id);
                self.free_list.push(front.slot_idx);
            }
            if remove_level {
                match order.side {
                    Side::Bid => {
                        self.asks.remove(&resting_price);
                    }
                    Side::Ask => {
                        self.bids.remove(&Reverse(resting_price));
                    }
                }
            }
        }
        Ok(())
    }
}

impl OrderBook {
    /// Cancels an active resting order in O(1) arena lookup plus O(log P) empty-level cleanup.
    pub fn cancel(&mut self, order_id: u64) -> Result<FixedDec, EngineError> {
        let Some(slot_idx) = self.id_to_slot.remove(&order_id) else {
            return Err(EngineError::OrderNotFound(order_id));
        };
        let slot = &mut self.arena[slot_idx];
        let canceled_qty = slot.qty;
        let side = slot.side;
        let price = slot.price;
        slot.active = false;
        slot.qty = FixedDec::ZERO;
        self.free_list.push(slot_idx);
        if Self::is_high_mag_order(price, canceled_qty) {
            self.high_mag_orders = self.high_mag_orders.saturating_sub(1);
        }

        let (remove_level, dropped_hi_level) = {
            let arena = &self.arena;
            let lvl = match side {
                Side::Bid => self.bids.get_mut(&Reverse(price)),
                Side::Ask => self.asks.get_mut(&price),
            };
            if let Some(lvl) = lvl {
                let was_hi = Self::is_high_mag_val(lvl.total_qty);
                lvl.total_qty = lvl
                    .total_qty
                    .checked_sub(canceled_qty)
                    .ok_or(EngineError::ArithmeticOverflow)?;
                let dropped = was_hi && !Self::is_high_mag_val(lvl.total_qty);
                while let Some(front) = lvl.queue.front().copied() {
                    if Self::entry_live(arena, front) {
                        break;
                    }
                    lvl.queue.pop_front();
                }
                (lvl.total_qty.is_zero() || lvl.queue.is_empty(), dropped)
            } else {
                (false, false)
            }
        };
        if dropped_hi_level {
            self.high_mag_levels = self.high_mag_levels.saturating_sub(1);
        }

        if remove_level {
            match side {
                Side::Bid => {
                    self.bids.remove(&Reverse(price));
                }
                Side::Ask => {
                    self.asks.remove(&price);
                }
            }
        }
        Ok(canceled_qty)
    }

    /// Pre-scans opposite liquidity for an FOK order without mutating book state.
    pub fn available_qty_for(&self, order: &Order) -> Result<FixedDec, EngineError> {
        self.available_qty_with_stp(order, StpPolicy::None)
    }

    /// Submits a validated Limit, Market, IOC, or FOK order.
    pub fn submit(&mut self, order: &Order, next_seq: &mut u64) -> Result<Vec<Fill>, EngineError> {
        order.validate()?;
        if order.symbol != self.symbol {
            return Err(EngineError::InvalidOrder(format!(
                "order symbol {} does not match book {}",
                order.symbol, self.symbol
            )));
        }
        if self.id_to_slot.contains_key(&order.id) {
            return Err(EngineError::DuplicateOrderId(order.id));
        }
        if order.kind == OrderKind::Fok {
            let avail = self.available_qty_for(order)?;
            if avail < order.qty {
                return Err(EngineError::FokRejected(order.id));
            }
        }
        self.submit_basic(order, next_seq)
    }
}

/// Outcome returned when submitting an order to an `OrderBook`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SubmitOutcome {
    pub fills: Vec<Fill>,
    pub canceled_orders: Vec<u64>,
    pub rested_qty: FixedDec,
}

impl OrderBook {
    /// Pre-scans opposite liquidity accounting for STP policy without mutating state.
    pub fn available_qty_with_stp(
        &self,
        order: &Order,
        stp: StpPolicy,
    ) -> Result<FixedDec, EngineError> {
        let mut total = FixedDec::ZERO;
        let mut scan_level = |price: FixedDec, lvl: &PriceLevel| -> Result<bool, EngineError> {
            if !Self::price_crosses(order.side, order.kind, order.price, price) {
                return Ok(false);
            }
            for entry in lvl.queue.iter().copied() {
                if !self.is_entry_live(entry) {
                    continue;
                }
                let slot = &self.arena[entry.slot_idx];
                if slot.account_id == order.account_id {
                    match stp {
                        StpPolicy::None => {}
                        StpPolicy::CancelNewest => return Ok(false),
                        StpPolicy::CancelOldest => continue,
                    }
                }
                let needed = order
                    .qty
                    .checked_sub(total)
                    .ok_or(EngineError::ArithmeticOverflow)?;
                let take = slot.qty.min(needed);
                total = total
                    .checked_add(take)
                    .ok_or(EngineError::ArithmeticOverflow)?;
                if total >= order.qty {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        match order.side {
            Side::Bid => {
                for (price, lvl) in &self.asks {
                    if !scan_level(*price, lvl)? {
                        break;
                    }
                }
            }
            Side::Ask => {
                for (Reverse(price), lvl) in &self.bids {
                    if !scan_level(*price, lvl)? {
                        break;
                    }
                }
            }
        }
        Ok(total)
    }

    /// Submits a validated order with explicit self-trade prevention policy.
    pub fn submit_with_stp(
        &mut self,
        order: &Order,
        stp: StpPolicy,
        next_seq: &mut u64,
    ) -> Result<SubmitOutcome, EngineError> {
        order.validate()?;
        if order.symbol != self.symbol {
            return Err(EngineError::InvalidOrder(format!(
                "order symbol {} does not match book {}",
                order.symbol, self.symbol
            )));
        }
        if self.id_to_slot.contains_key(&order.id) {
            return Err(EngineError::DuplicateOrderId(order.id));
        }
        if order.kind == OrderKind::Fok {
            let avail = self.available_qty_with_stp(order, stp)?;
            if avail < order.qty {
                return Err(EngineError::FokRejected(order.id));
            }
        }
        self.preflight_seq(order, stp, *next_seq)?;

        let mut remaining = order.qty;
        let mut outcome = SubmitOutcome::default();
        let mut cancel_incoming = false;

        while remaining.is_positive() {
            let best_price = match order.side {
                Side::Bid => self.asks.keys().next().copied(),
                Side::Ask => self.bids.keys().next().map(|Reverse(p)| *p),
            };
            let Some(resting_price) = best_price else {
                break;
            };
            if !Self::price_crosses(order.side, order.kind, order.price, resting_price) {
                break;
            }
            let entry = {
                let arena = &self.arena;
                let level = match order.side {
                    Side::Bid => self.asks.get_mut(&resting_price),
                    Side::Ask => self.bids.get_mut(&Reverse(resting_price)),
                };
                let Some(lvl) = level else { break };
                let mut found = None;
                while let Some(front) = lvl.queue.front().copied() {
                    if Self::entry_live(arena, front) {
                        found = Some(front);
                        break;
                    }
                    lvl.queue.pop_front();
                }
                found
            };
            let Some(front) = entry else {
                match order.side {
                    Side::Bid => {
                        self.asks.remove(&resting_price);
                    }
                    Side::Ask => {
                        self.bids.remove(&Reverse(resting_price));
                    }
                }
                continue;
            };

            let (maker_order_id, maker_account_id, maker_qty) = {
                let slot = &self.arena[front.slot_idx];
                (slot.order_id, slot.account_id, slot.qty)
            };

            if maker_account_id == order.account_id {
                match stp {
                    StpPolicy::None => {}
                    StpPolicy::CancelNewest => {
                        outcome.canceled_orders.push(order.id);
                        cancel_incoming = true;
                        break;
                    }
                    StpPolicy::CancelOldest => {
                        self.cancel(maker_order_id)?;
                        outcome.canceled_orders.push(maker_order_id);
                        continue;
                    }
                }
            }

            let fill_qty = remaining.min(maker_qty);
            remaining = remaining
                .checked_sub(fill_qty)
                .ok_or(EngineError::ArithmeticOverflow)?;
            let seq = *next_seq;
            *next_seq = next_seq
                .checked_add(1)
                .ok_or(EngineError::ArithmeticOverflow)?;
            self.last_trade_price = Some(resting_price);

            outcome.fills.push(Fill {
                seq,
                symbol: self.symbol.clone(),
                maker_order_id,
                taker_order_id: order.id,
                maker_account_id,
                taker_account_id: order.account_id,
                taker_side: order.side,
                price: resting_price,
                qty: fill_qty,
                ts_ns: order.ts_ns,
            });

            let (exhausted, dropped_hi_order) = {
                let slot = &mut self.arena[front.slot_idx];
                let was_hi = Self::is_high_mag_order(resting_price, slot.qty);
                slot.qty = slot
                    .qty
                    .checked_sub(fill_qty)
                    .ok_or(EngineError::ArithmeticOverflow)?;
                let ex = if slot.qty.is_zero() {
                    slot.active = false;
                    true
                } else {
                    false
                };
                let now_hi = !ex && Self::is_high_mag_order(resting_price, slot.qty);
                (ex, was_hi && !now_hi)
            };
            if dropped_hi_order {
                self.high_mag_orders = self.high_mag_orders.saturating_sub(1);
            }
            let (remove_level, dropped_hi_level) = {
                let lvl = match order.side {
                    Side::Bid => self.asks.get_mut(&resting_price),
                    Side::Ask => self.bids.get_mut(&Reverse(resting_price)),
                };
                if let Some(lvl) = lvl {
                    let was_hi = Self::is_high_mag_val(lvl.total_qty);
                    lvl.total_qty = lvl
                        .total_qty
                        .checked_sub(fill_qty)
                        .ok_or(EngineError::ArithmeticOverflow)?;
                    let dropped = was_hi && !Self::is_high_mag_val(lvl.total_qty);
                    if exhausted {
                        lvl.queue.pop_front();
                    }
                    (lvl.total_qty.is_zero() || lvl.queue.is_empty(), dropped)
                } else {
                    (false, false)
                }
            };
            if dropped_hi_level {
                self.high_mag_levels = self.high_mag_levels.saturating_sub(1);
            }
            if exhausted {
                self.id_to_slot.remove(&maker_order_id);
                self.free_list.push(front.slot_idx);
            }
            if remove_level {
                match order.side {
                    Side::Bid => {
                        self.asks.remove(&resting_price);
                    }
                    Side::Ask => {
                        self.bids.remove(&Reverse(resting_price));
                    }
                }
            }
        }

        if !cancel_incoming && remaining.is_positive() && order.kind == OrderKind::Limit {
            self.rest_order(order, remaining)?;
            outcome.rested_qty = remaining;
        }
        Ok(outcome)
    }
}
