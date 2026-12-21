#![forbid(unsafe_code)]

pub mod fees;

use thiserror::Error;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreTypeError {
    #[error("negative quantity not allowed")]
    NegativeQuantity,
    #[error("non-positive price not allowed")]
    NonPositivePrice,
    #[error("arithmetic overflow")]
    Overflow,
    #[error("invalid scale: {0}")]
    InvalidScale(u8),
    #[error("division by zero")]
    DivisionByZero,
    #[error("invalid decimal text")]
    InvalidDecimal,
}

pub type CoreTypeResult<T> = Result<T, CoreTypeError>;

pub const CURRENCY_INR: &str = "INR";
pub const MONEY_SCALE: u32 = 2;
pub const PRICE_SCALE: u32 = 2;
pub const FINANCIAL_SCHEMA: &str = "vajra-financial/1";

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FinancialScaleMetadata {
    pub currency: &'static str,
    pub money_scale: u32,
    pub price_scale: u32,
    pub schema: &'static str,
}

pub const FINANCIAL_METADATA: FinancialScaleMetadata = FinancialScaleMetadata {
    currency: CURRENCY_INR,
    money_scale: MONEY_SCALE,
    price_scale: PRICE_SCALE,
    schema: FINANCIAL_SCHEMA,
};

pub fn parse_scaled_decimal(text: &str, scale: u32) -> CoreTypeResult<i64> {
    if scale > 18 {
        return Err(CoreTypeError::InvalidScale(scale.min(255) as u8));
    }
    if text.is_empty() {
        return Err(CoreTypeError::InvalidDecimal);
    }
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    if digits.is_empty() {
        return Err(CoreTypeError::InvalidDecimal);
    }
    let (int_part, frac_part) = match digits.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (digits, None),
    };
    if int_part.is_empty() || !int_part.bytes().all(|b| b.is_ascii_digit()) {
        return Err(CoreTypeError::InvalidDecimal);
    }
    let frac = frac_part.unwrap_or("");
    if frac_part.is_some() && (frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit())) {
        return Err(CoreTypeError::InvalidDecimal);
    }
    if (frac.len() as u32) > scale {
        return Err(CoreTypeError::InvalidDecimal);
    }
    let mut value: i128 = 0;
    for b in int_part.bytes() {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add((b - b'0') as i128))
            .ok_or(CoreTypeError::Overflow)?;
    }
    for _ in 0..scale {
        value = value.checked_mul(10).ok_or(CoreTypeError::Overflow)?;
    }
    let mut frac_value: i128 = 0;
    for b in frac.bytes() {
        frac_value = frac_value * 10 + (b - b'0') as i128;
    }
    for _ in frac.len() as u32..scale {
        frac_value *= 10;
    }
    value = value.checked_add(frac_value).ok_or(CoreTypeError::Overflow)?;
    if negative {
        value = -value;
    }
    if value > i64::MAX as i128 || value < i64::MIN as i128 {
        return Err(CoreTypeError::Overflow);
    }
    Ok(value as i64)
}

pub fn format_scaled_decimal(value: i64, scale: u32) -> String {
    let scale = scale.min(18);
    if scale == 0 {
        return value.to_string();
    }
    let divisor = 10u64.pow(scale);
    let magnitude = value.unsigned_abs();
    let int_part = magnitude / divisor;
    let frac_part = magnitude % divisor;
    let sign = if value < 0 { "-" } else { "" };
    format!("{}{}.{:0width$}", sign, int_part, frac_part, width = scale as usize)
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct Money(pub i64);

impl Money {
    pub const ZERO: Self = Self(0);
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }
    pub fn checked_mul_i64(self, rhs: i64) -> Option<Self> {
        self.0.checked_mul(rhs).map(Self)
    }
    pub fn checked_div(self, rhs: Self) -> Option<Self> {
        if rhs.0 == 0 { None } else { self.0.checked_div(rhs.0).map(Self) }
    }
    pub fn from_inr_decimal_str(text: &str) -> CoreTypeResult<Self> {
        parse_scaled_decimal(text, MONEY_SCALE).map(Self)
    }
    pub fn to_inr_decimal_string(&self) -> String {
        format_scaled_decimal(self.0, MONEY_SCALE)
    }
    pub fn to_scaled(&self, scale: u8, rounding: Rounding) -> CoreTypeResult<i64> {
        convert_scale(self.0, MONEY_SCALE as u8, scale, rounding)
    }
}

