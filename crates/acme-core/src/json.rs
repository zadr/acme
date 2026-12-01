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

/// The input of a parse: its bytes, and the same text as `&str` when the
/// caller passed a `&str` (then no UTF-8 check is needed to get text back).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Src<'a> {
    bytes: &'a [u8],
    text: Option<&'a str>,
}

impl<'a> Src<'a> {
    fn bytes(&self, a: usize, b: usize) -> &'a [u8] {
        self.bytes.get(a..b).unwrap_or(&[])
    }

    /// Text of `a..b`. Both ends are at ASCII bytes of valid input, so this
    /// never fails for ranges the parser hands out.
    fn text(&self, a: usize, b: usize) -> &'a str {
        match self.text {
            Some(t) => t.get(a..b).unwrap_or(""),
            None => core::str::from_utf8(self.bytes(a, b)).unwrap_or(""),
        }
    }
}

/// A validated JSON value inside some input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Val<'a> {
    src: Src<'a>,
    start: usize,
    end: usize,
    kind: Kind,
}

/// A JSON string, still escaped. Compare and decode without allocating.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JStr<'a> {
    src: Src<'a>,
    /// The text between the quotes.
    start: usize,
    end: usize,
}

/// Checks `src` and returns its top-level value.
pub fn parse(src: &str) -> Result<Val<'_>, Error> {
    parse_src(Src {
        bytes: src.as_bytes(),
        text: Some(src),
    })
}

/// Checks `src` (including that strings are valid UTF-8) and returns its top-level value.
pub fn parse_bytes(src: &[u8]) -> Result<Val<'_>, Error> {
    parse_src(Src { bytes: src, text: None })
}

