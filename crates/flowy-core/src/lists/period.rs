//! Calendar periods of the generated lists, in the user's local time.
//!
//! A period is an ordinal of a local calendar unit, never a UTC range: the offset in force "now"
//! already includes daylight saving, so a list changes at local midnight (or at its local hour)
//! before and after a clock change alike.

/// The wall clock as list generation sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalNow {
    pub unix_ms: i64,
    /// East positive (Istanbul: +180).
    pub utc_offset_min: i32,
}

/// Part of a day, by local time: 05–12, 12–17, 17–22, 22–05.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayPart {
    Morning,
    Noon,
    Evening,
    Night,
}

/// How often a list changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cadence {
    Daily,
    Mondays,
    Fridays,
    DayParts,
}

const DAY_S: i64 = 86_400;
/// The morning starts here; the night before it belongs to the previous day.
const DAY_STARTS_S: i64 = 5 * 3600;

fn local_secs(unix_ms: i64, utc_offset_min: i32) -> i64 {
    unix_ms.div_euclid(1000) + i64::from(utc_offset_min) * 60
}

/// Local calendar day, as days since 1970-01-01.
pub fn local_day(unix_ms: i64, utc_offset_min: i32) -> i64 {
    local_secs(unix_ms, utc_offset_min).div_euclid(DAY_S)
}

/// Unix ms at which the local day starts, at the given offset.
pub fn day_start_ms(day: i64, utc_offset_min: i32) -> i64 {
    (day * DAY_S - i64::from(utc_offset_min) * 60) * 1000
}

/// 0 = Monday.
pub fn weekday(day: i64) -> i64 {
    (day + 3).rem_euclid(7)
}

/// The day a moment belongs to (a night counts for the evening before it) and its part.
pub fn day_part(unix_ms: i64, utc_offset_min: i32) -> (i64, DayPart) {
    let shifted = local_secs(unix_ms, utc_offset_min) - DAY_STARTS_S;
    let part = match shifted.rem_euclid(DAY_S) / 3600 {
        0..7 => DayPart::Morning,
        7..12 => DayPart::Noon,
        12..17 => DayPart::Evening,
        _ => DayPart::Night,
    };
    (shifted.div_euclid(DAY_S), part)
}

impl Cadence {
    /// Ordinal of the period `now` falls in; larger is later.
    pub fn period(self, now: LocalNow) -> i64 {
        let day = local_day(now.unix_ms, now.utc_offset_min);
        match self {
            Cadence::Daily => day,
            Cadence::Mondays => day - weekday(day),
            Cadence::Fridays => day - (weekday(day) + 3) % 7,
            Cadence::DayParts => {
                let (day, part) = day_part(now.unix_ms, now.utc_offset_min);
                day * 4 + part as i64
            }
        }
    }

    /// The local day a period starts on.
    pub fn first_day(self, period: i64) -> i64 {
        match self {
            Cadence::DayParts => period.div_euclid(4),
            _ => period,
        }
    }

    fn length(self) -> i64 {
        match self {
            Cadence::Daily | Cadence::DayParts => 1,
            Cadence::Mondays | Cadence::Fridays => 7,
        }
    }

    /// Whether a snapshot of period `stored` must be replaced in period `current`. A part of
    /// the day always follows the clock. Otherwise a clock that moved back a little (travel
    /// west spans at most two local days) keeps the newer list, and one that was further ahead
    /// does not freeze it.
    pub fn is_due(self, stored: i64, current: i64) -> bool {
        match self {
            Cadence::DayParts => stored != current,
            _ => current > stored || stored - current > self.length().max(2),
        }
    }
}

