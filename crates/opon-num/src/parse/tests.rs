use super::*;

fn num(s: &str) -> f64 {
    let wide: Vec<u16> = s.encode_utf16().collect();
    let v = string_to_number(&wide);
    if s.is_ascii() {
        let narrow = string_to_number(s.as_bytes());
        assert_eq!(v.to_bits(), narrow.to_bits(), "{s}");
    }
    v
}

#[test]
fn strings() {
    for (s, v) in [
        ("", 0.0),
        ("  \t\n", 0.0),
        (
            "\u{FEFF}\u{A0}\u{1680}\u{2003}12\u{2028}\u{2029}\u{202F}\u{205F}\u{3000}",
            12.0,
        ),
        ("-0", -0.0),
        ("+5.", 5.0),
        (".5", 0.5),
        ("00012", 12.0),
        ("0e5", 0.0),
        ("1e1000", f64::INFINITY),
        ("1e-1000", 0.0),
        ("-Infinity", f64::NEG_INFINITY),
        ("0x1F", 31.0),
        ("0b101", 5.0),
        ("0O17", 15.0),
        ("0x20000000000001", 9007199254740992.0),
        ("0x20000000000003", 9007199254740996.0),
        ("0x200000000000010000000000001", 4056481920730335e16),
        ("9007199254740993", 9007199254740992.0),
        (
            "9007199254740993.0000000000000000000000000000000001",
            9007199254740994.0,
        ),
        ("5e-324", 5e-324),
        ("2.4703282292062327e-324", 0.0),
        ("2.4703282292062328e-324", 5e-324),
        ("1.7976931348623158e308", f64::MAX),
        ("1.7976931348623159e308", f64::INFINITY),
        ("2.2250738585072011e-308", 2.225073858507201e-308),
        ("1e99999999999999999999", f64::INFINITY),
        ("0e99999999999999999999", 0.0),
    ] {
        assert_eq!(num(s).to_bits(), v.to_bits(), "{s:?} {}", num(s));
    }
    for s in [
        ".",
        "e5",
        "1e",
        "1e+",
        "1 2",
        "1_000",
        "0x",
        "-0x10",
        "+0b1",
        "0b2",
        "infinity",
        "Infinityx",
        "+-1",
        "--1",
        "\u{180E}1",
        "1n",
        "0x1p3",
        "NaN",
        "\u{200B}1",
        "1.2.3",
    ] {
        assert!(num(s).is_nan(), "{s:?}");
    }
    let zeros = format!("0.{}1e1000000", "0".repeat(999_999));
    assert_eq!(num(&zeros), 1.0);
    let long = format!("1{}e-5000", "0".repeat(5000));
    assert_eq!(num(&long), 1.0);
}

#[test]
fn prefixes() {
    let f = |s: &str| parse_float(s.as_bytes());
    assert_eq!(f("  3.25abc"), 3.25);
    assert_eq!(f("1e"), 1.0);
    assert_eq!(f("1e+"), 1.0);
    assert_eq!(f("-.5e-1x"), -0.05);
    assert_eq!(f("Infinityx"), f64::INFINITY);
    assert_eq!(f("0x10"), 0.0);
    assert_eq!(f("1_000"), 1.0);
    assert!(f(".").is_nan() && f("").is_nan() && f("-").is_nan() && f("e1").is_nan());
}

#[test]
fn integers() {
    let i = |s: &str, r| parse_int(s.as_bytes(), r);
    assert_eq!(i("0x1f", 0), 31.0);
    assert_eq!(i("0x1f", 16), 31.0);
    assert_eq!(i("0x1f", 10), 0.0);
    assert_eq!(i(" -42px", 0), -42.0);
    assert_eq!(i("-0", 0).to_bits(), (-0.0f64).to_bits());
    assert_eq!(i("z", 36), 35.0);
    assert!(i("0x", 0).is_nan() && i("9", 8).is_nan() && i("1", 1).is_nan() && i("1", 37).is_nan());
    assert_eq!(i("9007199254740993", 10), 9007199254740992.0);
    assert_eq!(i(&"1".repeat(2000), 2), f64::INFINITY);
    assert_eq!(i(&"z".repeat(2000), 36), f64::INFINITY);
    // 2^53 + 1 in base 3 is a tie, which goes to even.
    assert_eq!(
        i("1121202011211211122211100012101112", 3),
        9007199254740992.0
    );
}

#[test]
fn keys() {
    let c = |s: &str| canonical_numeric(s.as_bytes());
    assert_eq!(c("1.5"), Some(1.5));
    assert_eq!(c("-0").map(f64::to_bits), Some((-0.0f64).to_bits()));
    assert_eq!(c("1e+21"), Some(1e21));
    assert_eq!(c("Infinity"), Some(f64::INFINITY));
    assert!(c("NaN").is_some_and(f64::is_nan));
    for s in [
        "", "1.0", "01", "+1", "1e21", "foo", "-", "Inf", "0x1", " 1",
    ] {
        assert_eq!(c(s), None, "{s}");
    }
    let a = |s: &str| array_index(s.as_bytes());
    assert_eq!(a("0"), Some(0));
    assert_eq!(a("4294967294"), Some(4294967294));
    for s in ["4294967295", "", "00", "-1", "1a", "99999999999"] {
        assert_eq!(a(s), None, "{s}");
    }
    assert_eq!(integer_index(b"9007199254740991"), Some((1 << 53) - 1));
    assert_eq!(integer_index(b"9007199254740992"), None);
}

#[test]
fn short_and_std_agree() {
    let mut s = 1u64;
    for _ in 0..500_000 {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let m = s >> (s >> 58);
        let e = (s >> 20) as i64 % 660 - 345;
        let expected: f64 = format!("{m}e{e}").parse().unwrap();
        assert_eq!(
            decimal_to_f64(m, e).to_bits(),
            expected.to_bits(),
            "{m}e{e}"
        );
    }
}
