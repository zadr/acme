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

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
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

/// Writes a decimal integer.
pub fn put_i64(sink: &mut dyn Sink, v: i64) -> Result<(), Full> {
    let mut digits = [0u8; 20];
    let mut n = v.unsigned_abs();
    let mut i = digits.len();
    loop {
        i -= 1;
        if let Some(d) = digits.get_mut(i) {
            *d = b'0' + (n % 10) as u8;
        }
        n /= 10;
        if n == 0 || i == 0 {
            break;
        }
    }
    if v < 0 {
        sink.put("-")?;
    }
    let text = digits
        .get(i..)
        .and_then(|d| core::str::from_utf8(d).ok())
        .unwrap_or("0");
    sink.put(text)
}

pub fn put_u64(sink: &mut dyn Sink, v: u64) -> Result<(), Full> {
    match i64::try_from(v) {
        Ok(x) => put_i64(sink, x),
        Err(_) => {
            put_i64(sink, (v / 10) as i64)?;
            put_i64(sink, (v % 10) as i64)
        }
    }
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

    /// Integer output round-trips through a parse.
    #[kani::proof]
    #[kani::unwind(22)]
    fn integers_round_trip() {
        let v: i64 = kani::any();
        let mut b = Buf::<24>::new();
        assert!(put_i64(&mut b, v).is_ok());
        assert!(crate::json::parse_i64(b.as_str().as_bytes()) == Some(v));
    }
}
