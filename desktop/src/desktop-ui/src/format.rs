use core_types::{Money, Price, Qty};

fn unsigned_abs(v: i64) -> u64 {
    if v == i64::MIN {
        (i64::MAX as u64) + 1
    } else {
        v.unsigned_abs()
    }
}

fn group_indian(int_part: &str) -> ([u8; 64], usize) {
    let negative = int_part.starts_with('-');
    let digits = int_part.trim_start_matches('-');
    let mut buf = [0u8; 64];
    let mut len = 0usize;
    if digits.len() <= 3 {
        if negative { buf[len] = b'-'; len += 1; }
        buf[len..len + digits.len()].copy_from_slice(digits.as_bytes());
        len += digits.len();
    } else {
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
        if negative { buf[len] = b'-'; len += 1; }
        for (i, g) in groups.iter().enumerate() {
            if i > 0 { buf[len] = b','; len += 1; }
            buf[len..len + g.len()].copy_from_slice(g.as_bytes());
            len += g.len();
        }
        buf[len] = b',';
        len += 1;
        buf[len..len + tail3.len()].copy_from_slice(tail3.as_bytes());
        len += tail3.len();
    }
    (buf, len)
}

fn split_decimal(s: &str) -> (bool, &str, &str) {
    let negative = s.starts_with('-');
    let body = s.trim_start_matches('-');
    match body.split_once('.') {
        Some((int_part, frac_part)) => (negative, int_part, frac_part),
        None => (negative, body, "00"),
    }
}

pub fn write_money_inr(buf: &mut [u8; 64], value: Money) -> &str {
    let s = value.to_inr_decimal_string();
    let (negative, int_part, frac_part) = split_decimal(&s);
    let (gbuf, glen) = group_indian(int_part);
    let mut pos = 0usize;
    if negative { buf[pos] = b'-'; pos += 1; }
    let rupee = [0xE2u8, 0x82, 0xB9];
    buf[pos..pos + 3].copy_from_slice(&rupee);
    pos += 3;
    buf[pos..pos + glen].copy_from_slice(&gbuf[..glen]);
    pos += glen;
    buf[pos] = b'.';
    pos += 1;
    buf[pos..pos + frac_part.len()].copy_from_slice(frac_part.as_bytes());
    pos += frac_part.len();
    std::str::from_utf8(&buf[..pos]).unwrap_or("")
}

pub fn write_money_ascii(buf: &mut [u8; 64], value: Money) -> &str {
    let s = value.to_inr_decimal_string();
    let (negative, int_part, frac_part) = split_decimal(&s);
    let (gbuf, glen) = group_indian(int_part);
    let mut pos = 0usize;
    if negative { buf[pos] = b'-'; pos += 1; }
    let prefix = b"Rs. ";
    buf[pos..pos + prefix.len()].copy_from_slice(prefix);
    pos += prefix.len();
    buf[pos..pos + glen].copy_from_slice(&gbuf[..glen]);
    pos += glen;
    buf[pos] = b'.';
    pos += 1;
    buf[pos..pos + frac_part.len()].copy_from_slice(frac_part.as_bytes());
    pos += frac_part.len();
    std::str::from_utf8(&buf[..pos]).unwrap_or("")
}

pub fn write_pnl_inr(buf: &mut [u8; 64], value: Money) -> &str {
    if value.0 > 0 {
        let inner_len = write_money_inr(buf, value).len();
        for i in (0..inner_len).rev() {
            buf[i + 1] = buf[i];
        }
        buf[0] = b'+';
        std::str::from_utf8(&buf[..inner_len + 1]).unwrap_or("")
    } else {
        write_money_inr(buf, value)
    }
}

pub fn write_price_inr(buf: &mut [u8; 64], value: Price) -> &str {
    write_money_inr(buf, Money(value.0))
}

pub fn write_qty(buf: &mut [u8; 64], value: Qty) -> &str {
    let s = value.to_units_string();
    let (gbuf, glen) = group_indian(&s);
    buf[..glen].copy_from_slice(&gbuf[..glen]);
    let suffix = b" shares";
    buf[glen..glen + suffix.len()].copy_from_slice(suffix);
    std::str::from_utf8(&buf[..glen + suffix.len()]).unwrap_or("")
}

pub fn format_money_inr(value: Money) -> String {
    let mut buf = [0u8; 64];
    write_money_inr(&mut buf, value).to_string()
}

pub fn format_money_ascii(value: Money) -> String {
    let mut buf = [0u8; 64];
    write_money_ascii(&mut buf, value).to_string()
}

pub fn format_pnl_inr(value: Money) -> String {
    let mut buf = [0u8; 64];
    write_pnl_inr(&mut buf, value).to_string()
}

pub fn format_price_inr(value: Price) -> String {
    let mut buf = [0u8; 64];
    write_price_inr(&mut buf, value).to_string()
}

pub fn format_qty(value: Qty) -> String {
    let mut buf = [0u8; 64];
    write_qty(&mut buf, value).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indian_grouping() {
        assert_eq!(format_money_inr(Money(0)), "\u{20b9}0.00");
        assert_eq!(format_money_inr(Money(5)), "\u{20b9}0.05");
        assert_eq!(format_money_inr(Money(100)), "\u{20b9}1.00");
        assert_eq!(format_money_inr(Money(100_000)), "\u{20b9}1,000.00");
        assert_eq!(format_money_inr(Money(125_000_000)), "\u{20b9}12,50,000.00");
        assert_eq!(format_money_inr(Money(1_000_000_000)), "\u{20b9}1,00,00,000.00");
        assert_eq!(format_money_inr(Money(-123_456)), "-\u{20b9}1,234.56");
        assert_eq!(format_money_ascii(Money(125_000_000)), "Rs. 12,50,000.00");
        assert_eq!(
            format_money_inr(Money(i64::MAX)),
            "\u{20b9}92,23,37,20,36,85,47,758.07"
        );
        assert_eq!(format_money_inr(Money(i64::MIN)), "-\u{20b9}92,23,37,20,36,85,47,758.08");
    }

    #[test]
    fn pnl_sign_is_text_not_colour_only() {
        assert!(format_pnl_inr(Money(100)).starts_with('+'));
        assert!(format_pnl_inr(Money(-100)).starts_with('-'));
        assert_eq!(format_pnl_inr(Money(0)), "\u{20b9}0.00");
    }

    #[test]
    fn price_and_qty_formatting() {
        assert_eq!(format_price_inr(Price(250_000)), "\u{20b9}2,500.00");
        assert_eq!(format_qty(Qty(100)), "100 shares");
        assert_eq!(format_qty(Qty(125_000)), "1,25,000 shares");
        assert_eq!(format_qty(Qty(0)), "0 shares");
    }
}
''', filePath='E:\\Tide-Workspace\\tide-v6-impl-06b\\desktop\\src\\desktop-ui\\src\\format.rs')