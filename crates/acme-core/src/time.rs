//! UTC dates from Unix time, without allocation or the standard library.
//! Uses Howard Hinnant's `civil_from_days` algorithm.
//!
//! The work is split into small steps with Kani contracts, so each step is
//! proven on its own and the round trip is proven from those contracts.

use crate::sink::{Full, Sink};

/// Days in one 400-year era.
const ERA_DAYS: i64 = 146_097;
/// Days from 0000-03-01 to 1970-01-01.
const EPOCH_SHIFT: i64 = 719_468;
/// Day numbers accepted by [`civil_from_days`] (about ±1 million years).
pub const DAY_RANGE: core::ops::Range<i64> = -365_000_000..365_000_000;

/// (era, day of era) for days since 0000-03-01.
#[cfg_attr(kani, kani::requires((-400_000_000..400_000_000).contains(&z)))]
#[cfg_attr(kani, kani::ensures(|r: &(i64, i64)|
    r.0.checked_mul(ERA_DAYS).and_then(|x| x.checked_add(r.1)) == Some(z) && (0..ERA_DAYS).contains(&r.1)))]
fn split_era(z: i64) -> (i64, i64) {
    (z.div_euclid(ERA_DAYS), z.rem_euclid(ERA_DAYS))
}

/// (era, year of era) for a year that starts in March.
#[cfg_attr(kani, kani::requires((-2_000_000..2_000_000).contains(&y)))]
#[cfg_attr(kani, kani::ensures(|r: &(i64, i64)|
    r.0.checked_mul(400).and_then(|x| x.checked_add(r.1)) == Some(y) && (0..400).contains(&r.1)))]
fn split_year(y: i64) -> (i64, i64) {
    (y.div_euclid(400), y.rem_euclid(400))
}

/// (year of era, month, day) for a day of an era.
#[cfg_attr(kani, kani::requires((0..ERA_DAYS).contains(&doe)))]
#[cfg_attr(kani, kani::ensures(|r: &(i64, u32, u32)|
    (0..400).contains(&r.0) && (1..=12).contains(&r.1) && (1..=31).contains(&r.2)
        && doe_from_civil(r.0, r.1, r.2) == doe))]
fn civil_from_doe(doe: i64) -> (i64, u32, u32) {
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32; // [1, 12]
    (yoe, m, d)
}

/// Day of the era for (year of era, month, day). Inverse of [`civil_from_doe`].
fn doe_from_civil(yoe: i64, m: u32, d: u32) -> i64 {
    let m = i64::from(m);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    yoe * 365 + yoe / 4 - yoe / 100 + doy
}

/// (year, month 1-12, day 1-31) for days since 1970-01-01. Proven for [`DAY_RANGE`].
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let (era, doe) = split_era(z + EPOCH_SHIFT);
    let (yoe, m, d) = civil_from_doe(doe);
    let y = yoe + era * 400;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Days since 1970-01-01 for a date. Inverse of [`civil_from_days`] on [`DAY_RANGE`].
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let (era, yoe) = split_year(if m <= 2 { y - 1 } else { y });
    era * ERA_DAYS + doe_from_civil(yoe, m, d) - EPOCH_SHIFT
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
        for d in [DAY_RANGE.start, DAY_RANGE.end - 1] {
            let (y, m, dd) = civil_from_days(d);
            assert_eq!(days_from_civil(y, m, dd), d);
        }
    }

    /// Every day of one full era (all calendar cases repeat every 400 years).
    #[test]
    #[cfg_attr(miri, ignore = "146,097 iterations are too slow in Miri; Kani proves this case")]
    fn every_day_of_an_era() {
        for doe in 0..ERA_DAYS {
            let (yoe, m, d) = civil_from_doe(doe);
            assert!((0..400).contains(&yoe) && (1..=12).contains(&m) && (1..=31).contains(&d));
            assert_eq!(doe_from_civil(yoe, m, d), doe);
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    #[kani::proof_for_contract(split_era)]
    fn split_era_contract() {
        let _ = split_era(kani::any());
    }

    #[kani::proof_for_contract(split_year)]
    fn split_year_contract() {
        let _ = split_year(kani::any());
    }

    #[kani::proof_for_contract(civil_from_doe)]
    fn civil_from_doe_contract() {
        let _ = civil_from_doe(kani::any());
    }

    /// For any day within ±1 million years, the date is valid and converts back exactly.
    #[kani::proof]
    #[kani::stub_verified(split_era)]
    #[kani::stub_verified(split_year)]
    #[kani::stub_verified(civil_from_doe)]
    fn civil_round_trip() {
        let d: i64 = kani::any_where(|d: &i64| DAY_RANGE.contains(d));
        let (y, m, dd) = civil_from_days(d);
        assert!((1..=12).contains(&m));
        assert!((1..=31).contains(&dd));
        assert!(days_from_civil(y, m, dd) == d);
    }
}
