#![forbid(unsafe_code)]

pub mod book;
pub mod calendar;
pub mod decimal;
pub mod engine;
pub mod error;
pub mod json;
pub mod json;
pub mod ledger;
pub mod risk;

pub use book::{BookSnapshot, LevelSnapshot, OrderBook, RestingOrderView, SubmitOutcome};
pub use calendar::Market;
pub use decimal::{FixedDec, DECIMALS, SCALE};
pub use engine::{Engine, EngineConfig, EngineSnapshot};
pub use error::{EngineError, RiskViolation};
pub use json::{parse_command, Command, JsonValue};
pub use json::{parse_command, Command, JsonValue};
pub use ledger::{sha256_hex, AccountState, Ledger, Position};
pub use risk::{RiskConfig, RiskManager};

use std::fmt;

/// Compact owned ticker identifier stored in deterministic sorted maps.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct SymbolId(pub String);

impl SymbolId {
    pub fn new(raw: impl Into<String>) -> Result<Self, EngineError> {
        let s = raw.into();
        if s.is_empty()
            || s.len() > 16
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        {
            return Err(EngineError::InvalidOrder(format!("invalid symbol: {s}")));
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SymbolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Order side.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Side {
    Bid,
    Ask,
}

impl Side {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bid => "bid",
            Self::Ask => "ask",
        }
    }

    pub const fn opposite(self) -> Self {
        match self {
            Self::Bid => Self::Ask,
            Self::Ask => Self::Bid,
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, EngineError> {
        match s {
            "bid" | "BUY" | "buy" => Ok(Self::Bid),
            "ask" | "SELL" | "sell" => Ok(Self::Ask),
            other => Err(EngineError::InvalidOrder(format!("invalid side: {other}"))),
        }
    }
}

/// Order execution policy.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum OrderKind {
    Limit,
    Market,
    Ioc,
    Fok,
}

impl OrderKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Limit => "limit",
            Self::Market => "market",
            Self::Ioc => "ioc",
            Self::Fok => "fok",
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, EngineError> {
        match s {
            "limit" | "Limit" | "LIMIT" => Ok(Self::Limit),
            "market" | "Market" | "MARKET" => Ok(Self::Market),
            "ioc" | "IOC" => Ok(Self::Ioc),
            "fok" | "FOK" => Ok(Self::Fok),
            other => Err(EngineError::InvalidOrder(format!(
                "invalid order kind: {other}"
            ))),
        }
    }
}

/// Self-trade prevention policy evaluated when incoming and resting accounts match.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum StpPolicy {
    None,
    #[default]
    CancelNewest,
    CancelOldest,
}

impl StpPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::CancelNewest => "cancel_newest",
            Self::CancelOldest => "cancel_oldest",
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, EngineError> {
        match s {
            "none" => Ok(Self::None),
            "cancel_newest" => Ok(Self::CancelNewest),
            "cancel_oldest" => Ok(Self::CancelOldest),
            other => Err(EngineError::InvalidOrder(format!(
                "invalid stp policy: {other}"
            ))),
        }
    }
}

/// Simulation-only order request. `paper` must be strictly `true`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Order {
    pub id: u64,
    pub account_id: u64,
    pub symbol: SymbolId,
    pub side: Side,
    pub kind: OrderKind,
    pub price: FixedDec,
    pub qty: FixedDec,
    pub ts_ns: u64,
    pub paper: bool,
}

impl Order {
    /// Fails closed if `paper` is false or quantity/price invariants are violated.
    pub fn validate(&self) -> Result<(), EngineError> {
        if !self.paper {
            return Err(EngineError::LiveExecutionForbiddenError);
        }
        if self.id == 0 {
            return Err(EngineError::InvalidOrder(
                "order id must be > 0".to_string(),
            ));
        }
        if !self.qty.is_positive() {
            return Err(EngineError::InvalidOrder(
                "order qty must be > 0".to_string(),
            ));
        }
        if self.kind != OrderKind::Market && !self.price.is_positive() {
            return Err(EngineError::InvalidOrder(
                "non-market order price must be > 0".to_string(),
            ));
        }
        if self.kind == OrderKind::Market && self.price.is_negative() {
            return Err(EngineError::InvalidOrder(
                "market order price collar must be >= 0".to_string(),
            ));
        }
        Ok(())
    }
}

/// Executed match record emitted in deterministic price-time order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fill {
    pub seq: u64,
    pub symbol: SymbolId,
    pub maker_order_id: u64,
    pub taker_order_id: u64,
    pub maker_account_id: u64,
    pub taker_account_id: u64,
    pub taker_side: Side,
    pub price: FixedDec,
    pub qty: FixedDec,
    pub ts_ns: u64,
}