impl fmt::Display for Money {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[repr(transparent)]
pub struct Price(pub i64);

impl Price {
    pub const ZERO: Self = Self(0);
    pub fn new(v: i64) -> CoreTypeResult<Self> {
        if v <= 0 { Err(CoreTypeError::NonPositivePrice) } else { Ok(Self(v)) }
    }
    pub fn validate(self) -> CoreTypeResult<Self> {
        if self.0 <= 0 { Err(CoreTypeError::NonPositivePrice) } else { Ok(self) }
    }
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }
    pub fn checked_mul_qty(self, qty: Qty) -> Option<i128> {
        (self.0 as i128).checked_mul(qty.0 as i128)
    }
    pub fn from_inr_decimal_str(text: &str) -> CoreTypeResult<Self> {
        Self::new(parse_scaled_decimal(text, PRICE_SCALE)?)
    }
    pub fn to_inr_decimal_string(&self) -> String {
        format_scaled_decimal(self.0, PRICE_SCALE)
    }
    pub fn checked_mul_qty_money(self, qty: Qty) -> Option<Money> {
        let value = self.checked_mul_qty(qty)?;
        if value > i64::MAX as i128 || value < i64::MIN as i128 {
            None
        } else {
            Some(Money(value as i64))
        }
    }
    pub fn to_scaled(&self, scale: u8, rounding: Rounding) -> CoreTypeResult<i64> {
        convert_scale(self.0, PRICE_SCALE as u8, scale, rounding)
    }
}

impl fmt::Display for Price {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl<'de> serde::Deserialize<'de> for Price {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = i64::deserialize(deserializer)?;
        if value <= 0 {
            return Err(serde::de::Error::custom("price must be positive"));
        }
        Ok(Price(value))
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[repr(transparent)]
pub struct Qty(pub i64);

impl Qty {
    pub const ZERO: Self = Self(0);
    pub fn new(v: i64) -> CoreTypeResult<Self> {
        if v < 0 { Err(CoreTypeError::NegativeQuantity) } else { Ok(Self(v)) }
    }
    pub fn validate(self) -> CoreTypeResult<Self> {
        if self.0 < 0 { Err(CoreTypeError::NegativeQuantity) } else { Ok(self) }
    }
    pub fn checked_add(self, rhs: Self) -> Option<Self> {
        self.0.checked_add(rhs.0).map(Self)
    }
    pub fn checked_sub(self, rhs: Self) -> Option<Self> {
        self.0.checked_sub(rhs.0).map(Self)
    }
    pub fn checked_mul(self, rhs: i64) -> Option<Self> {
        self.0.checked_mul(rhs).map(Self)
    }
    pub fn from_units_str(text: &str) -> CoreTypeResult<Self> {
        if text.is_empty() {
            return Err(CoreTypeError::InvalidDecimal);
        }
        let digits = text.strip_prefix('-').unwrap_or(text);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(CoreTypeError::InvalidDecimal);
        }
        let value: i64 = text.parse().map_err(|_| CoreTypeError::Overflow)?;
        Self::new(value)
    }
    pub fn to_units_string(&self) -> String {
        self.0.to_string()
    }
}

impl fmt::Display for Qty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl<'de> serde::Deserialize<'de> for Qty {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = i64::deserialize(deserializer)?;
        if value < 0 {
            return Err(serde::de::Error::custom("quantity must be non-negative"));
        }
        Ok(Qty(value))
    }
}

pub const SIMULATED_FEE_PER_SHARE_PAISE: i64 = 20;
pub const SIMULATED_FEE_PER_SHARE: Money = Money(SIMULATED_FEE_PER_SHARE_PAISE);

pub fn simulated_fee_for_qty(qty: Qty) -> Option<Money> {
    SIMULATED_FEE_PER_SHARE.checked_mul_i64(qty.0)
}

