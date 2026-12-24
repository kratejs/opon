//! Decimal numbers of any size, and rounding them as `Intl` does.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Finite,
    Infinity,
    Nan,
}

/// `0.d1d2d3... * 10^exponent`, with neither leading nor trailing zeros.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decimal {
    pub kind: Kind,
    pub negative: bool,
    /// Values, not characters.
    digits: Vec<u8>,
    exponent: i32,
}

/// The `roundingMode` option.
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

/// Which digits count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Fraction,
    Significant,
    MorePrecision,
    LessPrecision,
}

/// What `SetNumberFormatDigitOptions` sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Digits {
    pub min_integer: usize,
    pub min_fraction: usize,
    pub max_fraction: usize,
    pub min_significant: usize,
    pub max_significant: usize,
    pub priority: Priority,
    pub increment: u32,
    pub mode: RoundingMode,
    /// `trailingZeroDisplay` is "stripIfInteger".
    pub strip_if_integer: bool,
}

impl Default for Digits {
    fn default() -> Digits {
        Digits {
            min_integer: 1,
            min_fraction: 0,
            max_fraction: 3,
            min_significant: 1,
            max_significant: 21,
            priority: Priority::Fraction,
            increment: 1,
            mode: RoundingMode::HalfExpand,
            strip_if_integer: false,
        }
    }
}

/// The digits of a rounded number, as values.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rounded {
    pub integer: Vec<u8>,
    pub fraction: Vec<u8>,
}

impl Rounded {
    pub fn is_zero(&self) -> bool {
        self.integer.iter().chain(&self.fraction).all(|&d| d == 0)
    }
}

impl Decimal {
    pub const fn special(kind: Kind, negative: bool) -> Decimal {
        Decimal {
            kind,
            negative,
            digits: Vec::new(),
            exponent: 0,
        }
    }

    fn new(negative: bool, digits: Vec<u8>, exponent: i32) -> Decimal {
        let mut n = Decimal {
            kind: Kind::Finite,
            negative,
            digits,
            exponent,
        };
        n.trim();
        n
    }

    fn trim(&mut self) {
        while self.digits.last() == Some(&0) {
            self.digits.pop();
        }
        let zeros = self.digits.iter().take_while(|&&d| d == 0).count();
        self.digits.drain(..zeros);
        self.exponent -= zeros as i32;
        if self.digits.is_empty() {
            self.exponent = 0;
        }
    }

    /// The shortest decimal that stands for the double, like ICU, rather than
    /// its exact value: 1.005 with two digits gives 1.01.
    pub fn from_f64(n: f64) -> Decimal {
        if n.is_nan() {
            return Decimal::special(Kind::Nan, false);
        }
        if n.is_infinite() {
            return Decimal::special(Kind::Infinity, n < 0.0);
        }
        if n.abs() < 1e15 && n.trunc() == n {
            let mut digits = Vec::with_capacity(15);
            let mut rest = n.abs() as u64;
            while rest > 0 {
                digits.push((rest % 10) as u8);
                rest /= 10;
            }
            digits.reverse();
            let exponent = digits.len() as i32;
            return Decimal::new(n.is_sign_negative(), digits, exponent);
        }
        let text = format!("{:e}", n.abs());
        let mut value = Decimal::parse(&text).expect("a number");
        value.negative = n.is_sign_negative();
        value
    }

    /// `[-+]digits[.digits][e[-+]digits]`, or `[-+]Infinity`.
    pub fn parse(text: &str) -> Option<Decimal> {
        let (negative, text) = match text.as_bytes().first()? {
            b'-' => (true, &text[1..]),
            b'+' => (false, &text[1..]),
            _ => (false, text),
        };
        if text == "Infinity" {
            return Some(Decimal::special(Kind::Infinity, negative));
        }
        let (text, power) = match text.split_once(['e', 'E']) {
            // Exponents too large for the type are too large for anything.
            Some((text, power)) => {
                let digits = power.strip_prefix(['-', '+']).unwrap_or(power);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let limit = if power.starts_with('-') {
                    -(1 << 29)
                } else {
                    1 << 29
                };
                (
                    text,
                    power.parse().unwrap_or(limit).clamp(-(1 << 29), 1 << 29),
                )
            }
            None => (text, 0),
        };
        let (integer, fraction) = text.split_once('.').unwrap_or((text, ""));
        if integer.is_empty() && fraction.is_empty() {
            return None;
        }
        let bytes = integer.bytes().chain(fraction.bytes());
        let digits: Option<Vec<u8>> = bytes
            .map(|b| b.is_ascii_digit().then(|| b - b'0'))
            .collect();
        Some(Decimal::new(
            negative,
            digits?,
            integer.len() as i32 + power,
        ))
    }

