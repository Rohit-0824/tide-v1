//! Date-versioned NSE Capital Market (equity cash) tick-size rules.
//!
//! Primary official sources verified 2026-12-22:
//! - `NSE/CMTR/62174` (dated 2024-05-24): initial price-linked tick-size framework.
//! - `NSE/CMTR/66133` / Circular Ref. No. `33/2025` (dated 2025-03-13): revised
//!   six-tier equity cash tick-size schedule effective **2025-04-15**.
//!
//! Monthly review rule: exchange reviews the closing price on the last trading
//! day of the previous month to determine the active tick slab. This module
//! exposes pure, deterministic helpers; it performs no I/O or wall-clock reads.

use crate::Price;
use serde::{Deserialize, Serialize};

/// Calendar date (Gregorian) for effective-date rule selection.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EffectiveDate {
    pub year: u16,
    pub month: u8,
    pub day: u8,
}

impl EffectiveDate {
    pub const fn new(year: u16, month: u8, day: u8) -> Option<Self> {
        if year < 1900 || month < 1 || month > 12 || day < 1 {
            return None;
        }
        let max_day = days_in_month(year, month);
        if day > max_day {
            None
        } else {
            Some(Self { year, month, day })
        }
    }
}

const fn is_leap_year(year: u16) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

const fn days_in_month(year: u16, month: u8) -> u8 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// First trading date of NSE Circular Ref. No. `33/2025` (`NSE/CMTR/66133`).
pub const NSE_SIX_TIER_EFFECTIVE_DATE: EffectiveDate = EffectiveDate {
    year: 2025,
    month: 4,
    day: 15,
};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NseCashTickRuleVersion {
    /// Pre-2025-04-15 baseline (`NSE/CMTR/62174`, May 24, 2024): ₹0.01 below ₹250, ₹0.05 at/above ₹250.
    Pre2025April15V1,
    /// Revised six-tier schedule (`NSE/CMTR/66133` / Ref `33/2025`, effective 2025-04-15).
    SixTier2025April15V1,
}

pub fn nse_cash_tick_rule_for_date(date: EffectiveDate) -> NseCashTickRuleVersion {
    if date >= NSE_SIX_TIER_EFFECTIVE_DATE {
        NseCashTickRuleVersion::SixTier2025April15V1
    } else {
        NseCashTickRuleVersion::Pre2025April15V1
    }
}

/// Return the NSE equity cash tick size in paise for a positive reference price
/// on the given effective date. Returns `None` for non-positive prices.
pub fn tick_size_for_reference_price(date: EffectiveDate, reference_price: Price) -> Option<Price> {
    if reference_price.0 <= 0 {
        return None;
    }
    let p = reference_price.0;
    let tick_paise = match nse_cash_tick_rule_for_date(date) {
        NseCashTickRuleVersion::Pre2025April15V1 => {
            if p < 25_000 {
                1
            } else {
                5
            }
        }
        NseCashTickRuleVersion::SixTier2025April15V1 => {
            if p < 25_000 {
                1 // < ₹250.00 -> ₹0.01
            } else if p <= 100_000 {
                5 // ₹250.00 ..= ₹1,000.00 -> ₹0.05
            } else if p <= 500_000 {
                10 // > ₹1,000.00 ..= ₹5,000.00 -> ₹0.10
            } else if p <= 1_000_000 {
                50 // > ₹5,000.00 ..= ₹10,000.00 -> ₹0.50
            } else if p <= 2_000_000 {
                100 // > ₹10,000.00 ..= ₹20,000.00 -> ₹1.00
            } else {
                500 // > ₹20,000.00 -> ₹5.00
            }
        }
    };
    Some(Price(tick_paise))
}

/// Check whether `order_price` is strictly positive and aligned to the
/// applicable NSE equity cash tick size for `(date, reference_price)`.
pub fn is_valid_order_price(date: EffectiveDate, reference_price: Price, order_price: Price) -> bool {
    match tick_size_for_reference_price(date, reference_price) {
        Some(tick) => order_price.is_multiple_of_tick(tick),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effective_date_validates_calendar_and_leap_years() {
        assert!(EffectiveDate::new(2024, 2, 29).is_some());
        assert!(EffectiveDate::new(2025, 2, 29).is_none());
        assert!(EffectiveDate::new(2000, 2, 29).is_some());
        assert!(EffectiveDate::new(1900, 2, 29).is_none());
        assert!(EffectiveDate::new(2025, 13, 1).is_none());
        assert!(EffectiveDate::new(2025, 4, 31).is_none());
        assert!(EffectiveDate::new(2025, 4, 30).is_some());
    }

    #[test]
    fn effective_date_switches_on_2025_04_15() {
        let day_before = EffectiveDate::new(2025, 4, 14).unwrap();
        let on_date = EffectiveDate::new(2025, 4, 15).unwrap();
        assert_eq!(
            nse_cash_tick_rule_for_date(day_before),
            NseCashTickRuleVersion::Pre2025April15V1
        );
        assert_eq!(
            nse_cash_tick_rule_for_date(on_date),
            NseCashTickRuleVersion::SixTier2025April15V1
        );
        assert_eq!(tick_size_for_reference_price(day_before, Price(250_000)), Some(Price(5)));
        assert_eq!(tick_size_for_reference_price(on_date, Price(250_000)), Some(Price(10)));
    }

    #[test]
    fn six_tier_boundaries_match_nse_cmtr_66133() {
        let d = EffectiveDate::new(2026, 12, 22).unwrap();
        let cases = [
            (24_999, 1),    // ₹249.99 -> ₹0.01
            (25_000, 5),    // ₹250.00 -> ₹0.05
            (100_000, 5),   // ₹1,000.00 -> ₹0.05
            (100_001, 10),  // ₹1,000.01 -> ₹0.10
            (500_000, 10),  // ₹5,000.00 -> ₹0.10
            (500_001, 50),  // ₹5,000.01 -> ₹0.50
            (1_000_000, 50),  // ₹10,000.00 -> ₹0.50
            (1_000_001, 100), // ₹10,000.01 -> ₹1.00
            (2_000_000, 100), // ₹20,000.00 -> ₹1.00
            (2_000_001, 500), // ₹20,000.01 -> ₹5.00
        ];
        for (ref_paise, expected_tick) in cases {
            assert_eq!(
                tick_size_for_reference_price(d, Price(ref_paise)),
                Some(Price(expected_tick)),
                "ref_paise={ref_paise}"
            );
        }
        assert_eq!(tick_size_for_reference_price(d, Price(0)), None);
        assert_eq!(tick_size_for_reference_price(d, Price(-100)), None);
    }

    #[test]
    fn order_price_tick_alignment_checked() {
        let d = EffectiveDate::new(2026, 12, 22).unwrap();
        assert!(is_valid_order_price(d, Price(150_000), Price(150_010)));
        assert!(!is_valid_order_price(d, Price(150_000), Price(150_005)));
        assert!(is_valid_order_price(d, Price(2_500_000), Price(2_500_500)));
        assert!(!is_valid_order_price(d, Price(2_500_000), Price(2_500_100)));
        assert!(!is_valid_order_price(d, Price(0), Price(100)));
    }
}
