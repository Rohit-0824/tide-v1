#![forbid(unsafe_code)]

//! QH-10F adversarial integration contracts for the integer-paise financial
//! arithmetic and parsing surface of `core-types` (`src/lib.rs`).
//! Every expected value is derived by hand from the production source.

use core_types::{
    average_price, convert_scale, format_scaled_decimal, parse_scaled_decimal, round_scaled,
    simulated_fee_for_qty, CoreTypeError, ExecutionId, FinancialScaleMetadata, Money, OrderId,
    PaperOnlyProof, Price, Qty, Rounding, Side, TradingMode, CURRENCY_INR, FINANCIAL_METADATA,
    FINANCIAL_SCHEMA, MONEY_SCALE, PRICE_SCALE, SIMULATED_FEE_PER_SHARE,
    SIMULATED_FEE_PER_SHARE_PAISE,
};
use serde_json::json;

const ALL_ROUNDINGS: [Rounding; 5] = [
    Rounding::HalfUp,
    Rounding::HalfEven,
    Rounding::Floor,
    Rounding::Ceil,
    Rounding::Truncate,
];

#[test]
fn parse_scaled_decimal_accepts_signed_leading_zero_and_scale_forms() {
    assert_eq!(parse_scaled_decimal("0", 0), Ok(0));
    assert_eq!(parse_scaled_decimal("-0", 0), Ok(0));
    assert_eq!(parse_scaled_decimal("-0.00", 2), Ok(0));
    assert_eq!(parse_scaled_decimal("123456", 0), Ok(123_456));
    assert_eq!(parse_scaled_decimal("5", 2), Ok(500));
    assert_eq!(parse_scaled_decimal("5.5", 2), Ok(550));
    assert_eq!(parse_scaled_decimal("2500.5", 2), Ok(250_050));
    assert_eq!(parse_scaled_decimal("-12.30", 2), Ok(-1_230));
    assert_eq!(parse_scaled_decimal("-000.50", 2), Ok(-50));
    assert_eq!(parse_scaled_decimal("007.50", 2), Ok(750));
    assert_eq!(parse_scaled_decimal("123.4", 1), Ok(1_234));
    assert_eq!(parse_scaled_decimal("0.5", 1), Ok(5));
    assert_eq!(parse_scaled_decimal("0.001", 3), Ok(1));

    // Leading zeros are accumulated as zero and never overflow the i128 builder.
    let padded = format!("{}1.25", "0".repeat(40));
    assert_eq!(parse_scaled_decimal(&padded, 2), Ok(125));
    assert_eq!(parse_scaled_decimal(&"0".repeat(40), 2), Ok(0));

    assert_eq!(parse_scaled_decimal("0.000000000000000001", 18), Ok(1));
    assert_eq!(
        parse_scaled_decimal("0.1", 18),
        Ok(100_000_000_000_000_000)
    );
    assert_eq!(
        parse_scaled_decimal("1", 18),
        Ok(1_000_000_000_000_000_000)
    );
    assert_eq!(
        parse_scaled_decimal("1.5", 18),
        Ok(1_500_000_000_000_000_000)
    );
}

#[test]
fn parse_scaled_decimal_exact_i64_bounds_scale_errors_and_overflow() {
    assert_eq!(parse_scaled_decimal("9223372036854775807", 0), Ok(i64::MAX));
    assert_eq!(
        parse_scaled_decimal("-9223372036854775808", 0),
        Ok(i64::MIN)
    );
    assert_eq!(
        parse_scaled_decimal("9223372036854775808", 0),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        parse_scaled_decimal("-9223372036854775809", 0),
        Err(CoreTypeError::Overflow)
    );

    assert_eq!(
        parse_scaled_decimal("92233720368547758.07", 2),
        Ok(i64::MAX)
    );
    assert_eq!(
        parse_scaled_decimal("-92233720368547758.08", 2),
        Ok(i64::MIN)
    );
    assert_eq!(
        parse_scaled_decimal("92233720368547758.08", 2),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        parse_scaled_decimal("-92233720368547758.09", 2),
        Err(CoreTypeError::Overflow)
    );

    assert_eq!(
        parse_scaled_decimal("9.223372036854775807", 18),
        Ok(i64::MAX)
    );
    assert_eq!(
        parse_scaled_decimal("-9.223372036854775808", 18),
        Ok(i64::MIN)
    );
    assert_eq!(
        parse_scaled_decimal("9.223372036854775808", 18),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        parse_scaled_decimal("-9.223372036854775809", 18),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        parse_scaled_decimal("10", 18),
        Err(CoreTypeError::Overflow)
    );
    // Fraction width is validated before magnitude (lib.rs:76-78), so a
    // 19-digit fraction at scale 18 is InvalidDecimal, not Overflow.
    assert_eq!(
        parse_scaled_decimal("9.2233720368547758080", 18),
        Err(CoreTypeError::InvalidDecimal)
    );

    // Huge integer and huge scale combinations must return Overflow, never panic:
    // 19-digit integer at scale 18 fits i128 and overflows only the i64 bound.
    assert_eq!(
        parse_scaled_decimal("9223372036854775808", 18),
        Err(CoreTypeError::Overflow)
    );
    // 30 digits * 10^18 overflows the i128 scale multiplication.
    assert_eq!(
        parse_scaled_decimal(&"9".repeat(30), 18),
        Err(CoreTypeError::Overflow)
    );
    // 39 digits overflows the i128 integer accumulator.
    assert_eq!(
        parse_scaled_decimal(&"9".repeat(39), 0),
        Err(CoreTypeError::Overflow)
    );

    // Scale guard precedes text validation, and InvalidScale clamps to 255 (lib.rs:52-54).
    assert_eq!(
        parse_scaled_decimal("1", 19),
        Err(CoreTypeError::InvalidScale(19))
    );
    assert_eq!(
        parse_scaled_decimal("", 19),
        Err(CoreTypeError::InvalidScale(19))
    );
    assert_eq!(
        parse_scaled_decimal("not-a-number", 255),
        Err(CoreTypeError::InvalidScale(255))
    );
    assert_eq!(
        parse_scaled_decimal("1", 256),
        Err(CoreTypeError::InvalidScale(255))
    );
    assert_eq!(
        parse_scaled_decimal("1", u32::MAX),
        Err(CoreTypeError::InvalidScale(255))
    );
    assert_eq!(parse_scaled_decimal("0", 18), Ok(0));
}

