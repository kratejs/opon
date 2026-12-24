//! The calendars that CLDR names and Intl.Era-monthcode specifies.
//!
//! Each calendar only says how its years are made (`year_start`,
//! `days_in_month`, which months are leap months); the arithmetic on top is
//! the same for all of them, ISO 8601 included.

mod arithmetic;
mod fields;
mod lunisolar;
mod solar;
mod tables;

pub use fields::{Fields, Kind, key};

use crate::iso::IsoDate;
use lunisolar::Lunar;

/// A calendar type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Calendar {
    Iso,
    Buddhist,
    Chinese,
    Coptic,
    Dangi,
    EthiopicAmeteAlem,
    Ethiopic,
    Gregory,
    Hebrew,
    Indian,
    IslamicCivil,
    IslamicTabular,
    IslamicUmmAlQura,
    Japanese,
    Persian,
    Roc,
}

/// Canonical identifiers, in alphabetical order but for the first.
const IDS: [(&str, Calendar); 16] = [
    ("iso8601", Calendar::Iso),
    ("buddhist", Calendar::Buddhist),
    ("chinese", Calendar::Chinese),
    ("coptic", Calendar::Coptic),
    ("dangi", Calendar::Dangi),
    ("ethioaa", Calendar::EthiopicAmeteAlem),
    ("ethiopic", Calendar::Ethiopic),
    ("gregory", Calendar::Gregory),
    ("hebrew", Calendar::Hebrew),
    ("indian", Calendar::Indian),
    ("islamic-civil", Calendar::IslamicCivil),
    ("islamic-tbla", Calendar::IslamicTabular),
    ("islamic-umalqura", Calendar::IslamicUmmAlQura),
    ("japanese", Calendar::Japanese),
    ("persian", Calendar::Persian),
    ("roc", Calendar::Roc),
];

/// The month of a year, by the name it keeps from year to year.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MonthCode {
    pub number: u8,
    /// The leap month after the numbered one.
    pub leap: bool,
}

impl MonthCode {
    pub const fn new(number: u8) -> MonthCode {
        MonthCode {
            number,
            leap: false,
        }
    }

    /// `ParseMonthCode`
    pub fn parse(text: &[u8]) -> Option<MonthCode> {
        let (digits, leap) = match text {
            [b'M', a, b] => ([a, b], false),
            [b'M', a, b, b'L'] => ([a, b], true),
            _ => return None,
        };
        if !digits.iter().all(|d| d.is_ascii_digit()) {
            return None;
        }
        let number = (digits[0] - b'0') * 10 + (digits[1] - b'0');
        (number > 0 || leap).then_some(MonthCode { number, leap })
    }
}

impl std::fmt::Display for MonthCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "M{:02}{}", self.number, if self.leap { "L" } else { "" })
    }
}

/// A date of some calendar. Months count from 1 in the order they come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Date {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

/// The eras of a calendar.
struct Era {
    name: &'static str,
    alias: &'static str,
    /// The arithmetic year of the era's first; years go backwards if
    /// `negative`.
    first: i32,
    negative: bool,
}
const fn era(name: &'static str, first: i32) -> Era {
    Era {
        name,
        alias: "",
        first,
        negative: false,
    }
}
const fn era_before(name: &'static str) -> Era {
    Era {
        name,
        alias: "",
        first: 0,
        negative: true,
    }
}
const CE: Era = Era {
    alias: "ad",
    ..era("ce", 1)
};
const BCE: Era = Era {
    alias: "bc",
    ..era_before("bce")
};

/// The eras that start within the Japanese calendar's years.
static JAPANESE: [(IsoDate, Era); 5] = [
    (IsoDate::new(2019, 5, 1), era("reiwa", 2019)),
    (IsoDate::new(1989, 1, 8), era("heisei", 1989)),
    (IsoDate::new(1926, 12, 25), era("showa", 1926)),
    (IsoDate::new(1912, 7, 30), era("taisho", 1912)),
    // Meiji began in 1868, but before 1873 the calendar was another.
    (IsoDate::new(1873, 1, 1), era("meiji", 1868)),
];

