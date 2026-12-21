use core_types::{Money, Price, Qty};

fn group_indian(int_part: &str) -> String {
    let digits = int_part.trim_start_matches('-');
    if digits.len() <= 3 {
        return digits.to_string();
    }
    let (head, tail3) = digits.split_at(digits.len() - 3);
    let mut groups: Vec<&str> = Vec::new();
    let mut rest = head;
    while rest.len() > 2 {
        let (h, t) = rest.split_at(rest.len() - 2);
        groups.push(t);
        rest = h;
    }
    groups.push(rest);
    groups.reverse();
    let mut out = groups.join(",");
    out.push(',');
    out.push_str(tail3);
    out
}

fn split_decimal(s: String) -> (bool, String, String) {
    let negative = s.starts_with('-');
    let body = s.trim_start_matches('-');
    match body.split_once('.') {
        Some((int_part, frac_part)) => (negative, int_part.to_string(), frac_part.to_string()),
        None => (negative, body.to_string(), "00".to_string()),
    }
}

pub fn format_money_inr(value: Money) -> String {
    let (negative, int_part, frac_part) = split_decimal(value.to_inr_decimal_string());
    let sign = if negative { "-" } else { "" };
    format!("{}₹{}.{}", sign, group_indian(&int_part), frac_part)
}

pub fn format_money_ascii(value: Money) -> String {
    let (negative, int_part, frac_part) = split_decimal(value.to_inr_decimal_string());
    let sign = if negative { "-" } else { "" };
    format!("{}Rs. {}.{}", sign, group_indian(&int_part), frac_part)
}

pub fn format_pnl_inr(value: Money) -> String {
    if value.0 > 0 {
        format!("+{}", format_money_inr(value))
    } else {
        format_money_inr(value)
    }
}

pub fn format_price_inr(value: Price) -> String {
    format_money_inr(Money(value.0))
}

pub fn format_qty(value: Qty) -> String {
    let grouped = group_indian(&value.to_units_string());
    format!("{} shares", grouped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indian_grouping() {
        assert_eq!(format_money_inr(Money(0)), "₹0.00");
        assert_eq!(format_money_inr(Money(5)), "₹0.05");
        assert_eq!(format_money_inr(Money(100)), "₹1.00");
        assert_eq!(format_money_inr(Money(100_000)), "₹1,000.00");
        assert_eq!(format_money_inr(Money(125_000_000)), "₹12,50,000.00");
        assert_eq!(format_money_inr(Money(1_000_000_000)), "₹1,00,00,000.00");
        assert_eq!(format_money_inr(Money(-123_456)), "-₹1,234.56");
        assert_eq!(format_money_ascii(Money(125_000_000)), "Rs. 12,50,000.00");
        assert_eq!(
            format_money_inr(Money(i64::MAX)),
            "₹92,23,37,20,36,85,47,758.07"
        );
    }

    #[test]
    fn pnl_sign_is_text_not_colour_only() {
        assert!(format_pnl_inr(Money(100)).starts_with('+'));
        assert!(format_pnl_inr(Money(-100)).starts_with('-'));
        assert_eq!(format_pnl_inr(Money(0)), "₹0.00");
    }

    #[test]
    fn price_and_qty_formatting() {
        assert_eq!(format_price_inr(Price(250_000)), "₹2,500.00");
        assert_eq!(format_qty(Qty(100)), "100 shares");
        assert_eq!(format_qty(Qty(125_000)), "1,25,000 shares");
        assert_eq!(format_qty(Qty(0)), "0 shares");
    }
}
