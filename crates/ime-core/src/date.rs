//! A calendar date (proleptic Gregorian) and today's local date, for the date
//! rewriter. Replaces the `chrono` dependency (unmaintained, RUSTSEC-2026-0543).

/// A calendar date. Ordered chronologically.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NaiveDate {
    year: i32,
    month: u32,
    day: u32,
}

impl NaiveDate {
    /// The date `year`-`month`-`day`, or None if it does not exist.
    pub fn from_ymd_opt(year: i32, month: u32, day: u32) -> Option<Self> {
        if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Self { year, month, day })
    }

    pub fn year(self) -> i32 {
        self.year
    }

    pub fn month(self) -> u32 {
        self.month
    }

    pub fn day(self) -> u32 {
        self.day
    }

    /// The date `days` later (earlier when negative), or None past year ±1,000,000.
    pub fn checked_add_days(self, days: i64) -> Option<Self> {
        let n = days_from_civil(self.year, self.month, self.day).checked_add(days)?;
        if !(-365_000_000..=365_000_000).contains(&n) {
            return None;
        }
        let (year, month, day) = civil_from_days(n);
        Some(Self { year, month, day })
    }

    /// 0 = Sunday .. 6 = Saturday.
    pub fn weekday_from_sunday(self) -> u32 {
        // 1970-01-01 was a Thursday (4).
        (days_from_civil(self.year, self.month, self.day) + 4).rem_euclid(7) as u32
    }

    /// Today in the system's local time zone (1970-01-01 if the clock or the
    /// time zone cannot be read).
    pub fn today_local() -> Self {
        let fallback = Self {
            year: 1970,
            month: 1,
            day: 1,
        };
        let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) else {
            return fallback;
        };
        let Ok(secs) = libc::time_t::try_from(now.as_secs()) else {
            return fallback;
        };
        // SAFETY: `localtime_r` writes only into `tm`, which outlives the call;
        // both pointers are valid and non-null.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let ok = unsafe { !libc::localtime_r(&secs, &mut tm).is_null() };
        if !ok {
            return fallback;
        }
        let (Ok(month), Ok(day)) = (u32::try_from(tm.tm_mon + 1), u32::try_from(tm.tm_mday)) else {
            return fallback;
        };
        Self::from_ymd_opt(tm.tm_year + 1900, month, day).unwrap_or(fallback)
    }
}

fn is_leap(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of `days_from_civil`. `days` must be within ±365,000,000.
fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year as i32, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_dates_that_do_not_exist() {
        assert!(NaiveDate::from_ymd_opt(2026, 2, 29).is_none());
        assert!(NaiveDate::from_ymd_opt(2024, 2, 29).is_some());
        assert!(NaiveDate::from_ymd_opt(1900, 2, 29).is_none());
        assert!(NaiveDate::from_ymd_opt(2000, 2, 29).is_some());
        assert!(NaiveDate::from_ymd_opt(2026, 13, 1).is_none());
        assert!(NaiveDate::from_ymd_opt(2026, 4, 31).is_none());
        assert!(NaiveDate::from_ymd_opt(2026, 1, 0).is_none());
    }

    #[test]
    fn adds_days_across_months_years_and_leap_days() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        assert_eq!(d(2026, 12, 31).checked_add_days(1), Some(d(2027, 1, 1)));
        assert_eq!(d(2027, 1, 1).checked_add_days(-1), Some(d(2026, 12, 31)));
        assert_eq!(d(2024, 2, 28).checked_add_days(1), Some(d(2024, 2, 29)));
        assert_eq!(d(2024, 2, 29).checked_add_days(1), Some(d(2024, 3, 1)));
        assert_eq!(d(2026, 3, 1).checked_add_days(-1), Some(d(2026, 2, 28)));
        assert_eq!(d(1970, 1, 1).checked_add_days(-1), Some(d(1969, 12, 31)));
        assert_eq!(d(2026, 12, 13).checked_add_days(i64::MAX), None);
        // Round trip over a wide range, one day at a time.
        let mut day = d(1899, 12, 25);
        for n in days_from_civil(1899, 12, 25)..days_from_civil(2101, 1, 5) {
            assert_eq!(days_from_civil(day.year, day.month, day.day), n);
            let next = day.checked_add_days(1).unwrap();
            assert!(next > day);
            day = next;
        }
    }

    #[test]
    fn weekdays() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        assert_eq!(d(1970, 1, 1).weekday_from_sunday(), 4);
        assert_eq!(d(2026, 12, 13).weekday_from_sunday(), 0);
        assert_eq!(d(2026, 12, 11).weekday_from_sunday(), 5);
        assert_eq!(d(2000, 2, 29).weekday_from_sunday(), 2);
        assert_eq!(d(1900, 1, 1).weekday_from_sunday(), 1);
    }

    #[test]
    fn today_is_a_plausible_date() {
        let today = NaiveDate::today_local();
        assert!(today.year() >= 2025, "{today:?}");
    }
}
