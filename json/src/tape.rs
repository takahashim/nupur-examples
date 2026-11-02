//! A prototype: JSON parsed into a tape - a flat array of entries, no Ruby
//! object made - in the style of simdjson's. Stage one of a two-stage parse:
//! everything here is Rust, so it could run with the GVL released or on
//! another thread; stage two (`doc.rs`) makes Ruby values from the tape,
//! all of them or only the ones read.
//!
//! Default options only (no comments, no NaN, no trailing comma, duplicate
//! keys kept as they come); a malformed text is an `Err` with a short
//! message.

/// One entry of the tape. A container's entry holds its length and the
/// index past its last descendant, so a reader skips it in one step; an
/// object's entries are its keys and values, alternating.
#[derive(Clone, Copy, Debug)]
pub enum Entry {
    Null,
    True,
    False,
    Int(i64),
    Float(f64),
    /// An integer past an `i64`: its decimal digits in `strings`.
    Big { off: u32, len: u32 },
    /// A string's decoded bytes in `strings`, valid UTF-8.
    Str { off: u32, len: u32 },
    Array { len: u32, end: u32 },
    Object { len: u32, end: u32 },
}

pub struct Tape {
    pub entries: Vec<Entry>,
    pub strings: Vec<u8>,
}

impl Tape {
    pub fn bytes(&self, off: u32, len: u32) -> &[u8] {
        let (o, l) = (off as usize, len as usize);
        self.strings.get(o..o + l).unwrap_or_default()
    }

    /// Bytes the tape holds, for the GC's accounting.
    pub fn heap_size(&self) -> usize {
        self.entries.capacity() * core::mem::size_of::<Entry>() + self.strings.capacity()
    }
}

pub struct ParseError(pub &'static str);

const MAX_DEPTH: u32 = 10_000;

const STRING_END: nupur::bytes::ByteSet = nupur::bytes::ByteSet::new(0x20, b"\"\\", false);

struct Builder<'a> {
    s: &'a [u8],
    pos: usize,
    tape: Tape,
    stack_low: fn() -> bool,
}

/// Parse `s` (valid UTF-8, checked by the caller) into a tape.
pub fn parse(s: &[u8], stack_low: fn() -> bool) -> Result<Tape, ParseError> {
    let mut b = Builder {
        s,
        pos: 0,
        tape: Tape {
            entries: Vec::new(),
            strings: Vec::new(),
        },
        stack_low,
    };
    /* A guess from the size, so most documents never regrow. */
    b.tape
        .entries
        .try_reserve(s.len() / 6 + 16)
        .map_err(|_| ParseError("out of memory"))?;
    b.tape
        .strings
        .try_reserve(s.len() / 2 + 16)
        .map_err(|_| ParseError("out of memory"))?;
    b.ws();
    b.value(0)?;
    b.ws();
    if b.pos != s.len() {
        return Err(ParseError("unexpected token at end of stream"));
    }
    Ok(b.tape)
}