#[test]
fn parse_scaled_decimal_rejects_malformed_text_forms() {
    let bad_at_two = [
        "", ".", "-", "-.", ".5", "-.5", "5.", "-5.", "1..0", "1.2.3", "--1", "--1.00", "+1.00",
        " 1.00", "1.00 ", "1. 00", "\t1", "1\n", "1,000.00", "1_000.00", "1e2", "abc", "1.234",
        "0.000", "-0.001", "１２３.45", "1٢3.00",
    ];
    for bad in bad_at_two {
        assert_eq!(
            parse_scaled_decimal(bad, 2),
            Err(CoreTypeError::InvalidDecimal),
            "input {bad:?}"
        );
    }
    assert_eq!(
        parse_scaled_decimal("1.0", 0),
        Err(CoreTypeError::InvalidDecimal)
    );
    assert_eq!(
        parse_scaled_decimal("5.", 0),
        Err(CoreTypeError::InvalidDecimal)
    );
    assert_eq!(
        parse_scaled_decimal("1.2", 0),
        Err(CoreTypeError::InvalidDecimal)
    );
    // Canonical counterparts of the same shapes are accepted.
    assert_eq!(parse_scaled_decimal("1.99", 2), Ok(199));
    assert_eq!(parse_scaled_decimal("-1.23", 3), Ok(-1_230));
}

#[test]
fn format_scaled_decimal_signs_width_clamp_and_roundtrip() {
    assert_eq!(format_scaled_decimal(0, 0), "0");
    assert_eq!(format_scaled_decimal(0, 2), "0.00");
    assert_eq!(format_scaled_decimal(0, 18), "0.000000000000000000");
    assert_eq!(format_scaled_decimal(1, 2), "0.01");
    assert_eq!(format_scaled_decimal(-1, 2), "-0.01");
    assert_eq!(format_scaled_decimal(-1, 18), "-0.000000000000000001");
    assert_eq!(format_scaled_decimal(5, 2), "0.05");
    assert_eq!(format_scaled_decimal(-250_000, 0), "-250000");
    assert_eq!(format_scaled_decimal(250_000, 4), "25.0000");
    assert_eq!(format_scaled_decimal(i64::MAX, 0), "9223372036854775807");
    assert_eq!(format_scaled_decimal(i64::MIN, 0), "-9223372036854775808");
    assert_eq!(format_scaled_decimal(i64::MAX, 2), "92233720368547758.07");
    assert_eq!(format_scaled_decimal(i64::MIN, 2), "-92233720368547758.08");
    assert_eq!(
        format_scaled_decimal(i64::MAX, 18),
        "9.223372036854775807"
    );
    assert_eq!(
        format_scaled_decimal(i64::MIN, 18),
        "-9.223372036854775808"
    );

    // Formatting clamps scales above 18 instead of erroring (lib.rs:107).
    assert_eq!(format_scaled_decimal(1, 19), "0.000000000000000001");
    assert_eq!(format_scaled_decimal(-1, 255), "-0.000000000000000001");
    assert_eq!(
        format_scaled_decimal(1_000_000_000_000_000_000, 200),
        format_scaled_decimal(1_000_000_000_000_000_000, 18)
    );

    let samples = [
        0i64,
        1,
        -1,
        7,
        -7,
        250_000,
        -250_000,
        123_456_789,
        -123_456_789,
        922_337_203_685_477_580,
        -922_337_203_685_477_580,
        i64::MAX,
        i64::MIN,
    ];
    for value in samples {
        for scale in 0..=18 {
            let text = format_scaled_decimal(value, scale);
            assert_eq!(
                parse_scaled_decimal(&text, scale),
                Ok(value),
                "roundtrip value={value} scale={scale} text={text:?}"
            );
        }
    }
}

#[test]
fn money_checked_arithmetic_extremes() {
    assert_eq!(Money::ZERO, Money(0));
    assert_eq!(Money::default(), Money(0));
    assert_eq!(Money(-5).to_string(), "-5");
    assert_eq!(Money(250_000).to_string(), "250000");

    assert_eq!(Money(100).checked_add(Money(50)), Some(Money(150)));
    assert_eq!(Money(i64::MAX).checked_add(Money(1)), None);
    assert_eq!(Money(i64::MIN).checked_add(Money(-1)), None);
    assert_eq!(
        Money(i64::MAX).checked_add(Money(0)),
        Some(Money(i64::MAX))
    );
    assert_eq!(
        Money(i64::MAX).checked_add(Money(-1)),
        Some(Money(9_223_372_036_854_775_806))
    );
    assert_eq!(
        Money(i64::MIN).checked_add(Money(i64::MAX)),
        Some(Money(-1))
    );

    assert_eq!(Money(50).checked_sub(Money(100)), Some(Money(-50)));
    assert_eq!(Money(i64::MIN).checked_sub(Money(1)), None);
    assert_eq!(Money(i64::MAX).checked_sub(Money(-1)), None);
    assert_eq!(
        Money(i64::MIN).checked_sub(Money(i64::MIN)),
        Some(Money(0))
    );
    assert_eq!(
        Money(i64::MAX).checked_sub(Money(i64::MAX)),
        Some(Money(0))
    );

    assert_eq!(Money(20).checked_mul_i64(5), Some(Money(100)));
    assert_eq!(Money(-3).checked_mul_i64(-4), Some(Money(12)));
    assert_eq!(Money(i64::MAX).checked_mul_i64(1), Some(Money(i64::MAX)));
    assert_eq!(Money(i64::MAX).checked_mul_i64(2), None);
    assert_eq!(Money(i64::MAX).checked_mul_i64(0), Some(Money(0)));
    assert_eq!(Money(i64::MIN).checked_mul_i64(1), Some(Money(i64::MIN)));
    assert_eq!(Money(i64::MIN).checked_mul_i64(-1), None);
    assert_eq!(
        Money(i64::MAX).checked_mul_i64(-1),
        Some(Money(-9_223_372_036_854_775_807))
    );

    assert_eq!(Money(10).checked_div(Money(0)), None);
    assert_eq!(Money(0).checked_div(Money(0)), None);
    assert_eq!(Money(i64::MIN).checked_div(Money(-1)), None);
    assert_eq!(Money(i64::MIN).checked_div(Money(1)), Some(Money(i64::MIN)));
    assert_eq!(
        Money(i64::MAX).checked_div(Money(-1)),
        Some(Money(-9_223_372_036_854_775_807))
    );
    assert_eq!(Money(7).checked_div(Money(2)), Some(Money(3)));
    assert_eq!(Money(7).checked_div(Money(-2)), Some(Money(-3)));
    assert_eq!(Money(-7).checked_div(Money(2)), Some(Money(-3)));
    assert_eq!(Money(-7).checked_div(Money(-2)), Some(Money(3)));

    assert_eq!(Money(i64::MIN).checked_neg(), None);
    assert_eq!(Money(0).checked_neg(), Some(Money(0)));
    assert_eq!(Money(-42).checked_neg(), Some(Money(42)));
    assert_eq!(Money(42).checked_neg(), Some(Money(-42)));
    assert_eq!(
        Money(i64::MAX).checked_neg(),
        Some(Money(-9_223_372_036_854_775_807))
    );

    assert_eq!(Money(i64::MIN).checked_abs(), None);
    assert_eq!(Money(0).checked_abs(), Some(Money(0)));
    assert_eq!(Money(-42).checked_abs(), Some(Money(42)));
    assert_eq!(Money(42).checked_abs(), Some(Money(42)));
}

