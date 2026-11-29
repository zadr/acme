//! UTC dates from Unix time, without allocation or the standard library.
//! Uses Howard Hinnant's `civil_from_days` algorithm.

use crate::sink::{Full, Sink};

/// (year, month 1-12, day 1-31) for days since 1970-01-01.
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Days since 1970-01-01 for a date. Inverse of [`civil_from_days`].
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(m);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn put2(s: &mut dyn Sink, v: u32) -> Result<(), Full> {
    let b = [b'0' + (v / 10 % 10) as u8, b'0' + (v % 10) as u8];
    s.put(core::str::from_utf8(&b).unwrap_or("00"))
}

/// Writes `secs` (Unix time) as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn put_iso8601(s: &mut dyn Sink, secs: i64) -> Result<(), Full> {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as u32;
    let (y, m, d) = civil_from_days(days);
    if (0..10_000).contains(&y) {
        let y = y as u32;
        put2(s, y / 100)?;
        put2(s, y % 100)?;
    } else {
        crate::sink::put_i64(s, y)?;
    }
    s.put("-")?;
    put2(s, m)?;
    s.put("-")?;
    put2(s, d)?;
    s.put("T")?;
    put2(s, rem / 3600)?;
    s.put(":")?;
    put2(s, rem / 60 % 60)?;
    s.put(":")?;
    put2(s, rem % 60)?;
    s.put("Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::Buf;

    fn iso(secs: i64) -> Buf<32> {
        let mut b = Buf::new();
        put_iso8601(&mut b, secs).unwrap();
        b
    }

    #[test]
    fn known_dates() {
        assert_eq!(iso(0).as_str(), "1970-01-01T00:00:00Z");
        assert_eq!(iso(951_782_400).as_str(), "2000-02-29T00:00:00Z");
        assert_eq!(iso(1_796_083_199).as_str(), "2026-11-30T23:59:59Z");
        assert_eq!(iso(-1).as_str(), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn round_trips() {
        for d in (-800_000..800_000).step_by(97) {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// For any day within ±1 million years, the date is valid and converts back exactly.
    #[kani::proof]
    fn civil_round_trip() {
        let d: i64 = kani::any_where(|d: &i64| (-365_000_000..365_000_000).contains(d));
        let (y, m, dd) = civil_from_days(d);
        assert!((1..=12).contains(&m));
        assert!((1..=31).contains(&dd));
        assert!(days_from_civil(y, m, dd) == d);
    }
}
