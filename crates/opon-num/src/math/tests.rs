use super::*;

fn same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || a.is_nan() && b.is_nan()
}

#[test]
fn rounding() {
    for (x, t, f, c, r) in [
        (0.5, 0.0, 0.0, 1.0, 1.0),
        (-0.5, -0.0, -1.0, -0.0, -0.0),
        (-0.2, -0.0, -1.0, -0.0, -0.0),
        (-0.0, -0.0, -0.0, -0.0, -0.0),
        (2.5, 2.0, 2.0, 3.0, 3.0),
        (-2.5, -2.0, -3.0, -2.0, -2.0),
        (-2.6, -2.0, -3.0, -2.0, -3.0),
        // One below a half must not be rounded up by adding 0.5.
        (0.49999999999999994, 0.0, 0.0, 1.0, 0.0),
        (
            4503599627370495.5,
            4503599627370495.0,
            4503599627370495.0,
            TWO52,
            TWO52,
        ),
        (
            -9007199254740991.0,
            -9007199254740991.0,
            -9007199254740991.0,
            -9007199254740991.0,
            -9007199254740991.0,
        ),
        (
            f64::INFINITY,
            f64::INFINITY,
            f64::INFINITY,
            f64::INFINITY,
            f64::INFINITY,
        ),
        (f64::NAN, f64::NAN, f64::NAN, f64::NAN, f64::NAN),
    ] {
        assert!(same(trunc(x), t), "trunc {x}");
        assert!(same(floor(x), f), "floor {x}");
        assert!(same(ceil(x), c), "ceil {x}");
        assert!(same(round(x), r), "round {x}: {}", round(x));
    }
}

#[test]
fn integer_conversions() {
    for (x, i) in [
        (0.0, 0),
        (-1.9, -1),
        (2147483648.0, i32::MIN),
        (4294967296.0, 0),
        (4294967295.0, -1),
        (-2147483649.0, i32::MAX),
        (9223372036854775808.0, 0),
        (-9223372036854777856.0, -2048),
        (6442450944e10, 0),
        (1e300, 0),
        (f64::INFINITY, 0),
        (f64::NAN, 0),
        (5e-324, 0),
    ] {
        assert_eq!(to_int32(x), i, "{x}");
        assert_eq!(to_uint32(x), i as u32);
        assert_eq!(to_uint8(x), i as u8);
    }
    for (x, c) in [
        (0.5, 0),
        (1.5, 2),
        (2.5, 2),
        (254.5, 254),
        (254.51, 255),
        (-1.0, 0),
        (f64::NAN, 0),
        (1e9, 255),
        (0.50001, 1),
    ] {
        assert_eq!(to_uint8_clamp(x), c, "{x}");
    }
    assert_eq!(as_int32(-0.0), None);
    assert_eq!(as_int32(-2147483648.0), Some(i32::MIN));
    assert_eq!(as_int32(2147483648.0), None);
    assert_eq!(as_int32(1.5), None);
    assert!(same(to_integer_or_infinity(-0.5), 0.0));
}

#[test]
fn half_precision() {
    // Every half survives the round trip.
    for h in 0..=u16::MAX {
        let x = f16_to_f64(h);
        if !x.is_nan() {
            assert_eq!(f64_to_f16(x), h);
        }
    }
    // Each midpoint goes to even, its neighbours to the nearer side.
    for h in 0..0x7BFFu16 {
        let mid = (f16_to_f64(h) + f16_to_f64(h + 1)) / 2.0;
        assert_eq!(f64_to_f16(mid), h + (h & 1), "{h:x}");
        assert_eq!(f64_to_f16(f64::from_bits(mid.to_bits() - 1)), h);
        assert_eq!(f64_to_f16(f64::from_bits(mid.to_bits() + 1)), h + 1);
    }
    assert_eq!(f64_to_f16(65520.0), 0x7C00);
    assert_eq!(f64_to_f16(65519.99999999999), 0x7BFF);
    // Going through f32 would round this twice.
    assert_eq!(f16round(1.0004882812500002), 1.0009765625);
}