#[test]
fn money_decimal_string_and_to_scaled_rounding() {
    assert_eq!(Money::from_inr_decimal_str("2500.00"), Ok(Money(250_000)));
    assert_eq!(Money::from_inr_decimal_str("2500"), Ok(Money(250_000)));
    assert_eq!(Money::from_inr_decimal_str("0"), Ok(Money::ZERO));
    assert_eq!(Money::from_inr_decimal_str("-0"), Ok(Money::ZERO));
    assert_eq!(Money::from_inr_decimal_str("-0.00"), Ok(Money::ZERO));
    assert_eq!(Money::from_inr_decimal_str("0.05"), Ok(Money(5)));
    assert_eq!(Money::from_inr_decimal_str("-0.05"), Ok(Money(-5)));
    assert_eq!(
        Money::from_inr_decimal_str("92233720368547758.07"),
        Ok(Money(i64::MAX))
    );
    assert_eq!(
        Money::from_inr_decimal_str("-92233720368547758.08"),
        Ok(Money(i64::MIN))
    );
    assert_eq!(
        Money::from_inr_decimal_str("92233720368547758.08"),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        Money::from_inr_decimal_str("-92233720368547758.09"),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        Money::from_inr_decimal_str("1.234"),
        Err(CoreTypeError::InvalidDecimal)
    );
    assert_eq!(
        Money::from_inr_decimal_str(""),
        Err(CoreTypeError::InvalidDecimal)
    );
    assert_eq!(
        Money::from_inr_decimal_str("+0.01"),
        Err(CoreTypeError::InvalidDecimal)
    );
    assert_eq!(
        Money::from_inr_decimal_str(" 1.00"),
        Err(CoreTypeError::InvalidDecimal)
    );

    assert_eq!(Money(250_000).to_inr_decimal_string(), "2500.00");
    assert_eq!(Money(0).to_inr_decimal_string(), "0.00");
    assert_eq!(Money(1).to_inr_decimal_string(), "0.01");
    assert_eq!(Money(-5).to_inr_decimal_string(), "-0.05");
    assert_eq!(Money(-100).to_inr_decimal_string(), "-1.00");
    assert_eq!(Money(i64::MAX).to_inr_decimal_string(), "92233720368547758.07");
    assert_eq!(Money(i64::MIN).to_inr_decimal_string(), "-92233720368547758.08");

    assert_eq!(Money(250).to_scaled(0, Rounding::HalfUp), Ok(3));
    assert_eq!(Money(250).to_scaled(0, Rounding::HalfEven), Ok(2));
    assert_eq!(Money(250).to_scaled(0, Rounding::Floor), Ok(2));
    assert_eq!(Money(250).to_scaled(0, Rounding::Ceil), Ok(3));
    assert_eq!(Money(250).to_scaled(0, Rounding::Truncate), Ok(2));
    assert_eq!(Money(-250).to_scaled(0, Rounding::HalfUp), Ok(-3));
    assert_eq!(Money(-250).to_scaled(0, Rounding::HalfEven), Ok(-2));
    assert_eq!(Money(-250).to_scaled(0, Rounding::Floor), Ok(-3));
    assert_eq!(Money(-250).to_scaled(0, Rounding::Ceil), Ok(-2));
    assert_eq!(Money(-250).to_scaled(0, Rounding::Truncate), Ok(-2));
    assert_eq!(Money(350).to_scaled(0, Rounding::HalfEven), Ok(4));
    assert_eq!(Money(-350).to_scaled(0, Rounding::HalfEven), Ok(-4));
    assert_eq!(Money(249).to_scaled(0, Rounding::HalfUp), Ok(2));
    assert_eq!(Money(251).to_scaled(0, Rounding::HalfUp), Ok(3));
    assert_eq!(Money(250_150).to_scaled(0, Rounding::HalfEven), Ok(2502));
    assert_eq!(Money(250_150).to_scaled(0, Rounding::Truncate), Ok(2501));
    assert_eq!(Money(-250_150).to_scaled(0, Rounding::HalfEven), Ok(-2502));

    assert_eq!(
        Money(250_000).to_scaled(4, Rounding::Truncate),
        Ok(25_000_000)
    );
    assert_eq!(
        Money(250_000).to_scaled(2, Rounding::HalfUp),
        Ok(250_000)
    );
    assert_eq!(Money(-5).to_scaled(4, Rounding::Floor), Ok(-500));
    assert_eq!(Money(0).to_scaled(18, Rounding::Ceil), Ok(0));
    assert_eq!(
        Money(1).to_scaled(18, Rounding::Ceil),
        Ok(10_000_000_000_000_000)
    );
    assert_eq!(
        Money(i64::MAX).to_scaled(2, Rounding::Floor),
        Ok(i64::MAX)
    );
    assert_eq!(
        Money(i64::MAX).to_scaled(3, Rounding::Truncate),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        Money(i64::MIN).to_scaled(3, Rounding::HalfEven),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        Money(1).to_scaled(19, Rounding::Truncate),
        Err(CoreTypeError::InvalidScale(19))
    );
}

