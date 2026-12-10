//! Exact timestamp forms used in the supported sources.

/// Accept positive Unix milliseconds representable with a four-digit year.
pub(crate) fn unix_millis(value: i64) -> Option<i64> {
    (1..=253_402_300_799_999).contains(&value).then_some(value)
}

/// Parse RFC 3339 with an explicit offset. Fractional precision below one
/// millisecond is discarded. Leap seconds and unknown offsets are unsupported.
pub(crate) fn parse_timestamp(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    bytes.get(19)?;
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return None;
    }
    let year = digits(&bytes[..4])?;
    let month = digits(&bytes[5..7])?;
    let day = digits(&bytes[8..10])?;
    let hour = digits(&bytes[11..13])?;
    let minute = digits(&bytes[14..16])?;
    let second = digits(&bytes[17..19])?;
    if year == 0 || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let leap = |year| year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let months = [
        31,
        28 + i64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let month_index = usize::try_from(month - 1).ok()?;
    if day == 0 || day > *months.get(month_index)? {
        return None;
    }
    let years = year - 1;
    let days = 365 * years + years / 4 - years / 100 + years / 400 - 719_162
        + months[..month_index].iter().sum::<i64>()
        + day
        - 1;
    let (fraction, offset) = match &bytes[19..] {
        [b'.', rest @ ..] => {
            let width = rest
                .iter()
                .take_while(|digit| digit.is_ascii_digit())
                .count();
            if width == 0 {
                return None;
            }
            let precision = width.min(3);
            let millis = digits(&rest[..precision])? * 10_i64.pow((3 - precision) as u32);
            (millis, &rest[width..])
        }
        offset => (0, offset),
    };
    let offset_seconds = match offset {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let hours = digits(&[*h1, *h2])?;
            let minutes = digits(&[*m1, *m2])?;
            if hours > 23 || minutes > 59 || (*sign == b'-' && hours == 0 && minutes == 0) {
                return None;
            }
            let magnitude = hours * 3600 + minutes * 60;
            if *sign == b'+' { magnitude } else { -magnitude }
        }
        _ => return None,
    };
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset_seconds;
    unix_millis(seconds * 1000 + fraction)
}

fn digits(bytes: &[u8]) -> Option<i64> {
    bytes.iter().try_fold(0, |value, digit| {
        digit
            .is_ascii_digit()
            .then(|| value * 10 + i64::from(digit - b'0'))
    })
}

#[cfg(test)]
mod tests {
    use super::parse_timestamp;

    #[test]
    fn checks_calendar_and_offset_without_rounding_up() {
        assert_eq!(parse_timestamp("1970-01-01T01:00:00.001999+01:00"), Some(1));
        assert_eq!(
            parse_timestamp("1970-01-01t00:00:00.12345678901z"),
            Some(123)
        );
        assert_eq!(
            parse_timestamp("2000-02-29T00:00:00Z"),
            Some(951_782_400_000)
        );
        assert_eq!(
            parse_timestamp("9999-12-31T23:59:59.999Z"),
            Some(253_402_300_799_999)
        );
        for invalid in [
            "2100-02-29T00:00:00Z",
            "2026-02-30T00:00:00Z",
            "2026-01-01T00:00:00",
            "2026-01-01t00:00:00.z",
            "2026-01-01t00:00:00.12345678901",
            "2026-01-01T00:00:00-00:00",
            "2026-01-01T00:00:00.00Z-00:00",
            "2026-01-01T24:00:00Z",
            "2026-01-01T00:00:60Z",
        ] {
            assert_eq!(parse_timestamp(invalid), None, "{invalid}");
        }
    }
}
