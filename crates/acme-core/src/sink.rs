//! Output without allocation.
//!
//! The core never allocates. Everything it produces goes to a [`Sink`]. The
//! binary passes a growable buffer (so output has no size limit); tests and
//! proofs pass a fixed [`Buf`].

/// The sink is full. Only fixed-size sinks return this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Full;

pub trait Sink {
    fn put(&mut self, s: &str) -> Result<(), Full>;
}

/// A fixed-size UTF-8 buffer on the stack.
#[derive(Clone)]
pub struct Buf<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for Buf<N> {
    fn default() -> Self {
        Buf { bytes: [0; N], len: 0 }
    }
}

impl<const N: usize> Buf<N> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn as_str(&self) -> &str {
        // Only whole `&str` values are ever copied in, so the bytes are valid UTF-8.
        self.bytes
            .get(..self.len)
            .and_then(|b| core::str::from_utf8(b).ok())
            .unwrap_or("")
    }

    /// The written bytes. They are valid UTF-8 (only whole `&str` values are
    /// copied in); use this to read them back without a UTF-8 check.
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.get(..self.len).unwrap_or(&[])
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends one byte. The caller keeps the contents UTF-8 by appending only
    /// whole characters over time (the shell reader appends bytes of a `&str`
    /// in order and never stops inside a character it keeps).
    pub fn push_byte(&mut self, b: u8) -> Result<(), Full> {
        let slot = self.bytes.get_mut(self.len).ok_or(Full)?;
        *slot = b;
        self.len += 1;
        Ok(())
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> PartialEq for Buf<N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl<const N: usize> Eq for Buf<N> {}

impl<const N: usize> core::fmt::Debug for Buf<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        core::fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<const N: usize> Sink for Buf<N> {
    fn put(&mut self, s: &str) -> Result<(), Full> {
        let end = self.len.checked_add(s.len()).ok_or(Full)?;
        let slot = self.bytes.get_mut(self.len..end).ok_or(Full)?;
        slot.copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// Counts bytes without storing them.
#[derive(Default)]
pub struct Count(pub usize);

impl Sink for Count {
    fn put(&mut self, s: &str) -> Result<(), Full> {
        self.0 = self.0.saturating_add(s.len());
        Ok(())
    }
}

/// Powers of ten that fit in a `u64`, largest first.
pub(crate) const POWERS: [u64; 20] = [
    10_000_000_000_000_000_000,
    1_000_000_000_000_000_000,
    100_000_000_000_000_000,
    10_000_000_000_000_000,
    1_000_000_000_000_000,
    100_000_000_000_000,
    10_000_000_000_000,
    1_000_000_000_000,
    100_000_000_000,
    10_000_000_000,
    1_000_000_000,
    100_000_000,
    10_000_000,
    1_000_000,
    100_000,
    10_000,
    1_000,
    100,
    10,
    1,
];

const DIGITS: &str = "0123456789";

/// One decimal digit: how many times `p` fits in `n` (at most 9), and the rest.
/// Uses repeated subtraction, not division: the result is the same, and it
/// is much cheaper for the Kani model checker.
#[cfg_attr(kani, kani::requires(POWERS.contains(&p) && (p == POWERS[0] || n < p.saturating_mul(10))))]
#[cfg_attr(kani, kani::ensures(|r: &(usize, u64)|
    r.0 <= 9 && (r.0 as u64).checked_mul(p).and_then(|x| x.checked_add(r.1)) == Some(n) && r.1 < p))]
pub(crate) fn digit_step(mut n: u64, p: u64) -> (usize, u64) {
    let mut d = 0usize;
    while n >= p && d < 9 {
        n -= p;
        d += 1;
    }
    (d, n)
}

/// Writes the decimal digits of `n`.
fn put_digits(sink: &mut dyn Sink, mut n: u64) -> Result<(), Full> {
    let mut started = false;
    // No early return inside the loop: it would make the path condition of
    // all later code larger for the Kani model checker. After an error,
    // nothing more is written.
    let mut result = Ok(());
    for p in POWERS {
        let (d, rest) = digit_step(n, p);
        n = rest;
        if d > 0 || started || p == 1 {
            started = true;
            if result.is_ok() {
                result = sink.put(DIGITS.get(d..d + 1).unwrap_or("0"));
            }
        }
    }
    result
}

/// Writes a decimal integer.
pub fn put_i64(sink: &mut dyn Sink, v: i64) -> Result<(), Full> {
    if v < 0 {
        sink.put("-")?;
    }
    put_digits(sink, v.unsigned_abs())
}