#[test]
fn price_validation_arithmetic_ticks_and_quantity_products() {
    assert_eq!(Price::ZERO, Price(0));
    // Derived Default yields the non-positive sentinel even though `new(0)` rejects it (lib.rs:160,166).
    assert_eq!(Price::default(), Price(0));
    assert_eq!(
        Price::default().validate(),
        Err(CoreTypeError::NonPositivePrice)
    );

    assert_eq!(Price::new(0), Err(CoreTypeError::NonPositivePrice));
    assert_eq!(Price::new(-1), Err(CoreTypeError::NonPositivePrice));
    assert_eq!(Price::new(i64::MIN), Err(CoreTypeError::NonPositivePrice));
    assert_eq!(Price::new(1), Ok(Price(1)));
    assert_eq!(Price::new(i64::MAX), Ok(Price(i64::MAX)));
    assert_eq!(Price(0).validate(), Err(CoreTypeError::NonPositivePrice));
    assert_eq!(Price(-1).validate(), Err(CoreTypeError::NonPositivePrice));
    assert_eq!(Price(1).validate(), Ok(Price(1)));
    assert_eq!(Price(i64::MAX).validate(), Ok(Price(i64::MAX)));

    assert_eq!(Price(1).checked_add(Price(2)), Some(Price(3)));
    assert_eq!(Price(i64::MAX).checked_add(Price(1)), None);
    assert_eq!(Price(i64::MIN).checked_add(Price(-1)), None);
    assert_eq!(
        Price(i64::MAX).checked_add(Price(i64::MIN)),
        Some(Price(-1))
    );
    assert_eq!(Price(1).checked_sub(Price(2)), Some(Price(-1)));
    assert_eq!(Price(i64::MIN).checked_sub(Price(1)), None);
    assert_eq!(Price(i64::MAX).checked_sub(Price(-1)), None);

    assert!(Price(25_005).is_multiple_of_tick(Price(5)));
    assert!(!Price(25_001).is_multiple_of_tick(Price(5)));
    assert!(Price(100).is_multiple_of_tick(Price(100)));
    assert!(Price(100).is_multiple_of_tick(Price(1)));
    assert!(!Price(100).is_multiple_of_tick(Price(101)));
    assert!(Price(i64::MAX).is_multiple_of_tick(Price(1)));
    // Zero/negative price or tick are rejected before `%` (lib.rs:179), so no panic.
    assert!(!Price(0).is_multiple_of_tick(Price(1)));
    assert!(!Price(100).is_multiple_of_tick(Price(0)));
    assert!(!Price(100).is_multiple_of_tick(Price(-5)));
    assert!(!Price(-100).is_multiple_of_tick(Price(5)));
    assert!(!Price(i64::MIN).is_multiple_of_tick(Price(1)));
    assert!(!Price(i64::MIN).is_multiple_of_tick(Price(i64::MIN)));

    assert_eq!(
        Price(250_000).checked_mul_qty(Qty(100)),
        Some(25_000_000)
    );
    assert_eq!(
        Price(i64::MAX).checked_mul_qty(Qty(2)),
        Some(18_446_744_073_709_551_614)
    );
    assert_eq!(
        Price(i64::MIN).checked_mul_qty(Qty(i64::MIN)),
        Some(85_070_591_730_234_615_865_843_651_857_942_052_864)
    );
    assert_eq!(
        Price(i64::MAX).checked_mul_qty(Qty(i64::MIN)),
        Some(-85_070_591_730_234_615_856_620_279_821_087_277_056)
    );

    assert_eq!(
        Price(250_000).checked_mul_qty_money(Qty(100)),
        Some(Money(25_000_000))
    );
    assert_eq!(
        Price(250_000).checked_mul_qty_money(Qty(0)),
        Some(Money(0))
    );
    assert_eq!(
        Price(i64::MAX).checked_mul_qty_money(Qty(1)),
        Some(Money(i64::MAX))
    );
    assert_eq!(Price(i64::MAX).checked_mul_qty_money(Qty(2)), None);
    assert_eq!(
        Price(i64::MAX).checked_mul_qty_money(Qty(-1)),
        Some(Money(-9_223_372_036_854_775_807))
    );
    assert_eq!(Price(i64::MAX).checked_mul_qty_money(Qty(-2)), None);
    assert_eq!(Price(1).checked_mul_qty_money(Qty(-1)), Some(Money(-1)));
    assert_eq!(
        Price(2).checked_mul_qty_money(Qty(-4_611_686_018_427_387_904)),
        Some(Money(i64::MIN))
    );
    assert_eq!(
        Price(2).checked_mul_qty_money(Qty(-4_611_686_018_427_387_905)),
        None
    );
    assert_eq!(Price(i64::MAX).checked_mul_qty_money(Qty(i64::MAX)), None);
    assert_eq!(Price(i64::MAX).checked_mul_qty_money(Qty(i64::MIN)), None);

    assert_eq!(
        Price::from_inr_decimal_str("2500.00"),
        Ok(Price(250_000))
    );
    assert_eq!(Price::from_inr_decimal_str("0.01"), Ok(Price(1)));
    assert_eq!(
        Price::from_inr_decimal_str("92233720368547758.07"),
        Ok(Price(i64::MAX))
    );
    assert_eq!(
        Price::from_inr_decimal_str("0"),
        Err(CoreTypeError::NonPositivePrice)
    );
    assert_eq!(
        Price::from_inr_decimal_str("0.00"),
        Err(CoreTypeError::NonPositivePrice)
    );
    assert_eq!(
        Price::from_inr_decimal_str("-0.00"),
        Err(CoreTypeError::NonPositivePrice)
    );
    assert_eq!(
        Price::from_inr_decimal_str("-1.00"),
        Err(CoreTypeError::NonPositivePrice)
    );
    // Fraction width is checked during parsing before positivity (lib.rs:76,185).
    assert_eq!(
        Price::from_inr_decimal_str("0.001"),
        Err(CoreTypeError::InvalidDecimal)
    );
    assert_eq!(
        Price::from_inr_decimal_str("92233720368547758.08"),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        Price::from_inr_decimal_str("abc"),
        Err(CoreTypeError::InvalidDecimal)
    );

    assert_eq!(Price(250_000).to_inr_decimal_string(), "2500.00");
    assert_eq!(Price(1).to_inr_decimal_string(), "0.01");
    assert_eq!(
        Price(i64::MAX).to_inr_decimal_string(),
        "92233720368547758.07"
    );
    assert_eq!(Price(250_000).to_string(), "250000");

    assert_eq!(Price(25_005).to_scaled(0, Rounding::Truncate), Ok(250));
    assert_eq!(Price(25_005).to_scaled(0, Rounding::Floor), Ok(250));
    assert_eq!(Price(25_005).to_scaled(0, Rounding::Ceil), Ok(251));
    assert_eq!(Price(25_005).to_scaled(0, Rounding::HalfUp), Ok(250));
    assert_eq!(Price(25_005).to_scaled(0, Rounding::HalfEven), Ok(250));
    assert_eq!(Price(25_050).to_scaled(0, Rounding::HalfUp), Ok(251));
    assert_eq!(Price(25_050).to_scaled(0, Rounding::HalfEven), Ok(250));
    assert_eq!(Price(25_150).to_scaled(0, Rounding::HalfEven), Ok(252));
    assert_eq!(
        Price(25_050).to_scaled(4, Rounding::Truncate),
        Ok(2_505_000)
    );
    assert_eq!(
        Price(1).to_scaled(18, Rounding::Ceil),
        Ok(10_000_000_000_000_000)
    );
    assert_eq!(
        Price(i64::MAX).to_scaled(3, Rounding::HalfEven),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        Price(1).to_scaled(19, Rounding::Truncate),
        Err(CoreTypeError::InvalidScale(19))
    );
}

