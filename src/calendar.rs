use crate::error::EngineError;

/// Maximum supported timestamp: 9999-12-31T23:59:59Z (Unix seconds).
const MAX_SUPPORTED_UTC_SECS: i64 = 253_402_300_799;

/// Supported cash equity venues for deterministic session enforcement.
#[derive(Copy, Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub enum Market {
    Nyse,
    Nasdaq,
    Nse,
    Bse,
}

impl Market {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Nyse => "NYSE",
            Self::Nasdaq => "NASDAQ",
            Self::Nse => "NSE",
            Self::Bse => "BSE",
        }
    }

    pub fn parse_str(s: &str) -> Result<Self, EngineError> {
        match s {
            "NYSE" => Ok(Self::Nyse),
            "NASDAQ" => Ok(Self::Nasdaq),
            "NSE" => Ok(Self::Nse),
            "BSE" => Ok(Self::Bse),
            other => Err(EngineError::InvalidOrder(format!(
                "unsupported market: {other}"
            ))),
        }
    }

    /// Returns true if `ts_ns` (Unix epoch nanoseconds) falls inside regular trading hours.
    ///
    /// Covers 2007+ US DST rules (and 1987-2006 rules for historical checks), standard fixed
    /// and rule-based holidays, and NYSE/NASDAQ 13:00 ET early closes (Black Friday, Christmas
    /// Eve, July 3). Lunar/variable holidays require caller-provided overrides outside this table.
    pub fn is_open(self, ts_ns: u64) -> bool {
        let utc_secs = (ts_ns / 1_000_000_000) as i64;
        if !(0..=MAX_SUPPORTED_UTC_SECS).contains(&utc_secs) {
            return false;
        }
        match self {
            Self::Nyse | Self::Nasdaq => is_us_equity_open(utc_secs),
            Self::Nse | Self::Bse => is_india_equity_open(utc_secs),
        }
    }

    pub fn check_open(self, ts_ns: u64) -> Result<(), EngineError> {
        if self.is_open(ts_ns) {
            Ok(())
        } else {
            Err(EngineError::MarketClosed {
                market: self.as_str(),
                ts_ns,
            })
        }
    }
}

/// Howard Hinnant's proleptic Gregorian conversion: Unix day -> (year, month, day).
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    (y as i32, m as u32, d as u32)
}

/// Proleptic Gregorian date -> days since 1970-01-01 (callers pass valid calendar dates).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = m as u64;
    let d = d as u64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

/// Weekday where 0 = Monday, ..., 6 = Sunday.
fn weekday_from_days(days: i64) -> u32 {
    (days + 3).rem_euclid(7) as u32
}

/// Finds the nth occurrence (1-indexed) of `target_wd` (0=Mon..=6=Sun) in `(year, month)`.
fn nth_weekday_days(year: i32, month: u32, target_wd: u32, n: u32) -> i64 {
    let first = days_from_civil(year, month, 1);
    let wd = weekday_from_days(first);
    let offset = (target_wd + 7 - wd) % 7;
    first + i64::from(offset) + 7 * i64::from(n - 1)
}

/// Finds the last occurrence of `target_wd` (0=Mon..=6=Sun) in `(year, month)`.
fn last_weekday_days(year: i32, month: u32, target_wd: u32) -> i64 {
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let last = days_from_civil(next_y, next_m, 1) - 1;
    let wd = weekday_from_days(last);
    let back = (wd + 7 - target_wd) % 7;
    last - i64::from(back)
}

/// Observed fixed US holiday: Saturday observed Friday, Sunday observed Monday.
fn is_observed_fixed(year: i32, month: u32, day: u32, target_days: i64) -> bool {
    let d = days_from_civil(year, month, day);
    let wd = weekday_from_days(d);
    let obs = match wd {
        5 => d - 1,
        6 => d + 1,
        _ => d,
    };
    target_days == obs
}

