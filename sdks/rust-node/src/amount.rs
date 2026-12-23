use crate::error::{Result, invalid};

const BASE_UNITS_PER_WRF: u64 = 100_000_000;

/// `"1.5"` to `150000000`. Refuses anything that is not a plain decimal with at most 8 places.
pub fn parse_wrf(text: &str) -> Result<u64> {
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    let (whole, fraction) = match text.split_once('.') {
        Some((whole, fraction)) if digits(fraction) && fraction.len() <= 8 => (whole, fraction),
        None => (text, "0"),
        _ => return invalid("amount must be a decimal number with at most 8 decimal places"),
    };
    if !digits(whole) {
        return invalid("amount must be a decimal number with at most 8 decimal places");
    }
    // Both parts are digits only, so the one way to fail is a number too large for 64 bits.
    let parse = || {
        let fraction: u64 = format!("{fraction:0<8}").parse().ok()?;
        whole
            .parse::<u64>()
            .ok()?
            .checked_mul(BASE_UNITS_PER_WRF)?
            .checked_add(fraction)
    };
    parse().map_or_else(|| invalid("amount is out of range"), Ok)
}

/// `150000000` to `"1.5"`.
pub fn format_wrf(base_units: u64) -> String {
    let (whole, fraction) = (
        base_units / BASE_UNITS_PER_WRF,
        base_units % BASE_UNITS_PER_WRF,
    );
    if fraction == 0 {
        return whole.to_string();
    }
    let fraction = format!("{fraction:08}");
    format!("{whole}.{}", fraction.trim_end_matches('0'))
}