#[test]
fn qty_validation_arithmetic_and_units_parsing() {
    assert_eq!(Qty::ZERO, Qty(0));
    assert_eq!(Qty::default(), Qty(0));
    assert_eq!(Qty::new(-1), Err(CoreTypeError::NegativeQuantity));
    assert_eq!(Qty::new(i64::MIN), Err(CoreTypeError::NegativeQuantity));
    assert_eq!(Qty::new(0), Ok(Qty(0)));
    assert_eq!(Qty::new(1), Ok(Qty(1)));
    assert_eq!(Qty::new(i64::MAX), Ok(Qty(i64::MAX)));
    assert_eq!(Qty(0).validate(), Ok(Qty(0)));
    assert_eq!(Qty(i64::MAX).validate(), Ok(Qty(i64::MAX)));
    assert_eq!(Qty(-1).validate(), Err(CoreTypeError::NegativeQuantity));
    assert_eq!(
        Qty(i64::MIN).validate(),
        Err(CoreTypeError::NegativeQuantity)
    );

    assert_eq!(Qty(2).checked_add(Qty(3)), Some(Qty(5)));
    assert_eq!(Qty(i64::MAX).checked_add(Qty(0)), Some(Qty(i64::MAX)));
    assert_eq!(Qty(i64::MAX).checked_add(Qty(1)), None);
    assert_eq!(Qty(i64::MIN).checked_add(Qty(-1)), None);
    assert_eq!(Qty(-1).checked_add(Qty(1)), Some(Qty(0)));

    assert_eq!(Qty(5).checked_sub(Qty(2)), Some(Qty(3)));
    // checked_sub does not re-validate the sign of its result (lib.rs:237-239).
    assert_eq!(Qty(2).checked_sub(Qty(5)), Some(Qty(-3)));
    assert_eq!(Qty(0).checked_sub(Qty(1)), Some(Qty(-1)));
    assert_eq!(Qty(i64::MIN).checked_sub(Qty(1)), None);
    assert_eq!(Qty(0).checked_sub(Qty(i64::MIN)), None);

    assert_eq!(Qty(3).checked_mul(4), Some(Qty(12)));
    assert_eq!(Qty(i64::MAX).checked_mul(1), Some(Qty(i64::MAX)));
    assert_eq!(Qty(i64::MAX).checked_mul(0), Some(Qty(0)));
    assert_eq!(Qty(i64::MAX).checked_mul(2), None);
    assert_eq!(Qty(i64::MIN).checked_mul(-1), None);
    // checked_mul also skips sign validation of the product (lib.rs:240-242).
    assert_eq!(Qty(5).checked_mul(-3), Some(Qty(-15)));

    assert_eq!(Qty::from_units_str("0"), Ok(Qty(0)));
    // "-0" passes the digit filter and parses to 0, so it is accepted (lib.rs:247-252).
    assert_eq!(Qty::from_units_str("-0"), Ok(Qty(0)));
    assert_eq!(Qty::from_units_str("007"), Ok(Qty(7)));
    assert_eq!(Qty::from_units_str("100"), Ok(Qty(100)));
    assert_eq!(
        Qty::from_units_str("9223372036854775807"),
        Ok(Qty(i64::MAX))
    );
    assert_eq!(
        Qty::from_units_str("9223372036854775808"),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        Qty::from_units_str("-1"),
        Err(CoreTypeError::NegativeQuantity)
    );
    // A negative string that parses as i64::MIN reaches `Qty::new` and fails sign validation.
    assert_eq!(
        Qty::from_units_str("-9223372036854775808"),
        Err(CoreTypeError::NegativeQuantity)
    );
    // One step further fails i64 parsing first, so it surfaces as Overflow.
    assert_eq!(
        Qty::from_units_str("-9223372036854775809"),
        Err(CoreTypeError::Overflow)
    );
    for bad in [
        "", "-", "1.5", "1.0", "+1", " 1", "1 ", "1_000", "abc", "--1",
    ] {
        assert_eq!(
            Qty::from_units_str(bad),
            Err(CoreTypeError::InvalidDecimal),
            "input {bad:?}"
        );
    }

    assert_eq!(Qty(0).to_units_string(), "0");
    assert_eq!(Qty(1234).to_units_string(), "1234");
    assert_eq!(Qty(42).to_string(), "42");
    let negative = Qty(-5);
    assert_eq!(negative.to_units_string(), "-5");
    assert_eq!(negative.to_string(), "-5");
    for qty in [Qty(0), Qty(7), Qty(100), Qty(i64::MAX)] {
        assert_eq!(Qty::from_units_str(&qty.to_units_string()), Ok(qty));
    }
}

#[test]
fn order_and_execution_id_bounds_display_and_sql_parity() {
    let max_valid = i64::MAX as u64;
    let above_max = max_valid + 1;

    assert_eq!(OrderId::new(0), Err(CoreTypeError::InvalidIdentity(0)));
    assert_eq!(ExecutionId::new(0), Err(CoreTypeError::InvalidIdentity(0)));
    assert_eq!(
        OrderId::new(above_max),
        Err(CoreTypeError::InvalidIdentity(above_max))
    );
    assert_eq!(
        ExecutionId::new(above_max),
        Err(CoreTypeError::InvalidIdentity(above_max))
    );
    assert_eq!(
        OrderId::new(u64::MAX),
        Err(CoreTypeError::InvalidIdentity(u64::MAX))
    );
    assert_eq!(
        ExecutionId::new(u64::MAX),
        Err(CoreTypeError::InvalidIdentity(u64::MAX))
    );

    let order_one = OrderId::new(1).unwrap();
    assert_eq!(order_one.as_u64(), 1);
    assert_eq!(order_one.as_sql_i64(), Ok(1));
    let order_max = OrderId::new(max_valid).unwrap();
    assert_eq!(order_max.as_u64(), max_valid);
    assert_eq!(order_max.as_sql_i64(), Ok(i64::MAX));
    let exec_max = ExecutionId::new(max_valid).unwrap();
    assert_eq!(exec_max.as_u64(), max_valid);
    assert_eq!(exec_max.as_sql_i64(), Ok(i64::MAX));
    assert_eq!(ExecutionId::new(1).unwrap().as_sql_i64(), Ok(1));

    assert_eq!(OrderId::new(42).unwrap().to_string(), "42");
    assert_eq!(ExecutionId::new(42).unwrap().to_string(), "42");
    assert!(OrderId::new(1).unwrap() < OrderId::new(2).unwrap());
    assert!(ExecutionId::new(1).unwrap() < ExecutionId::new(2).unwrap());

    assert_eq!(
        serde_json::to_string(&OrderId::new(42).unwrap()).unwrap(),
        "42"
    );
    assert_eq!(
        serde_json::to_string(&ExecutionId::new(42).unwrap()).unwrap(),
        "42"
    );
    for id in [order_one, order_max] {
        let encoded = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<OrderId>(&encoded).unwrap(), id);
    }
    for id in [
        ExecutionId::new(1).unwrap(),
        exec_max,
        ExecutionId::new(max_valid - 1).unwrap(),
    ] {
        let encoded = serde_json::to_string(&id).unwrap();
        assert_eq!(serde_json::from_str::<ExecutionId>(&encoded).unwrap(), id);
    }

    // Values representable as u64 reach `new` and surface the identity error text.
    for invalid in ["0", "9223372036854775808", "18446744073709551615"] {
        let err = serde_json::from_str::<OrderId>(invalid).unwrap_err();
        assert!(
            err.to_string()
                .contains("invalid positive persistent identity"),
            "value {invalid}: {err}"
        );
        let err = serde_json::from_str::<ExecutionId>(invalid).unwrap_err();
        assert!(
            err.to_string()
                .contains("invalid positive persistent identity"),
            "value {invalid}: {err}"
        );
    }
    // Negative and non-numeric JSON fail the u64 wire shape before identity validation.
    for malformed in ["-1", "1.5", "\"42\"", "null"] {
        assert!(serde_json::from_str::<OrderId>(malformed).is_err());
        assert!(serde_json::from_str::<ExecutionId>(malformed).is_err());
    }
    assert!(serde_json::from_str::<ExecutionId>("0").is_err());
}

