//! Zero-copy JSON (RFC 8259): a validating reader and a streaming writer.
//!
//! Reading does not allocate and has no size limit. [`parse`] checks the whole
//! input once; after that, [`Val`] is a view into the input (a byte range) and
//! navigation walks the bytes. Nesting is limited to [`MAX_DEPTH`].
//!
//! Numbers are kept as text. [`Val::as_i64`] parses integers; other numbers are
//! passed through unchanged with [`Val::raw`].

use crate::sink::{self, Full, Sink};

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

/// A validated JSON value inside some input text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Val<'a> {
    src: &'a str,
    start: usize,
    end: usize,
    kind: Kind,
}

/// A JSON string, still escaped. Compare and decode without allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JStr<'a> {
    /// The text between the quotes.
    raw: &'a str,
}

/// Checks `src` and returns its top-level value.
pub fn parse(src: &str) -> Result<Val<'_>, Error> {
    let mut p = Parser {
        s: src.as_bytes(),
        i: 0,
    };
    p.ws();
    let (start, kind) = (p.i, p.value(0)?);
    let end = p.i;
    p.ws();
    if p.i != p.s.len() {
        return Err(p.err(ErrorKind::TrailingData));
    }
    Ok(Val { src, start, end, kind })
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
                _ => {}
            }
        }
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

/// Parses an optional `-` and decimal digits. `None` on anything else or overflow.
pub fn parse_i64(b: &[u8]) -> Option<i64> {
    let (neg, digits) = match b.first() {
        Some(b'-') => (true, b.get(1..)?),
        _ => (false, b),
    };
    if digits.is_empty() {
        return None;
    }
    let mut v: i64 = 0;
    for &d in digits {
        if !d.is_ascii_digit() {
            return None;
        }
        let d = i64::from(d - b'0');
        v = v.checked_mul(10)?;
        v = if neg { v.checked_sub(d)? } else { v.checked_add(d)? };
    }
    Some(v)
}

// ---------- navigation over validated input ----------

/// Index just past the value that starts at `i` (after whitespace). Input must be valid.
fn skip_value(s: &[u8], i: usize) -> usize {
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

fn kind_at(s: &[u8], i: usize) -> Kind {
    match s.get(i) {
        Some(b'n') => Kind::Null,
        Some(b't' | b'f') => Kind::Bool,
        Some(b'"') => Kind::String,
        Some(b'[') => Kind::Array,
        Some(b'{') => Kind::Object,
        _ => Kind::Number,
    }
}

impl<'a> Val<'a> {
    fn at(src: &'a str, i: usize) -> Val<'a> {
        let s = src.as_bytes();
        let start = skip_ws(s, i);
        Val {
            src,
            start,
            end: skip_value(s, start),
            kind: kind_at(s, start),
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// The value's JSON text, exactly as in the input.
    pub fn raw(&self) -> &'a str {
        self.src.get(self.start..self.end).unwrap_or("")
    }

    pub fn is_null(&self) -> bool {
        self.kind == Kind::Null
    }

    pub fn as_bool(&self) -> Option<bool> {
        match (self.kind, self.raw()) {
            (Kind::Bool, "true") => Some(true),
            (Kind::Bool, _) => Some(false),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        if self.kind != Kind::Number {
            return None;
        }
        parse_i64(self.raw().as_bytes())
    }

    pub fn as_str(&self) -> Option<JStr<'a>> {
        if self.kind != Kind::String {
            return None;
        }
        let r = self.src.get(self.start + 1..self.end.saturating_sub(1)).unwrap_or("");
        Some(JStr { raw: r })
    }

    /// Items of an array. Empty for other kinds.
    pub fn items(&self) -> Items<'a> {
        let pos = if self.kind == Kind::Array {
            self.start + 1
        } else {
            self.end
        };
        Items {
            src: self.src,
            pos,
            end: self.end,
        }
    }

    /// Members of an object. Empty for other kinds.
    pub fn members(&self) -> Members<'a> {
        let pos = if self.kind == Kind::Object {
            self.start + 1
        } else {
            self.end
        };
        Members {
            src: self.src,
            pos,
            end: self.end,
        }
    }

    /// First member named `key`.
    pub fn get(&self, key: &str) -> Option<Val<'a>> {
        self.members().find(|(k, _)| k.is(key)).map(|(_, v)| v)
    }

    /// Follows object keys.
    pub fn path(&self, keys: &[&str]) -> Option<Val<'a>> {
        let mut cur = *self;
        for k in keys {
            cur = cur.get(k)?;
        }
        Some(cur)
    }

    /// The string at `key`, if it is a string.
    pub fn str_at(&self, key: &str) -> Option<JStr<'a>> {
        self.get(key).and_then(|v| v.as_str())
    }

    /// True when the string at `key` equals `want`.
    pub fn str_is(&self, key: &str, want: &str) -> bool {
        self.str_at(key).is_some_and(|s| s.is(want))
    }
}

