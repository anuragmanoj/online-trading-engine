use std::fmt;

use crate::decimal::FixedDec;

/// Reasons a pre-trade risk check may reject an order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RiskViolation {
    KillSwitchActive,
    MaxOrderNotionalExceeded {
        notional: FixedDec,
        limit: FixedDec,
    },
    MaxSymbolPositionExceeded {
        projected: FixedDec,
        limit: FixedDec,
    },
    DailyLossLimitExceeded {
        pnl: FixedDec,
        limit: FixedDec,
    },
}

impl fmt::Display for RiskViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::KillSwitchActive => f.write_str("kill switch is active"),
            Self::MaxOrderNotionalExceeded { notional, limit } => {
                write!(f, "order notional {notional} exceeds limit {limit}")
            }
            Self::MaxSymbolPositionExceeded { projected, limit } => {
                write!(f, "projected position {projected} exceeds limit {limit}")
            }
            Self::DailyLossLimitExceeded { pnl, limit } => {
                write!(f, "daily pnl {pnl} exceeds loss limit -{limit}")
            }
        }
    }
}

/// Errors emitted by validation, risk, matching, calendar, and protocol layers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EngineError {
    LiveExecutionForbiddenError,
    InvalidOrder(String),
    InvalidDecimal(String),
    ArithmeticOverflow,
    DivisionByZero,
    MarketClosed { market: &'static str, ts_ns: u64 },
    RiskViolation(RiskViolation),
    DuplicateOrderId(u64),
    OrderNotFound(u64),
    FokRejected(u64),
    NonMonotonicTimestamp { prev_ns: u64, got_ns: u64 },
    ProtocolError(String),
}

impl EngineError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::LiveExecutionForbiddenError => "LiveExecutionForbiddenError",
            Self::InvalidOrder(_) => "InvalidOrder",
            Self::InvalidDecimal(_) => "InvalidDecimal",
            Self::ArithmeticOverflow => "ArithmeticOverflow",
            Self::DivisionByZero => "DivisionByZero",
            Self::MarketClosed { .. } => "MarketClosed",
            Self::RiskViolation(_) => "RiskViolation",
            Self::DuplicateOrderId(_) => "DuplicateOrderId",
            Self::OrderNotFound(_) => "OrderNotFound",
            Self::FokRejected(_) => "FokRejected",
            Self::NonMonotonicTimestamp { .. } => "NonMonotonicTimestamp",
            Self::ProtocolError(_) => "ProtocolError",
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LiveExecutionForbiddenError => {
                f.write_str("live execution is forbidden: paper must be true")
            }
            Self::InvalidOrder(msg) => write!(f, "invalid order: {msg}"),
            Self::InvalidDecimal(msg) => write!(f, "invalid decimal: {msg}"),
            Self::ArithmeticOverflow => f.write_str("fixed-point arithmetic overflow"),
            Self::DivisionByZero => f.write_str("division by zero"),
            Self::MarketClosed { market, ts_ns } => {
                write!(f, "market {market} is closed at {ts_ns}")
            }
            Self::RiskViolation(v) => write!(f, "risk violation: {v}"),
            Self::DuplicateOrderId(id) => write!(f, "duplicate order id {id}"),
            Self::OrderNotFound(id) => write!(f, "order id {id} not found"),
            Self::FokRejected(id) => write!(f, "FOK order {id} cannot be completely filled"),
            Self::NonMonotonicTimestamp { prev_ns, got_ns } => {
                write!(f, "timestamp {got_ns} precedes previous {prev_ns}")
            }
            Self::ProtocolError(msg) => write!(f, "protocol error: {msg}"),
        }
    }
}

impl std::error::Error for EngineError {}
