//! Reference copy of the earlier recursive JSON validator. Not used by acme.
#![allow(dead_code)]

pub const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    UnexpectedEnd,
    UnexpectedByte,
    InvalidNumber,
    InvalidEscape,
    InvalidUnicode,
    TooDeep,
    TrailingData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub offset: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Null,
    Bool,
    Number,
    String,
    Array,
    Object,
}

/// Validates `src`; returns the top-level kind and its byte range.
pub fn validate(src: &[u8]) -> Result<(Kind, usize, usize), Error> {
    let mut p = Parser { s: src, i: 0 };
    p.ws();
    let (start, kind) = (p.i, p.value(0)?);
    let end = p.i;
    p.ws();
    if p.i != p.s.len() {
        return Err(p.err(ErrorKind::TrailingData));
    }
    Ok((kind, start, end))
}


struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn err(&self, kind: ErrorKind) -> Error {
        Error { kind, offset: self.i }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn next(&mut self) -> Result<u8, Error> {
        let b = self.peek().ok_or(self.err(ErrorKind::UnexpectedEnd))?;
        self.i += 1;
        Ok(b)
    }

    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.i += 1;
        }
    }

    fn expect(&mut self, b: u8) -> Result<(), Error> {
        let at = self.i;
        match self.next()? {
            x if x == b => Ok(()),
            _ => Err(Error {
                kind: ErrorKind::UnexpectedByte,
                offset: at,
            }),
        }
    }

    fn literal(&mut self, word: &[u8], k: Kind) -> Result<Kind, Error> {
        for &w in word {
            self.expect(w)?;
        }
        Ok(k)
    }

    fn value(&mut self, depth: usize) -> Result<Kind, Error> {
        if depth >= MAX_DEPTH {
            return Err(self.err(ErrorKind::TooDeep));
        }
        match self.peek() {
            None => Err(self.err(ErrorKind::UnexpectedEnd)),
            Some(b'n') => self.literal(b"null", Kind::Null),
            Some(b't') => self.literal(b"true", Kind::Bool),
            Some(b'f') => self.literal(b"false", Kind::Bool),
            Some(b'"') => self.string().map(|_| Kind::String),
            Some(b'[') => self.array(depth),
            Some(b'{') => self.object(depth),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err(ErrorKind::UnexpectedByte)),
        }
    }

    fn array(&mut self, depth: usize) -> Result<Kind, Error> {
        self.i += 1;
        self.ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Kind::Array);
        }
        loop {
            self.ws();
            self.value(depth + 1)?;
            self.ws();
            let at = self.i;
            match self.next()? {
                b',' => {}
                b']' => return Ok(Kind::Array),
                _ => {
                    return Err(Error {
                        kind: ErrorKind::UnexpectedByte,
                        offset: at,
                    });
                }
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<Kind, Error> {
        self.i += 1;
        self.ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Kind::Object);
        }
        loop {
            self.ws();
            match self.peek() {
                Some(b'"') => self.string()?,
                Some(_) => return Err(self.err(ErrorKind::UnexpectedByte)),
                None => return Err(self.err(ErrorKind::UnexpectedEnd)),
            }
            self.ws();
            self.expect(b':')?;
            self.ws();
            self.value(depth + 1)?;
            self.ws();
            let at = self.i;
            match self.next()? {
                b',' => {}
                b'}' => return Ok(Kind::Object),
                _ => {
                    return Err(Error {
                        kind: ErrorKind::UnexpectedByte,
                        offset: at,
                    });
                }
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, Error> {
        let mut v = 0u32;
        for _ in 0..4 {
            let d = hex_digit(self.next()?).ok_or(self.err(ErrorKind::InvalidEscape))?;
            v = (v << 4) | d;
        }
        Ok(v)
    }

    /// Checks a string, including escapes and surrogate pairs.
    fn string(&mut self) -> Result<(), Error> {
        self.i += 1;
        loop {
            match self.next()? {
                b'"' => return Ok(()),
                b'\\' => match self.next()? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => {}
                    b'u' => {
                        let hi = self.hex4()?;
                        if (0xD800..0xDC00).contains(&hi) {
                            if self.next()? != b'\\' || self.next()? != b'u' {
                                return Err(self.err(ErrorKind::InvalidUnicode));
                            }
                            let lo = self.hex4()?;
                            if !(0xDC00..0xE000).contains(&lo) {
                                return Err(self.err(ErrorKind::InvalidUnicode));
                            }
                        } else if (0xDC00..0xE000).contains(&hi) {
                            return Err(self.err(ErrorKind::InvalidUnicode));
                        }
                    }
                    _ => return Err(self.err(ErrorKind::InvalidEscape)),
                },
                0..=0x1F => {
                    self.i -= 1;
                    return Err(self.err(ErrorKind::UnexpectedByte));
                }
                0x80..=0xFF => {
                    self.i -= 1;
                    self.utf8_char()?;
                }
                _ => {}
            }
        }
    }

    /// Checks one UTF-8 encoded character that starts at `i` (RFC 3629:
    /// no overlong forms, no surrogates, nothing above U+10FFFF).
    fn utf8_char(&mut self) -> Result<(), Error> {
        let bad = self.err(ErrorKind::InvalidUnicode);
        let lead = self.next()?;
        let (more, lo, hi) = match lead {
            0xC2..=0xDF => (1, 0x80, 0xBF),
            0xE0 => (2, 0xA0, 0xBF),
            0xE1..=0xEC | 0xEE..=0xEF => (2, 0x80, 0xBF),
            0xED => (2, 0x80, 0x9F),
            0xF0 => (3, 0x90, 0xBF),
            0xF1..=0xF3 => (3, 0x80, 0xBF),
            0xF4 => (3, 0x80, 0x8F),
            _ => return Err(bad),
        };
        let second = self.next().map_err(|_| bad)?;
        if !(lo..=hi).contains(&second) {
            return Err(bad);
        }
        for _ in 1..more {
            if !(0x80..=0xBF).contains(&self.next().map_err(|_| bad)?) {
                return Err(bad);
            }
        }
        Ok(())
    }

    fn digits(&mut self) -> usize {
        let start = self.i;
        while let Some(b'0'..=b'9') = self.peek() {
            self.i += 1;
        }
        self.i - start
    }

    fn number(&mut self) -> Result<Kind, Error> {
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        let int_start = self.i;
        let n = self.digits();
        if n == 0 {
            return Err(self.err(ErrorKind::InvalidNumber));
        }
        if n > 1 && self.s.get(int_start) == Some(&b'0') {
            return Err(Error {
                kind: ErrorKind::InvalidNumber,
                offset: int_start,
            });
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if self.digits() == 0 {
                return Err(self.err(ErrorKind::InvalidNumber));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            self.i += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.i += 1;
            }
            if self.digits() == 0 {
                return Err(self.err(ErrorKind::InvalidNumber));
            }
        }
        Ok(Kind::Number)
    }
}

fn hex_digit(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some(u32::from(b - b'0')),
        b'a'..=b'f' => Some(u32::from(b - b'a' + 10)),
        b'A'..=b'F' => Some(u32::from(b - b'A' + 10)),
        _ => None,
    }
}


