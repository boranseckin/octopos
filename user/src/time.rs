use core::time::Duration;

use kernel::abi::SysError;

use crate::syscall::raw::{self, check_unit};

/// Returns the elapsed time since boot.
///
/// Corresponds to [`Syscall::Uptime`](kernel::abi::Syscall::Uptime).
pub fn uptime() -> Duration {
    Duration::from_nanos(raw::uptime() as u64)
}

/// Returns the wall time since 1970 (UTC).
/// It can jump to the past or the future when time is set using [`set_now`].
/// Use [`uptime`] for measuring elapsed time.
///
/// Corresponds to [`Syscall::Time`](kernel::abi::Syscall::Time).
pub fn now() -> Duration {
    Duration::from_nanos(raw::time() as u64)
}

/// Sets the wall time since 1970 (UTC).
///
/// Corresponds to [`Syscall::SetTime`](kernel::abi::Syscall::SetTime).
pub fn set_now(time: Duration) -> Result<(), SysError> {
    check_unit(raw::set_time(
        usize::try_from(time.as_nanos()).map_err(|_| SysError::InvalidArgument)?,
    ))
}

/// A calendar date and time in UTC, with whole seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateTime {
    year: u64,
    month: u64,
    day: u64,
    hour: u64,
    minute: u64,
    second: u64,
}

impl DateTime {
    /// Creates a checked date time.
    /// Returns None when invalid.
    pub fn new(
        year: u64,
        month: u64,
        day: u64,
        hour: u64,
        minute: u64,
        second: u64,
    ) -> Option<Self> {
        if !((1970..=9999).contains(&year)
            && (1..=12).contains(&month)
            && (1..=31).contains(&day)
            && hour < 24
            && minute < 60
            && second < 60)
        {
            return None;
        }

        if civil_from_days(days_from_civil(year, month, day)) != (year, month, day) {
            return None;
        }

        Some(Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        })
    }
}

const SECS_PER_MINUTE: u64 = 60;
const MINS_PER_HOUR: u64 = 60;
const HOURS_PER_DAY: u64 = 24;
const SECS_PER_DAY: u64 = HOURS_PER_DAY * MINS_PER_HOUR * SECS_PER_MINUTE;

impl From<Duration> for DateTime {
    fn from(value: Duration) -> Self {
        let seconds = value.as_secs();
        let (year, month, day) = civil_from_days(seconds / SECS_PER_DAY);
        let rest = seconds % SECS_PER_DAY;
        let hour = rest / (MINS_PER_HOUR * SECS_PER_MINUTE);
        let minute = rest % (MINS_PER_HOUR * SECS_PER_MINUTE) / SECS_PER_MINUTE;
        let second = rest % SECS_PER_MINUTE;

        Self {
            year,
            month,
            day,
            hour,
            minute,
            second,
        }
    }
}

impl From<DateTime> for Duration {
    fn from(value: DateTime) -> Self {
        let days = days_from_civil(value.year, value.month, value.day);
        Self::from_secs(
            days * SECS_PER_DAY
                + value.hour * MINS_PER_HOUR * SECS_PER_MINUTE
                + value.minute * SECS_PER_MINUTE
                + value.second,
        )
    }
}

impl core::fmt::Display for DateTime {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

// Howard Hinnant's date algorithms, without the handling of negative years, since the clock
// starts in 1970. Years start on March 1, so that the leap day is the last day of the year.
// https://howardhinnant.github.io/date_algorithms.html

// Days from 0000-03-01 to 1970-01-01
const DAY_OFFSET: u64 = 719468;

// Days in 400 years (one era).
// 100 leap days (every 4th year) - 4 (centuries) + 1 (the 400th).
const DAYS_IN_ERA: u64 = 400 * 365 + 100 - 4 + 1;

fn civil_from_days(days: u64) -> (u64, u64, u64) {
    // move the starting point
    let z = days + DAY_OFFSET;

    // split into 400-year eras
    let era = z / DAYS_IN_ERA;
    let doe = z % DAYS_IN_ERA; // day of era

    // year of era
    // remove leap days that have passed, then divide by 365
    let yoe = (doe // start from days
        - doe / (4 * 365) // every 4th year has a leap day
        + doe / (100 * 365 + 24) // except every century
        - doe / (DAYS_IN_ERA - 1)) // except every era's last day
        / 365;

    // day of year
    // subtract days in all the earlier years.
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);

    // month
    // from March, months lengths repeat 31, 30, 31, 30, ..
    // 153 days every 5 months, or 30.6 days on average.
    let mp = (5 * doy + 2) / 153;

    // day of month
    // month calculation in reverse gives days before month mp.
    // +1 to start days from 1.
    let day = doy - (153 * mp + 2) / 5 + 1;

    // January start
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    // Jan and Feb are at the end of the year so they belong to the next calendar year.
    let year = yoe + (era * 400) + if month <= 2 { 1 } else { 0 };

    (year, month, day)
}

// same algorithm as `civil_from_days` in reverse.
fn days_from_civil(year: u64, month: u64, day: u64) -> u64 {
    // shift years so that months start from March.
    let y = if month <= 2 { year - 1 } else { year };
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let era = y / 400;
    let yoe = y % 400;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = 365 * yoe + yoe / 4 - yoe / 100 + doy;
    era * DAYS_IN_ERA + doe - DAY_OFFSET
}
