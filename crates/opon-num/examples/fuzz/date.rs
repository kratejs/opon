use crate::{Out, Rng};
use opon_num::date::*;
use std::io::Write;

fn time(rng: &mut Rng) -> i64 {
    let range = match rng.below(4) {
        0 => 8_640_000_000_000_000,
        1 => 100_000_000_000_000,
        _ => 5_000_000_000_000,
    };
    rng.below(2 * range + 1) as i64 - range as i64
}

/// Calendar arithmetic and the formats in UTC.
pub fn utc(out: &mut Out, rng: &mut Rng, cases: u64) {
    let mut b = DateBuffer::new();
    for _ in 0..cases {
        let t = time(rng);
        writeln!(out, "iso\t{t}\t{}", b.iso(t)).unwrap();
        writeln!(out, "utc\t{t}\t{}", b.utc(t)).unwrap();
        let part = |rng: &mut Rng, size: u64| match rng.below(30) {
            0 => rng.double(),
            1 => rng.below(1 << 40) as f64 - (1u64 << 39) as f64,
            2 => rng.unit() * size as f64,
            _ => rng.below(2 * size) as f64 - size as f64 / 2.0,
        };
        let year = part(rng, 300_000);
        let v = [
            // Date.UTC itself moves years 0 to 99.
            if (-1.0..100.0).contains(&year) {
                100.0
            } else {
                year
            },
            part(rng, 30),
            part(rng, 60),
            part(rng, 48),
            part(rng, 120),
            part(rng, 120),
            part(rng, 2000),
        ];
        let r = time_clip(make_date(
            make_day(v[0], v[1], v[2]),
            make_time(v[3], v[4], v[5], v[6]),
        ));
        let args = v.map(|x| format!("{:x}", x.to_bits())).join(" ");
        writeln!(out, "Date.UTC\t{args}\t{:x}", r.to_bits()).unwrap();
    }
}

const PIECES: &[&str] = &[
    " ",
    " ",
    " ",
    " ",
    ":",
    ":",
    "-",
    "-",
    "/",
    ".",
    ",",
    "+",
    "T",
    "Z",
    "AM",
    "pm",
    "GMT",
    "UTC",
    "ut",
    "PST",
    "edt",
    "Jan",
    "February",
    "mar",
    "Sept",
    "DEC",
    "Mon",
    "foo",
    "(x)",
    "(a(b)c",
    ")",
    "::",
    "1",
    "2",
    "9",
    "12",
    "13",
    "31",
    "32",
    "45",
    "59",
    "60",
    "99",
    "100",
    "0",
    "00",
    "01",
    "24",
    "1970",
    "2020",
    "2024",
    "000000",
    "002020",
    "275760",
    "1234567890",
    "0530",
    "530",
    "123",
    "\u{A0}",
    "\u{2028}",
    "\u{E9}",
    "\u{FEFF}",
    "th",
    "\u{0}",
    "Date",
    "*",
    "[",
];