// Earlier nested-loop value skipper.
/// Index just past the value that starts at `i` (after whitespace). Input must be valid.
pub fn skip_value(s: &[u8], i: usize) -> usize {
    let mut i = skip_ws(s, i);
    match s.get(i) {
        Some(b'"') => skip_string(s, i),
        Some(b'[' | b'{') => {
            // Count brackets, skipping strings. Valid input keeps this balanced.
            let mut depth = 0usize;
            while let Some(&b) = s.get(i) {
                match b {
                    b'"' => {
                        i = skip_string(s, i);
                        continue;
                    }
                    b'[' | b'{' => depth += 1,
                    b']' | b'}' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            return i + 1;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            i
        }
        _ => {
            while let Some(&b) = s.get(i) {
                if matches!(b, b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r') {
                    break;
                }
                i += 1;
            }
            i
        }
    }
}

fn skip_ws(s: &[u8], mut i: usize) -> usize {
    while let Some(b' ' | b'\t' | b'\n' | b'\r') = s.get(i) {
        i += 1;
    }
    i
}

/// `i` is at an opening quote. Returns the index after the closing quote.
fn skip_string(s: &[u8], mut i: usize) -> usize {
    i += 1;
    while let Some(&b) = s.get(i) {
        match b {
            b'\\' => i += 2,
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    i
}