pub fn put_u64(sink: &mut dyn Sink, v: u64) -> Result<(), Full> {
    put_digits(sink, v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    #[test]
    fn fixed_buffer() {
        let mut b = Buf::<4>::new();
        assert!(b.put("ab").is_ok());
        assert!(b.put("cde").is_err());
        assert_eq!(b.as_str(), "ab");
        assert!(b.put("é").is_ok());
        assert_eq!(b.as_str(), "abé");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "200,000 values are too slow in Miri; the other tests cover the same code"
    )]
    fn integers_match_std() {
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for _ in 0..200_000 {
            // xorshift: values spread over the whole range, plus their neighbors.
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            for v in [x as i64, (x >> (x % 64)) as i64, -((x >> (x % 64)) as i64)] {
                let mut b = Buf::<32>::new();
                put_i64(&mut b, v).unwrap();
                assert_eq!(b.as_str(), std::format!("{v}"));
            }
        }
    }

    #[test]
    fn integers() {
        for (v, s) in [
            (0i64, "0"),
            (-7, "-7"),
            (1234, "1234"),
            (i64::MIN, "-9223372036854775808"),
            (i64::MAX, "9223372036854775807"),
        ] {
            let mut b = Buf::<32>::new();
            put_i64(&mut b, v).unwrap();
            assert_eq!(b.as_str(), s);
        }
        let mut b = Buf::<32>::new();
        put_u64(&mut b, u64::MAX).unwrap();
        assert_eq!(b.as_str(), "18446744073709551615");
        for v in [1u64, 9, 10, 99, 100, 1_000_000_007, 10_000_000_000_000_000_000] {
            let mut b = Buf::<32>::new();
            put_u64(&mut b, v).unwrap();
            assert_eq!(b.as_str(), std::format!("{v}"));
        }
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// A fixed buffer never holds more than its size and always holds valid text.
    #[kani::proof]
    #[kani::unwind(8)]
    fn buf_is_bounded_and_valid() {
        let mut b = Buf::<4>::new();
        let a: [u8; 3] = kani::any();
        let n: usize = kani::any_where(|n| *n <= 3);
        if let Ok(s) = core::str::from_utf8(a.get(..n).unwrap_or(&[])) {
            let before = b.len();
            let r = b.put(s);
            assert!(b.len() <= 4);
            assert!(r.is_ok() == (before + s.len() <= 4));
            assert!(core::str::from_utf8(b.bytes.get(..b.len).unwrap_or(&[])).is_ok());
        }
    }

    #[kani::proof_for_contract(digit_step)]
    #[kani::unwind(11)]
    fn digit_step_contract() {
        let _ = digit_step(kani::any(), kani::any());
    }

    /// Integer output round-trips through a parse. Split by the number of
    /// digits of the magnitude (1 to 19), so each harness has digits at fixed
    /// places; together they cover every `i64`.
    fn round_trip_with_digits(digits: u32) {
        let lo = if digits == 1 { 0 } else { 10u64.pow(digits - 1) };
        let hi = if digits == 19 {
            1u64 << 63
        } else {
            10u64.pow(digits) - 1
        };
        let v: i64 = kani::any_where(|v: &i64| (lo..=hi).contains(&v.unsigned_abs()));
        let mut b = Buf::<24>::new();
        assert!(put_i64(&mut b, v).is_ok());
        assert!(crate::json::parse_i64(b.as_bytes()) == Some(v));
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_01() {
        round_trip_with_digits(1);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_02() {
        round_trip_with_digits(2);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_03() {
        round_trip_with_digits(3);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_04() {
        round_trip_with_digits(4);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_05() {
        round_trip_with_digits(5);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_06() {
        round_trip_with_digits(6);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_07() {
        round_trip_with_digits(7);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_08() {
        round_trip_with_digits(8);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_09() {
        round_trip_with_digits(9);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_10() {
        round_trip_with_digits(10);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_11() {
        round_trip_with_digits(11);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_12() {
        round_trip_with_digits(12);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_13() {
        round_trip_with_digits(13);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_14() {
        round_trip_with_digits(14);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_15() {
        round_trip_with_digits(15);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_16() {
        round_trip_with_digits(16);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_17() {
        round_trip_with_digits(17);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_18() {
        round_trip_with_digits(18);
    }

    #[kani::proof]
    #[kani::stub_verified(digit_step)]
    #[kani::unwind(22)]
    fn integers_round_trip_19() {
        round_trip_with_digits(19);
    }
}