#[test]
fn serde_roundtrip_for_scalars_side_rounding_and_financial_metadata() {
    assert_eq!(serde_json::to_string(&Money(250_000)).unwrap(), "250000");
    for raw in [0i64, -5, i64::MAX, i64::MIN] {
        let encoded = serde_json::to_string(&Money(raw)).unwrap();
        assert_eq!(serde_json::from_str::<Money>(&encoded).unwrap(), Money(raw));
    }
    assert_eq!(
        serde_json::from_str::<Money>("-9223372036854775808").unwrap(),
        Money(i64::MIN)
    );

    assert_eq!(
        serde_json::to_string(&Price(i64::MAX)).unwrap(),
        "9223372036854775807"
    );
    for raw in [1i64, 250_000, i64::MAX] {
        let encoded = serde_json::to_string(&Price(raw)).unwrap();
        assert_eq!(serde_json::from_str::<Price>(&encoded).unwrap(), Price(raw));
    }
    for invalid in ["0", "-1", "-9223372036854775808"] {
        let err = serde_json::from_str::<Price>(invalid).unwrap_err();
        assert!(
            err.to_string().contains("price must be positive"),
            "value {invalid}: {err}"
        );
    }
    assert!(serde_json::from_str::<Price>("1.5").is_err());
    assert!(serde_json::from_str::<Price>("\"1\"").is_err());

    assert_eq!(serde_json::to_string(&Qty(42)).unwrap(), "42");
    for raw in [0i64, 1, i64::MAX] {
        let encoded = serde_json::to_string(&Qty(raw)).unwrap();
        assert_eq!(serde_json::from_str::<Qty>(&encoded).unwrap(), Qty(raw));
    }
    for invalid in ["-1", "-9223372036854775808"] {
        let err = serde_json::from_str::<Qty>(invalid).unwrap_err();
        assert!(
            err.to_string().contains("quantity must be non-negative"),
            "value {invalid}: {err}"
        );
    }
    assert!(serde_json::from_str::<Qty>("1.5").is_err());

    assert_eq!(serde_json::to_string(&Side::Buy).unwrap(), "\"Buy\"");
    assert_eq!(serde_json::to_string(&Side::Sell).unwrap(), "\"Sell\"");
    for side in [Side::Buy, Side::Sell] {
        let encoded = serde_json::to_string(&side).unwrap();
        assert_eq!(serde_json::from_str::<Side>(&encoded).unwrap(), side);
    }
    assert!(serde_json::from_str::<Side>("\"Hold\"").is_err());

    for rounding in ALL_ROUNDINGS {
        let encoded = serde_json::to_string(&rounding).unwrap();
        assert_eq!(
            serde_json::from_str::<Rounding>(&encoded).unwrap(),
            rounding
        );
    }
    assert_eq!(
        serde_json::to_string(&Rounding::HalfEven).unwrap(),
        "\"HalfEven\""
    );
    assert_eq!(
        serde_json::to_string(&Rounding::Truncate).unwrap(),
        "\"Truncate\""
    );
    assert!(serde_json::from_str::<Rounding>("\"Nearest\"").is_err());

    let metadata: FinancialScaleMetadata = FINANCIAL_METADATA;
    assert_eq!(CURRENCY_INR, "INR");
    assert_eq!(MONEY_SCALE, 2);
    assert_eq!(PRICE_SCALE, 2);
    assert_eq!(FINANCIAL_SCHEMA, "vajra-financial/1");
    assert_eq!(metadata.currency, "INR");
    assert_eq!(metadata.money_scale, 2);
    assert_eq!(metadata.price_scale, 2);
    assert_eq!(metadata.schema, "vajra-financial/1");
    assert_eq!(metadata, FINANCIAL_METADATA);
    assert_eq!(
        serde_json::to_value(FINANCIAL_METADATA).unwrap(),
        json!({
            "currency": "INR",
            "money_scale": 2,
            "price_scale": 2,
            "schema": "vajra-financial/1",
        })
    );
}

#[test]
fn trading_modes_and_paper_only_proof_forbid_live_submission() {
    let modes = [
        TradingMode::OfflineResearch,
        TradingMode::HistoricalReplay,
        TradingMode::LivePaper,
        TradingMode::ShadowExecution,
        TradingMode::LiveExecutionLocked,
        TradingMode::Halted,
    ];
    let expected_strs = [
        "OFFLINE_RESEARCH",
        "HISTORICAL_REPLAY",
        "LIVE_PAPER",
        "SHADOW_EXECUTION",
        "LIVE_EXECUTION_LOCKED",
        "HALTED",
    ];
    let expected_json = [
        "\"OfflineResearch\"",
        "\"HistoricalReplay\"",
        "\"LivePaper\"",
        "\"ShadowExecution\"",
        "\"LiveExecutionLocked\"",
        "\"Halted\"",
    ];
    let expected_paper = [true, true, true, true, false, false];

    for ((mode, name), (json_name, paper)) in modes
        .into_iter()
        .zip(expected_strs)
        .zip(expected_json.into_iter().zip(expected_paper))
    {
        assert!(
            !mode.allows_live_order_submission(),
            "{mode:?} must never allow live orders"
        );
        assert_eq!(mode.allows_paper_simulation(), paper, "{mode:?}");
        assert_eq!(mode.as_str(), name);
        assert_eq!(serde_json::to_string(&mode).unwrap(), json_name);
        assert_eq!(
            serde_json::from_str::<TradingMode>(json_name).unwrap(),
            mode
        );
    }
    assert!(serde_json::from_str::<TradingMode>("\"LiveTrading\"").is_err());

    // PaperOnlyProof is a zero-sized capability marker with no `Default` and no
    // `Deserialize`; the only public constructor is the simulation-only one (lib.rs:357-368).
    fn requires_marker_traits<T: Copy + Clone + std::fmt::Debug + PartialEq + Eq>() {}
    requires_marker_traits::<PaperOnlyProof>();
    let proof = PaperOnlyProof::simulation_only();
    let copied = proof;
    assert_eq!(copied, proof);
    assert_eq!(proof.classification(), "SIMULATION_ONLY");
    assert_eq!(std::mem::size_of::<PaperOnlyProof>(), 0);
}

