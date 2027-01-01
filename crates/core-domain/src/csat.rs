//! CSAT survey policy grammar shared by the workflow validator and the
//! runtime service.
//!
//! Purpose: the editable `csat.request` node accepts a small, closed delay
//! grammar and an optional pair of quiet-hours bounds. Keeping the parser
//! here means an author-time workflow save and the execution path reject the
//! same values instead of letting a bad default fail only when a ticket
//! closes.

use crate::notifications::QuietHours;

/// Longest survey delay a workflow may schedule (one year).
pub const MAX_DELAY_SECS: i64 = 365 * 86_400;

/// Parses a delay such as `30m`, `24h`, `7d` or bare seconds. Empty means no
/// delay. Rejects negatives, unknown units, overflow and delays over a year.
pub fn parse_delay_secs(raw: &str) -> Result<i64, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(0);
    }
    if let Ok(seconds) = raw.parse::<i64>() {
        return validate_delay_secs(seconds);
    }
    if raw.len() < 2 || !raw.is_ascii() {
        return Err(format!("invalid delay {raw:?}; use s, m, h or d"));
    }
    let (digits, unit) = raw.split_at(raw.len() - 1);
    let value: i64 = digits
        .parse()
        .map_err(|_| format!("invalid delay {raw:?}; use s, m, h or d"))?;
    if value < 0 {
        return Err("delay must not be negative".into());
    }
    let multiplier = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        other => return Err(format!("invalid delay unit {other:?}; use s, m, h or d")),
    };
    let seconds = value
        .checked_mul(multiplier)
        .ok_or_else(|| "delay is too large".to_string())?;
    validate_delay_secs(seconds)
}

fn validate_delay_secs(seconds: i64) -> Result<i64, String> {
    if seconds < 0 {
        return Err("delay must not be negative".into());
    }
    if seconds > MAX_DELAY_SECS {
        return Err("delay may be at most 365 days".into());
    }
    Ok(seconds)
}

/// Validates the optional quiet-hours pair. Both bounds must be empty or
/// both must be valid `HH:MM` times; a lone bound is refused at save time.
pub fn validate_quiet_bounds(from: &str, until: &str) -> Result<(), String> {
    let from = from.trim();
    let until = until.trim();
    if from.is_empty() && until.is_empty() {
        return Ok(());
    }
    if from.is_empty() || until.is_empty() {
        return Err("quiet hours need both bounds (quiet_from and quiet_until)".into());
    }
    QuietHours::parse(Some(from), Some(until), "UTC")
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// Returns the effective quiet bounds legacy orgs used: valid pairs stay,
/// anything old code would have silently dropped becomes empty/empty.
pub fn normalize_legacy_quiet_bounds(
    from: String,
    until: String,
    timezone: &str,
) -> (String, String) {
    let valid = QuietHours::parse(Some(&from), Some(&until), timezone)
        .ok()
        .flatten()
        .is_some();
    if valid {
        (from, until)
    } else {
        (String::new(), String::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_parser_accepts_units_and_rejects_overflow_or_past_a_year() {
        assert_eq!(parse_delay_secs("").unwrap(), 0);
        assert_eq!(parse_delay_secs("90").unwrap(), 90);
        assert_eq!(parse_delay_secs("30m").unwrap(), 1_800);
        assert_eq!(parse_delay_secs("2h").unwrap(), 7_200);
        assert_eq!(parse_delay_secs("1d").unwrap(), 86_400);
        assert!(parse_delay_secs("-1h").is_err());
        assert!(parse_delay_secs("1w").is_err());
        assert!(parse_delay_secs("999999999999999999999d").is_err());
        assert!(parse_delay_secs("400d").is_err());
        assert_eq!(parse_delay_secs("365d").unwrap(), MAX_DELAY_SECS);
    }

    #[test]
    fn quiet_bounds_require_a_complete_valid_pair() {
        assert!(validate_quiet_bounds("", "").is_ok());
        assert!(validate_quiet_bounds("22:00", "07:00").is_ok());
        assert!(validate_quiet_bounds("22:00", "").is_err());
        assert!(validate_quiet_bounds("", "07:00").is_err());
        assert!(validate_quiet_bounds("25:00", "07:00").is_err());
        let (from, until) = normalize_legacy_quiet_bounds("22:00".into(), "07:00".into(), "UTC");
        assert_eq!((from.as_str(), until.as_str()), ("22:00", "07:00"));
        let (from, until) = normalize_legacy_quiet_bounds("22:00".into(), "".into(), "UTC");
        assert_eq!((from.as_str(), until.as_str()), ("", ""));
        let (from, until) = normalize_legacy_quiet_bounds("".into(), "".into(), "UTC");
        assert_eq!((from.as_str(), until.as_str()), ("", ""));
    }
}