/// US DST check supporting 1987-2006 and post-2007 Energy Policy Act rules.
/// Returns `None` for pre-1987 or out-of-range timestamps.
pub fn is_us_dst(utc_secs: i64) -> Option<bool> {
    if !(0..=MAX_SUPPORTED_UTC_SECS).contains(&utc_secs) {
        return None;
    }
    let days = utc_secs.div_euclid(86_400);
    let (year, _, _) = civil_from_days(days);
    let (start_utc, end_utc) = if year >= 2007 {
        (
            nth_weekday_days(year, 3, 6, 2) * 86_400 + 7 * 3_600,
            nth_weekday_days(year, 11, 6, 1) * 86_400 + 6 * 3_600,
        )
    } else if year >= 1987 {
        (
            nth_weekday_days(year, 4, 6, 1) * 86_400 + 7 * 3_600,
            last_weekday_days(year, 10, 6) * 86_400 + 6 * 3_600,
        )
    } else {
        return None;
    };
    Some(utc_secs >= start_utc && utc_secs < end_utc)
}

fn is_us_holiday(local_days: i64, year: i32) -> bool {
    // Fixed holidays (observed rule).
    if is_observed_fixed(year, 1, 1, local_days)
        || (year >= 2022 && is_observed_fixed(year, 6, 19, local_days))
        || is_observed_fixed(year, 7, 4, local_days)
        || is_observed_fixed(year, 12, 25, local_days)
    {
        return true;
    }
    // MLK Day (3rd Mon Jan, observed since 1998), Presidents' Day (3rd Mon Feb),
    // Memorial Day (last Mon May), Labor Day (1st Mon Sep), Thanksgiving (4th Thu Nov).
    if (year >= 1998 && local_days == nth_weekday_days(year, 1, 0, 3))
        || local_days == nth_weekday_days(year, 2, 0, 3)
        || local_days == last_weekday_days(year, 5, 0)
        || local_days == nth_weekday_days(year, 9, 0, 1)
        || local_days == nth_weekday_days(year, 11, 3, 4)
    {
        return true;
    }
    false
}

fn is_us_early_close(local_days: i64, year: i32, month: u32, day: u32) -> bool {
    let thanksgiving = nth_weekday_days(year, 11, 3, 4);
    if local_days == thanksgiving + 1 {
        return true; // Black Friday 13:00 ET close
    }
    let wd = weekday_from_days(local_days);
    if wd < 5 && month == 12 && day == 24 {
        return true; // Christmas Eve 13:00 ET close
    }
    if wd < 5 && month == 7 && day == 3 {
        return true; // Day before Independence Day 13:00 ET close
    }
    false
}

fn is_us_equity_open(utc_secs: i64) -> bool {
    let Some(dst) = is_us_dst(utc_secs) else {
        return false;
    };
    let offset = if dst { -4 * 3_600 } else { -5 * 3_600 };
    let local_secs = utc_secs + offset;
    let local_days = local_secs.div_euclid(86_400);
    let wd = weekday_from_days(local_days);
    if wd >= 5 {
        return false;
    }
    let (year, month, day) = civil_from_days(local_days);
    if is_us_holiday(local_days, year) {
        return false;
    }
    let close_sec = if is_us_early_close(local_days, year, month, day) {
        13 * 3_600
    } else {
        16 * 3_600
    };
    let sec_of_day = local_secs.rem_euclid(86_400);
    (9 * 3_600 + 30 * 60..close_sec).contains(&sec_of_day)
}

fn is_india_equity_open(utc_secs: i64) -> bool {
    // IST is UTC+05:30 year-round (no DST).
    let local_secs = utc_secs + 5 * 3_600 + 30 * 60;
    let local_days = local_secs.div_euclid(86_400);
    let wd = weekday_from_days(local_days);
    if wd >= 5 {
        return false;
    }
    let (_, month, day) = civil_from_days(local_days);
    if matches!((month, day), (1, 26) | (8, 15) | (10, 2) | (12, 25)) {
        return false;
    }
    let sec_of_day = local_secs.rem_euclid(86_400);
    (9 * 3_600 + 15 * 60..15 * 3_600 + 30 * 60).contains(&sec_of_day)
}
