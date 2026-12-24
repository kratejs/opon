//! Calendars whose months always come in the same order: solar ones and the
//! Islamic ones. Days are counted from 1970-01-01.

use super::tables::UMM_AL_QURA;
use super::{Calendar, IsoDate};

/// The Unix epoch as a "fixed date" (Rata Die), which the epochs are given in.
pub(super) const RD: i64 = 719_163;

const COPTIC: i64 = 103_605 - RD;
const ETHIOPIC: i64 = 2796 - RD;
const PERSIAN: i64 = 226_896 - RD;
/// 16 July 622 in the Julian calendar.
const HIJRA: i64 = 227_015 - RD;
/// 1300-01-01 of Umm al-Qura: 1882-11-12.
const UMM_AL_QURA_START: i64 = -31_826;
const UMM_AL_QURA_FIRST: i32 = 1300;

/// Persian years that the 33-year rule takes for leap years although the
/// following year is one, as ICU found by following the sun. The years up to
/// 1498 that the Iranian calendar authority has published need no correction.
const PERSIAN_NOT_LEAP: [i16; 78] = [
    1502, 1601, 1634, 1667, 1700, 1733, 1766, 1799, 1832, 1865, 1898, 1931, 1964, 1997, 2030, 2059,
    2063, 2096, 2129, 2158, 2162, 2191, 2195, 2224, 2228, 2257, 2261, 2290, 2294, 2323, 2327, 2356,
    2360, 2389, 2393, 2422, 2426, 2455, 2459, 2488, 2492, 2521, 2525, 2554, 2558, 2587, 2591, 2620,
    2624, 2653, 2657, 2686, 2690, 2719, 2723, 2748, 2752, 2756, 2781, 2785, 2789, 2818, 2822, 2847,
    2851, 2855, 2880, 2884, 2888, 2913, 2917, 2921, 2946, 2950, 2954, 2979, 2983, 2987,
];

/// A year of Umm al-Qura if it has been published.
fn umm_al_qura(year: i32) -> Option<u32> {
    UMM_AL_QURA
        .get(usize::try_from(year.checked_sub(UMM_AL_QURA_FIRST)?).ok()?)
        .copied()
}

impl Calendar {
    /// The start of year 1, and the length of 1000 years.
    pub(super) fn solar_epoch(self) -> (i64, i64) {
        match self {
            Calendar::Coptic => (COPTIC, 365_250),
            Calendar::Ethiopic => (ETHIOPIC, 365_250),
            Calendar::EthiopicAmeteAlem => (ETHIOPIC - 5500 * 1461 / 4, 365_250),
            Calendar::Indian => (IsoDate::new(79, 3, 22).epoch_days(), 365_243),
            Calendar::Persian => (PERSIAN - 1, 365_242),
            _ => (HIJRA, 354_367),
        }
    }

    pub(super) fn solar_month_start(self, year: i32, month: u8) -> i64 {
        let (y, before) = (year as i64, month as i64 - 1);
        let julian_like = |epoch, y: i64| epoch + 365 * (y - 1) + y.div_euclid(4) + 30 * before;
        let tabular = |epoch| {
            let year = epoch + (y - 1) * 354 + (11 * y + 3).div_euclid(30);
            year + 29 * before + (before + 1) / 2
        };
        match self {
            Calendar::Coptic => julian_like(COPTIC, y),
            Calendar::Ethiopic => julian_like(ETHIOPIC, y),
            Calendar::EthiopicAmeteAlem => julian_like(ETHIOPIC, y - 5500),
            Calendar::Indian => {
                // 22 March, or 21 March in leap years.
                let leap = crate::iso::is_leap_year(year + 78);
                let start = IsoDate::new(year + 78, 3, 22 - leap as u8).epoch_days();
                let first = 30 + leap as i64;
                match before {
                    0 => start,
                    1..=5 => start + first + 31 * (before - 1),
                    _ => start + first + 31 * 5 + 30 * (before - 6),
                }
            }
            Calendar::Persian => {
                let corrected = i16::try_from(year - 1)
                    .is_ok_and(|before| PERSIAN_NOT_LEAP.binary_search(&before).is_ok());
                let start = PERSIAN - 1 + 365 * (y - 1) + (8 * y + 21).div_euclid(33);
                start - corrected as i64 + 30 * before + before.min(6)
            }
            Calendar::IslamicTabular => tabular(HIJRA - 1),
            Calendar::IslamicUmmAlQura => match umm_al_qura(year) {
                Some(data) => {
                    let long = (data & ((1 << before) - 1)).count_ones();
                    UMM_AL_QURA_START + (data >> 12) as i64 + 29 * before + long as i64
                }
                None => tabular(HIJRA),
            },
            _ => tabular(HIJRA),
        }
    }

    pub(super) fn solar_days_in_month(self, year: i32, month: u8) -> u8 {
        let last = self.fixed_months().unwrap_or(12);
        let end = if month == last {
            self.solar_month_start(year + 1, 1)
        } else {
            self.solar_month_start(year, month + 1)
        };
        (end - self.solar_month_start(year, month)) as u8
    }

    /// The month and day of a day in the year.
    pub(super) fn solar_month_of(self, year: i32, days: i64) -> (u8, u8) {
        // No month is shorter than 29 days, but for a thirteenth.
        let into = days - self.solar_month_start(year, 1);
        let mut month = (into / 29 + 1).min(self.fixed_months().unwrap_or(12) as i64) as u8;
        while self.solar_month_start(year, month) > days {
            month -= 1;
        }
        (
            month,
            (days - self.solar_month_start(year, month)) as u8 + 1,
        )
    }
}