    pub fn is_zero(&self) -> bool {
        self.kind == Kind::Finite && self.digits.is_empty()
    }

    /// The power of ten of the first digit; 0 for zero.
    pub fn magnitude(&self) -> i32 {
        if self.digits.is_empty() {
            0
        } else {
            self.exponent - 1
        }
    }

    /// Multiplies by a power of ten.
    pub fn scale(&mut self, power: i32) {
        if !self.digits.is_empty() {
            self.exponent += power;
        }
    }

    /// The digit for `10^place`.
    fn digit(&self, place: i32) -> u8 {
        let i = self.exponent - 1 - place;
        usize::try_from(i)
            .ok()
            .and_then(|i| self.digits.get(i))
            .copied()
            .unwrap_or(0)
    }

    /// Rounds to a multiple of `increment * 10^place`.
    pub fn round(&mut self, place: i32, increment: u32, mode: RoundingMode) {
        if self.kind != Kind::Finite || self.digits.is_empty() {
            return;
        }
        let last = self.exponent - self.digits.len() as i32;
        if increment == 1 && last >= place {
            return;
        }
        // The kept digits, a whole number of units of `10^place`.
        let keep = (self.exponent - place).max(0) as usize;
        let mut kept: Vec<u8> = self.digits.iter().copied().take(keep).collect();
        kept.resize(keep, 0);
        let rest = self.digits.get(keep..).unwrap_or(&[]);
        // Divide by the increment, in place.
        let mut remainder = 0;
        for d in &mut kept {
            let n = remainder * 10 + *d as u32;
            *d = (n / increment) as u8;
            remainder = n % increment;
        }
        // Where the number is between two multiples: compare to the middle.
        let has_rest = !rest.is_empty();
        let is_exact = remainder == 0 && !has_rest;
        // The first dropped digit counts only if it is the very next one.
        let first = if self.exponent >= place {
            rest.first().copied().unwrap_or(0)
        } else {
            0
        };
        let more = if self.exponent >= place {
            rest.len() > 1
        } else {
            has_rest
        };
        let twice = (remainder * 10 + first as u32) * 2;
        let half = (twice.cmp(&(increment * 10))).then(more.cmp(&false));
        let is_odd = kept.last().is_some_and(|d| d % 2 == 1);
        use RoundingMode::*;
        let up = !is_exact
            && match mode {
                Ceil => !self.negative,
                Floor => self.negative,
                Expand => true,
                Trunc => false,
                _ if half.is_ne() => half.is_gt(),
                HalfCeil => !self.negative,
                HalfFloor => self.negative,
                HalfExpand => true,
                HalfTrunc => false,
                HalfEven => is_odd,
            };
        if up {
            match kept.iter().rposition(|&d| d < 9) {
                Some(i) => {
                    kept[i] += 1;
                    kept[i + 1..].fill(0);
                }
                None => {
                    kept.fill(0);
                    kept.insert(0, 1);
                }
            }
        }
        if increment != 1 {
            let mut carry = 0;
            for d in kept.iter_mut().rev() {
                let n = *d as u32 * increment + carry;
                *d = (n % 10) as u8;
                carry = n / 10;
            }
            while carry > 0 {
                kept.insert(0, (carry % 10) as u8);
                carry /= 10;
            }
        }
        self.exponent = place + kept.len() as i32;
        self.digits = kept;
        self.trim();
    }

