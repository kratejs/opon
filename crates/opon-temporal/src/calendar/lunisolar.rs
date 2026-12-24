//! Calendars that insert leap months: Hebrew, Chinese and Korean.

use super::solar::RD;
use super::tables::{CHINESE, DANGI};
use crate::iso::IsoDate;

/// The months of one year.
#[derive(Clone, Copy, Debug)]
pub(super) struct Lunar {
    /// The first day, since the epoch.
    start: i64,
    /// The position of the leap month, or 0.
    pub leap: u8,
    /// Bits for the months of 30 days, from the first; others have 29.
    long: u16,
}

impl Lunar {
    pub fn month_start(self, month: u8) -> i64 {
        let before = month as u32 - 1;
        let long = (self.long as u32 & ((1 << before) - 1)).count_ones();
        self.start + 29 * before as i64 + long as i64
    }
    pub fn days_in_month(self, month: u8) -> u8 {
        29 + (self.long >> (month - 1) & 1) as u8
    }
    /// The month and day of a day in the year.
    pub fn month_of(self, days: i64) -> (u8, u8) {
        let last = 12 + (self.leap != 0) as i64;
        let mut month = ((days - self.start) / 30 + 1).min(last) as u8;
        while (month as i64) < last && self.month_start(month + 1) <= days {
            month += 1;
        }
        (month, (days - self.month_start(month)) as u8 + 1)
    }
}

// --- Hebrew -------------------------------------------------------------------------

/// 1 Tishri 1: 7 October 3761 BCE in the Julian calendar.
pub(super) const HEBREW_EPOCH: i64 = -1_373_427 - RD;

/// The day of the new moon of Tishri, put off if it would be a Sunday,
/// Wednesday or Friday, since the epoch of the calendar.
fn hebrew_molad(year: i64) -> i64 {
    let months = (235 * year - 234).div_euclid(19);
    // A day has 25920 parts; a month is 29 days and 13753 parts.
    let days = 29 * months + (12_084 + 13_753 * months).div_euclid(25_920);
    days + ((3 * (days + 1)).rem_euclid(7) < 3) as i64
}

/// Where in the year the leap month is, or 0: Adar I is the sixth.
pub(super) fn hebrew_leap_month(year: i32) -> u8 {
    if (7 * year as i64 + 1).rem_euclid(19) < 7 {
        6
    } else {
        0
    }
}

pub(super) fn hebrew(year: i32) -> Lunar {
    let year64 = year as i64;
    let molad = [year64 - 1, year64, year64 + 1, year64 + 2].map(hebrew_molad);
    // Years of 356 or 382 days are not allowed.
    let new_year = |i: usize| {
        let delay = if molad[i + 1] - molad[i] == 356 {
            2
        } else {
            (molad[i] - molad[i - 1] == 382) as i64
        };
        HEBREW_EPOCH + molad[i] + delay
    };
    let start = new_year(1);
    let length = new_year(2) - start;
    let leap = hebrew_leap_month(year);
    let is_leap = leap != 0;
    // Heshvan and Kislev, the second and third month, vary with the length of
    // the year. The others alternate, but Adar I also has 30 days.
    let kind = length - if is_leap { 384 } else { 354 };
    let others = if is_leap {
        0b1010_1011_0001
    } else {
        0b0101_0101_0001
    };
    let long = others | ((kind > 0) as u16) << 1 | ((kind >= 0) as u16) << 2;
    Lunar { start, leap, long }
}

// --- Chinese and Korean ----------------------------------------------------------------

const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;
/// Average lengths, in milliseconds. The solar one is that of the Gregorian
/// calendar, so that the new year stays where it is in it.
const SOLAR_TERM: i64 = 2_629_746_000;
const YEAR: i64 = 12 * SOLAR_TERM;
const MONTH: i64 = 2_551_442_876;
/// The winter solstice of 1999 and the first new moon of 2000, in UTC.
const SOLSTICE: i64 = 945_848_640_000;
const NEW_MOON: i64 = 947_182_440_000;