impl Builder<'_> {
    #[inline(always)]
    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    #[inline(always)]
    fn ws(&mut self) {
        let s = self.s;
        let mut i = self.pos;
        loop {
            match s.get(i) {
                Some(b' ') => {
                    i += 1;
                    while let Some(chunk) = s.get(i..i + 8) {
                        let mut w = [0u8; 8];
                        w.copy_from_slice(chunk);
                        let x = u64::from_le_bytes(w) ^ 0x2020_2020_2020_2020;
                        if x == 0 {
                            i += 8;
                            continue;
                        }
                        i += (x.trailing_zeros() / 8) as usize;
                        break;
                    }
                }
                Some(b'\n' | b'\t' | b'\r') => i += 1,
                _ => break,
            }
        }
        self.pos = i;
    }

    fn push(&mut self, e: Entry) -> Result<usize, ParseError> {
        self.tape
            .entries
            .try_reserve(1)
            .map_err(|_| ParseError("out of memory"))?;
        self.tape.entries.push(e);
        Ok(self.tape.entries.len() - 1)
    }

    fn value(&mut self, depth: u32) -> Result<(), ParseError> {
        match self.peek() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => {
                let (off, len) = self.string()?;
                self.push(Entry::Str { off, len }).map(|_| ())
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b't') => self.word(b"true", Entry::True),
            Some(b'f') => self.word(b"false", Entry::False),
            Some(b'n') => self.word(b"null", Entry::Null),
            None => Err(ParseError("unexpected end of input")),
            Some(_) => Err(ParseError("unexpected character")),
        }
    }

    fn word(&mut self, w: &[u8], e: Entry) -> Result<(), ParseError> {
        if self.s.get(self.pos..self.pos + w.len()) != Some(w) {
            return Err(ParseError("unexpected token"));
        }
        self.pos += w.len();
        self.push(e).map(|_| ())
    }

    fn enter(&self, depth: u32) -> Result<(), ParseError> {
        if depth > MAX_DEPTH || (depth % 8 == 0 && (self.stack_low)()) {
            return Err(ParseError("nesting too deep"));
        }
        Ok(())
    }

    fn array(&mut self, depth: u32) -> Result<(), ParseError> {
        self.enter(depth)?;
        self.pos += 1;
        let at = self.push(Entry::Array { len: 0, end: 0 })?;
        let mut len: u32 = 0;
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
        } else {
            loop {
                self.ws();
                self.value(depth)?;
                len += 1;
                self.ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b']') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(ParseError("expected ',' or ']'")),
                }
            }
        }
        let end = self.tape.entries.len() as u32;
        self.tape.entries[at] = Entry::Array { len, end };
        Ok(())
    }

    fn object(&mut self, depth: u32) -> Result<(), ParseError> {
        self.enter(depth)?;
        self.pos += 1;
        let at = self.push(Entry::Object { len: 0, end: 0 })?;
        let mut len: u32 = 0;
        self.ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
        } else {
            loop {
                self.ws();
                if self.peek() != Some(b'"') {
                    return Err(ParseError("expected object key"));
                }
                let (off, l) = self.string()?;
                self.push(Entry::Str { off, len: l })?;
                self.ws();
                if self.peek() != Some(b':') {
                    return Err(ParseError("expected ':'"));
                }
                self.pos += 1;
                self.ws();
                self.value(depth)?;
                len += 1;
                self.ws();
                match self.peek() {
                    Some(b',') => self.pos += 1,
                    Some(b'}') => {
                        self.pos += 1;
                        break;
                    }
                    _ => return Err(ParseError("expected ',' or '}'")),
                }
            }
        }
        let end = self.tape.entries.len() as u32;
        self.tape.entries[at] = Entry::Object { len, end };
        Ok(())
    }

    /// The string at the cursor, decoded onto the end of `strings`.
    fn string(&mut self) -> Result<(u32, u32), ParseError> {
        self.pos += 1;
        let out = &mut self.tape.strings;
        let off = out.len();
        let s = self.s;
        let mut i = self.pos;
        loop {
            let run_end = nupur::bytes::find(s, i, &STRING_END);
            let run = s.get(i..run_end).unwrap_or_default();
            out.try_reserve(run.len() + 4)
                .map_err(|_| ParseError("out of memory"))?;
            out.extend_from_slice(run);
            i = run_end;
            match s.get(i) {
                Some(b'"') => {
                    i += 1;
                    break;
                }
                Some(b'\\') => {
                    let c = match s.get(i + 1) {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            let (c, used) = unicode(s, i)?;
                            i += used;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                            continue;
                        }
                        _ => return Err(ParseError("invalid escape")),
                    };
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                    i += 2;
                }
                None => return Err(ParseError("unterminated string")),
                Some(_) => return Err(ParseError("control character in string")),
            }
        }
        self.pos = i;
        let len = out.len() - off;
        Ok((off as u32, len as u32))
    }

    fn number(&mut self) -> Result<(), ParseError> {
        let s = self.s;
        let start = self.pos;
        let mut i = self.pos;
        let negative = s.get(i) == Some(&b'-');
        if negative {
            i += 1;
        }
        let mut mantissa: u64 = 0;
        let digits = |i: &mut usize, acc: &mut u64| {
            let from = *i;
            while let Some(&d) = s.get(*i) {
                if !d.is_ascii_digit() {
                    break;
                }
                *acc = acc.wrapping_mul(10).wrapping_add(u64::from(d - b'0'));
                *i += 1;
            }
            *i - from
        };
        let int_start = i;
        let mut nd = digits(&mut i, &mut mantissa);
        if nd == 0 || (nd > 1 && s.get(int_start) == Some(&b'0')) {
            return Err(ParseError("invalid number"));
        }
        let mut integer = true;
        let mut point = None;
        if s.get(i) == Some(&b'.') {
            integer = false;
            point = Some(nd);
            i += 1;
            let f = digits(&mut i, &mut mantissa);
            if f == 0 {
                return Err(ParseError("invalid number"));
            }
            nd += f;
        }
        let mut exponent: i64 = 0;
        if matches!(s.get(i), Some(b'e' | b'E')) {
            integer = false;
            i += 1;
            let neg_e = s.get(i) == Some(&b'-');
            if matches!(s.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            let mut abs: u64 = 0;
            let n = digits(&mut i, &mut abs);
            if n == 0 {
                return Err(ParseError("invalid number"));
            }
            exponent = if n >= 20 || abs > i64::MAX as u64 {
                if neg_e { i64::from(i32::MIN) } else { i64::from(i32::MAX) }
            } else if neg_e {
                -(abs as i64)
            } else {
                abs as i64
            };
        }
        self.pos = i;
        let text = &s[start..i];
        if integer {
            if nd <= 18 {
                let n = mantissa as i64;
                return self.push(Entry::Int(if negative { -n } else { n })).map(|_| ());
            }
            let off = self.tape.strings.len() as u32;
            self.tape.strings.extend_from_slice(text);
            return self
                .push(Entry::Big { off, len: text.len() as u32 })
                .map(|_| ());
        }
        if let Some(p) = point {
            exponent -= (nd - p) as i64;
        }
        let ndi = nd as i64;
        let d = if exponent >= i64::from(i32::MAX) {
            if negative { f64::NEG_INFINITY } else { f64::INFINITY }
        } else if exponent <= i64::from(i32::MIN) || (nd <= 18 && ndi + exponent < -324) {
            if negative { -0.0 } else { 0.0 }
        } else if nd > 18 || ndi + exponent < -307 {
            core::str::from_utf8(text)
                .ok()
                .and_then(|t| t.parse::<f64>().ok())
                .ok_or(ParseError("invalid number"))?
        } else {
            crate::eisel_lemire::s2d(exponent, mantissa, negative)
        };
        self.push(Entry::Float(d)).map(|_| ())
    }
}

