//! Text helpers that never split a UTF-8 character and never allocate.

use crate::sink::{Full, Sink};

pub const CUT_NOTE: &str = "\n[... truncated]";

/// Largest index `<= max` that is a char boundary of `s`.
pub fn floor_boundary(s: &str, max: usize) -> usize {
    if max >= s.len() {
        return s.len();
    }
    let mut i = max;
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The longest prefix of `s` that is at most `max` bytes.
pub fn prefix(s: &str, max: usize) -> &str {
    s.get(..floor_boundary(s, max)).unwrap_or("")
}

/// Writes at most `max` bytes of `s`. When `s` is cut, ends with [`CUT_NOTE`]
/// if it fits. Returns true when `s` was cut.
pub fn put_truncated(sink: &mut dyn Sink, s: &str, max: usize) -> Result<bool, Full> {
    if s.len() <= max {
        sink.put(s)?;
        return Ok(false);
    }
    let room = max.saturating_sub(CUT_NOTE.len());
    sink.put(prefix(s, room))?;
    if max >= CUT_NOTE.len() {
        sink.put(CUT_NOTE)?;
    }
    Ok(true)
}

/// Rough token estimate for Apple's models (about 4 bytes per token).
pub fn estimate_tokens(s: &str) -> usize {
    s.len().div_ceil(4)
}

/// First line of `s`.
pub fn first_line(s: &str) -> &str {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() && b.get(i) != Some(&b'\n') {
        i += 1;
    }
    s.get(..i).unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::Buf;

    #[test]
    fn truncates_on_boundary() {
        let s = "héllo wörld, this is long enough to be cut";
        for max in 0..s.len() + 2 {
            let mut b = Buf::<64>::new();
            let cut = put_truncated(&mut b, s, max).unwrap();
            assert!(b.len() <= max.max(s.len().min(max)));
            assert_eq!(cut, s.len() > max);
            assert!(s.starts_with(b.as_str().trim_end_matches(CUT_NOTE)));
        }
        assert_eq!(prefix("é", 1), "");
        assert_eq!(first_line("a\nb"), "a");
        assert_eq!(first_line("ab"), "ab");
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;
    use crate::sink::Buf;

    /// Output never exceeds `max` and never splits a character.
    #[kani::proof]
    #[kani::unwind(10)]
    fn truncate_respects_limit() {
        let a: char = kani::any();
        let b: char = kani::any();
        let mut tmp = [0u8; 8];
        let la = a.encode_utf8(&mut tmp).len();
        let lb = b.encode_utf8(tmp.get_mut(la..).unwrap_or(&mut [])).len();
        let Ok(s) = core::str::from_utf8(tmp.get(..la + lb).unwrap_or(&[])) else {
            return;
        };
        let max: usize = kani::any_where(|m| *m <= 8);
        let i = floor_boundary(s, max);
        assert!(i <= s.len() && s.is_char_boundary(i));
        let mut out = Buf::<32>::new();
        if put_truncated(&mut out, s, max).is_ok() {
            assert!(out.len() <= max || out.len() == s.len());
            if s.len() > max {
                assert!(out.len() <= max);
            }
        }
    }
}