pub struct Items<'a> {
    src: &'a str,
    pos: usize,
    end: usize,
}

impl<'a> Iterator for Items<'a> {
    type Item = Val<'a>;

    fn next(&mut self) -> Option<Val<'a>> {
        let s = self.src.as_bytes();
        let i = skip_ws(s, self.pos);
        if i + 1 >= self.end || s.get(i) == Some(&b']') {
            self.pos = self.end;
            return None;
        }
        let v = Val::at(self.src, i);
        let after = skip_ws(s, v.end);
        self.pos = if s.get(after) == Some(&b',') {
            after + 1
        } else {
            self.end
        };
        Some(v)
    }
}

pub struct Members<'a> {
    src: &'a str,
    pos: usize,
    end: usize,
}

impl<'a> Iterator for Members<'a> {
    type Item = (JStr<'a>, Val<'a>);

    fn next(&mut self) -> Option<(JStr<'a>, Val<'a>)> {
        let s = self.src.as_bytes();
        let i = skip_ws(s, self.pos);
        if i + 1 >= self.end || s.get(i) != Some(&b'"') {
            self.pos = self.end;
            return None;
        }
        let key_end = skip_string(s, i);
        let key = JStr {
            raw: self.src.get(i + 1..key_end.saturating_sub(1)).unwrap_or(""),
        };
        let colon = skip_ws(s, key_end);
        let v = Val::at(self.src, colon + 1);
        let after = skip_ws(s, v.end);
        self.pos = if s.get(after) == Some(&b',') {
            after + 1
        } else {
            self.end
        };
        Some((key, v))
    }
}

/// Decodes the escapes of a validated JSON string, one char at a time.
pub struct Chars<'a> {
    b: &'a [u8],
    i: usize,
    s: &'a str,
}

impl Iterator for Chars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        let b = *self.b.get(self.i)?;
        if b != b'\\' {
            let c = self.s.get(self.i..)?.chars().next()?;
            self.i += c.len_utf8();
            return Some(c);
        }
        let e = *self.b.get(self.i + 1)?;
        self.i += 2;
        Some(match e {
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let hi = self.hex4()?;
                if (0xD800..0xDC00).contains(&hi) {
                    self.i += 2;
                    let lo = self.hex4()?;
                    char::from_u32(0x10000 + ((hi - 0xD800) << 10) + (lo.wrapping_sub(0xDC00) & 0x3FF))?
                } else {
                    char::from_u32(hi)?
                }
            }
            other => char::from(other),
        })
    }
}

impl Chars<'_> {
    fn hex4(&mut self) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            v = (v << 4) | hex_digit(*self.b.get(self.i)?)?;
            self.i += 1;
        }
        Some(v)
    }
}