/// `\uXXXX` at `i` (a surrogate in a pair): the character and the bytes
/// it took.
fn unicode(s: &[u8], i: usize) -> Result<(char, usize), ParseError> {
    let hex = |at: usize| -> Option<u32> {
        let h = s.get(at..at + 4)?;
        let mut n = 0u32;
        for &b in h {
            n = n * 16 + char::from(b).to_digit(16)?;
        }
        Some(n)
    };
    let u = hex(i + 2).ok_or(ParseError("invalid unicode escape"))?;
    match u {
        0xd800..=0xdbff => {
            if s.get(i + 6..i + 8) != Some(b"\\u") {
                return Err(ParseError("incomplete surrogate pair"));
            }
            let lo = hex(i + 8).ok_or(ParseError("invalid unicode escape"))?;
            if !(0xdc00..=0xdfff).contains(&lo) {
                return Err(ParseError("incomplete surrogate pair"));
            }
            let c = 0x10000 + ((u - 0xd800) << 10) + (lo - 0xdc00);
            Ok((char::from_u32(c).unwrap_or('\u{fffd}'), 12))
        }
        0xdc00..=0xdfff => Err(ParseError("unpaired trailing surrogate")),
        _ => Ok((char::from_u32(u).unwrap_or('\u{fffd}'), 6)),
    }
}