#[test]
fn precise_sum() {
    let sum = |v: &[f64]| {
        let mut s = PreciseSum::new();
        v.iter().for_each(|&x| s.add(x));
        s.finish()
    };
    assert!(same(sum(&[]), -0.0));
    assert!(same(sum(&[-0.0, -0.0]), -0.0));
    assert!(same(sum(&[-0.0, 0.0]), 0.0));
    assert!(same(sum(&[1.0, -1.0]), 0.0));
    assert_eq!(
        sum(&[1e308, 1e308, 0.1, 0.1, 1e30, 0.1, -1e30, -1e308, -1e308]),
        0.30000000000000004
    );
    assert_eq!(sum(&[1e30, 0.1, -1e30]), 0.1);
    assert_eq!(
        sum(&[1.7976931348623157e308, 9.979201547673598e291]),
        f64::MAX
    );
    assert_eq!(
        sum(&[1.7976931348623157e308, 9.9792015476736e291]),
        f64::INFINITY
    );
    assert_eq!(sum(&[-5e-324, -5e-324]), -1e-323);
    assert!(sum(&[f64::INFINITY, f64::NEG_INFINITY]).is_nan());
    assert_eq!(sum(&[f64::INFINITY, 1.0]), f64::INFINITY);
    assert_eq!(sum(&vec![0.1; 100_000]), 10000.000000000000555);
}

#[test]
fn remainder() {
    for (x, y, r) in [
        (5.5, 2.0, 1.5),
        (-5.0, 5.0, -0.0),
        (1e308, 3.0, 2.0),
        (5e-324, 1.0, 5e-324),
        (1.0, 5e-324, 0.0),
        (3.0, f64::INFINITY, 3.0),
        (3.0, 0.0, f64::NAN),
        (f64::INFINITY, 3.0, f64::NAN),
        (-0.0, 3.0, -0.0),
        (f64::NAN, 3.0, f64::NAN),
        (3.0, f64::NAN, f64::NAN),
    ] {
        assert!(same(fmod(x, y), r), "{x} % {y} = {}", fmod(x, y));
    }
    let mut s = 1u64;
    for _ in 0..200_000 {
        s = s
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let x = f64::from_bits(s ^ s >> 29);
        let y = f64::from_bits(s.rotate_left(23));
        assert!(same(fmod(x, y), x % y), "{x:e} % {y:e}");
    }
}

/// Expected values from test262's `test/built-ins/Math`.
#[test]
fn edge_values() {
    assert!(same(atan2(-0.0, -0.0), -std::f64::consts::PI));
    assert!(same(atan2(0.0, -0.0), std::f64::consts::PI));
    assert!(same(atan2(-0.0, 1.0), -0.0));
    assert!(same(sin(-0.0), -0.0));
    assert!(same(tan(-0.0), -0.0));
    assert!(same(expm1(-0.0), -0.0));
    assert!(same(log1p(-0.0), -0.0));
    assert!(same(asinh(-0.0), -0.0));
    assert!(same(atanh(-1.0), f64::NEG_INFINITY));
    assert!(same(cbrt(-0.0), -0.0));
    assert!(same(cosh(f64::NEG_INFINITY), f64::INFINITY));
    assert!(same(sinh(f64::NEG_INFINITY), f64::NEG_INFINITY));
    assert!(same(tanh(f64::NEG_INFINITY), -1.0));
    assert!(same(exp(f64::NEG_INFINITY), 0.0));
    assert!(same(max(-0.0, 0.0), 0.0) && same(max(0.0, -0.0), 0.0));
    assert!(same(min(-0.0, 0.0), -0.0) && same(min(0.0, -0.0), -0.0));
    assert!(max(f64::NAN, 1.0).is_nan() && min(1.0, f64::NAN).is_nan());
    assert!(same(hypot(&[]), 0.0) && same(hypot(&[-0.0]), 0.0));
    assert_eq!(hypot(&[3.0, 4.0]), 5.0);
    assert_eq!(hypot(&[f64::NAN, f64::INFINITY]), f64::INFINITY);
    // One ULP off, as in V8.
    assert_eq!(hypot(&[3e200, 4e200]), 4.9999999999999995e200);
    for (b, l) in [(1.0, 0.0), (10.0, 1.0), (1000.0, 3.0), (1e15, 15.0)] {
        assert_eq!(log10(b), l);
    }
    for e in -1074..1024 {
        assert_eq!(log2(scalbn(1.0, e)), e as f64);
        assert_eq!(scalbn(1.0, e), pow(2.0, e as f64));
    }
}