impl<'a> JStr<'a> {
    /// The text between the quotes, still escaped.
    pub fn raw(&self) -> &'a str {
        self.raw
    }

    /// The text without escapes, when it has none.
    pub fn plain(&self) -> Option<&'a str> {
        if self.raw.as_bytes().contains(&b'\\') {
            None
        } else {
            Some(self.raw)
        }
    }

    pub fn chars(&self) -> Chars<'a> {
        Chars {
            b: self.raw.as_bytes(),
            i: 0,
            s: self.raw,
        }
    }

    /// Compares the decoded text with `want`.
    pub fn is(&self, want: &str) -> bool {
        match self.plain() {
            Some(p) => p.as_bytes() == want.as_bytes(),
            None => self.chars().eq(want.chars()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    /// Writes the decoded text.
    pub fn decode_into(&self, sink: &mut dyn Sink) -> Result<(), Full> {
        if let Some(p) = self.plain() {
            return sink.put(p);
        }
        let mut buf = [0u8; 4];
        for c in self.chars() {
            sink.put(c.encode_utf8(&mut buf))?;
        }
        Ok(())
    }
}

// ---------- writing ----------

/// Writes `s` as a JSON string, with quotes and escapes.
pub fn put_str(sink: &mut dyn Sink, s: &str) -> Result<(), Full> {
    sink.put("\"")?;
    put_escaped(sink, s)?;
    sink.put("\"")
}

/// Writes the inside of a JSON string: `s` with escapes, without quotes.
pub fn put_escaped(sink: &mut dyn Sink, s: &str) -> Result<(), Full> {
    let bytes = s.as_bytes();
    let mut run = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let esc: Option<&str> = match b {
            b'"' => Some("\\\""),
            b'\\' => Some("\\\\"),
            b'\n' => Some("\\n"),
            b'\r' => Some("\\r"),
            b'\t' => Some("\\t"),
            0..=0x1F => Some(""),
            _ => None,
        };
        if let Some(e) = esc {
            sink.put(s.get(run..i).unwrap_or(""))?;
            if e.is_empty() {
                let hex = b"0123456789abcdef";
                let hi = hex.get(usize::from(b >> 4)).copied().unwrap_or(b'0');
                let lo = hex.get(usize::from(b & 0xF)).copied().unwrap_or(b'0');
                let tmp = [b'\\', b'u', b'0', b'0', hi, lo];
                sink.put(core::str::from_utf8(&tmp).unwrap_or(""))?;
            } else {
                sink.put(e)?;
            }
            run = i + 1;
        }
    }
    sink.put(s.get(run..).unwrap_or(""))
}

/// A sink that escapes what it receives for use inside a JSON string.
pub struct Escaping<'s> {
    pub inner: &'s mut dyn Sink,
}

impl Sink for Escaping<'_> {
    fn put(&mut self, s: &str) -> Result<(), Full> {
        put_escaped(self.inner, s)
    }
}

/// Streaming JSON writer that tracks commas. Errors are sticky; check
/// [`Writer::finish`]. Supports nesting up to 64 levels, like the reader.
pub struct Writer<'s> {
    sink: &'s mut dyn Sink,
    /// Bit `d` is set when the container at depth `d` already has an element.
    has_item: u64,
    depth: u32,
    /// A key was written; the next value belongs to it and takes no comma.
    after_key: bool,
    err: bool,
}

impl<'s> Writer<'s> {
    pub fn new(sink: &'s mut dyn Sink) -> Self {
        Writer {
            sink,
            has_item: 0,
            depth: 0,
            after_key: false,
            err: false,
        }
    }

    fn put(&mut self, s: &str) {
        if !self.err && self.sink.put(s).is_err() {
            self.err = true;
        }
    }

    fn bit(&self) -> u64 {
        1u64.checked_shl(self.depth).unwrap_or(0)
    }

    /// Comma before a new element, unless it is the first or follows a key.
    fn value_prefix(&mut self) {
        if self.after_key {
            self.after_key = false;
            return;
        }
        if self.has_item & self.bit() != 0 {
            self.put(",");
        }
        self.has_item |= self.bit();
    }

