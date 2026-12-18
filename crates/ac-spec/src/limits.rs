//! Shared normalization of statement resource-limit strings.

/// Parses a statement time limit into milliseconds.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn parse_time_limit_text(value: &str) -> Option<u64> {
    let (number, unit) = split(value)?;
    let multiplier = match unit.as_str() {
        "" | "s" | "sec" | "second" | "seconds" => 1_000.0,
        "ms" | "msec" | "millisecond" | "milliseconds" => 1.0,
        "m" | "min" | "minute" | "minutes" => 60_000.0,
        _ => return None,
    };
    to_u64(number * multiplier)
}

/// Parses a statement memory limit into bytes. `AtCoder`'s MB-family values
/// use binary (1024-based) units, matching the display contract.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
pub fn parse_memory_limit_text(value: &str) -> Option<u64> {
    let (number, unit) = split(value)?;
    let multiplier = match unit.as_str() {
        "b" | "byte" | "bytes" => 1.0,
        "kb" | "kib" => 1024.0,
        "mb" | "mib" => 1024.0 * 1024.0,
        "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    to_u64(number * multiplier)
}

fn split(value: &str) -> Option<(f64, String)> {
    let text = value.trim().to_ascii_lowercase();
    let split_at = text
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split_at);
    let number = number.trim().parse::<f64>().ok()?;
    number.is_finite().then(|| (number, unit.trim().to_owned()))
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn to_u64(value: f64) -> Option<u64> {
    (value.is_finite() && value >= 0.0 && value <= u64::MAX as f64).then(|| value.round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_time_units_used_by_statements() {
        assert_eq!(parse_time_limit_text("2 sec"), Some(2_000));
        assert_eq!(parse_time_limit_text("2000 ms"), Some(2_000));
        assert_eq!(parse_time_limit_text("1 min"), Some(60_000));
        assert_eq!(parse_time_limit_text("2"), Some(2_000));
        assert_eq!(parse_time_limit_text("unknown"), None);
    }

    #[test]
    fn normalizes_binary_memory_units() {
        assert_eq!(parse_memory_limit_text("1024 MB"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_memory_limit_text("512 MiB"), Some(512 * 1024 * 1024));
        assert_eq!(parse_memory_limit_text("128KB"), Some(128 * 1024));
        assert_eq!(
            parse_memory_limit_text("8 GB"),
            Some(8 * 1024 * 1024 * 1024)
        );
        assert_eq!(parse_memory_limit_text("unknown"), None);
    }
}