fn parse_src(src: Src<'_>) -> Result<Val<'_>, Error> {
    let mut p = Parser { s: src.bytes, i: 0 };
    p.ws();
    let (start, kind) = (p.i, p.value()?);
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

    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.i += 1;
        }
    }

    /// Checks one JSON value (with everything nested in it) and returns its kind.
    ///
    /// One flat state machine that looks at one byte per step, with an
    /// explicit stack: bit `d` of `objects` is set when the open container at
    /// depth `d` is an object. No recursion and no inner loops, which keeps
    /// it cheap for the Kani model checker. The results (including error
    /// kinds and offsets) are the same as a recursive-descent parser's; the
    /// `json_equiv` fuzz target checks this against one.
    fn value(&mut self) -> Result<Kind, Error> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum State {
            /// A value starts here (after optional whitespace).
            Value,
            /// Just after `[`: a value or `]`.
            ArrayFirst,
            /// Just after `{`: a key or `}`.
            ObjectFirst,
            /// A key starts here.
            Key,
            /// After a key: `:`.
            Colon,
            /// After a value inside a container: `,` or the closing bracket.
            AfterValue,
            /// Inside `null`, `true` or `false`.
            Literal,
            /// Inside a string.
            Str,
            /// After `\` in a string.
            Escape,
            /// Reading the 4 hex digits of `\u`.
            Hex,
            /// After a high surrogate: `\` must follow.
            SurrogateSlash,
            /// After a high surrogate and `\`: `u` must follow.
            SurrogateU,
            /// Reading continuation bytes of a UTF-8 character.
            Utf8,
            /// After `-` in a number.
            NumSign,
            /// Integer digits.
            NumInt,
            /// After `.`: a digit must follow.
            NumFracFirst,
            NumFrac,
            /// After `e`: a sign or digit must follow.
            NumExpSign,
            /// After the exponent sign: a digit must follow.
            NumExpFirst,
            NumExp,
        }
        const WORDS: [&[u8]; 3] = [b"null", b"true", b"false"];
        let mut objects: u64 = 0;
        let mut depth: usize = 0;
        let mut state = State::Value;
        // Literal: which word, how many bytes matched, its kind.
        let (mut word, mut matched, mut word_kind) = (0usize, 0usize, Kind::Null);
        // String: whether it is an object key.
        let mut key = false;
        // `\u` escape: digits left, value so far, whether this is the low half.
        let (mut hex_left, mut hex_v, mut hex_low) = (0u8, 0u32, false);
        // UTF-8: where the character starts, bytes left, range of the next byte.
        let (mut lead_at, mut utf_left, mut utf_lo, mut utf_hi) = (0usize, 0u8, 0u8, 0u8);
        // Number: where the integer part starts, whether it starts with `0`, digits.
        let (mut int_start, mut int_zero, mut int_n) = (0usize, false, 0usize);
        // A fixed number of steps; once `out` is set the rest do nothing. A
        // loop that exits on a data-dependent condition (or returns early)
        // makes every later step's path condition larger for the verifier.
        // Each step either reads a byte or is followed by one that does (or
        // ends), so `2 * remaining + 2` steps are enough.
        let steps = 2 * self.s.len().saturating_sub(self.i) + 3;
        let mut out: Option<Result<Kind, Error>> = None;
        for _ in 0..steps {
            if out.is_some() {
                continue;
            }
            let at = self.i;
            let c = self.peek();
            let ws = matches!(c, Some(b' ' | b'\t' | b'\n' | b'\r'));
            let digit = matches!(c, Some(b'0'..=b'9'));
            let mut consume = true;
            // A finished scalar or a container that just closed.
            let mut done: Option<Kind> = None;
            let mut closed = false;
            let mut fail: Option<(ErrorKind, usize)> = None;
            match state {
                State::Value if ws => {}
                State::Value if depth >= MAX_DEPTH => fail = Some((ErrorKind::TooDeep, at)),
                State::Value => match c {
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                    Some(b @ (b'n' | b't' | b'f')) => {
                        (word, word_kind) = match b {
                            b'n' => (0, Kind::Null),
                            b't' => (1, Kind::Bool),
                            _ => (2, Kind::Bool),
                        };
                        matched = 1;
                        state = State::Literal;
                    }
                    Some(b'"') => {
                        key = false;
                        state = State::Str;
                    }
                    Some(b'-') => state = State::NumSign,
                    Some(b'0'..=b'9') => {
                        (int_start, int_zero, int_n) = (at, c == Some(b'0'), 1);
                        state = State::NumInt;
                    }
                    Some(b'[') => {
                        objects &= !(1u64 << depth);
                        depth += 1;
                        state = State::ArrayFirst;
                    }
                    Some(b'{') => {
                        objects |= 1u64 << depth;
                        depth += 1;
                        state = State::ObjectFirst;
                    }
                    Some(_) => fail = Some((ErrorKind::UnexpectedByte, at)),
                },
                State::ArrayFirst if ws => {}
                State::ArrayFirst => {
                    if c == Some(b']') {
                        closed = true;
                    } else {
                        consume = false;
                        state = State::Value;
                    }
                }
                State::ObjectFirst if ws => {}
                State::ObjectFirst => {
                    if c == Some(b'}') {
                        closed = true;
                    } else {
                        consume = false;
                        state = State::Key;
                    }
                }
                State::Key if ws => {}
                State::Key => match c {
                    Some(b'"') => {
                        key = true;
                        state = State::Str;
                    }
                    Some(_) => fail = Some((ErrorKind::UnexpectedByte, at)),
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                },
                State::Colon if ws => {}
                State::Colon => match c {
                    Some(b':') => state = State::Value,
                    Some(_) => fail = Some((ErrorKind::UnexpectedByte, at)),
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                },
                State::AfterValue if ws => {}
                State::AfterValue => {
                    let in_object = objects & (1u64 << (depth - 1)) != 0;
                    match (c, in_object) {
                        (None, _) => fail = Some((ErrorKind::UnexpectedEnd, at)),
                        (Some(b','), false) => state = State::Value,
                        (Some(b','), true) => state = State::Key,
                        (Some(b']'), false) | (Some(b'}'), true) => closed = true,
                        _ => fail = Some((ErrorKind::UnexpectedByte, at)),
                    }
                }
                State::Literal => {
                    let w = WORDS.get(word).copied().unwrap_or(b"");
                    match c {
                        None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                        Some(b) if w.get(matched) == Some(&b) => {
                            matched += 1;
                            if matched == w.len() {
                                done = Some(word_kind);
                            }
                        }
                        Some(_) => fail = Some((ErrorKind::UnexpectedByte, at)),
                    }
                }
                State::Str => match c {
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                    Some(b'"') => {
                        if key {
                            state = State::Colon;
                        } else {
                            done = Some(Kind::String);
                        }
                    }
                    Some(b'\\') => state = State::Escape,
                    Some(0..=0x1F) => fail = Some((ErrorKind::UnexpectedByte, at)),
                    Some(lead @ 0x80..=0xFF) => {
                        // RFC 3629: no overlong forms, no surrogates, nothing
                        // above U+10FFFF.
                        (utf_left, utf_lo, utf_hi) = match lead {
                            0xC2..=0xDF => (1, 0x80, 0xBF),
                            0xE0 => (2, 0xA0, 0xBF),
                            0xE1..=0xEC | 0xEE..=0xEF => (2, 0x80, 0xBF),
                            0xED => (2, 0x80, 0x9F),
                            0xF0 => (3, 0x90, 0xBF),
                            0xF1..=0xF3 => (3, 0x80, 0xBF),
                            0xF4 => (3, 0x80, 0x8F),
                            _ => {
                                fail = Some((ErrorKind::InvalidUnicode, at));
                                (0, 0, 0)
                            }
                        };
                        lead_at = at;
                        state = State::Utf8;
                    }
                    Some(_) => {}
                },
                State::Utf8 => match c {
                    Some(b) if utf_lo <= b && b <= utf_hi => {
                        (utf_lo, utf_hi) = (0x80, 0xBF);
                        utf_left -= 1;
                        if utf_left == 0 {
                            state = State::Str;
                        }
                    }
                    _ => fail = Some((ErrorKind::InvalidUnicode, lead_at)),
                },
                State::Escape => match c {
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                    Some(b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't') => state = State::Str,
                    Some(b'u') => {
                        (hex_left, hex_v, hex_low) = (4, 0, false);
                        state = State::Hex;
                    }
                    Some(_) => fail = Some((ErrorKind::InvalidEscape, at + 1)),
                },
                State::Hex => match c.map(hex_digit) {
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                    Some(None) => fail = Some((ErrorKind::InvalidEscape, at + 1)),
                    Some(Some(d)) => {
                        hex_v = (hex_v << 4) | d;
                        hex_left -= 1;
                        let high = (0xD800..0xDC00).contains(&hex_v);
                        let low = (0xDC00..0xE000).contains(&hex_v);
                        if hex_left > 0 {
                            // More digits to come.
                        } else if !hex_low && high {
                            state = State::SurrogateSlash;
                        } else if hex_low != low {
                            // A lone low surrogate, or no low one after a high one.
                            fail = Some((ErrorKind::InvalidUnicode, at + 1));
                        } else {
                            state = State::Str;
                        }
                    }
                },
                State::SurrogateSlash => match c {
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                    Some(b'\\') => state = State::SurrogateU,
                    Some(_) => fail = Some((ErrorKind::InvalidUnicode, at + 1)),
                },
                State::SurrogateU => match c {
                    None => fail = Some((ErrorKind::UnexpectedEnd, at)),
                    Some(b'u') => {
                        (hex_left, hex_v, hex_low) = (4, 0, true);
                        state = State::Hex;
                    }
                    Some(_) => fail = Some((ErrorKind::InvalidUnicode, at + 1)),
                },
                State::NumSign if !digit => fail = Some((ErrorKind::InvalidNumber, at)),
                State::NumSign => {
                    (int_start, int_zero, int_n) = (at, c == Some(b'0'), 1);
                    state = State::NumInt;
                }
                State::NumInt if digit => int_n += 1,
                State::NumInt if int_n > 1 && int_zero => fail = Some((ErrorKind::InvalidNumber, int_start)),
                State::NumInt => match c {
                    Some(b'.') => state = State::NumFracFirst,
                    Some(b'e' | b'E') => state = State::NumExpSign,
                    _ => {
                        consume = false;
                        done = Some(Kind::Number);
                    }
                },
                State::NumFracFirst if !digit => fail = Some((ErrorKind::InvalidNumber, at)),
                State::NumFracFirst => state = State::NumFrac,
                State::NumFrac if digit => {}
                State::NumFrac => match c {
                    Some(b'e' | b'E') => state = State::NumExpSign,
                    _ => {
                        consume = false;
                        done = Some(Kind::Number);
                    }
                },
                State::NumExpSign => match c {
                    Some(b'+' | b'-') => state = State::NumExpFirst,
                    _ if digit => state = State::NumExp,
                    _ => fail = Some((ErrorKind::InvalidNumber, at)),
                },
                State::NumExpFirst if !digit => fail = Some((ErrorKind::InvalidNumber, at)),
                State::NumExpFirst => state = State::NumExp,
                State::NumExp if digit => {}
                State::NumExp => {
                    consume = false;
                    done = Some(Kind::Number);
                }
            }
            if let Some((kind, offset)) = fail {
                out = Some(Err(Error { kind, offset }));
            } else {
                if consume {
                    self.i += 1;
                }
                if closed {
                    depth -= 1;
                    done = Some(if objects & (1u64 << depth) != 0 {
                        Kind::Object
                    } else {
                        Kind::Array
                    });
                }
                if let Some(kind) = done {
                    if depth == 0 {
                        out = Some(Ok(kind));
                    }
                    state = State::AfterValue;
                }
            }
        }
        // Not reached: `steps` is always enough.
        out.unwrap_or(Err(Error {
            kind: ErrorKind::UnexpectedEnd,
            offset: self.i,
        }))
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
///
/// Reads digits from the right: value = digit × power + value-so-far, with the
/// same power table the writer ([`crate::sink::put_i64`]) uses. The result is
/// the same as the usual multiply-by-ten loop. The order matches how the writer
/// splits a number, which lets Kani prove the round trip one digit at a time.
pub fn parse_i64(b: &[u8]) -> Option<i64> {
    let (neg, digits) = match b.first() {
        Some(b'-') => (true, b.get(1..)?),
        _ => (false, b),
    };
    if digits.is_empty() {
        return None;
    }
    let powers = &crate::sink::POWERS;
    let mut mag: u64 = 0;
    for (j, &c) in digits.iter().rev().enumerate() {
        if !c.is_ascii_digit() {
            return None;
        }
        let d = u64::from(c - b'0');
        match powers.len().checked_sub(j + 1).and_then(|k| powers.get(k)) {
            Some(&p) => mag = d.checked_mul(p)?.checked_add(mag)?,
            // More than 20 digits: only leading zeros are allowed there.
            None if d == 0 => {}
            None => return None,
        }
    }
    if neg {
        if mag > 1u64 << 63 {
            return None;
        }
        Some(0i64.wrapping_sub_unsigned(mag))
    } else {
        i64::try_from(mag).ok()
    }
}

