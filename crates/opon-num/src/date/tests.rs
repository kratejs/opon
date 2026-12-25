use super::*;

/// 2024-03-10T07:00:00Z, when New York springs forward.
const SPRING: i64 = 1_710_054_000;
/// 2024-11-03T06:00:00Z, when it falls back.
const AUTUMN: i64 = 1_730_613_600;

fn new_york() -> Zone {
    Zone::from_posix("New York", "EST5EDT,M3.2.0,M11.1.0").unwrap()
}

fn date(text: &str) -> f64 {
    let mut zones = TimeZones::new();
    zones.set_local(new_york().into());
    let wide: Vec<u16> = text.encode_utf16().collect();
    let v = parse(&wide, &mut zones);
    if text.is_ascii() {
        assert_eq!(v.to_bits(), parse(text.as_bytes(), &mut zones).to_bits());
    }
    v
}

#[test]
fn calendar() {
    assert_eq!(days_from_civil(1970, 0, 1), 0);
    assert_eq!(civil_from_days(0), (1970, 0, 1));
    assert_eq!(days_from_civil(275760, 8, 13), 100_000_000);
    assert_eq!(days_from_civil(-271821, 3, 20), -100_000_000);
    // Every day of the range, against a step-by-step calendar.
    let (mut y, mut m, mut d) = civil_from_days(-100_000_001);
    assert_eq!((y, m, d), (-271821, 3, 19));
    for days in -100_000_000..=100_000_000 {
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let length = [31, 28 + leap as u32, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][m as usize];
        d += 1;
        if d > length {
            (d, m) = (1, m + 1);
            if m == 12 {
                (m, y) = (0, y + 1);
            }
        }
        assert_eq!(civil_from_days(days), (y, m, d));
        assert_eq!(days_from_civil(y, m, d as i32), days);
    }
    for year in [-1_100_000, 1_100_000] {
        assert_eq!(civil_from_days(days_from_civil(year, 5, 9)), (year, 5, 9));
    }
}

#[test]
fn time_values() {
    assert_eq!(make_day(1970.0, 0.0, 1.0), 0.0);
    assert_eq!(make_day(1970.9, -1.0, 1.9), -31.0);
    assert_eq!(make_day(1970.0, 0.0, 1e8 + 1.0), 1e8);
    assert!(make_day(f64::INFINITY, 0.0, 1.0).is_nan());
    assert!(make_day(1970.0, f64::NAN, 1.0).is_nan());
    assert!(make_day(1e9, 0.0, 1.0).is_nan());
    assert_eq!(make_time(1.5, -1.0, 2.0, 3.9), 3_542_003.0);
    assert!(make_time(0.0, 0.0, f64::INFINITY, 0.0).is_nan());
    assert_eq!(time_clip(8.64e15), 8.64e15);
    assert!(time_clip(8.64e15 + 1.0).is_nan());
    assert_eq!(time_clip(-0.0).to_bits(), 0);
    assert_eq!(time_clip(-1.9), -1.0);
}

