/// Format a log timestamp into a compact display string (up to 12 chars)
/// without ever panicking on non-ASCII UTF-8 char boundaries.
///
/// Preserves the log's own wall-clock time for ISO 8601 strings (both `T` and space
/// separated) and converts numeric epoch seconds/milliseconds/microseconds/nanoseconds
/// (including decimal epoch seconds such as `zap`'s default format) into UTC
/// `HH:MM:SS` or `HH:MM:SS.mmm`.
pub fn format_short_timestamp(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "—".to_string();
    }

    if let Some(iso_time) = extract_iso8601_time(trimmed) {
        return iso_time;
    }

    if let Some(epoch_time) = extract_epoch_time(trimmed) {
        return epoch_time;
    }

    truncate_chars(trimmed, 12)
}

fn extract_iso8601_time(s: &str) -> Option<String> {
    // Match YYYY-MM-DD[T ]HH:MM:SS(.frac...)(Z|+HH:MM|-HH:MM)?
    let bytes = s.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    if !(bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(u8::is_ascii_digit)
        && (bytes[10] == b'T' || bytes[10] == b't' || bytes[10] == b' ')
        && bytes[11..13].iter().all(u8::is_ascii_digit)
        && bytes[13] == b':'
        && bytes[14..16].iter().all(u8::is_ascii_digit)
        && bytes[16] == b':'
        && bytes[17..19].iter().all(u8::is_ascii_digit))
    {
        return None;
    }

    let hms = &s[11..19];
    let rest = &s[19..];

    if let Some(after_dot) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(',')) {
        let digits: String = after_dot
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .take(3)
            .collect();
        if !digits.is_empty() {
            return Some(format!("{hms}.{digits:0<3}"));
        }
    }

    Some(hms.to_string())
}

fn extract_epoch_time(s: &str) -> Option<String> {
    if let Some((int_part, frac_part)) = s.split_once('.') {
        if int_part.is_empty()
            || frac_part.is_empty()
            || !int_part.bytes().all(|b| b.is_ascii_digit())
            || !frac_part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        return match int_part.len() {
            9..=10 => {
                let secs: u128 = int_part.parse().ok()?;
                let digits: String = frac_part.chars().take(3).collect();
                let millis: u32 = format!("{digits:0<3}").parse().ok()?;
                Some(format_utc_hms(secs, Some(millis)))
            }
            11..=13 => {
                let val: u128 = int_part.parse().ok()?;
                Some(format_utc_hms(val / 1_000, Some((val % 1_000) as u32)))
            }
            _ => None,
        };
    }

    if !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u128 = s.parse().ok()?;
    let (secs, millis) = match s.len() {
        // Epoch seconds (e.g. 1766376070)
        9..=10 => (val, None),
        // Epoch milliseconds (e.g. 1766376070102)
        11..=13 => (val / 1_000, Some((val % 1_000) as u32)),
        // Epoch microseconds
        14..=16 => (val / 1_000_000, Some(((val / 1_000) % 1_000) as u32)),
        // Epoch nanoseconds
        17..=19 => (
            val / 1_000_000_000,
            Some(((val / 1_000_000) % 1_000) as u32),
        ),
        _ => return None,
    };

    Some(format_utc_hms(secs, millis))
}

fn format_utc_hms(secs: u128, millis: Option<u32>) -> String {
    let secs_of_day = (secs % 86_400) as u32;
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;

    match millis {
        Some(ms) => format!("{h:02}:{m:02}:{sec:02}.{ms:03}"),
        None => format!("{h:02}:{m:02}:{sec:02}"),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        let trimmed: String = taken.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{trimmed}…")
    } else {
        taken
    }
}

#[cfg(test)]
mod tests {
    use super::format_short_timestamp;

    #[test]
    fn handles_non_ascii_and_various_timestamp_formats_without_panicking() {
        // Non-ASCII Japanese timestamp (previously panicked at byte 12)
        let jp = format_short_timestamp("2026/12/22 午前4:01");
        assert!(jp.chars().count() <= 12);

        // Space-separated ISO 8601
        assert_eq!(
            format_short_timestamp("2026-12-22 04:01:10.102"),
            "04:01:10.102"
        );

        // Pino epoch milliseconds (1766376070102 -> 2025-12-22T04:01:10.102Z)
        assert_eq!(format_short_timestamp("1766376070102"), "04:01:10.102");

        // Epoch seconds
        assert_eq!(format_short_timestamp("1766376070"), "04:01:10");

        // Zap decimal epoch seconds
        assert_eq!(format_short_timestamp("1766376070.102"), "04:01:10.102");
        assert_eq!(format_short_timestamp("1766376070.5"), "04:01:10.500");
        assert_eq!(format_short_timestamp("1766376070.102999"), "04:01:10.102");

        // Non-epoch decimals stay truncated/raw rather than misparsed
        assert_eq!(format_short_timestamp("123.45"), "123.45");
        assert_eq!(format_short_timestamp("1.2.3"), "1.2.3");

        // ISO 8601 with timezone offset keeps log-recorded wall time
        assert_eq!(
            format_short_timestamp("2026-12-22T04:01:10+09:00"),
            "04:01:10"
        );

        // RFC 2822 / non-ISO does not split on 'T' of "Tue"
        let rfc = format_short_timestamp("Tue, 22 Dec 2026 04:01:10 GMT");
        assert!(rfc.starts_with("Tue,"));
        assert!(rfc.chars().count() <= 12);
    }
}