#[test]
fn average_price_half_even_ties_negatives_and_extremes() {
    assert_eq!(average_price(Money(1000), Qty(4)), Some(Price(250)));
    assert_eq!(average_price(Money(0), Qty(5)), Some(Price(0)));

    // Non-positive quantity short-circuits to Price::ZERO before any division (lib.rs:418-420).
    assert_eq!(average_price(Money(100), Qty(0)), Some(Price::ZERO));
    assert_eq!(average_price(Money(i64::MIN), Qty(0)), Some(Price::ZERO));
    assert_eq!(average_price(Money(123), Qty(-7)), Some(Price::ZERO));

    assert_eq!(average_price(Money(5), Qty(2)), Some(Price(2)));
    assert_eq!(average_price(Money(-5), Qty(2)), Some(Price(-2)));
    assert_eq!(average_price(Money(7), Qty(2)), Some(Price(4)));
    assert_eq!(average_price(Money(-7), Qty(2)), Some(Price(-4)));
    assert_eq!(average_price(Money(3), Qty(2)), Some(Price(2)));
    assert_eq!(average_price(Money(-3), Qty(2)), Some(Price(-2)));
    assert_eq!(average_price(Money(1), Qty(2)), Some(Price(0)));
    assert_eq!(average_price(Money(-1), Qty(2)), Some(Price(0)));
    assert_eq!(average_price(Money(9), Qty(2)), Some(Price(4)));
    assert_eq!(average_price(Money(-9), Qty(2)), Some(Price(-4)));
    assert_eq!(average_price(Money(11), Qty(2)), Some(Price(6)));
    assert_eq!(average_price(Money(-11), Qty(2)), Some(Price(-6)));

    assert_eq!(average_price(Money(1), Qty(3)), Some(Price(0)));
    assert_eq!(average_price(Money(2), Qty(3)), Some(Price(1)));
    assert_eq!(average_price(Money(-2), Qty(3)), Some(Price(-1)));
    assert_eq!(average_price(Money(10), Qty(3)), Some(Price(3)));
    assert_eq!(average_price(Money(11), Qty(3)), Some(Price(4)));
    assert_eq!(average_price(Money(-10), Qty(3)), Some(Price(-3)));
    assert_eq!(average_price(Money(-11), Qty(3)), Some(Price(-4)));
    assert_eq!(average_price(Money(8), Qty(3)), Some(Price(3)));
    assert_eq!(average_price(Money(-8), Qty(3)), Some(Price(-3)));

    // Negative cost basis can surface as a non-positive Price because the rounded
    // i128 is wrapped directly without re-validating positivity (lib.rs:430-434).
    assert_eq!(average_price(Money(-5), Qty(2)), Some(Price(-2)));

    assert_eq!(
        average_price(Money(i64::MAX), Qty(1)),
        Some(Price(i64::MAX))
    );
    assert_eq!(
        average_price(Money(i64::MIN), Qty(1)),
        Some(Price(i64::MIN))
    );
    assert_eq!(
        average_price(Money(i64::MIN), Qty(2)),
        Some(Price(-4_611_686_018_427_387_904))
    );
    assert_eq!(
        average_price(Money(i64::MAX), Qty(2)),
        Some(Price(4_611_686_018_427_387_904))
    );
    assert_eq!(
        average_price(Money(i64::MIN), Qty(3)),
        Some(Price(-3_074_457_345_618_258_603))
    );
    assert_eq!(
        average_price(Money(i64::MAX), Qty(3)),
        Some(Price(3_074_457_345_618_258_602))
    );
    assert_eq!(
        average_price(Money(i64::MAX), Qty(i64::MAX)),
        Some(Price(1))
    );
    assert_eq!(
        average_price(Money(i64::MIN), Qty(i64::MAX)),
        Some(Price(-1))
    );
    assert_eq!(average_price(Money(5), Qty(i64::MAX)), Some(Price(0)));
    assert_eq!(average_price(Money(-5), Qty(i64::MAX)), Some(Price(0)));
}

#[test]
fn simulated_fee_overflow_boundaries() {
    assert_eq!(SIMULATED_FEE_PER_SHARE_PAISE, 20);
    assert_eq!(SIMULATED_FEE_PER_SHARE, Money(20));

    assert_eq!(simulated_fee_for_qty(Qty(0)), Some(Money(0)));
    assert_eq!(simulated_fee_for_qty(Qty(1)), Some(Money(20)));
    assert_eq!(simulated_fee_for_qty(Qty(3)), Some(Money(60)));

    // i64::MAX / 20 = 461_168_601_842_738_790 with remainder 7.
    assert_eq!(
        simulated_fee_for_qty(Qty(461_168_601_842_738_790)),
        Some(Money(9_223_372_036_854_775_800))
    );
    assert_eq!(
        simulated_fee_for_qty(Qty(461_168_601_842_738_791)),
        None
    );
    assert_eq!(simulated_fee_for_qty(Qty(i64::MAX)), None);
    assert_eq!(simulated_fee_for_qty(Qty(i64::MIN)), None);

    // The fee helper omits Qty::validate (lib.rs:413-415) while Qty's tuple field is
    // public, so a negative quantity yields a negative fee.
    assert_eq!(simulated_fee_for_qty(Qty(-5)), Some(Money(-100)));
}

