//! Deterministic datetime parsing (no clock, no floats, no time zone database).
//!
//! Records carry atproto `datetime` strings; core turns them into UTC epoch
//! milliseconds with integer math so every platform agrees on ordering and
//! windows. Accepted form (the strict subset atproto clients write):
//! `YYYY-MM-DDTHH:MM:SS[.fraction](Z|+HH:MM|-HH:MM)`, uppercase `T`/`Z`,
//! no `-00:00`, no leap second. Fractions beyond milliseconds are truncated.

pub const MS_PER_DAY: i64 = 86_400_000;

/// Parses an atproto datetime into UTC epoch milliseconds.
pub fn parse_datetime_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 20
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year = digits(&b[0..4])?;
    let month = digits(&b[5..7])?;
    let day = digits(&b[8..10])?;
    let hour = digits(&b[11..13])?;
    let minute = digits(&b[14..16])?;
    let second = digits(&b[17..19])?;
    if year == 0 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }

    let mut rest = &b[19..];
    let mut frac_ms = 0;
    if rest.first() == Some(&b'.') {
        let n = rest[1..].iter().take_while(|c| c.is_ascii_digit()).count();
        if n == 0 {
            return None;
        }
        // First three digits, right-padded: ".5" -> 500 ms.
        for i in 0..3 {
            frac_ms = frac_ms * 10
                + rest
                    .get(1 + i)
                    .filter(|_| i < n)
                    .map_or(0, |c| i64::from(c - b'0'));
        }
        rest = &rest[1 + n..];
    }

    let offset_ms = match rest {
        [b'Z'] => 0,
        [sign @ (b'+' | b'-'), h1, h2, b':', m1, m2] => {
            let h = digits(&[*h1, *h2])?;
            let m = digits(&[*m1, *m2])?;
            if h > 23 || m > 59 || (*sign == b'-' && h == 0 && m == 0) {
                return None;
            }
            let off = (h * 60 + m) * 60_000;
            if *sign == b'+' {
                off
            } else {
                -off
            }
        }
        _ => return None,
    };

    let days = days_from_civil(year, month, day);
    Some(days * MS_PER_DAY + ((hour * 60 + minute) * 60 + second) * 1000 + frac_ms - offset_ms)
}

/// `YYYY-MM-DD` of a UTC epoch-ms instant.
pub fn utc_date(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(MS_PER_DAY));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Canonical atproto datetime `YYYY-MM-DDTHH:MM:SS.mmmZ` of a UTC epoch-ms
/// instant (the inverse of [`parse_datetime_ms`] for years 1..=9999).
pub fn format_datetime_ms(ms: i64) -> String {
    let (y, m, d) = civil_from_days(ms.div_euclid(MS_PER_DAY));
    let t = ms.rem_euclid(MS_PER_DAY);
    let (hh, mm, ss, mmm) = (t / 3_600_000, t / 60_000 % 60, t / 1000 % 60, t % 1000);
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{mmm:03}Z")
}

fn digits(b: &[u8]) -> Option<i64> {
    b.iter().try_fold(0i64, |acc, c| {
        c.is_ascii_digit().then(|| acc * 10 + i64::from(c - b'0'))
    })
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if is_leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if m <= 2 {
            yoe + era * 400 + 1
        } else {
            yoe + era * 400
        },
        m,
        d,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_utc_offsets_and_fractions() {
        assert_eq!(parse_datetime_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_datetime_ms("1970-01-01T00:00:00.5Z"), Some(500));
        assert_eq!(
            parse_datetime_ms("1970-01-01T00:00:00.123456789Z"),
            Some(123)
        );
        assert_eq!(
            parse_datetime_ms("2026-11-13T00:00:00.000Z"),
            Some(1_794_528_000_000)
        );
        assert_eq!(
            parse_datetime_ms("2026-11-13T08:00:00.000+08:00"),
            parse_datetime_ms("2026-11-13T00:00:00.000Z")
        );
        assert_eq!(
            parse_datetime_ms("2024-02-29T23:59:59.999-01:30"),
            Some(1_709_256_599_999)
        );
        assert_eq!(parse_datetime_ms("1969-12-31T23:59:59.999Z"), Some(-1));
    }

    #[test]
    fn rejects_malformed() {
        for bad in [
            "tomorrow",
            "2026-11-13",
            "2026-11-13T00:00:00",
            "2026-11-13t00:00:00Z",
            "2026-11-13T00:00:00z",
            "2026-13-01T00:00:00Z",
            "2025-02-29T00:00:00Z",
            "2026-11-13T24:00:00Z",
            "2026-11-13T23:59:60Z",
            "2026-11-13T00:00:00.Z",
            "2026-11-13T00:00:00-00:00",
            "2026-11-13T00:00:00+0800",
            "0000-01-01T00:00:00Z",
        ] {
            assert_eq!(parse_datetime_ms(bad), None, "{bad}");
        }
    }

    #[test]
    fn utc_date_round_trips() {
        for s in [
            "1970-01-01",
            "2000-02-29",
            "2026-11-13",
            "1969-12-31",
            "2400-12-31",
        ] {
            let ms = parse_datetime_ms(&format!("{s}T00:00:00Z")).unwrap();
            assert_eq!(utc_date(ms), s);
            assert_eq!(utc_date(ms + MS_PER_DAY - 1), s);
        }
    }

    #[test]
    fn format_datetime_round_trips() {
        for s in [
            "1970-01-01T00:00:00.000Z",
            "1969-12-31T23:59:59.999Z",
            "2000-02-29T12:34:56.789Z",
            "2026-11-13T08:00:00.001Z",
            "9999-12-31T23:59:59.999Z",
        ] {
            assert_eq!(format_datetime_ms(parse_datetime_ms(s).unwrap()), s);
        }
        assert_eq!(
            format_datetime_ms(parse_datetime_ms("2026-11-13T08:00:00+08:00").unwrap()),
            "2026-11-13T00:00:00.000Z"
        );
    }
}