    fn open(&mut self, c: &str) -> &mut Self {
        self.value_prefix();
        self.put(c);
        self.depth = self.depth.saturating_add(1);
        self.has_item &= !self.bit();
        self
    }

    fn close(&mut self, c: &str) -> &mut Self {
        self.put(c);
        self.depth = self.depth.saturating_sub(1);
        self.after_key = false;
        self
    }

    pub fn obj(&mut self) -> &mut Self {
        self.open("{")
    }

    pub fn end_obj(&mut self) -> &mut Self {
        self.close("}")
    }

    pub fn arr(&mut self) -> &mut Self {
        self.open("[")
    }

    pub fn end_arr(&mut self) -> &mut Self {
        self.close("]")
    }

    /// Writes an object key. The next call writes its value.
    pub fn key(&mut self, k: &str) -> &mut Self {
        self.value_prefix();
        if !self.err && put_str(self.sink, k).is_err() {
            self.err = true;
        }
        self.put(":");
        self.after_key = true;
        self
    }

    pub fn str(&mut self, s: &str) -> &mut Self {
        self.value_prefix();
        if !self.err && put_str(self.sink, s).is_err() {
            self.err = true;
        }
        self
    }

    /// Writes a string taken from validated input. Its escapes are already valid.
    pub fn jstr(&mut self, s: JStr<'_>) -> &mut Self {
        self.value_prefix();
        self.put("\"");
        self.put(s.raw());
        self.put("\"");
        self
    }