/// Year of a local day (proleptic Gregorian).
pub fn year_of(day: i64) -> i32 {
    let z = day + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    // Months counted from March: January and February belong to the next civil year.
    let year = yoe + era * 400 + i64::from((5 * doy + 2) / 153 >= 10);
    year as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2026-12-28 00:00 UTC, a Monday.
    const MONDAY: i64 = 20_815;

    fn at(day: i64, hour: i64, min: i64, offset: i32) -> LocalNow {
        LocalNow {
            unix_ms: day_start_ms(day, offset) + (hour * 60 + min) * 60_000,
            utc_offset_min: offset,
        }
    }

    #[test]
    fn calendar_basics() {
        assert_eq!(weekday(MONDAY), 0);
        assert_eq!(weekday(0), 3);
        assert_eq!(year_of(MONDAY), 2026);
        assert_eq!(year_of(MONDAY + 3), 2026);
        assert_eq!(year_of(MONDAY + 4), 2027);
        assert_eq!(year_of(0), 1970);
        assert_eq!(year_of(-1), 1969);
    }

    #[test]
    fn periods_turn_at_local_borders() {
        for offset in [0, 180, -300, 345] {
            let day = Cadence::Daily;
            assert_eq!(day.period(at(MONDAY, 0, 0, offset)), MONDAY);
            assert_eq!(day.period(at(MONDAY, 23, 59, offset)), MONDAY);
            let week = Cadence::Mondays;
            assert_eq!(week.period(at(MONDAY - 1, 23, 59, offset)), MONDAY - 7);
            assert_eq!(week.period(at(MONDAY, 0, 0, offset)), MONDAY);
            assert_eq!(week.period(at(MONDAY + 6, 23, 59, offset)), MONDAY);
            let fri = Cadence::Fridays;
            assert_eq!(fri.period(at(MONDAY + 3, 23, 59, offset)), MONDAY - 3);
            assert_eq!(fri.period(at(MONDAY + 4, 0, 0, offset)), MONDAY + 4);
            let part = Cadence::DayParts;
            let night_before = part.period(at(MONDAY, 4, 59, offset));
            assert_eq!(night_before, (MONDAY - 1) * 4 + 3);
            assert_eq!(part.period(at(MONDAY, 5, 0, offset)), MONDAY * 4);
            assert_eq!(part.period(at(MONDAY, 12, 0, offset)), MONDAY * 4 + 1);
            assert_eq!(part.period(at(MONDAY, 17, 0, offset)), MONDAY * 4 + 2);
            assert_eq!(part.period(at(MONDAY, 22, 0, offset)), MONDAY * 4 + 3);
            assert_eq!(part.first_day(MONDAY * 4 + 3), MONDAY);
        }
    }

    #[test]
    fn a_clock_change_or_a_journey_does_not_regenerate_backwards() {
        // The same instant in another zone is another local day.
        let utc = at(MONDAY, 22, 0, 0);
        let east = LocalNow {
            utc_offset_min: 180,
            ..utc
        };
        assert_eq!(Cadence::Daily.period(utc), MONDAY);
        assert_eq!(Cadence::Daily.period(east), MONDAY + 1);
        // Flying back keeps the newer list; the next day replaces it.
        assert!(!Cadence::Daily.is_due(MONDAY + 1, MONDAY));
        assert!(!Cadence::Daily.is_due(MONDAY + 1, MONDAY + 1));
        assert!(Cadence::Daily.is_due(MONDAY + 1, MONDAY + 2));
        assert!(!Cadence::Mondays.is_due(MONDAY, MONDAY - 7));
        assert!(Cadence::Mondays.is_due(MONDAY, MONDAY + 7));
        // A part of the day follows the clock in both directions.
        let parts = Cadence::DayParts;
        assert!(parts.is_due(MONDAY * 4 + 3, MONDAY * 4 + 1));
        assert!(parts.is_due(MONDAY * 4 + 1, MONDAY * 4 + 3));
        assert!(!parts.is_due(MONDAY * 4 + 1, MONDAY * 4 + 1));
        // A clock corrected by a few days or weeks does not freeze the list.
        assert!(Cadence::Daily.is_due(MONDAY + 3, MONDAY));
        assert!(Cadence::Mondays.is_due(MONDAY + 14, MONDAY));
        // A clock that was a month ahead does not freeze the list.
        assert!(Cadence::Daily.is_due(MONDAY + 30, MONDAY));
        // Daylight saving: an hour less or more, the day still turns at local midnight.
        assert_eq!(Cadence::Daily.period(at(MONDAY, 0, 1, 120)), MONDAY);
        assert_eq!(Cadence::Daily.period(at(MONDAY, 0, 1, 60)), MONDAY);
    }
}