const FIRST: i32 = 1900;

/// The published calendar of a year, or else an approximation.
pub(super) fn chinese(year: i32, korean: bool) -> Lunar {
    if let Some(lunar) = published(year, korean) {
        return lunar;
    }
    let mut lunar = approximate(year, korean);
    if let Some(next) = published(year + 1, korean) {
        // The last month ends where the published years start.
        let last = 12 + (lunar.leap != 0) as u8;
        let is_long = next.start - lunar.month_start(last) == 30;
        lunar.long = lunar.long & !(1 << (last - 1)) | (is_long as u16) << (last - 1);
    }
    lunar
}

fn published(year: i32, korean: bool) -> Option<Lunar> {
    let index = usize::try_from(year.checked_sub(FIRST)?).ok()?;
    let mut data = *CHINESE.get(index)?;
    if korean && let Ok(i) = DANGI.binary_search_by_key(&(year as u16), |d| d.0) {
        data = DANGI[i].1;
    }
    let january = IsoDate::new(year, 1, 19).epoch_days();
    Some(Lunar {
        start: january + (data & 63) as i64,
        leap: (data >> 6 & 15) as u8,
        long: (data >> 10) as u16,
    })
}

/// The months from one winter solstice to the next.
struct Sui {
    /// The new moon that the month of the solstice starts with, by number.
    first: i64,
    /// The leap month, counted from there, or 0.
    leap: i64,
}

/// Approximates with average months and years: the month without a solar term
/// is the leap month, as in the calendar of the Ming dynasty.
struct Mean {
    solstice: i64,
    new_moon: i64,
}

impl Mean {
    /// The day a month starts on.
    fn moon(&self, number: i64) -> i64 {
        (self.new_moon + number * MONTH).div_euclid(DAY)
    }
    /// The month a day is in.
    fn month_on(&self, day: i64) -> i64 {
        ((day + 1) * DAY - 1 - self.new_moon).div_euclid(MONTH)
    }

    /// The solstice is the last one before `year`.
    fn sui(&self, year: i64) -> Sui {
        let last_day = IsoDate::new(year as i32, 1, 1).epoch_days() - 1;
        let solstice = |day: i64| {
            let count = ((day + 1) * DAY - 1 - self.solstice).div_euclid(YEAR);
            self.solstice + count * YEAR
        };
        let start = solstice(last_day);
        let first = self.month_on(start.div_euclid(DAY));
        let next = self.month_on((start + YEAR).div_euclid(DAY));
        let mut leap = 0;
        if next - first == 13 {
            // Each month before the leap month has a solar term of its own.
            leap = (1..13)
                .find(|&i| {
                    let term = (start + i * SOLAR_TERM).div_euclid(DAY);
                    self.moon(first + i + 1) <= term
                })
                .unwrap_or(12);
        }
        Sui { first, leap }
    }
}

impl Sui {
    /// The first month of the year: two after the solstice's, not counting a
    /// leap month.
    fn new_year(&self) -> i64 {
        self.first + 2 + (1..=2).contains(&self.leap) as i64
    }
}

fn approximate(year: i32, korean: bool) -> Lunar {
    // Until 1911, both countries went by the time in Beijing.
    let offset = match year {
        ..FIRST => HOUR * 1397 / 180,
        _ => HOUR * (8 + korean as i64),
    };
    let mean = Mean {
        solstice: SOLSTICE + offset,
        new_moon: NEW_MOON + offset,
    };
    let (this, next) = (mean.sui(year as i64), mean.sui(year as i64 + 1));
    let (first, end) = (this.new_year(), next.new_year());
    let leap = if this.leap > 2 {
        this.first + this.leap - first + 1
    } else if (1..=2).contains(&next.leap) {
        next.first + next.leap - first + 1
    } else {
        0
    };
    let mut long = 0;
    for i in first..end {
        long |= ((mean.moon(i + 1) - mean.moon(i) == 30) as u16) << (i - first);
    }
    Lunar {
        start: mean.moon(first),
        leap: leap as u8,
        long,
    }
}
