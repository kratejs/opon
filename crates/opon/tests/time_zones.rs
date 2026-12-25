//! Time zones have to work on systems without files of them, such as Windows.
#![cfg(feature = "intl")]

use opon::{Context, Runtime};

#[track_caller]
fn check(cases: &[(&str, &str)]) {
    let rt = Runtime::new().unwrap();
    let ctx = Context::full(&rt).unwrap();
    ctx.with(|ctx| {
        for (source, expected) in cases {
            let got: String = ctx.eval(format!("String({source})")).unwrap();
            assert_eq!(&got, expected, "{source}");
        }
    });
}

#[test]
fn named_zones() {
    check(&[
        (
            "new Date(0).toLocaleDateString('fr-FR', { dateStyle: 'long', timeZone: 'Asia/Tokyo' })",
            "1 janvier 1970",
        ),
        (
            "new Date(1e12).toLocaleString('en-US', { timeZone: 'America/New_York', timeZoneName: 'short' })",
            "9/8/2001, 9:46:40 PM EDT",
        ),
        (
            "Temporal.Instant.from('2030-07-01T00:00Z').toZonedDateTimeISO('Europe/Kiev')",
            "2030-07-01T03:00:00+03:00[Europe/Kiev]",
        ),
        ("Intl.supportedValuesOf('timeZone').length > 400", "true"),
    ]);
}

/// `OPON_TEST_ZONE=Asia/Tokyo` says that the system is set to that zone.
#[test]
fn the_zone_of_the_system() {
    let Ok(zone) = std::env::var("OPON_TEST_ZONE") else {
        return;
    };
    let same = format!(
        "(d => d.toLocaleString() === d.toLocaleString('en-US', {{ timeZone: '{zone}' }}))(new Date(1e12))"
    );
    check(&[
        (
            "new Intl.DateTimeFormat().resolvedOptions().timeZone",
            &zone,
        ),
        ("Temporal.Now.timeZoneId()", &zone),
        (&same, "true"),
        (
            "[1e12, 1.02e12].map(t => new Date(t).getTimezoneOffset() * -60e9 === Temporal.Instant.fromEpochMilliseconds(t).toZonedDateTimeISO(Temporal.Now.timeZoneId()).offsetNanoseconds)",
            "true,true",
        ),
    ]);
}
