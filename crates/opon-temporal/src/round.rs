//! Units and rounding.

use std::cmp::Ordering;

/// Temporal units, from the largest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Unit {
    Year,
    Month,
    Week,
    Day,
    Hour,
    Minute,
    Second,
    Millisecond,
    Microsecond,
    Nanosecond,
}

impl Unit {
    pub const ALL: [Unit; 10] = [
        Unit::Year,
        Unit::Month,
        Unit::Week,
        Unit::Day,
        Unit::Hour,
        Unit::Minute,
        Unit::Second,
        Unit::Millisecond,
        Unit::Microsecond,
        Unit::Nanosecond,
    ];

    /// The unit of a singular or plural name.
    pub fn from_name(name: &[u8]) -> Option<Unit> {
        let name = name.strip_suffix(b"s").unwrap_or(name);
        Some(match name {
            b"year" => Unit::Year,
            b"month" => Unit::Month,
            b"week" => Unit::Week,
            b"day" => Unit::Day,
            b"hour" => Unit::Hour,
            b"minute" => Unit::Minute,
            b"second" => Unit::Second,
            b"millisecond" => Unit::Millisecond,
            b"microsecond" => Unit::Microsecond,
            b"nanosecond" => Unit::Nanosecond,
            _ => return None,
        })
    }

    /// `LargerOfTwoTemporalUnits`
    pub fn larger(self, other: Unit) -> Unit {
        self.min(other)
    }

    /// `IsCalendarUnit`
    pub fn is_calendar(self) -> bool {
        self < Unit::Day
    }

    /// Whether its category is "date".
    pub fn is_date(self) -> bool {
        self <= Unit::Day
    }

    /// The length in nanoseconds, days having 24 hours. Calendar units have
    /// none.
    pub const fn ns(self) -> i64 {
        match self {
            Unit::Year | Unit::Month | Unit::Week | Unit::Day => 86_400_000_000_000,
            Unit::Hour => 3_600_000_000_000,
            Unit::Minute => 60_000_000_000,
            Unit::Second => 1_000_000_000,
            Unit::Millisecond => 1_000_000,
            Unit::Microsecond => 1000,
            Unit::Nanosecond => 1,
        }
    }

    /// `MaximumTemporalDurationRoundingIncrement`
    pub fn max_increment(self) -> Option<i64> {
        match self {
            Unit::Year | Unit::Month | Unit::Week | Unit::Day => None,
            Unit::Hour => Some(24),
            Unit::Minute | Unit::Second => Some(60),
            Unit::Millisecond | Unit::Microsecond | Unit::Nanosecond => Some(1000),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoundingMode {
    Ceil,
    Floor,
    Expand,
    Trunc,
    HalfCeil,
    HalfFloor,
    HalfExpand,
    HalfTrunc,
    HalfEven,
}

impl RoundingMode {
    pub fn from_name(name: &[u8]) -> Option<RoundingMode> {
        Some(match name {
            b"ceil" => RoundingMode::Ceil,
            b"floor" => RoundingMode::Floor,
            b"expand" => RoundingMode::Expand,
            b"trunc" => RoundingMode::Trunc,
            b"halfCeil" => RoundingMode::HalfCeil,
            b"halfFloor" => RoundingMode::HalfFloor,
            b"halfExpand" => RoundingMode::HalfExpand,
            b"halfTrunc" => RoundingMode::HalfTrunc,
            b"halfEven" => RoundingMode::HalfEven,
            _ => return None,
        })
    }

    /// `NegateRoundingMode`
    pub fn negate(self) -> RoundingMode {
        match self {
            RoundingMode::Ceil => RoundingMode::Floor,
            RoundingMode::Floor => RoundingMode::Ceil,
            RoundingMode::HalfCeil => RoundingMode::HalfFloor,
            RoundingMode::HalfFloor => RoundingMode::HalfCeil,
            other => other,
        }
    }

    /// Whether a magnitude strictly between two multiples goes to the larger
    /// one. `half` compares it with the middle; `odd` is about the smaller.
    pub(crate) fn rounds_up(self, negative: bool, half: Ordering, odd: bool) -> bool {
        use RoundingMode::*;
        let on_tie = match self {
            Ceil => return !negative,
            Floor => return negative,
            Expand => return true,
            Trunc => return false,
            HalfCeil => !negative,
            HalfFloor => negative,
            HalfExpand => true,
            HalfTrunc => false,
            HalfEven => odd,
        };
        half == Ordering::Greater || half == Ordering::Equal && on_tie
    }
}

/// `RoundNumberToIncrement`
pub fn round_to_increment(x: i128, increment: i128, mode: RoundingMode) -> i128 {
    let (magnitude, negative) = (x.abs(), x < 0);
    let (count, rest) = (magnitude / increment, magnitude % increment);
    if rest == 0 {
        return x;
    }
    let up = mode.rounds_up(negative, rest.cmp(&(increment - rest)), count & 1 == 1);
    let rounded = (count + up as i128) * increment;
    if negative { -rounded } else { rounded }
}

/// `RoundNumberToIncrementAsIfPositive`
pub fn round_as_if_positive(x: i128, increment: i128, mode: RoundingMode) -> i128 {
    let (count, rest) = (x.div_euclid(increment), x.rem_euclid(increment));
    if rest == 0 {
        return x;
    }
    let up = mode.rounds_up(false, rest.cmp(&(increment - rest)), count & 1 == 1);
    (count + up as i128) * increment
}

/// `ValidateTemporalRoundingIncrement`
pub fn validate_increment(increment: i64, dividend: i64, inclusive: bool) -> crate::Result {
    let maximum = if inclusive { dividend } else { dividend - 1 };
    if increment > maximum || dividend % increment != 0 {
        return crate::range("roundingIncrement value is out of range.");
    }
    Ok(())
}

/// The double nearest to a quotient, exactly rounded. `d` is positive and
/// below 2^126.
pub fn divide(n: i128, d: i128) -> f64 {
    let magnitude = n.unsigned_abs();
    let d = d as u128;
    let (mut q, mut r) = (magnitude / d, magnitude % d);
    if r == 0 {
        // Converting an integer rounds correctly.
        return if n < 0 { -(q as f64) } else { q as f64 };
    }
    let mut exponent = 0;
    // One bit at a time until there are more than a double and a half holds.
    while q >> 60 == 0 {
        r <<= 1;
        q = q << 1 | (r >= d) as u128;
        if r >= d {
            r -= d;
        }
        exponent -= 1;
    }
    // Whatever is left only matters for breaking ties.
    let q = q | (r != 0) as u128;
    let x = q as f64 * 2f64.powi(exponent);
    if n < 0 { -x } else { x }
}
