//! Calendar dates a person types into search, read as spans of local time. Everything here is a
//! function of values: the zone and the years on record are parameters, never read.

use std::ops::RangeInclusive;

/// Milliseconds in one minute, the unit of a timezone offset.
pub(super) const MS_PER_MIN: i64 = 60_000;
/// Milliseconds in one civil day.
pub(super) const MS_PER_DAY: i64 = 86_400_000;
/// Digits a year is written with; a shorter or longer number is not read as a year.
const YEAR_DIGITS: usize = 4;
/// Most digits a month or a day is written with.
const FIELD_MAX_DIGITS: usize = 2;
/// Most numbers a date is written with: year, month and day.
const DATE_MAX_FIELDS: usize = 3;
/// Most years a date typed without a year is spread over, counted back from the newest
/// recording, so the size of one search never follows the age of the library.
pub const DATE_ASK_MAX_YEARS: i64 = 32;

/// A date as typed, before it is placed in a zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DateAsk {
    /// A whole year, `2027` or `2027年`.
    Year(i64),
    /// One month of one year, `2027-01`, `2027/1` or `2027年1月`.
    Month { year: i64, month: u32 },
    /// One day, `2027-01-02` or `2027年1月2日`.
    Day { year: i64, month: u32, day: u32 },
    /// A month of every year on record, `1月`.
    MonthOfAnyYear { month: u32 },
    /// A day of every year on record, `1月2日`, `1-2` or `1/2`.
    DayOfAnyYear { month: u32, day: u32 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    End,
    Punct(char),
    Year,
    Month,
    Day,
}

/// What may follow a number inside a date, a row per character.
const MARKS: &[(char, Mark)] = &[
    ('年', Mark::Year),
    ('년', Mark::Year),
    ('月', Mark::Month),
    ('월', Mark::Month),
    ('日', Mark::Day),
    ('号', Mark::Day),
    ('號', Mark::Day),
    ('일', Mark::Day),
    ('-', Mark::Punct('-')),
    ('/', Mark::Punct('/')),
    ('.', Mark::Punct('.')),
];

#[derive(Clone, Copy)]
struct Field {
    value: u32,
    digits: usize,
    mark: Mark,
}

fn fields(term: &str) -> Option<Vec<Field>> {
    let mut out = Vec::new();
    let (mut value, mut digits) = (0u32, 0usize);
    for c in term.chars() {
        if let Some(d) = c.to_digit(10) {
            if digits == YEAR_DIGITS {
                return None;
            }
            value = value * 10 + d;
            digits += 1;
            continue;
        }
        let mark = MARKS.iter().find(|(m, _)| *m == c)?.1;
        if digits == 0 || out.len() == DATE_MAX_FIELDS {
            return None;
        }
        out.push(Field { value, digits, mark });
        (value, digits) = (0, 0);
    }
    if digits > 0 {
        if out.len() == DATE_MAX_FIELDS {
            return None;
        }
        out.push(Field { value, digits, mark: Mark::End });
    }
    Some(out)
}

fn is_year(f: &Field) -> bool {
    f.digits == YEAR_DIGITS && f.value > 0
}

fn is_short(f: &Field) -> bool {
    f.digits <= FIELD_MAX_DIGITS
}

/// Reads one search term as a date, or `None` when it is not written as one. The term is
/// already folded the way search folds text (full-width digits are plain digits).
pub fn parse(term: &str) -> Option<DateAsk> {
    let fields = fields(term)?;
    let ask = match fields.as_slice() {
        [y] if is_year(y) && matches!(y.mark, Mark::End | Mark::Year) => {
            DateAsk::Year(i64::from(y.value))
        }
        [m] if is_short(m) && m.mark == Mark::Month => DateAsk::MonthOfAnyYear { month: m.value },
        [y, m]
            if is_year(y)
                && is_short(m)
                && match y.mark {
                    Mark::Year => matches!(m.mark, Mark::Month | Mark::End),
                    Mark::Punct(_) => m.mark == Mark::End,
                    _ => false,
                } =>
        {
            DateAsk::Month { year: i64::from(y.value), month: m.value }
        }
        [m, d]
            if is_short(m)
                && is_short(d)
                && match m.mark {
                    Mark::Month => matches!(d.mark, Mark::Day | Mark::End),
                    Mark::Punct('-' | '/') => d.mark == Mark::End,
                    _ => false,
                } =>
        {
            DateAsk::DayOfAnyYear { month: m.value, day: d.value }
        }
        [y, m, d]
            if is_year(y)
                && is_short(m)
                && is_short(d)
                && match y.mark {
                    Mark::Year => m.mark == Mark::Month && matches!(d.mark, Mark::Day | Mark::End),
                    Mark::Punct(_) => m.mark == y.mark && d.mark == Mark::End,
                    _ => false,
                } =>
        {
            DateAsk::Day { year: i64::from(y.value), month: m.value, day: d.value }
        }
        _ => return None,
    };
    let real = match ask {
        DateAsk::Year(_) => true,
        DateAsk::Month { month, .. } | DateAsk::MonthOfAnyYear { month } => {
            (1..=12).contains(&month)
        }
        DateAsk::Day { year, month, day } => {
            (1..=12).contains(&month) && (1..=days_in_month(year, month)).contains(&day)
        }
        DateAsk::DayOfAnyYear { month, day } => {
            (1..=12).contains(&month) && (1..=days_in_month(LEAP_YEAR, month)).contains(&day)
        }
    };
    real.then_some(ask)
}