/// The cases of test262's `Math/sumPrecise`.
#[test]
fn precise_sum_test262() {
    const INF: f64 = f64::INFINITY;
    #[rustfmt::skip]
    #[allow(clippy::excessive_precision)]
    let cases: &[(&[f64], f64)] = &[
        (&[f64::NAN], f64::NAN),
        (&[INF, -INF], f64::NAN),
        (&[-INF, INF], f64::NAN),
        (&[INF], INF),
        (&[INF, INF], INF),
        (&[-INF], -INF),
        (&[-INF, -INF], -INF),
        (&[], -0.0),
        (&[-0.0], -0.0),
        (&[-0.0, -0.0], -0.0),
        (&[-0.0, 0.0], 0.0),
        (&[1.0, 2.0, 3.0], 6.0),
        (&[1e308], 1e308),
        (&[1e308, -1e308], 0.0),
        (&[0.1], 0.1),
        (&[0.1, 0.1], 0.2),
        (&[0.1, -0.1], 0.0),
        (&[1e308, 1e308, 0.1, 0.1, 1e30, 0.1, -1e30, -1e308, -1e308], 0.30000000000000004),
        (&[1e30, 0.1, -1e30], 0.1),
        (&[8.98846567431158e+307, 8.988465674311579e+307, -1.7976931348623157e+308], 9.9792015476736e+291),
        (&[-5.630637621603525e+255, 9.565271205476345e+307, 2.9937604643020797e+292], 9.565271205476347e+307),
        (&[6.739986666787661e+66, 2.0, -1.2689709186578243e-116, 1.7046015739467354e+308, -9.979201547673601e+291, 6.160926733208294e+307, -3.179557053031852e+234, -7.027282978772846e+307, -0.7500000000000001], 1.61796594939028e+308),
        (&[0.31150493246968836, -8.988465674311582e+307, 1.8315037361673755e-270, -15.999999999999996, 2.9999999999999996, 7.345200721499384e+164, -2.033582473639399, -8.98846567431158e+307, -3.5737295155405993e+292, 4.13894772383715e-124, -3.6111186457260667e-35, 2.387234887098013e+180, 7.645295562778372e-298, 3.395189016861822e-103, -2.6331611115768973e-149], -INF),
        (&[-1.1442589134409902e+308, 9.593842098384855e+138, 4.494232837155791e+307, -1.3482698511467367e+308, 4.494232837155792e+307], -1.5936821971565685e+308),
        (&[-1.1442589134409902e+308, 4.494232837155791e+307, -1.3482698511467367e+308, 4.494232837155792e+307], -1.5936821971565687e+308),
        (&[9.593842098384855e+138, -6.948356297254111e+307, -1.3482698511467367e+308, 4.494232837155792e+307], -1.5936821971565685e+308),
        (&[-2.534858246857893e+115, 8.988465674311579e+307, 8.98846567431158e+307], 1.7976931348623157e+308),
        (&[1.3588124894186193e+308, 1.4803986201152006e+223, 6.741349255733684e+307], INF),
        (&[6.741349255733684e+307, 1.7976931348623155e+308, -7.388327292663961e+41], INF),
        (&[-1.9807040628566093e+28, 1.7976931348623157e+308, 9.9792015476736e+291], 1.7976931348623157e+308),
        (&[-1.0214557991173964e+61, 1.7976931348623157e+308, 8.98846567431158e+307, -8.988465674311579e+307], 1.7976931348623157e+308),
        (&[1.7976931348623157e+308, 7.999999999999999, -1.908963895403937e-230, 1.6445950082320264e+292, 2.0734856707605806e+205], INF),
        (&[6.197409167220438e-223, -9.979201547673601e+291, -1.7976931348623157e+308], -INF),
        (&[4.49423283715579e+307, 8.944251746776101e+307, -0.0002441406250000001, 1.1752060710043817e+308, 4.940846717201632e+292, -1.6836699406454528e+308], 8.353845887521184e+307),
        (&[8.988465674311579e+307, 7.999999999999998, 7.029158107234023e-308, -2.2303483759420562e-172, -1.7976931348623157e+308, -8.98846567431158e+307], -1.7976931348623157e+308),
        (&[8.98846567431158e+307, 8.98846567431158e+307], INF),
    ];
    for (values, expected) in cases {
        let mut sum = PreciseSum::new();
        values.iter().for_each(|&x| sum.add(x));
        assert!(
            same(sum.finish(), *expected),
            "{values:?}: {}",
            sum.finish()
        );
    }
}