#[test]
fn round_scaled_all_rounding_modes_and_convert_scale_delegation() {
    // Order matches ALL_ROUNDINGS: [HalfUp, HalfEven, Floor, Ceil, Truncate].
    let downscale_cases: [(i64, u8, u8, [i64; 5]); 19] = [
        (250, 2, 0, [3, 2, 2, 3, 2]),
        (249, 2, 0, [2, 2, 2, 3, 2]),
        (251, 2, 0, [3, 3, 2, 3, 2]),
        (350, 2, 0, [4, 4, 3, 4, 3]),
        (200, 2, 0, [2, 2, 2, 2, 2]),
        (0, 2, 0, [0, 0, 0, 0, 0]),
        (-250, 2, 0, [-3, -2, -3, -2, -2]),
        (-249, 2, 0, [-2, -2, -3, -2, -2]),
        (-251, 2, 0, [-3, -3, -3, -2, -2]),
        (-350, 2, 0, [-4, -4, -4, -3, -3]),
        (-200, 2, 0, [-2, -2, -2, -2, -2]),
        (25, 2, 1, [3, 2, 2, 3, 2]),
        (35, 2, 1, [4, 4, 3, 4, 3]),
        (-25, 2, 1, [-3, -2, -3, -2, -2]),
        (-35, 2, 1, [-4, -4, -4, -3, -3]),
        (500, 3, 0, [1, 0, 0, 1, 0]),
        (1500, 3, 0, [2, 2, 1, 2, 1]),
        (-500, 3, 0, [-1, 0, -1, 0, 0]),
        (-1500, 3, 0, [-2, -2, -2, -1, -1]),
    ];
    for (value, from, to, expected) in downscale_cases {
        for (rounding, want) in ALL_ROUNDINGS.into_iter().zip(expected) {
            assert_eq!(
                round_scaled(value, from, to, rounding),
                Ok(want),
                "value={value} scale {from}->{to} rounding={rounding:?}"
            );
        }
    }

    // i64 extremes: |quotient| is at most |i64::MIN| / 10 for factor >= 10, so the
    // `res -= 1` floor adjustment (lib.rs:476) cannot overflow; i64::MIN % 100 = -8.
    assert_eq!(
        round_scaled(i64::MAX, 2, 0, Rounding::HalfUp),
        Ok(92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MAX, 2, 0, Rounding::HalfEven),
        Ok(92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MAX, 2, 0, Rounding::Floor),
        Ok(92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MAX, 2, 0, Rounding::Ceil),
        Ok(92_233_720_368_547_759)
    );
    assert_eq!(
        round_scaled(i64::MAX, 2, 0, Rounding::Truncate),
        Ok(92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MIN, 2, 0, Rounding::HalfUp),
        Ok(-92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MIN, 2, 0, Rounding::HalfEven),
        Ok(-92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MIN, 2, 0, Rounding::Floor),
        Ok(-92_233_720_368_547_759)
    );
    assert_eq!(
        round_scaled(i64::MIN, 2, 0, Rounding::Ceil),
        Ok(-92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MIN, 2, 0, Rounding::Truncate),
        Ok(-92_233_720_368_547_758)
    );
    assert_eq!(
        round_scaled(i64::MIN, 1, 0, Rounding::Floor),
        Ok(-922_337_203_685_477_581)
    );
    assert_eq!(
        round_scaled(i64::MIN, 1, 0, Rounding::HalfUp),
        Ok(-922_337_203_685_477_581)
    );
    assert_eq!(
        round_scaled(i64::MIN, 1, 0, Rounding::Ceil),
        Ok(-922_337_203_685_477_580)
    );
    assert_eq!(
        round_scaled(i64::MIN, 18, 17, Rounding::Floor),
        Ok(-922_337_203_685_477_581)
    );
    assert_eq!(
        round_scaled(i64::MIN, 18, 0, Rounding::Floor),
        Ok(-10)
    );
    assert_eq!(round_scaled(i64::MIN, 18, 0, Rounding::Ceil), Ok(-9));
    assert_eq!(
        round_scaled(i64::MIN, 18, 0, Rounding::HalfUp),
        Ok(-9)
    );
    assert_eq!(round_scaled(i64::MAX, 18, 0, Rounding::Ceil), Ok(10));
    assert_eq!(
        round_scaled(i64::MAX, 18, 0, Rounding::HalfEven),
        Ok(9)
    );

    // Scale guard precedes identity and clamps/reports the larger scale (lib.rs:453-454).
    assert_eq!(
        round_scaled(1, 19, 2, Rounding::HalfUp),
        Err(CoreTypeError::InvalidScale(19))
    );
    assert_eq!(
        round_scaled(1, 2, 19, Rounding::HalfUp),
        Err(CoreTypeError::InvalidScale(19))
    );
    assert_eq!(
        round_scaled(1, 19, 19, Rounding::HalfUp),
        Err(CoreTypeError::InvalidScale(19))
    );
    assert_eq!(
        round_scaled(1, 20, 19, Rounding::Truncate),
        Err(CoreTypeError::InvalidScale(20))
    );
    assert_eq!(
        round_scaled(1, 255, 0, Rounding::Floor),
        Err(CoreTypeError::InvalidScale(255))
    );
    assert_eq!(
        round_scaled(1, 0, 255, Rounding::HalfEven),
        Err(CoreTypeError::InvalidScale(255))
    );
    assert_eq!(
        round_scaled(i64::MIN, 18, 19, Rounding::Ceil),
        Err(CoreTypeError::InvalidScale(19))
    );

    for rounding in ALL_ROUNDINGS {
        assert_eq!(round_scaled(i64::MIN, 7, 7, rounding), Ok(i64::MIN));
        assert_eq!(round_scaled(i64::MAX, 18, 18, rounding), Ok(i64::MAX));
        assert_eq!(round_scaled(0, 0, 0, rounding), Ok(0));
        // Upscaling is exact and ignores the rounding mode (lib.rs:494-497).
        assert_eq!(round_scaled(12, 0, 2, rounding), Ok(1200));
        assert_eq!(round_scaled(-7, 1, 3, rounding), Ok(-700));
        assert_eq!(round_scaled(0, 0, 18, rounding), Ok(0));
        assert_eq!(
            round_scaled(i64::MAX, 0, 1, rounding),
            Err(CoreTypeError::Overflow)
        );
        assert_eq!(
            round_scaled(i64::MIN, 0, 1, rounding),
            Err(CoreTypeError::Overflow)
        );
    }

    // Upscale overflow boundary uses checked_mul inside i64.
    assert_eq!(
        round_scaled(9, 0, 18, Rounding::HalfUp),
        Ok(9_000_000_000_000_000_000)
    );
    assert_eq!(
        round_scaled(-9, 0, 18, Rounding::Floor),
        Ok(-9_000_000_000_000_000_000)
    );
    assert_eq!(
        round_scaled(10, 0, 18, Rounding::Truncate),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        round_scaled(-10, 0, 18, Rounding::Ceil),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        round_scaled(922_337_203_685_477_580, 0, 1, Rounding::HalfUp),
        Ok(9_223_372_036_854_775_800)
    );
    assert_eq!(
        round_scaled(922_337_203_685_477_581, 0, 1, Rounding::HalfUp),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        round_scaled(-922_337_203_685_477_580, 0, 1, Rounding::Floor),
        Ok(-9_223_372_036_854_775_800)
    );
    assert_eq!(
        round_scaled(-922_337_203_685_477_581, 0, 1, Rounding::Floor),
        Err(CoreTypeError::Overflow)
    );

    // convert_scale must delegate identically, including error paths.
    let delegation_cases: [(i64, u8, u8); 12] = [
        (250, 2, 0),
        (i64::MAX, 2, 0),
        (i64::MIN, 2, 0),
        (250, 2, 4),
        (i64::MAX, 2, 4),
        (i64::MIN, 0, 1),
        (9, 0, 18),
        (10, 0, 18),
        (1, 19, 2),
        (1, 2, 19),
        (i64::MIN, 5, 5),
        (i64::MAX, 18, 0),
    ];
    for (value, from, to) in delegation_cases {
        for rounding in ALL_ROUNDINGS {
            assert_eq!(
                convert_scale(value, from, to, rounding),
                round_scaled(value, from, to, rounding),
                "value={value} scale {from}->{to} rounding={rounding:?}"
            );
        }
    }
    assert_eq!(convert_scale(12_345, 2, 4, Rounding::HalfUp), Ok(1_234_500));
    assert_eq!(convert_scale(1_234_500, 4, 2, Rounding::Truncate), Ok(12_345));
    assert_eq!(convert_scale(-25, 1, 0, Rounding::HalfUp), Ok(-3));
    assert_eq!(convert_scale(-25, 1, 0, Rounding::HalfEven), Ok(-2));
    assert_eq!(convert_scale(-29, 1, 0, Rounding::Floor), Ok(-3));
    assert_eq!(convert_scale(-21, 1, 0, Rounding::Ceil), Ok(-2));
    assert_eq!(
        convert_scale(i64::MAX, 2, 4, Rounding::HalfUp),
        Err(CoreTypeError::Overflow)
    );
    assert_eq!(
        convert_scale(1, 19, 19, Rounding::HalfUp),
        Err(CoreTypeError::InvalidScale(19))
    );
}