// ---------- navigation over validated input ----------

/// Index just past the value that starts at `i` (after whitespace). Input must be valid.
///
/// One loop with no inner loops, which keeps it cheap for the Kani model
/// checker. Strings, arrays and objects end after their closing quote or
/// bracket (brackets inside strings do not count); other values end at the
/// next delimiter.
fn skip_value(s: &[u8], i: usize) -> usize {
    let mut i = skip_ws(s, i);
    let scalar = !matches!(s.get(i), Some(b'"' | b'[' | b'{'));
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut done = false;
    while !done {
        match s.get(i).copied() {
            None => done = true,
            Some(b) if scalar => {
                if matches!(b, b',' | b']' | b'}' | b' ' | b'\t' | b'\n' | b'\r') {
                    done = true;
                } else {
                    i += 1;
                }
            }
            Some(b) => {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_string = false;
                        done = depth == 0;
                    }
                } else {
                    match b {
                        b'"' => in_string = true,
                        b'[' | b'{' => depth += 1,
                        b']' | b'}' => {
                            depth = depth.saturating_sub(1);
                            done = depth == 0;
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
        }
    }
    i
}

fn skip_ws(s: &[u8], mut i: usize) -> usize {
    while let Some(b' ' | b'\t' | b'\n' | b'\r') = s.get(i) {
        i += 1;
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
    fn at(src: Src<'a>, i: usize) -> Val<'a> {
        let s = src.bytes;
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
        self.src.text(self.start, self.end)
    }

    /// The value's JSON bytes, exactly as in the input.
    pub fn raw_bytes(&self) -> &'a [u8] {
        self.src.bytes(self.start, self.end)
    }

    pub fn is_null(&self) -> bool {
        self.kind == Kind::Null
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.kind {
            Kind::Bool => Some(self.raw_bytes() == b"true"),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        if self.kind != Kind::Number {
            return None;
        }
        parse_i64(self.raw_bytes())
    }

    pub fn as_str(&self) -> Option<JStr<'a>> {
        if self.kind != Kind::String {
            return None;
        }
        Some(JStr {
            src: self.src,
            start: self.start + 1,
            end: self.end.saturating_sub(1),
        })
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
    src: Src<'a>,
    pos: usize,
    end: usize,
}

impl<'a> Iterator for Items<'a> {
    type Item = Val<'a>;

    fn next(&mut self) -> Option<Val<'a>> {
        let s = self.src.bytes;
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
    src: Src<'a>,
    pos: usize,
    end: usize,
}

impl<'a> Iterator for Members<'a> {
    type Item = (JStr<'a>, Val<'a>);

    fn next(&mut self) -> Option<(JStr<'a>, Val<'a>)> {
        let s = self.src.bytes;
        let i = skip_ws(s, self.pos);
        if i + 1 >= self.end || s.get(i) != Some(&b'"') {
            self.pos = self.end;
            return None;
        }
        let key_end = skip_value(s, i);
        let key = JStr {
            src: self.src,
            start: i + 1,
            end: key_end.saturating_sub(1),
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

/// Decodes UTF-8 at the start of `b` (input the parser already checked).
fn utf8_at(b: &[u8]) -> Option<(char, usize)> {
    let lead = *b.first()?;
    let cont = |k: usize| b.get(k).map(|x| u32::from(x & 0x3F));
    let (code, len) = match lead {
        0x00..=0x7F => (u32::from(lead), 1),
        0xC0..=0xDF => ((u32::from(lead & 0x1F) << 6) | cont(1)?, 2),
        0xE0..=0xEF => ((u32::from(lead & 0x0F) << 12) | (cont(1)? << 6) | cont(2)?, 3),
        _ => (
            (u32::from(lead & 0x07) << 18) | (cont(1)? << 12) | (cont(2)? << 6) | cont(3)?,
            4,
        ),
    };
    Some((char::from_u32(code)?, len))
}

/// Decodes the escapes of a validated JSON string, one char at a time.
pub struct Chars<'a> {
    b: &'a [u8],
    i: usize,
}

impl Iterator for Chars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        let b = *self.b.get(self.i)?;
        if b != b'\\' {
            let (c, len) = utf8_at(self.b.get(self.i..)?)?;
            self.i += len;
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
        self.src.text(self.start, self.end)
    }

    /// The bytes between the quotes, still escaped.
    pub fn raw_bytes(&self) -> &'a [u8] {
        self.src.bytes(self.start, self.end)
    }

    fn has_escapes(&self) -> bool {
        self.raw_bytes().contains(&b'\\')
    }

    /// The text without escapes, when it has none.
    pub fn plain(&self) -> Option<&'a str> {
        if self.has_escapes() { None } else { Some(self.raw()) }
    }

    pub fn chars(&self) -> Chars<'a> {
        Chars {
            b: self.raw_bytes(),
            i: 0,
        }
    }

    /// Compares the decoded text with `want`.
    pub fn is(&self, want: &str) -> bool {
        if self.has_escapes() {
            self.chars().eq(want.chars())
        } else {
            self.raw_bytes() == want.as_bytes()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.start >= self.end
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
                // `\u00XX`. The digits are one-byte slices of an ASCII string.
                const HEX: &str = "0123456789abcdef";
                let (hi, lo) = (usize::from(b >> 4), usize::from(b & 0xF));
                sink.put("\\u00")?;
                sink.put(HEX.get(hi..hi + 1).unwrap_or("0"))?;
                sink.put(HEX.get(lo..lo + 1).unwrap_or("0"))?;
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
    fn bytes_and_utf8() {
        let src = "{\"k\":\"héllo 😀\",\"n\":[1,true]}";
        let a = parse(src).unwrap();
        let b = parse_bytes(src.as_bytes()).unwrap();
        assert_eq!(a.raw(), b.raw());
        assert!(b.str_is("k", "héllo 😀"));
        assert_eq!(b.get("n").unwrap().items().count(), 2);
        let mut out = Buf::<64>::new();
        b.str_at("k").unwrap().decode_into(&mut out).unwrap();
        assert_eq!(out.as_str(), "héllo 😀");
        // Invalid UTF-8 inside strings is rejected; outside strings any non-ASCII byte is.
        for bad in [
            &b"\"\xff\""[..],
            b"\"\xc0\xaf\"",         // overlong
            b"\"\xed\xa0\x80\"",     // surrogate
            b"\"\xf4\x90\x80\x80\"", // above U+10FFFF
            b"\"\xe2\x82\"",         // cut short
            b"\xc3\xa9",             // outside a string
        ] {
            assert!(parse_bytes(bad).is_err(), "{bad:?}");
        }
        for good in [
            &b"\"\xc3\xa9\""[..],
            b"\"\xe2\x82\xac\"",
            b"\"\xf0\x9f\x98\x80\"",
            b"\"\xef\xbf\xbf\"",
        ] {
            assert!(parse_bytes(good).is_ok(), "{good:?}");
        }
    }

    /// `parse_bytes` accepts exactly the valid JSON texts that are valid UTF-8.
    #[test]
    fn parse_bytes_agrees_with_std_utf8() {
        let mut seeds: std::vec::Vec<std::vec::Vec<u8>> = std::vec::Vec::new();
        for b0 in [
            0x22u8, 0x41, 0x5c, 0x7f, 0x80, 0xbf, 0xc2, 0xdf, 0xe0, 0xed, 0xef, 0xf0, 0xf4, 0xf5, 0xff,
        ] {
            for b1 in [0x80u8, 0x8f, 0x90, 0x9f, 0xa0, 0xbf, 0xc0, 0x41] {
                for b2 in [0x80u8, 0xbf, 0x22, 0x41] {
                    seeds.push(std::vec![b'"', b0, b1, b2, b'"']);
                    seeds.push(std::vec![b'"', b0, b1, b2, 0x80, b'"']);
                }
            }
        }
        for v in &seeds {
            let ours = parse_bytes(v).is_ok();
            let std_way = core::str::from_utf8(v).ok().is_some_and(|t| parse(t).is_ok());
            assert_eq!(ours, std_way, "{v:x?}");
        }
    }

    #[test]
    fn depth_limit() {
        let deep: String = "[".repeat(MAX_DEPTH + 1) + &"]".repeat(MAX_DEPTH + 1);
        assert_eq!(parse(&deep).unwrap_err().kind, ErrorKind::TooDeep);
        let fine: String = "[".repeat(MAX_DEPTH - 1) + &"]".repeat(MAX_DEPTH - 1);
        assert!(parse(&fine).is_ok());
    }

    /// Same answers as the standard library on tricky inputs and a wide spread of values.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "200,000 values are too slow in Miri; the other tests cover the same code"
    )]
    fn parse_i64_matches_std() {
        let fixed: [&[u8]; 16] = [
            b"0",
            b"-0",
            b"00012",
            b"-00012",
            b"9223372036854775807",
            b"9223372036854775808",
            b"-9223372036854775808",
            b"-9223372036854775809",
            b"99999999999999999999",
            b"18446744073709551615",
            b"18446744073709551616",
            b"000000000000000000000000001",
            b"1a",
            b"",
            b"-",
            b"+1",
        ];
        for f in fixed {
            let std_way = core::str::from_utf8(f)
                .ok()
                .filter(|t| !t.starts_with('+'))
                .and_then(|t| t.parse::<i64>().ok());
            assert_eq!(parse_i64(f), std_way, "{:?}", core::str::from_utf8(f));
        }
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            for v in [x as i64, (x >> (x % 64)) as i64, -((x >> (x % 64)) as i64)] {
                let t = std::format!("{v}");
                assert_eq!(parse_i64(t.as_bytes()), Some(v));
            }
        }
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
    #[kani::unwind(14)]
    fn parse_never_panics() {
        // Any bytes, not only valid UTF-8: `parse_bytes` must reject the rest.
        let bytes: [u8; 5] = kani::any();
        let len: usize = kani::any_where(|l| *l <= 5);
        let input = bytes.get(..len).unwrap_or(&[]);
        if let Ok(v) = parse_bytes(input) {
            assert!(v.raw_bytes().len() <= input.len());
            for item in v.items() {
                assert!(item.raw_bytes().len() <= input.len());
            }
        }
    }

    /// Writing any char as a JSON string gives quoted text without raw control bytes.
    #[kani::proof]
    #[kani::unwind(10)]
    fn write_str_escapes_quotes() {
        let c: char = kani::any();
        let mut buf = [0u8; 4];
        let mut out = crate::sink::Buf::<16>::new();
        assert!(put_str(&mut out, c.encode_utf8(&mut buf)).is_ok());
        let s = out.as_bytes();
        assert!(s.first() == Some(&b'"') && s.last() == Some(&b'"') && s.len() >= 2);
        assert!(!s.iter().any(|b| *b < 0x20));
    }
}
