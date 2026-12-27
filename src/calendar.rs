use crate::error::EngineError;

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
    pub fn is_open(self, ts_ns: u64) -> bool {
        let utc_secs = (ts_ns / 1_000_000_000) as i64;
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

/// Howard Hinnant's proleptic Gregorian calendar conversion: Unix day -> (year, month, day).
pub fn civil_from_days(z: i64) -> (i32, u32, u32) {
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

/// Proleptic Gregorian date -> days since 1970-01-01.
pub fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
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
pub fn weekday_from_days(days: i64) -> u32 {
    // 1970-01-01 was Thursday (index 3).
    (days + 3).rem_euclid(7) as u32
}

/// Finds the nth Sunday (1-indexed) of a given year and month as Unix days.
fn nth_sunday_days(year: i32, month: u32, n: u32) -> i64 {
    let first_day = days_from_civil(year, month, 1);
    let wd = weekday_from_days(first_day);
    let offset_to_sunday = (6 - wd) as i64;
    first_day + offset_to_sunday + 7 * (n as i64 - 1)
}

/// US DST window: second Sunday in March 07:00 UTC to first Sunday in November 06:00 UTC.
pub fn is_us_dst(utc_secs: i64) -> bool {
    let days = utc_secs.div_euclid(86_400);
    let (year, _, _) = civil_from_days(days);
    let start_utc = nth_sunday_days(year, 3, 2) * 86_400 + 7 * 3_600;
    let end_utc = nth_sunday_days(year, 11, 1) * 86_400 + 6 * 3_600;
    utc_secs >= start_utc && utc_secs < end_utc
}

fn is_us_equity_open(utc_secs: i64) -> bool {
    let offset = if is_us_dst(utc_secs) {
        -4 * 3_600
    } else {
        -5 * 3_600
    };
    let local_secs = utc_secs + offset;
    let local_days = local_secs.div_euclid(86_400);
    let wd = weekday_from_days(local_days);
    if wd >= 5 {
        return false;
    }
    let sec_of_day = local_secs.rem_euclid(86_400);
    // 09:30:00 <= t < 16:00:00 ET
    (9 * 3_600 + 30 * 60..16 * 3_600).contains(&sec_of_day)
}

fn is_india_equity_open(utc_secs: i64) -> bool {
    // IST is UTC+05:30 year-round (no DST).
    let local_secs = utc_secs + 5 * 3_600 + 30 * 60;
    let local_days = local_secs.div_euclid(86_400);
    let wd = weekday_from_days(local_days);
    if wd >= 5 {
        return false;
    }
    let sec_of_day = local_secs.rem_euclid(86_400);
    // 09:15:00 <= t < 15:30:00 IST
    (9 * 3_600 + 15 * 60..15 * 3_600 + 30 * 60).contains(&sec_of_day)
}