    pub fn int(&mut self, v: i64) -> &mut Self {
        self.value_prefix();
        if !self.err && sink::put_i64(self.sink, v).is_err() {
            self.err = true;
        }
        self
    }

    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.value_prefix();
        self.put(if v { "true" } else { "false" });
        self
    }

    pub fn null(&mut self) -> &mut Self {
        self.value_prefix();
        self.put("null");
        self
    }

    /// Writes JSON text that is already valid (for example [`Val::raw`]).
    pub fn raw(&mut self, json: &str) -> &mut Self {
        self.value_prefix();
        self.put(json);
        self
    }

    /// Shorthand for `key(k).str(v)`.
    pub fn kv(&mut self, k: &str, v: &str) -> &mut Self {
        self.key(k).str(v)
    }

    /// Writes a string value whose text comes from `f`, escaped as it is written.
    pub fn str_with(&mut self, f: impl FnOnce(&mut dyn Sink) -> Result<(), Full>) -> &mut Self {
        self.value_prefix();
        self.put("\"");
        if !self.err && f(&mut Escaping { inner: &mut *self.sink }).is_err() {
            self.err = true;
        }
        self.put("\"");
        self
    }

    pub fn finish(&self) -> Result<(), Full> {
        if self.err { Err(Full) } else { Ok(()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sink::Buf;
    use std::{
        format,
        string::{String, ToString},
        vec,
        vec::Vec,
    };

    fn ok(s: &str) -> Val<'_> {
        parse(s).unwrap()
    }

    #[test]
    fn parses_and_navigates() {
        let src = r#" {"a": [1, -2.5e1, true, null, "x\u00e9\ud83d\ude00"], "b": {"c": "d"}, "a": 0} "#;
        let v = ok(src);
        assert_eq!(v.kind(), Kind::Object);
        let a: Vec<_> = v.get("a").unwrap().items().collect();
        assert_eq!(a.len(), 5);
        assert_eq!(a[0].as_i64(), Some(1));
        assert_eq!(a[1].raw(), "-2.5e1");
        assert_eq!(a[1].as_i64(), None);
        assert_eq!(a[2].as_bool(), Some(true));
        assert!(a[3].is_null());
        let s = a[4].as_str().unwrap();
        assert!(s.is("xé😀"));
        assert!(!s.is("xé"));
        let mut b = Buf::<16>::new();
        s.decode_into(&mut b).unwrap();
        assert_eq!(b.as_str(), "xé😀");
        assert!(v.path(&["b", "c"]).unwrap().as_str().unwrap().is("d"));
        assert!(!v.str_is("x", "y"));
        assert_eq!(v.members().count(), 3);
        assert_eq!(ok("[]").items().count(), 0);
        assert_eq!(ok("{}").members().count(), 0);
        assert_eq!(ok("[ [] , {} ]").items().count(), 2);
    }

    #[test]
    fn rejects_bad() {
        for bad in [
            "",
            "{",
            "[1,]",
            "01",
            "1.",
            "\"\\x\"",
            "\"\x01\"",
            "nul",
            "{} x",
            "\"\\ud800\"",
            "\"\\udc00\"",
            "-",
            "1e",
            "{\"a\" 1}",
            "{1:2}",
            "[1 2]",
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn depth_limit() {
        let deep: String = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert_eq!(parse(&deep).unwrap_err().kind, ErrorKind::TooDeep);
        let fine: String = "[".repeat(MAX_DEPTH - 1) + &"]".repeat(MAX_DEPTH - 1);
        assert!(parse(&fine).is_ok());
    }

    #[test]
    fn integers() {
        assert_eq!(parse_i64(b"-9223372036854775808"), Some(i64::MIN));
        assert_eq!(parse_i64(b"9223372036854775808"), None);
        assert_eq!(parse_i64(b"-"), None);
        assert_eq!(parse_i64(b"1a"), None);
    }

    #[test]
    fn writer() {
        let mut b = Buf::<256>::new();
        let mut w = Writer::new(&mut b);
        w.obj()
            .kv("s", "q\"\\\n\u{1}")
            .key("n")
            .int(-7)
            .key("a")
            .arr()
            .null()
            .bool(false)
            .obj()
            .end_obj()
            .end_arr();
        w.key("r").raw("[1,2]").end_obj();
        w.finish().unwrap();
        let out = b.as_str();
        assert_eq!(out, r#"{"s":"q\"\\\n\u0001","n":-7,"a":[null,false,{}],"r":[1,2]}"#);
        let v = ok(out);
        assert!(v.str_at("s").unwrap().is("q\"\\\n\u{1}"));
        let mut small = Buf::<4>::new();
        let mut w = Writer::new(&mut small);
        w.obj().kv("long", "value").end_obj();
        assert!(w.finish().is_err());
    }

    #[test]
    fn jstr_round_trip() {
        let v = ok(r#"{"k":"a\"b\u00e9"}"#);
        let mut b = Buf::<64>::new();
        let mut w = Writer::new(&mut b);
        w.obj().key("k").jstr(v.str_at("k").unwrap()).end_obj();
        w.finish().unwrap();
        assert!(ok(b.as_str()).str_is("k", "a\"bé"));
    }
}

#[cfg(kani)]
mod proofs {
    use super::*;

    /// The parser never panics, and accepts only input that the navigation
    /// helpers can walk without going out of bounds.
    #[kani::proof]
    #[kani::unwind(7)]
    fn parse_never_panics() {
        let bytes: [u8; 5] = kani::any();
        let len: usize = kani::any_where(|l| *l <= 5);
        if let Ok(s) = core::str::from_utf8(bytes.get(..len).unwrap_or(&[])) {
            if let Ok(v) = parse(s) {
                assert!(v.raw().len() <= s.len());
                for item in v.items() {
                    assert!(item.raw().len() <= s.len());
                }
            }
        }
    }

    /// Writing any char as a JSON string gives quoted text without raw control bytes.
    #[kani::proof]
    #[kani::unwind(6)]
    fn write_str_escapes_quotes() {
        let c: char = kani::any();
        let mut buf = [0u8; 4];
        let mut out = crate::sink::Buf::<16>::new();
        assert!(put_str(&mut out, c.encode_utf8(&mut buf)).is_ok());
        let s = out.as_str();
        assert!(s.starts_with('"') && s.ends_with('"') && s.len() >= 2);
        assert!(!s.bytes().any(|b| b < 0x20));
    }
}
