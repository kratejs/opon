use crate::Overflow;
use crate::calendar::{Calendar, Fields, MonthCode};
use crate::iso::{IsoDate, MAX_DAYS};
use crate::round::{RoundingMode, divide, round_as_if_positive, round_to_increment};

/// Days to look at: all of the last centuries, and samples of the rest.
fn days() -> impl Iterator<Item = i64> {
    let sparse = (-MAX_DAYS - 1..=MAX_DAYS).step_by(99_991);
    let around = [-MAX_DAYS - 1, MAX_DAYS - 800]
        .into_iter()
        .flat_map(|d| d..d + 800);
    (-60_000..100_000).chain(sparse).chain(around)
}

#[test]
fn dates_follow_each_other() {
    for calendar in Calendar::all() {
        for day in days() {
            let (one, two) = (
                IsoDate::from_epoch_days(day),
                IsoDate::from_epoch_days(day + 1),
            );
            let (one, two) = (calendar.date(one.unwrap()), calendar.date(two.unwrap()));
            let last = calendar.days_in_month(one.year, one.month);
            // Only the additional month of the Coptic calendars is shorter.
            let shortest = if one.month == 13 && calendar.days_in_year(one.year) < 380 {
                5
            } else {
                28
            };
            assert!((shortest..=31).contains(&last), "{calendar:?} {day} {last}");
            if matches!(
                calendar,
                Calendar::Chinese | Calendar::Dangi | Calendar::IslamicUmmAlQura
            ) {
                assert!((29..=30).contains(&last), "{calendar:?} {day} {last}");
            }
            let expected = if one.day < last {
                (one.year, one.month, one.day + 1)
            } else if one.month < calendar.months_in_year(one.year) {
                (one.year, one.month + 1, 1)
            } else {
                (one.year + 1, 1, 1)
            };
            assert_eq!(
                (two.year, two.month, two.day),
                expected,
                "{calendar:?} {day}"
            );
        }
    }
}

#[test]
fn fields_give_the_date_back() {
    for calendar in Calendar::all() {
        for day in days().step_by(7) {
            let iso = IsoDate::from_epoch_days(day).unwrap();
            let fields = calendar.fields(iso, crate::calendar::Kind::Date);
            let back = calendar.date_from_fields(&fields, Overflow::Reject);
            assert_eq!(back, Ok(iso), "{calendar:?} {day}");
            let date = calendar.date(iso);
            let fields = Fields {
                year: Some(date.year as f64),
                month: Some(date.month as f64),
                day: Some(date.day as f64),
                ..Fields::default()
            };
            assert_eq!(
                calendar.date_from_fields(&fields, Overflow::Reject),
                Ok(iso)
            );
        }
    }
}

#[test]
fn differences_add_up() {
    use crate::round::Unit;
    let mut seed = 1u64;
    let mut next = move |range: i64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % (2 * range as u64 + 1)) as i64 - range
    };
    for calendar in Calendar::all() {
        for i in 0..20_000 {
            let range = if i % 4 == 0 { MAX_DAYS } else { 30_000 };
            let one = IsoDate::from_epoch_days(next(range)).unwrap();
            let two = IsoDate::from_epoch_days(next(range)).unwrap();
            for unit in [Unit::Year, Unit::Month, Unit::Week, Unit::Day] {
                let d = calendar.until(one, two, unit);
                let sum = calendar.add(one, d, Overflow::Constrain);
                assert_eq!(sum, Ok(two), "{calendar:?} {one:?} {two:?} {unit:?} {d:?}");
                assert!(d.months.abs() <= if unit == Unit::Year { 13 } else { i64::MAX });
                assert!(
                    d.days.abs() <= if unit == Unit::Day { i64::MAX } else { 36 },
                    "{calendar:?} {:?} {:?} {unit:?} {d:?}",
                    calendar.date(one),
                    calendar.date(two)
                );
            }
        }
    }
}

/// The reference years that Intl.Era-monthcode lists for Chinese months.
#[test]
fn lunisolar_reference_years() {
    let year = |calendar: Calendar, number, leap, day| {
        let fields = Fields {
            month_code: Some(MonthCode { number, leap }),
            day: Some(day),
            ..Fields::default()
        };
        calendar
            .month_day_from_fields(&fields, Overflow::Reject)
            .ok()
            .map(|d| d.year)
    };
    let common = [
        1970, 1972, 1966, 1970, 1972, 1971, 1972, 1971, 1972, 1972, 1970, 1972,
    ];
    let leap = [
        (None, None),
        (Some(1947), None),
        (Some(1966), Some(1955)),
        (Some(1963), Some(1944)),
        (Some(1971), Some(1952)),
        (Some(1960), Some(1941)),
        (Some(1968), Some(1938)),
        (Some(1957), None),
        (Some(2014), None),
        (Some(1984), None),
        (Some(2033), None),
        (None, None),
    ];
    for calendar in [Calendar::Chinese, Calendar::Dangi] {
        for n in 1..=12u8 {
            let i = n as usize - 1;
            assert_eq!(
                year(calendar, n, false, 29.0),
                Some(1972),
                "{calendar:?} M{n}"
            );
            let expected = if calendar == Calendar::Dangi && n == 3 {
                1968
            } else {
                common[i]
            };
            assert_eq!(
                year(calendar, n, false, 30.0),
                Some(expected),
                "{calendar:?} M{n}-30"
            );
            assert_eq!(
                year(calendar, n, true, 1.0),
                leap[i].0,
                "{calendar:?} M{n}L"
            );
            assert_eq!(
                year(calendar, n, true, 30.0),
                leap[i].1,
                "{calendar:?} M{n}L-30"
            );
        }
        assert_eq!(year(calendar, 11, true, 11.0), Some(2034));
    }
}

#[test]
fn rounding() {
    use RoundingMode::*;
    let modes = [
        Ceil, Floor, Expand, Trunc, HalfCeil, HalfFloor, HalfExpand, HalfTrunc, HalfEven,
    ];
    let expected = [
        (-15, [-1, -2, -2, -1, -1, -2, -2, -1, -2]),
        (4, [1, 0, 1, 0, 0, 0, 0, 0, 0]),
        (5, [1, 0, 1, 0, 1, 0, 1, 0, 0]),
        (6, [1, 0, 1, 0, 1, 1, 1, 1, 1]),
        (15, [2, 1, 2, 1, 2, 1, 2, 1, 2]),
    ];
    for (x, results) in expected {
        for (mode, result) in modes.into_iter().zip(results) {
            assert_eq!(round_to_increment(x, 10, mode), result * 10, "{x} {mode:?}");
        }
    }
    assert_eq!(round_as_if_positive(-15, 10, Trunc), -20);
    assert_eq!(round_as_if_positive(-15, 10, HalfExpand), -10);
}

#[test]
fn division_is_exact() {
    assert_eq!(divide(1, 3), 1.0 / 3.0);
    assert_eq!(divide(-7, 2), -3.5);
    assert_eq!(divide((1 << 53) + 1, 1), 9007199254740992.0);
    // Halfway between two doubles, and just above.
    assert_eq!(divide((1 << 54) + 2, 2), 9007199254740992.0);
    assert_eq!(divide(((1 << 54) + 2) * 1000 + 1, 2000), 9007199254740994.0);
    for (n, d) in [
        (1i64, 7i64),
        (123_456_789, 1000),
        (86_399_999, 86_400_000),
        (3, 1 << 40),
    ] {
        assert_eq!(divide(n as i128, d as i128), n as f64 / d as f64);
    }
}
