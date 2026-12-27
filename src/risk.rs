use crate::decimal::FixedDec;
use crate::error::{EngineError, RiskViolation};

/// Pre-trade risk limits enforced before any order enters the matching book.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RiskConfig {
    pub max_order_notional: FixedDec,
    pub max_symbol_position: FixedDec,
    pub daily_loss_limit: FixedDec,
}

impl RiskConfig {
    pub fn new(
        max_order_notional: FixedDec,
        max_symbol_position: FixedDec,
        daily_loss_limit: FixedDec,
    ) -> Result<Self, EngineError> {
        if max_order_notional.is_negative()
            || max_symbol_position.is_negative()
            || daily_loss_limit.is_negative()
        {
            return Err(EngineError::InvalidOrder(
                "risk limits must be non-negative".to_string(),
            ));
        }
        Ok(Self {
            max_order_notional,
            max_symbol_position,
            daily_loss_limit,
        })
    }

    pub fn permissive() -> Self {
        Self {
            max_order_notional: FixedDec::from_raw(1_000_000_000_000 * crate::decimal::SCALE),
            max_symbol_position: FixedDec::from_raw(1_000_000_000 * crate::decimal::SCALE),
            daily_loss_limit: FixedDec::from_raw(1_000_000_000_000 * crate::decimal::SCALE),
        }
    }
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self::permissive()
    }
}

/// Stateful pre-trade risk guard with a persistent kill switch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RiskManager {
    config: RiskConfig,
    kill_switch: bool,
}

impl RiskManager {
    pub fn new(config: RiskConfig) -> Self {
        Self {
            config,
            kill_switch: false,
        }
    }

    pub fn config(&self) -> RiskConfig {
        self.config
    }

    pub fn set_config(&mut self, config: RiskConfig) {
        self.config = config;
    }

    pub fn is_kill_switch_active(&self) -> bool {
        self.kill_switch
    }

    /// Sets the kill switch explicitly. Cancels remain allowed while active.
    pub fn set_kill_switch(&mut self, active: bool) {
        self.kill_switch = active;
    }

    /// Validates an incoming order against kill switch, daily loss, notional, and position caps.
    pub fn check_order(
        &self,
        notional: FixedDec,
        projected_abs_pos: FixedDec,
        total_daily_pnl: FixedDec,
    ) -> Result<(), EngineError> {
        if self.kill_switch {
            return Err(EngineError::RiskViolation(RiskViolation::KillSwitchActive));
        }
        let neg_loss_limit = self
            .config
            .daily_loss_limit
            .checked_neg()
            .ok_or(EngineError::ArithmeticOverflow)?;
        if total_daily_pnl < neg_loss_limit {
            return Err(EngineError::RiskViolation(
                RiskViolation::DailyLossLimitExceeded {
                    pnl: total_daily_pnl,
                    limit: self.config.daily_loss_limit,
                },
            ));
        }
        if notional > self.config.max_order_notional {
            return Err(EngineError::RiskViolation(
                RiskViolation::MaxOrderNotionalExceeded {
                    notional,
                    limit: self.config.max_order_notional,
                },
            ));
        }
        if projected_abs_pos > self.config.max_symbol_position {
            return Err(EngineError::RiskViolation(
                RiskViolation::MaxSymbolPositionExceeded {
                    projected: projected_abs_pos,
                    limit: self.config.max_symbol_position,
                },
            ));
        }
        Ok(())
    }
}