    /// Rounds as the options say. Returns the smallest number of fraction
    /// digits to show.
    pub fn apply(&mut self, options: &Digits) -> usize {
        let significant = self.magnitude() - options.max_significant as i32 + 1;
        let fraction = -(options.max_fraction as i32);
        let use_significant = match options.priority {
            Priority::Fraction => false,
            Priority::Significant => true,
            Priority::MorePrecision => significant <= fraction,
            Priority::LessPrecision => significant > fraction,
        };
        if !use_significant {
            self.round(fraction, options.increment, options.mode);
            return options.min_fraction;
        }
        self.round(significant, 1, options.mode);
        (options.min_significant as i32 - 1 - self.magnitude()).max(0) as usize
    }

    /// The digits, at least so many.
    pub fn digits(&self, min_integer: usize, min_fraction: usize, strip: bool) -> Rounded {
        let integer = self.exponent.max(min_integer as i32);
        let fraction = self.digits.len() as i32 - self.exponent;
        let min_fraction = if strip && fraction <= 0 {
            0
        } else {
            min_fraction as i32
        };
        let fraction = if self.digits.is_empty() { 0 } else { fraction }.max(min_fraction);
        Rounded {
            integer: (0..integer).rev().map(|place| self.digit(place)).collect(),
            fraction: (1..=fraction).map(|place| self.digit(-place)).collect(),
        }
    }

    /// `apply` and `digits` in one.
    pub fn format(&mut self, options: &Digits) -> Rounded {
        let min_fraction = self.apply(options);
        self.digits(options.min_integer, min_fraction, options.strip_if_integer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(r: Rounded) -> String {
        let s = |d: &[u8]| d.iter().map(|d| (d + b'0') as char).collect::<String>();
        let fraction = if r.fraction.is_empty() { "" } else { "." };
        format!("{}{fraction}{}", s(&r.integer), s(&r.fraction))
    }

    #[test]
    fn rounding() {
        use RoundingMode::*;
        let round = |n: &str, digits: i32, increment, mode| {
            let mut n = Decimal::parse(n).unwrap();
            n.round(-digits, increment, mode);
            text(n.digits(1, 0, false))
        };
        assert_eq!(round("1.005", 2, 1, HalfExpand), "1.01");
        assert_eq!(round("0.05", 1, 1, HalfExpand), "0.1");
        assert_eq!(round("0.05", 1, 1, HalfEven), "0");
        assert_eq!(round("0.15", 1, 1, HalfEven), "0.2");
        assert_eq!(round("0.0005", 1, 1, HalfExpand), "0");
        assert_eq!(round("0.0005", 1, 1, Expand), "0.1");
        assert_eq!(round("-0.0005", 1, 1, Floor), "0.1");
        assert_eq!(round("999.96", 1, 1, HalfExpand), "1000");
        assert_eq!(round("1.24", 2, 5, HalfExpand), "1.25");
        assert_eq!(round("1.225", 2, 5, HalfExpand), "1.25");
        assert_eq!(round("1.225", 2, 5, HalfTrunc), "1.2");
        assert_eq!(round("1.2250001", 2, 5, HalfTrunc), "1.25");
        assert_eq!(round("1.15", 1, 25, HalfExpand), "0");
        assert_eq!(round("1.25", 1, 25, HalfExpand), "2.5");
        assert_eq!(round("5001", 0, 5000, Expand), "10000");
        assert_eq!(
            round("123456789012345678901234567890", 0, 1, Expand),
            "123456789012345678901234567890"
        );
    }

    #[test]
    fn formatting() {
        let digits = |min_significant, max_significant, priority| Digits {
            min_significant,
            max_significant,
            priority,
            ..Digits::default()
        };
        let format = |n: f64, o: Digits| text(Decimal::from_f64(n).format(&o));
        assert_eq!(format(0.0, digits(3, 5, Priority::Significant)), "0.00");
        assert_eq!(
            format(1234567.891, digits(1, 3, Priority::Significant)),
            "1230000"
        );
        assert_eq!(
            format(0.00012345, digits(1, 3, Priority::Significant)),
            "0.000123"
        );
        assert_eq!(
            format(1.23456, digits(1, 2, Priority::MorePrecision)),
            "1.235"
        );
        assert_eq!(
            format(1.23456, digits(1, 2, Priority::LessPrecision)),
            "1.2"
        );
        assert_eq!(format(1e21, Digits::default()), "1000000000000000000000");
        assert_eq!(format(1e-7, Digits::default()), "0");
    }
}
