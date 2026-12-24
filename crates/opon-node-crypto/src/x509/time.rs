//! Times in certificates.

use crate::asn1::{Tlv, tag};

/// Seconds since 1970.
pub type Unix = i64;

/// Days from 1970-01-01 in the Gregorian calendar.
fn days(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The parts of a time: year, month, day, hour, minute, second.
type Parts = [i64; 6];

fn parts(time: Tlv<'_>) -> Option<Parts> {
    let digits = time.body.strip_suffix(b"Z")?;
    let (digits, long) = match (time.tag, digits.len()) {
        (tag::UTC_TIME, 12) => (digits, false),
        (tag::GENERALIZED_TIME, 14) => (digits, true),
        _ => return None,
    };
    if !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let pairs: Vec<i64> = digits
        .as_chunks::<2>()
        .0
        .iter()
        .map(|p| i64::from((p[0] - b'0') * 10 + p[1] - b'0'))
        .collect();
    let (year, rest) = if long {
        (pairs[0] * 100 + pairs[1], &pairs[2..])
    } else {
        (
            pairs[0] + if pairs[0] < 50 { 2000 } else { 1900 },
            &pairs[1..],
        )
    };
    let [month, day, hour, minute, second] = *rest else {
        return None;
    };
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let last = match month {
        2 if leap => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return None,
    };
    let ok = (1..=last).contains(&day) && hour < 24 && minute < 60 && second < 60;
    ok.then_some([year, month, day, hour, minute, second])
}

pub fn unix(time: Tlv<'_>) -> Option<Unix> {
    let [year, month, day, hour, minute, second] = parts(time)?;
    Some(((days(year, month, day) * 24 + hour) * 60 + minute) * 60 + second)
}

/// `Sep  3 21:40:37 2022 GMT`
pub fn text(time: Tlv<'_>) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let Some([year, month, day, hour, minute, second]) = parts(time) else {
        return "Bad time value".into();
    };
    let month = MONTHS[month as usize - 1];
    format!("{month} {day:2} {hour:02}:{minute:02}:{second:02} {year} GMT")
}

pub fn now() -> Unix {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}