pub fn average_price(cost_basis: Money, qty: Qty) -> Option<Price> {
    if qty.0 <= 0 {
        return Some(Price::ZERO);
    }
    let numerator = cost_basis.0 as i128;
    let denominator = qty.0 as i128;
    let quotient = numerator / denominator;
    let remainder = numerator % denominator;
    let double_remainder = remainder.unsigned_abs() * 2;
    let mut rounded = quotient;
    if double_remainder > denominator as u128 || (double_remainder == denominator as u128 && quotient.unsigned_abs() % 2 == 1) {
        if numerator < 0 { rounded -= 1; } else { rounded += 1; }
    }
    if rounded > i64::MAX as i128 || rounded < i64::MIN as i128 {
        None
    } else {
        Some(Price(rounded as i64))
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rounding {
    HalfUp,
    HalfEven,
    Floor,
    Ceil,
    Truncate,
}

pub fn round_scaled(value: i64, from_scale: u8, to_scale: u8, rounding: Rounding) -> CoreTypeResult<i64> {
    if from_scale > 18 || to_scale > 18 { return Err(CoreTypeError::InvalidScale(from_scale.max(to_scale))); }
    if from_scale == to_scale { return Ok(value); }
    if from_scale > to_scale {
        let factor = 10i64.pow((from_scale - to_scale) as u32);
        let q = value / factor;
        let r = value % factor;
        let abs_r = r.unsigned_abs();
        let half = factor / 2;
        let round_up = match rounding {
            Rounding::Floor => false,
            Rounding::Ceil => value > 0 && r != 0,
            Rounding::Truncate => false,
            Rounding::HalfUp => abs_r * 2 >= factor as u64,
            Rounding::HalfEven => {
                if abs_r * 2 > factor as u64 { true }
                else if abs_r * 2 == factor as u64 { q.unsigned_abs() % 2 == 1 }
                else { false }
            }
        };
        // sign handling for floor/ceil
        let mut res = q;
        if value < 0 {
            match rounding {
                Rounding::Floor => { if r != 0 { res -= 1; } }
                Rounding::Ceil => {}
                Rounding::Truncate => {}
                Rounding::HalfUp => { if round_up { res -= 1; } }
                Rounding::HalfEven => { if round_up { res -= 1; } }
            }
        } else {
            match rounding {
                Rounding::Floor => {}
                Rounding::Ceil => { if r != 0 { res += 1; } }
                Rounding::Truncate => {}
                Rounding::HalfUp => { if round_up { res += 1; } }
                Rounding::HalfEven => { if round_up { res += 1; } }
            }
        }
        // adjust for round_up computed for positive half
        let _ = half;
        Ok(res)
    } else {
        let factor = 10i64.pow((to_scale - from_scale) as u32);
        value.checked_mul(factor).ok_or(CoreTypeError::Overflow)
    }
}

pub fn convert_scale(value: i64, from: u8, to: u8, rounding: Rounding) -> CoreTypeResult<i64> {
    round_scaled(value, from, to, rounding)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_arithmetic() {
        let a = Money(100); let b = Money(50);
        assert_eq!(a.checked_add(b), Some(Money(150)));
        assert_eq!(a.checked_sub(b), Some(Money(50)));
        let p = Price::new(1000).unwrap();
        let q = Qty::new(3).unwrap();
        assert_eq!(p.checked_mul_qty(q), Some(3000));
    }

    #[test]
    fn invalid_negative_qty() {
        assert_eq!(Qty::new(-1), Err(CoreTypeError::NegativeQuantity));
    }

    #[test]
    fn overflow_rejection() {
        let m = Money(i64::MAX);
        assert_eq!(m.checked_add(Money(1)), None);
        assert_eq!(round_scaled(i64::MAX, 2, 4, Rounding::HalfUp), Err(CoreTypeError::Overflow));
    }

    #[test]
    fn scale_conversion() {
        // 12345 at scale 2 -> scale 4 = 1234500
        assert_eq!(convert_scale(12345, 2, 4, Rounding::HalfUp), Ok(1_234_500));
        // downscale 123456 at scale 4 -> scale 2 = 1235 (half up? 1234.56 -> 1234? let's check)
        assert_eq!(convert_scale(123456, 4, 2, Rounding::Truncate), Ok(1234));
    }

    #[test]
    fn financial_rounding_boundary() {
        // 2.5 -> 2 (half even) at scale0? value 25 scale1 -> scale0
        assert_eq!(convert_scale(25, 1, 0, Rounding::HalfEven), Ok(2));
        assert_eq!(convert_scale(35, 1, 0, Rounding::HalfEven), Ok(4));
        assert_eq!(convert_scale(25, 1, 0, Rounding::HalfUp), Ok(3));
    }

    #[test]
    fn inr_formatting_exact_no_float() {
        assert_eq!(Money(250000).to_inr_decimal_string(), "2500.00");
        assert_eq!(Money(0).to_inr_decimal_string(), "0.00");
        assert_eq!(Money(5).to_inr_decimal_string(), "0.05");
        assert_eq!(Money(-5).to_inr_decimal_string(), "-0.05");
        assert_eq!(Money(-123456).to_inr_decimal_string(), "-1234.56");
        assert_eq!(Money(i64::MIN).to_inr_decimal_string(), "-92233720368547758.08");
        assert_eq!(Money(i64::MAX).to_inr_decimal_string(), "92233720368547758.07");
        assert_eq!(Price(250000).to_inr_decimal_string(), "2500.00");
        assert_eq!(format_scaled_decimal(250000, 4), "25.0000");
        assert_eq!(format_scaled_decimal(250000, 2), "2500.00");
        assert_eq!(format_scaled_decimal(-250000, 0), "-250000");
    }

    #[test]
    fn exact_decimal_parsing() {
        assert_eq!(Money::from_inr_decimal_str("2500.00"), Ok(Money(250000)));
        assert_eq!(Money::from_inr_decimal_str("2500"), Ok(Money(250000)));
        assert_eq!(Money::from_inr_decimal_str("2500.5"), Ok(Money(250050)));
        assert_eq!(Money::from_inr_decimal_str("-0.05"), Ok(Money(-5)));
        assert_eq!(Money::from_inr_decimal_str("0"), Ok(Money(0)));
        assert_eq!(Money::from_inr_decimal_str("92233720368547758.07"), Ok(Money(i64::MAX)));
        assert_eq!(Price::from_inr_decimal_str("2500.00"), Ok(Price(250000)));
        for raw in [0i64, 5, -5, 250000, -123456, i64::MAX, i64::MIN] {
            let m = Money(raw);
            assert_eq!(Money::from_inr_decimal_str(&m.to_inr_decimal_string()), Ok(m));
        }
    }

    #[test]
    fn rejection_of_invalid_input() {
        for bad in ["", "abc", "1.234", "1,000.00", "1e3", "--1", "1..0", ".5", "5.", "-", "+", " 1.00", "1.00 "] {
            assert_eq!(Money::from_inr_decimal_str(bad), Err(CoreTypeError::InvalidDecimal), "input {bad:?}");
        }
        assert_eq!(Money::from_inr_decimal_str("99999999999999999999.99"), Err(CoreTypeError::Overflow));
        assert_eq!(Money::from_inr_decimal_str("92233720368547758.08"), Err(CoreTypeError::Overflow));
        assert_eq!(Price::from_inr_decimal_str("0.00"), Err(CoreTypeError::NonPositivePrice));
        assert_eq!(Price::from_inr_decimal_str("-1.00"), Err(CoreTypeError::NonPositivePrice));
        assert_eq!(Qty::from_units_str("1.5"), Err(CoreTypeError::InvalidDecimal));
        assert_eq!(Qty::from_units_str("-1"), Err(CoreTypeError::NegativeQuantity));
        assert_eq!(Qty::from_units_str("100"), Ok(Qty(100)));
        assert_eq!(Qty::from_units_str("99999999999999999999"), Err(CoreTypeError::Overflow));
    }

    #[test]
    fn scale_100x_discrepancy_price_250000() {
        assert_eq!(format_scaled_decimal(250000, 4), "25.0000");
        assert_eq!(format_scaled_decimal(250000, 2), "2500.00");
        assert_eq!(Price(250000).to_inr_decimal_string(), "2500.00");
        assert_eq!(convert_scale(250000, 2, 4, Rounding::Truncate), Ok(25_000_000));
        assert_eq!(convert_scale(25_000_000, 4, 2, Rounding::Truncate), Ok(250000));
        assert_eq!(convert_scale(250000, 4, 2, Rounding::Truncate), Ok(2500));
        assert_eq!(Money(250000).to_scaled(4, Rounding::Truncate), Ok(25_000_000));
        assert_eq!(FINANCIAL_METADATA.money_scale, 2);
        assert_eq!(FINANCIAL_METADATA.price_scale, 2);
        assert_eq!(FINANCIAL_METADATA.currency, "INR");
    }

    #[test]
    fn overflow_boundaries() {
        assert_eq!(Money(i64::MAX).checked_add(Money(1)), None);
        assert_eq!(Money(i64::MIN).checked_sub(Money(1)), None);
        assert_eq!(Money(i64::MAX).checked_mul_i64(2), None);
        assert_eq!(Price(i64::MAX).checked_mul_qty_money(Qty(2)), None);
        assert_eq!(Price(i64::MAX).checked_mul_qty(Qty(2)), Some(i64::MAX as i128 * 2));
        assert_eq!(convert_scale(i64::MAX, 2, 4, Rounding::HalfUp), Err(CoreTypeError::Overflow));
        assert_eq!(parse_scaled_decimal("1", 19), Err(CoreTypeError::InvalidScale(19)));
    }

    #[test]
    fn price_times_quantity_and_checked_money() {
        let p = Price(250000);
        assert_eq!(p.checked_mul_qty_money(Qty(100)), Some(Money(25_000_000)));
        assert_eq!(p.checked_mul_qty_money(Qty(100)).map(|m| m.to_inr_decimal_string()), Some("250000.00".to_string()));
        assert_eq!(Money(100).checked_add(Money(50)), Some(Money(150)));
        assert_eq!(Money(100).checked_sub(Money(150)), Some(Money(-50)));
    }

    #[test]
    fn explicit_rounding_rules() {
        assert_eq!(convert_scale(25, 1, 0, Rounding::HalfEven), Ok(2));
        assert_eq!(convert_scale(35, 1, 0, Rounding::HalfEven), Ok(4));
        assert_eq!(convert_scale(-25, 1, 0, Rounding::HalfEven), Ok(-2));
        assert_eq!(convert_scale(25, 1, 0, Rounding::HalfUp), Ok(3));
        assert_eq!(convert_scale(-25, 1, 0, Rounding::HalfUp), Ok(-3));
        assert_eq!(convert_scale(29, 1, 0, Rounding::Truncate), Ok(2));
        assert_eq!(convert_scale(-29, 1, 0, Rounding::Truncate), Ok(-2));
        assert_eq!(convert_scale(29, 1, 0, Rounding::Floor), Ok(2));
        assert_eq!(convert_scale(-29, 1, 0, Rounding::Floor), Ok(-3));
        assert_eq!(convert_scale(21, 1, 0, Rounding::Ceil), Ok(3));
        assert_eq!(convert_scale(-21, 1, 0, Rounding::Ceil), Ok(-2));
        assert_eq!(convert_scale(12345, 2, 4, Rounding::HalfEven), Ok(1_234_500));
    }

    #[test]
    fn deserialize_price_rejects_non_positive() {
        let invalid = ["0", "-1", "-100"];
        for v in invalid {
            let err = serde_json::from_str::<Price>(v).unwrap_err();
            assert!(err.to_string().contains("price must be positive"), "value {v}: {err}");
        }
        assert_eq!(serde_json::from_str::<Price>("1").unwrap(), Price(1));
        assert_eq!(serde_json::from_str::<Price>("250000").unwrap(), Price(250000));
    }

    #[test]
    fn deserialize_qty_rejects_negative() {
        let invalid = ["-1", "-100"];
        for v in invalid {
            let err = serde_json::from_str::<Qty>(v).unwrap_err();
            assert!(err.to_string().contains("quantity must be non-negative"), "value {v}: {err}");
        }
        assert_eq!(serde_json::from_str::<Qty>("0").unwrap(), Qty(0));
        assert_eq!(serde_json::from_str::<Qty>("100").unwrap(), Qty(100));
    }

    #[test]
    fn price_qty_validate_method() {
        assert!(Price(100).validate().is_ok());
        assert!(Price(0).validate().is_err());
        assert!(Price(-1).validate().is_err());
        assert!(Qty(100).validate().is_ok());
        assert!(Qty(0).validate().is_ok());
        assert!(Qty(-1).validate().is_err());
    }

    // M04A: average_price is public financial math consumed by risk-engine, oms and the
    // ledger, but had no coverage. Exact division and banker's rounding at the ties.
    #[test]
    fn average_price_exact_and_half_even() {
        assert_eq!(average_price(Money(1000), Qty(4)), Some(Price(250)));
        assert_eq!(average_price(Money(5), Qty(2)), Some(Price(2)));   // 2.5 -> 2 (even)
        assert_eq!(average_price(Money(7), Qty(2)), Some(Price(4)));   // 3.5 -> 4 (even)
        assert_eq!(average_price(Money(-5), Qty(2)), Some(Price(-2))); // -2.5 -> -2 (even)
        assert_eq!(average_price(Money(-7), Qty(2)), Some(Price(-4))); // -3.5 -> -4 (even)
        // Documented current convention (not a validated price): zero qty yields Price::ZERO.
        assert_eq!(average_price(Money(100), Qty(0)), Some(Price::ZERO));
    }
}
