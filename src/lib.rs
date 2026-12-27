#![forbid(unsafe_code)]

pub mod decimal;
pub mod error;

pub use decimal::{FixedDec, DECIMALS, SCALE};
pub use error::{EngineError, RiskViolation};