fn text(rng: &mut Rng) -> String {
    let months = [
        "Jan", "feb", "March", "Apr", "may", "June", "Jul", "August", "Sep", "Oct", "Nov", "Dec",
    ];
    let zones = [
        "",
        "",
        " GMT",
        " UTC",
        " Z",
        "Z",
        " PST",
        " EDT",
        " GMT+0100",
        " +05:30",
        "-0800",
        " UTC-3",
        " GMT+1:30",
        " (x)",
    ];
    let t = time(rng);
    let f = Fields::new(t);
    let zone = zones[rng.below(14) as usize];
    let month = months[f.month as usize];
    let clock = match rng.below(6) {
        0 => String::new(),
        1 => format!(" {}:{:02}", f.hour, f.minute),
        2 => format!(" {}:{:02}:{:02}", f.hour, f.minute, f.second),
        3 => format!(
            " {}:{:02} {}",
            f.hour % 13,
            f.minute,
            ["AM", "PM", "am"][rng.below(3) as usize]
        ),
        4 => format!(
            " {:02}:{:02}:{:02}.{}",
            f.hour,
            f.minute,
            f.second,
            rng.below(20000)
        ),
        _ => format!("T{:02}:{:02}:{:02}", f.hour, f.minute, f.second),
    };
    let year = if rng.below(4) == 0 {
        f.year % 100
    } else {
        f.year
    };
    let mut s = match rng.below(9) {
        0 => DateBuffer::new().iso(t).to_owned(),
        1 => DateBuffer::new().utc(t).to_owned(),
        2 => format!("{month} {} {year}{clock}{zone}", f.day),
        3 => format!("{} {month} {year}{clock}{zone}", f.day),
        4 => format!("{}/{}/{year}{clock}{zone}", f.month + 1, f.day),
        5 => format!("{:04}-{:02}-{:02}{clock}{zone}", f.year, f.month + 1, f.day),
        6 => format!("{:04}-{}-{}{clock}{zone}", f.year, f.month + 1, f.day),
        7 => DateBuffer::new()
            .local(t, 3600, "Zone (Name)", LocalFormat::DateAndTime)
            .to_owned(),
        _ => {
            let n = 1 + rng.below(9);
            (0..n)
                .map(|_| PIECES[rng.below(PIECES.len() as u64) as usize])
                .collect()
        }
    };
    // Damage some of the well-formed ones.
    for _ in 0..rng.below(3) {
        let at = rng.below(s.chars().count() as u64 + 1) as usize;
        let at = s.char_indices().nth(at).map_or(s.len(), |c| c.0);
        if rng.below(2) == 0 {
            s.insert_str(at, PIECES[rng.below(PIECES.len() as u64) as usize]);
        } else if at < s.len() {
            s.remove(at);
        }
    }
    s
}

/// `Date.parse` with a local zone that has daylight time.
pub fn parsing(out: &mut Out, rng: &mut Rng, cases: u64) {
    let mut zones = TimeZones::new();
    let name = "America/New_York";
    let zone = zones.get(name).expect("system zoneinfo");
    zones.set_local(zone);
    writeln!(out, "zone\t{name}\tok").unwrap();
    for _ in 0..cases {
        let s = text(rng);
        let wide: Vec<u16> = s.encode_utf16().collect();
        let v = parse(&wide, &mut zones);
        writeln!(
            out,
            "Date.parse\t{}\t{:x}",
            crate::text::json(&s),
            v.to_bits()
        )
        .unwrap();
    }
}

/// Local time in every zone; `cases` for each.
pub fn local(out: &mut Out, rng: &mut Rng, cases: u64) {
    let mut zones = TimeZones::new();
    for name in zones.available().to_vec() {
        let zone = zones.get(&name).unwrap();
        zones.set_local(zone.clone());
        writeln!(out, "zone\t{name}\tok").unwrap();
        let mut b = DateBuffer::new();
        for i in 0..cases {
            let mut t = time(rng);
            if i % 4 != 0 {
                // Close to a transition.
                t = rng.below(6_000_000_000_000) as i64 - 3_000_000_000_000;
                if let Some(next) = zone.next_transition(t as i128 * 1_000_000) {
                    t = (next / 1_000_000) as i64 + rng.below(4 * 7200) as i64 * 500 - 7_200_000;
                }
            }
            let offset = zones.local_offset(t);
            writeln!(out, "offset\t{t}\t{offset}").unwrap();
            let l = t + offset;
            writeln!(out, "fromLocal\t{l}\t{}", zones.utc_from_local(l)).unwrap();
            if i % 8 == 0 {
                let p = zones.local_period(t.div_euclid(1000));
                let s = b.local(
                    t,
                    p.offset,
                    &zone.display_name(&p),
                    LocalFormat::DateAndTime,
                );
                writeln!(out, "toString\t{t}\t{s}").unwrap();
            }
        }
    }
}