/// A leap year, so that a date typed without a year may be 29 February.
const LEAP_YEAR: i64 = 2024;

fn next_month(year: i64, month: u32) -> (i64, u32) {
    if month == 12 { (year + 1, 1) } else { (year, month + 1) }
}

fn days_in_month(year: i64, month: u32) -> u32 {
    let (ny, nm) = next_month(year, month);
    (days_from_civil(ny, nm, 1) - days_from_civil(year, month, 1)) as u32
}

fn span(first_day: i64, end_day: i64, tz_offset_min: i32) -> (i64, i64) {
    let tz_ms = i64::from(tz_offset_min) * MS_PER_MIN;
    (
        first_day.saturating_mul(MS_PER_DAY).saturating_sub(tz_ms),
        end_day.saturating_mul(MS_PER_DAY).saturating_sub(tz_ms),
    )
}

fn month_span(year: i64, month: u32, tz_offset_min: i32) -> (i64, i64) {
    let (ny, nm) = next_month(year, month);
    span(days_from_civil(year, month, 1), days_from_civil(ny, nm, 1), tz_offset_min)
}

fn day_span(year: i64, month: u32, day: u32, tz_offset_min: i32) -> (i64, i64) {
    let first = days_from_civil(year, month, day);
    span(first, first + 1, tz_offset_min)
}

/// The half-open spans of UTC milliseconds `[start, end)` that `ask` covers for a person whose
/// clock is `tz_offset_min` minutes east of UTC. A date typed without a year is spread over
/// `years` (the local years of the oldest and newest recording), at most the newest
/// [`DATE_ASK_MAX_YEARS`] of them; a day a year does not have (29 February) is left out.
pub fn spans(ask: DateAsk, tz_offset_min: i32, years: RangeInclusive<i64>) -> Vec<(i64, i64)> {
    let recent = (*years.start()).max(years.end().saturating_sub(DATE_ASK_MAX_YEARS - 1));
    let recent = recent..=*years.end();
    match ask {
        DateAsk::Year(year) => {
            vec![span(days_from_civil(year, 1, 1), days_from_civil(year + 1, 1, 1), tz_offset_min)]
        }
        DateAsk::Month { year, month } => vec![month_span(year, month, tz_offset_min)],
        DateAsk::Day { year, month, day } => vec![day_span(year, month, day, tz_offset_min)],
        DateAsk::MonthOfAnyYear { month } => {
            recent.map(|year| month_span(year, month, tz_offset_min)).collect()
        }
        DateAsk::DayOfAnyYear { month, day } => recent
            .filter(|year| day <= days_in_month(*year, month))
            .map(|year| day_span(year, month, day, tz_offset_min))
            .collect(),
    }
}

/// The local calendar year `started_ms` falls in, `tz_offset_min` minutes east of UTC.
pub fn local_year(started_ms: i64, tz_offset_min: i32) -> i64 {
    local_year_month(started_ms, tz_offset_min).0
}

pub(super) fn local_year_month(started_ms: i64, tz_offset_min: i32) -> (i64, u32) {
    let local_ms = started_ms.saturating_add(i64::from(tz_offset_min) * MS_PER_MIN);
    let (year, month, _) = civil_from_days(local_ms.div_euclid(MS_PER_DAY));
    (year, month)
}

/// Days from 1970-01-01 to a civil date (the exact `O(1)` era formula).
pub(super) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let day_of_year = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The civil date `(year, month, day)` of a day counted from 1970-01-01.
pub(super) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let y = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let d = day_of_year - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}
