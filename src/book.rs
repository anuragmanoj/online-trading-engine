use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, VecDeque};

use crate::decimal::FixedDec;
use crate::error::EngineError;
use crate::{Fill, Order, OrderKind, Side, SymbolId};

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
    id_to_slot: HashMap<u64, usize>,
    next_generation: u64,
    last_trade_price: Option<FixedDec>,
}

impl OrderBook {
    pub fn new(symbol: SymbolId) -> Self {
        Self {
            symbol,
            bids: BTreeMap::new(),
            asks: BTreeMap::new(),
            arena: Vec::new(),
            id_to_slot: HashMap::new(),
            next_generation: 1,
            last_trade_price: None,
        }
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

    pub fn best_bid(&self) -> Option<FixedDec> {
        self.bids.keys().next().map(|Reverse(p)| *p)
    }

    pub fn best_ask(&self) -> Option<FixedDec> {
        self.asks.keys().next().copied()
    }

    pub(crate) fn is_entry_live(&self, entry: QueueEntry) -> bool {
        if let Some(slot) = self.arena.get(entry.slot_idx) {
            slot.active && slot.order_id == entry.order_id && slot.generation == entry.generation
        } else {
            false
        }
    }

    pub(crate) fn rest_order(&mut self, order: &Order, qty: FixedDec) -> Result<(), EngineError> {
        if self.id_to_slot.contains_key(&order.id) {
            return Err(EngineError::DuplicateOrderId(order.id));
        }
        let gen = self.next_generation;
        self.next_generation = self
            .next_generation
            .checked_add(1)
            .ok_or(EngineError::ArithmeticOverflow)?;
        let slot_idx = self.arena.len();
        self.arena.push(OrderSlot {
            order_id: order.id,
            account_id: order.account_id,
            side: order.side,
            price: order.price,
            qty,
            ts_ns: order.ts_ns,
            generation: gen,
            active: true,
        });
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
        level.total_qty = level
            .total_qty
            .checked_add(qty)
            .ok_or(EngineError::ArithmeticOverflow)?;
        level.queue.push_back(entry);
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