#[test]
fn formats() {
    let mut b = DateBuffer::new();
    assert_eq!(b.iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(b.iso(-1), "1969-12-31T23:59:59.999Z");
    assert_eq!(b.iso(8_640_000_000_000_000), "+275760-09-13T00:00:00.000Z");
    assert_eq!(b.iso(-8_640_000_000_000_000), "-271821-04-20T00:00:00.000Z");
    assert_eq!(b.utc(-62_198_755_200_000), "Fri, 01 Jan -0001 00:00:00 GMT");
    let zone = "Eastern Standard Time";
    let full = "Wed Dec 31 1969 19:00:00 GMT-0500 (Eastern Standard Time)";
    assert_eq!(b.local(0, -18000, zone, LocalFormat::DateAndTime), full);
    assert_eq!(
        b.local(0, -18000, zone, LocalFormat::Date),
        "Wed Dec 31 1969"
    );
    assert_eq!(
        b.local(0, 5400, "X", LocalFormat::Time),
        "01:30:00 GMT+0130 (X)"
    );
}

#[test]
fn iso_dates() {
    for (s, v) in [
        ("1970", 0.0),
        ("1970-01", 0.0),
        ("1970-01-01", 0.0),
        ("1970-01-01T00:00Z", 0.0),
        ("1970-01-01T24:00:00.000Z", 86_400_000.0),
        ("1970-01-01T00:00:00.123456Z", 123.0),
        ("1970-01-01T00:00:00.5+01:00", -3_599_500.0),
        ("1970-01-01T00:00", 18_000_000.0),
        ("+275760-09-13T00:00:00.000Z", 8.64e15),
        ("-271821-04-20T00:00:00.000Z", -8.64e15),
        ("+000000-01-01T00:00:00Z", -62_167_219_200_000.0),
    ] {
        assert_eq!(date(s), v, "{s}");
    }
    for s in [
        "",
        "-000000-01-01T00:00:00Z",
        "+275760-09-13T00:00:00.001Z",
        "1970-13-01T00:00:00Z",
        "1970-01-01T25:00:00Z",
        "1970-01-01T24:00:01Z",
        "1970-01-01T00:60:00Z",
        "1970-01-01T00:00:00Zx",
        "1970-01-01T00",
        "\u{2212}000001-01-01T00:00:00Z",
    ] {
        assert!(date(s).is_nan(), "{s}");
    }
}

#[test]
fn lenient_dates() {
    for (s, v) in [
        ("Thu, 01 Jan 1970 00:00:00 GMT", 0.0),
        (
            "Thu Jan 01 1970 00:00:00 GMT+0100 (Central European Standard Time)",
            -3_600_000.0,
        ),
        ("Jan 1 2020 10:00 PST", 1_577_901_600_000.0),
        ("1/2/2020", 1_577_941_200_000.0),
        ("1/2/2020 3:04 PM", 1_577_995_440_000.0),
        ("12:00 AM Jan 2, 2020 UTC", 1_577_923_200_000.0),
        ("Jan 2 20 UTC", 1_577_923_200_000.0),
        ("January 2 1999 UTC", 915_235_200_000.0),
    ] {
        assert_eq!(date(s), v, "{s}");
    }
    for s in [
        "foo",
        "Jan",
        "1/2/2020 13:00 PM",
        "32/13/2020",
        "Jan 1 2020 foo",
        "2020-01-32x",
    ] {
        assert!(date(s).is_nan(), "{s}");
    }
}

#[test]
fn posix_rules() {
    let z = new_york();
    assert_eq!(z.period(SPRING - 1).offset, -18000);
    let summer = z.period(SPRING);
    assert_eq!(
        (summer.offset, summer.start, summer.end),
        (-14400, SPRING, AUTUMN)
    );
    assert_eq!(z.abbreviation(&summer), "EDT");
    // 02:30 is skipped in March and 01:30 happens twice in November.
    assert_eq!(
        z.local_offsets(SPRING - 18000 + 1800),
        LocalOffsets::None(-18000, -14400)
    );
    assert_eq!(
        z.local_offsets(AUTUMN - 14400 - 1800),
        LocalOffsets::Two(-14400, -18000)
    );
    assert_eq!(z.local_offsets(SPRING), LocalOffsets::One(-14400));
    let ns = |s: i64| s as i128 * 1_000_000_000;
    assert_eq!(z.next_transition(ns(SPRING) - 1), Some(ns(SPRING)));
    assert_eq!(z.next_transition(ns(SPRING)), Some(ns(AUTUMN)));
    assert_eq!(z.previous_transition(ns(AUTUMN)), Some(ns(SPRING)));
    assert_eq!(z.previous_transition(ns(AUTUMN) + 1), Some(ns(AUTUMN)));

    let fixed = Zone::from_posix("x", "<+0330>-3:30").unwrap();
    assert_eq!(fixed.period(0).offset, 12600);
    assert_eq!(fixed.next_transition(0), None);
    // Daylight time all year, as RFC 8536 suggests writing it.
    let always = Zone::from_posix("x", "EST5EDT,0/0,J365/25").unwrap();
    assert_eq!(always.period(SPRING).offset, -14400);
    assert_eq!(always.next_transition(ns(SPRING)), None);
    // The southern summer spans the new year.
    let sydney = Zone::from_posix("x", "AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
    assert!(sydney.period(1_704_067_200).dst);
    // Changes before midnight and Julian days.
    let nuuk = Zone::from_posix("x", "<-02>2<-01>,M3.5.0/-1,M10.5.0/0").unwrap();
    assert_eq!(nuuk.period(1_711_846_800).start, 1_711_846_800);
    for bad in [
        "",
        "E5",
        "EST",
        "EST5EDT,M13.1.0,M1.1.0",
        "EST5EDT,M3.2.0",
        "EST5 ",
        "EST5EDT,M3.2.0,M11.1.0x",
    ] {
        assert!(Zone::from_posix("x", bad).is_none(), "{bad}");
    }
}

#[test]
fn malformed_files() {
    let mut data = b"TZif2".to_vec();
    data.resize(44, 0);
    assert!(Zone::from_tzif("x", &data).is_none());
    // Counts that would overflow or reach past the end.
    data[20..44].fill(0xFF);
    assert!(Zone::from_tzif("x", &data).is_none());
    assert!(Zone::from_tzif("x", b"").is_none());
    let mut zones = TimeZones::new();
    let Some(_) = zones.get("Europe/London") else {
        return;
    };
    let good = std::fs::read("/usr/share/zoneinfo/Europe/London").unwrap_or_default();
    for end in 0..good.len() {
        // Must not panic; only the footer's last line may be cut harmlessly.
        let _ = Zone::from_tzif("x", &good[..end]);
    }
    for i in 0..good.len() {
        let mut bad = good.clone();
        bad[i] ^= 0xFF;
        if let Some(z) = Zone::from_tzif("x", &bad) {
            z.local_offsets(SPRING);
            z.period(1 << 40);
        }
    }
}

#[test]
fn system_zones() {
    let mut zones = TimeZones::new();
    if zones.get("Europe/London").is_none() {
        eprintln!("no zoneinfo on this system");
        return;
    }
    assert_eq!(zones.normalize("europe/LONDON"), Some("Europe/London"));
    assert_eq!(zones.canonicalize("Asia/Calcutta"), Some("Asia/Kolkata"));
    assert_eq!(zones.canonicalize("Etc/GMT"), Some("UTC"));
    assert_eq!(zones.canonicalize("Iceland"), Some("Atlantic/Reykjavik"));
    assert_eq!(zones.canonicalize("Mars/Base"), None);
    assert!(zones.get("../../../etc/passwd").is_none());
    assert_eq!(zones.get("us/eastern").unwrap().name(), "US/Eastern");
    let all: Vec<_> = zones.available().to_vec();
    assert!(all.len() > 400 && all.iter().any(|n| &**n == "UTC"));
    for name in &all {
        assert!(zones.get(name).is_some(), "{name}");
    }
    let london = zones.get("Europe/London").unwrap();
    let p = london.period(SPRING);
    assert_eq!((p.offset, london.abbreviation(&p)), (0, "GMT"));
    assert_eq!(london.display_name(&p), "Greenwich Mean Time");
    let p = london.period(1_720_000_000);
    assert_eq!(london.display_name(&p), "British Summer Time");
    // Local mean time before the railways.
    assert_eq!(london.period(-1 << 40).offset, -75);
    // The local zone keeps the name it was given, and has a primary one.
    for (name, primary) in [
        ("Etc/UTC", "UTC"),
        ("US/Pacific", "America/Los_Angeles"),
        ("Europe/London", "Europe/London"),
    ] {
        let zone = zones.resolve_tz(name).unwrap();
        zones.set_local(zone);
        assert_eq!(zones.local().name(), name);
        assert_eq!(zones.local_primary().name(), primary);
    }
    let zone = zones.resolve_tz(":America/New_York").unwrap();
    zones.set_local(zone);
    assert_eq!(zones.local_offset(SPRING * 1000), -14_400_000);
    assert_eq!(zones.local_offset(SPRING * 1000 - 1), -18_000_000);
    // A skipped time uses the offset from before.
    let skipped = (SPRING - 18000 + 1800) * 1000;
    assert_eq!(zones.utc_from_local(skipped), (SPRING + 1800) * 1000);
    let repeated = (AUTUMN - 14400 - 1800) * 1000;
    assert_eq!(zones.utc_from_local(repeated), (AUTUMN - 1800) * 1000);
}

/// Stepping through time finds the changes `next_transition` reports.
#[test]
fn transitions_match_a_scan() {
    let mut zones = TimeZones::new();
    let ns = |s: i64| s as i128 * 1_000_000_000;
    for name in [
        "Europe/London",
        "America/New_York",
        "Africa/Casablanca",
        "Australia/Lord_Howe",
        "Asia/Tehran",
        "Europe/Dublin",
        "Asia/Tokyo",
    ] {
        let Some(zone) = zones.get(name) else {
            return;
        };
        // Multiples of the step, so that changes fall on the grid.
        let (from, to) = (-999_999_900i64, 2_999_999_700i64);
        let mut scanned = Vec::new();
        let mut t = from;
        while t < to {
            if zone.period(t).offset != zone.period(t + 900).offset {
                scanned.push(t + 900);
            }
            t += 900;
        }
        let mut found = Vec::new();
        let mut at = ns(from);
        while let Some(next) = zone.next_transition(at).filter(|&n| n <= ns(to)) {
            found.push((next / 1_000_000_000) as i64);
            at = next;
        }
        assert_eq!(found, scanned, "{name}");
        // Backwards gives the same list.
        let mut back = Vec::new();
        let mut at = ns(to) + 1;
        while let Some(previous) = zone.previous_transition(at).filter(|&p| p > ns(from)) {
            back.push((previous / 1_000_000_000) as i64);
            at = previous;
        }
        back.reverse();
        assert_eq!(back, scanned, "{name}");
    }
}

/// Without files, there are the zones in the program.
#[test]
fn zones_without_files() {
    let mut zones = TimeZones::with_root("/nowhere");
    let tokyo = zones.get("asia/tokyo").unwrap();
    assert_eq!(tokyo.name(), "Asia/Tokyo");
    let p = tokyo.period(SPRING);
    assert_eq!((p.offset, tokyo.abbreviation(&p)), (32_400, "JST"));
    assert_eq!(tokyo.display_name(&p), "Japan Standard Time");
    // The rule for years to come, and local mean time.
    let london = zones.get("Europe/London").unwrap();
    assert!(london.period(4_118_126_400).dst && !london.period(4_102_444_800).dst);
    assert_eq!(london.period(-1 << 40).offset, -75);

    assert_eq!(zones.canonicalize("Asia/Calcutta"), Some("Asia/Kolkata"));
    assert_eq!(zones.canonicalize("etc/gmt"), Some("UTC"));
    assert_eq!(zones.canonicalize("Iceland"), Some("Atlantic/Reykjavik"));
    assert_eq!(zones.normalize("us/eastern"), Some("US/Eastern"));
    assert_eq!(zones.get("US/Eastern").unwrap().name(), "US/Eastern");
    assert!(zones.get("Mars/Base").is_none() && zones.get("Factory").is_none());
    let all: Vec<_> = zones.available().to_vec();
    assert!(all.len() > 400 && all.is_sorted());
    for name in &all {
        assert_eq!(zones.get(name).unwrap().name(), &**name);
        assert_eq!(zones.canonicalize(name), Some(&**name));
    }
    let new_york = zones.resolve_tz("America/New_York").unwrap();
    zones.set_local(new_york);
    assert_eq!(zones.local_offset(SPRING * 1000), -14_400_000);
}

/// The same as from the files, where they are of the same release. (Those of
/// Debian have more about the time before 1970.)
#[test]
fn built_in_zones_are_those_of_iana() {
    let mut files = TimeZones::new();
    let root = std::env::var("TZDIR").unwrap_or("/usr/share/zoneinfo".into());
    let text = std::fs::read_to_string(format!("{root}/tzdata.zi")).unwrap_or_default();
    let version = text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("# version "));
    if version != Some(super::builtin::version()) {
        eprintln!("not the same release: {version:?}");
        return;
    }
    let mut built_in = TimeZones::with_root("/nowhere");
    // IANA's own files are the same for all time and in everything. Ubuntu's say
    // of a few zones, such as Dublin's, that winter is the standard time.
    let exact = std::env::var_os("TZDIR").is_some();
    let start = if exact { -1 << 33 } else { 0 };
    let mut count = 0;
    for name in files.available().to_vec() {
        // Distributions differ in whether they are links.
        if ["CET", "EET", "MET", "WET", "EST", "MST", "HST"].contains(&&*name) {
            continue;
        }
        let file = files.get(&name).unwrap();
        let ours = built_in.get(&name).unwrap_or_else(|| panic!("{name}"));
        let mut at = start;
        while at < 1 << 32 {
            let (a, b) = (file.period(at), ours.period(at));
            assert_eq!(
                (a.offset, a.dst && exact, file.abbreviation(&a)),
                (b.offset, b.dst && exact, ours.abbreviation(&b)),
                "{name} at {at}"
            );
            at = a.end.min(b.end);
        }
        count += 1;
    }
    assert!(count > 400, "{count}");
}

#[test]
fn zones_of_windows() {
    use super::builtin::of_windows;
    let in_country = |c: &[u8; 2]| of_windows("W. Europe Standard Time", Some(*c));
    assert_eq!(in_country(b"AT"), Some("Europe/Vienna"));
    assert_eq!(in_country(b"DE"), Some("Europe/Berlin"));
    assert_eq!(in_country(b"JP"), Some("Europe/Berlin"));
    let anywhere = |key| of_windows(key, None);
    assert_eq!(anywhere("Tokyo Standard Time"), Some("Asia/Tokyo"));
    assert_eq!(anywhere("India Standard Time"), Some("Asia/Kolkata"));
    assert_eq!(anywhere("UTC"), Some("UTC"));
    assert_eq!(anywhere("Mars Standard Time"), None);
}