impl Calendar {
    /// The canonical identifier.
    pub fn id(self) -> &'static str {
        IDS[self as usize].0
    }

    /// `CanonicalizeCalendar`: the calendar of an identifier in any case.
    pub fn from_id(id: &[u8]) -> Option<Calendar> {
        if id.eq_ignore_ascii_case(b"iso8601") {
            return Some(Calendar::Iso);
        }
        let known = IDS
            .iter()
            .find(|(name, _)| id.eq_ignore_ascii_case(name.as_bytes()));
        known.map(|&(_, calendar)| calendar).or_else(|| {
            let is = |alias: &[u8]| id.eq_ignore_ascii_case(alias);
            if is(b"islamicc") {
                Some(Calendar::IslamicCivil)
            } else if is(b"ethiopic-amete-alem") {
                Some(Calendar::EthiopicAmeteAlem)
            } else {
                None
            }
        })
    }

    /// `AvailableCalendars`, by canonical identifier.
    pub fn all() -> impl Iterator<Item = Calendar> {
        IDS.iter().map(|&(_, calendar)| calendar)
    }

    /// For calendars that differ from ISO 8601 only in how years count: what
    /// to add to an ISO year.
    #[inline]
    fn iso_year_offset(self) -> Option<i32> {
        match self {
            Calendar::Iso | Calendar::Gregory | Calendar::Japanese => Some(0),
            Calendar::Buddhist => Some(543),
            Calendar::Roc => Some(-1911),
            _ => None,
        }
    }

    fn lunar(self, year: i32) -> Option<Lunar> {
        match self {
            Calendar::Chinese => Some(lunisolar::chinese(year, false)),
            Calendar::Dangi => Some(lunisolar::chinese(year, true)),
            Calendar::Hebrew => Some(lunisolar::hebrew(year)),
            _ => None,
        }
    }

    // --- Years and months -------------------------------------------------------

    /// The number of months in a year, if it is the same for all.
    fn fixed_months(self) -> Option<u8> {
        match self {
            Calendar::Chinese | Calendar::Dangi | Calendar::Hebrew => None,
            Calendar::Coptic | Calendar::Ethiopic | Calendar::EthiopicAmeteAlem => Some(13),
            _ => Some(12),
        }
    }

    pub fn months_in_year(self, year: i32) -> u8 {
        match self.fixed_months() {
            Some(n) => n,
            None => 12 + (self.leap_month(year) != 0) as u8,
        }
    }

    /// Where in the year its leap month is, or 0.
    fn leap_month(self, year: i32) -> u8 {
        if self == Calendar::Hebrew {
            // Asked for often, and much less work than the whole year.
            return lunisolar::hebrew_leap_month(year);
        }
        self.lunar(year).map_or(0, |l| l.leap)
    }

    /// Days since the epoch at which a month starts, counting from 1.
    fn month_start(self, year: i32, month: u8) -> i64 {
        if let Some(offset) = self.iso_year_offset() {
            return IsoDate::new(year - offset, month, 1).epoch_days();
        }
        match self.lunar(year) {
            Some(lunar) => lunar.month_start(month),
            None => self.solar_month_start(year, month),
        }
    }

    pub fn days_in_month(self, year: i32, month: u8) -> u8 {
        if let Some(offset) = self.iso_year_offset() {
            return crate::iso::days_in_month(year - offset, month);
        }
        match self.lunar(year) {
            Some(lunar) => lunar.days_in_month(month),
            None => self.solar_days_in_month(year, month),
        }
    }

    pub fn days_in_year(self, year: i32) -> u16 {
        (self.month_start(year + 1, 1) - self.month_start(year, 1)) as u16
    }

    pub fn is_leap_year(self, year: i32) -> bool {
        match self {
            Calendar::Chinese | Calendar::Dangi | Calendar::Hebrew => self.leap_month(year) != 0,
            Calendar::IslamicCivil | Calendar::IslamicTabular | Calendar::IslamicUmmAlQura => {
                self.days_in_year(year) == 355
            }
            _ => self.days_in_year(year) == 366,
        }
    }

    /// The code of a month that exists.
    pub fn month_code(self, year: i32, month: u8) -> MonthCode {
        if self.fixed_months().is_some() {
            return MonthCode::new(month);
        }
        match self.leap_month(year) {
            0 => MonthCode::new(month),
            leap if month == leap => MonthCode {
                number: month - 1,
                leap: true,
            },
            leap => MonthCode::new(month - (month > leap) as u8),
        }
    }

    /// Where in the year a month is, unless it is a leap month the year does
    /// not have. The code is valid for the calendar.
    fn month_of_code(self, year: i32, code: MonthCode) -> Option<u8> {
        if self.fixed_months().is_some() {
            return Some(code.number);
        }
        let leap = self.leap_month(year);
        if code.leap {
            return (leap == code.number + 1).then_some(leap);
        }
        Some(code.number + (leap != 0 && code.number >= leap) as u8)
    }

    /// `IsValidMonthCodeForCalendar`
    fn has_month_code(self, code: MonthCode) -> bool {
        match code {
            MonthCode {
                leap: false,
                number: 1..=12,
            } => true,
            MonthCode {
                leap: false,
                number: 13,
            } => self.fixed_months() == Some(13),
            MonthCode { leap: true, number } => match self {
                Calendar::Chinese | Calendar::Dangi => (1..=12).contains(&number),
                Calendar::Hebrew => number == 5,
                _ => false,
            },
            _ => false,
        }
    }

    /// `ConstrainMonthCode`, for a leap month the year does not have.
    fn common_month(self, code: MonthCode) -> MonthCode {
        // Adar I is a second Adar; other leap months repeat the one before.
        MonthCode::new(code.number + (self == Calendar::Hebrew) as u8)
    }

    // --- Dates --------------------------------------------------------------------

    /// The date in this calendar.
    pub fn date(self, iso: IsoDate) -> Date {
        if let Some(offset) = self.iso_year_offset() {
            return Date {
                year: iso.year + offset,
                month: iso.month,
                day: iso.day,
            };
        }
        let days = iso.epoch_days();
        // Guess the year from the average length of one; this is at most one
        // off.
        let mut year = self.guess_year(days);
        while self.month_start(year, 1) > days {
            year -= 1;
        }
        while self.month_start(year + 1, 1) <= days {
            year += 1;
        }
        let (month, day) = match self.lunar(year) {
            Some(lunar) => lunar.month_of(days),
            None => self.solar_month_of(year, days),
        };
        Date { year, month, day }
    }

    fn guess_year(self, days: i64) -> i32 {
        // The start of year 1, and the length of 1000 years.
        let (epoch, length) = match self {
            Calendar::Chinese | Calendar::Dangi => (-719_130, 365_243),
            Calendar::Hebrew => (lunisolar::HEBREW_EPOCH, 365_247),
            _ => self.solar_epoch(),
        };
        ((days - epoch) * 1000).div_euclid(length) as i32 + 1
    }

    /// The ISO date of a date that exists, if it is not far out of range.
    fn to_iso(self, date: Date) -> crate::Result<IsoDate> {
        if let Some(offset) = self.iso_year_offset() {
            return Ok(IsoDate::new(date.year - offset, date.month, date.day));
        }
        IsoDate::from_epoch_days(self.month_start(date.year, date.month) + date.day as i64 - 1)
    }

    pub fn day_of_year(self, iso: IsoDate, date: Date) -> u16 {
        (iso.epoch_days() - self.month_start(date.year, 1)) as u16 + 1
    }

    // --- Eras -----------------------------------------------------------------------

    fn eras(self) -> &'static [Era] {
        use Calendar::*;
        match self {
            Iso | Chinese | Dangi => &[],
            Buddhist => const { &[era("be", 1)] },
            Coptic | Hebrew => const { &[era("am", 1)] },
            EthiopicAmeteAlem => const { &[era("aa", 1)] },
            Ethiopic => const { &[era("am", 1), era("aa", -5499)] },
            Gregory | Japanese => const { &[CE, BCE] },
            Indian => const { &[era("shaka", 1)] },
            IslamicCivil | IslamicTabular | IslamicUmmAlQura => {
                const { &[era("ah", 1), era_before("bh")] }
            }
            Persian => const { &[era("ap", 1)] },
            Roc => const { &[era("roc", 1), era_before("broc")] },
        }
    }

    /// `CalendarSupportsEra`
    pub fn has_eras(self) -> bool {
        !self.eras().is_empty()
    }

    /// `CalendarHasMidYearEras`
    fn has_mid_year_eras(self) -> bool {
        self == Calendar::Japanese
    }

    /// The era and the year in it. `year` is that of `iso` in this calendar.
    pub fn era(self, iso: IsoDate, year: i32) -> Option<(&'static str, i32)> {
        if self == Calendar::Japanese
            && let Some((_, era)) = JAPANESE.iter().find(|(start, _)| iso >= *start)
        {
            return Some((era.name, year - era.first + 1));
        }
        let eras = self.eras();
        // The first is the current one; the other is for years before it.
        let era = if year < 1 {
            eras.last()?
        } else {
            eras.first()?
        };
        Some((
            era.name,
            if era.negative {
                1 - year
            } else {
                year - era.first + 1
            },
        ))
    }

    /// The arithmetic year of a year in an era; `None` if there is no such
    /// era.
    fn year_of_era(self, name: &str, era_year: f64) -> Option<f64> {
        let mid_year = if self.has_mid_year_eras() {
            &JAPANESE[..]
        } else {
            &[]
        };
        let mut eras = mid_year.iter().map(|(_, era)| era).chain(self.eras());
        let era = eras.find(|e| name == e.name || !e.alias.is_empty() && name == e.alias)?;
        Some(if era.negative {
            1.0 - era_year
        } else {
            era.first as f64 + era_year - 1.0
        })
    }
}
