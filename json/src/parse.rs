//! `NupurJSON.parse`: JSON text as Ruby values - Hash, Array, String,
//! Integer (a Bignum past an `i64`), Float, `true`, `false`, `nil` - as the
//! json gem (3.1.0) parses it, under the options it takes that run none of
//! the caller's Ruby. Nothing here calls a method: the values are built
//! through Nupur, a Hash's keys interned and frozen as the json gem's are.
//!
//! One departure, deliberate: the json gem passes bytes that are not UTF-8
//! inside a string through as they are, and answers a String that is not
//! valid in its own encoding. Here the whole text is checked as UTF-8 first,
//! and text that is not is a `ParserError`.

use nupur::rb::{prelude::*, Error, RHash, Ruby, Value};

use crate::errors::{nesting_error, no_memory, parser_error};

/// The parser's options, as the json gem's `Parser` reads them.
pub struct Options {
    /// 0 is no limit, as in the json gem - but see [`HARD_DEPTH`].
    pub max_nesting: u64,
    pub allow_nan: bool,
    pub allow_trailing_comma: bool,
    pub allow_comments: bool,
    pub allow_control_characters: bool,
    pub allow_invalid_escape: bool,
    pub allow_duplicate_key: bool,
    pub symbolize_names: bool,
    pub freeze: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            max_nesting: 100,
            allow_nan: false,
            allow_trailing_comma: false,
            allow_comments: false,
            allow_control_characters: false,
            allow_invalid_escape: false,
            allow_duplicate_key: false,
            symbolize_names: false,
            freeze: false,
        }
    }
}

/// The deepest nesting parsed whatever `max_nesting` says (0 is "no limit"
/// in the json gem); the native stack is asked at every level too.
const HARD_DEPTH: u64 = 100_000;

pub struct Parser<'a> {
    ruby: &'a Ruby,
    opts: &'a Options,
    s: &'a [u8],
    pos: usize,
    stack_low: fn() -> bool,
    /// A string's bytes, decoded; reused from one string to the next.
    scratch: Vec<u8>,
}

impl<'a> Parser<'a> {
    pub fn new(ruby: &'a Ruby, opts: &'a Options, s: &'a [u8]) -> Parser<'a> {
        Parser {
            ruby,
            opts,
            s,
            pos: 0,
            stack_low: nupur::stack::stack_probe(ruby),
            scratch: Vec::new(),
        }
    }

    /// The one value the whole text holds.
    pub fn document(&mut self) -> Result<Value, Error> {
        self.skip_ws()?;
        if self.pos >= self.s.len() {
            return Err(self.error_here("unexpected end of input"));
        }
        let v = self.value(0)?;
        self.skip_ws()?;
        if self.pos < self.s.len() {
            return Err(self.error_with_rest("unexpected token at end of stream"));
        }
        Ok(v)
    }

    /* ---- positions and errors ---- */

    fn line_col(&self) -> (usize, usize) {
        let before = &self.s[..self.pos.min(self.s.len())];
        let line = before.iter().filter(|&&b| b == b'\n').count() + 1;
        let col = match before.iter().rposition(|&b| b == b'\n') {
            Some(nl) => self.pos - nl,
            None => self.pos + 1,
        };
        (line, col)
    }

    fn error_here(&self, what: &str) -> Error {
        let (l, c) = self.line_col();
        parser_error(format_args!("{what} at line {l} column {c}"))
    }

    /// `what: '<the text from here, up to 32 bytes>'`, as the json gem
    /// quotes the place it stopped.
    fn error_with_rest(&self, what: &str) -> Error {
        let (l, c) = self.line_col();
        let rest = self.s.get(self.pos..).unwrap_or_default();
        let mut end = rest.len().min(32);
        while end > 0 && core::str::from_utf8(&rest[..end]).is_err() {
            end -= 1;
        }
        let shown = core::str::from_utf8(&rest[..end]).unwrap_or("");
        parser_error(format_args!("{what} '{shown}' at line {l} column {c}"))
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    /* ---- whitespace and comments ---- */

    #[inline]
    fn skip_ws(&mut self) -> Result<(), Error> {
        let s = self.s;
        let mut i = self.pos;
        loop {
            /* A run of indentation, eight spaces at a time. */
            while s.get(i..i + 8) == Some(b"        ") {
                i += 8;
            }
            match s.get(i) {
                Some(b' ' | b'\t' | b'\n' | b'\r') => i += 1,
                Some(b'/') if self.opts.allow_comments => {
                    self.pos = i;
                    self.comment()?;
                    i = self.pos;
                }
                _ => {
                    self.pos = i;
                    return Ok(());
                }
            }
        }
    }

    fn comment(&mut self) -> Result<(), Error> {
        match self.s.get(self.pos + 1) {
            Some(b'/') => {
                self.pos += 2;
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' {
                        break;
                    }
                }
                Ok(())
            }
            Some(b'*') => {
                let start = self.pos;
                self.pos += 2;
                loop {
                    match self.peek() {
                        None => {
                            self.pos = start;
                            return Err(
                                self.error_here("unterminated comment, expected closing '*/'")
                            );
                        }
                        Some(b'*') if self.s.get(self.pos + 1) == Some(&b'/') => {
                            self.pos += 2;
                            return Ok(());
                        }
                        Some(_) => self.pos += 1,
                    }
                }
            }
            _ => Err(self.error_with_rest("unexpected token")),
        }
    }

    /* ---- values ---- */

    /// The value at the cursor, inside `depth` containers.
    fn value(&mut self, depth: u64) -> Result<Value, Error> {
        let ruby = self.ruby;
        match self.peek() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => {
                self.string()?;
                self.make_string(false)
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b't') => self.literal(b"true", ruby.qtrue()),
            Some(b'f') => self.literal(b"false", ruby.qfalse()),
            Some(b'n') => self.literal(b"null", ruby.qnil()),
            Some(b'N') if self.opts.allow_nan => {
                let nan = nupur::build::float(ruby, f64::NAN)?.as_value();
                self.literal(b"NaN", nan)
            }
            Some(b'I') if self.opts.allow_nan => {
                let inf = nupur::build::float(ruby, f64::INFINITY)?.as_value();
                self.literal(b"Infinity", inf)
            }
            None => Err(self.error_here("unexpected end of input")),
            Some(b'N' | b'I') => Err(self.error_token()),
            Some(_) => Err(self.error_with_rest("unexpected character:")),
        }
    }

    /// `unexpected token '<the word here>'`, for a bare word the grammar
    /// does not know.
    fn error_token(&self) -> Error {
        let rest = self.s.get(self.pos..).unwrap_or_default();
        let n = rest
            .iter()
            .position(|b| !b.is_ascii_alphanumeric())
            .unwrap_or(rest.len());
        let (l, c) = self.line_col();
        let word = core::str::from_utf8(&rest[..n]).unwrap_or("");
        parser_error(format_args!(
            "unexpected token '{word}' at line {l} column {c}"
        ))
    }

    fn literal(&mut self, word: &[u8], v: Value) -> Result<Value, Error> {
        if self.s.get(self.pos..self.pos + word.len()) == Some(word) {
            self.pos += word.len();
            Ok(v)
        } else {
            Err(self.error_token())
        }
    }

    /// A container at `depth` (1 for the outermost) about to hold a value:
    /// past `max_nesting` it is refused - the json gem counts a container
    /// only once it holds something, so `[[]]` passes `max_nesting: 1`.
    fn check_depth(&self, depth: u64) -> Result<(), Error> {
        let max = self.opts.max_nesting;
        if max != 0 && depth > max {
            return Err(nesting_error(format_args!(
                "nesting of {depth} is too deep"
            )));
        }
        if depth > HARD_DEPTH || (self.stack_low)() {
            return Err(nesting_error(format_args!(
                "nesting of {depth} is too deep for the native stack"
            )));
        }
        Ok(())
    }

    fn array(&mut self, depth: u64) -> Result<Value, Error> {
        let ruby = self.ruby;
        self.pos += 1; // '['
        self.skip_ws()?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            let a = nupur::build::ary(ruby, 0)?;
            return self.finish(a.as_value());
        }
        self.check_depth(depth)?;
        /* Elements are gathered on this frame, where the GC sees them, and
         * go into the Array BATCH at a time: one protected call per batch
         * rather than one per push. */
        let mut buf = [ruby.qnil(); BATCH];
        let mut n = 0;
        let mut a: Option<nupur::rb::RArray> = None;
        loop {
            self.skip_ws()?;
            let v = self.value(depth)?;
            if let Some(slot) = buf.get_mut(n) {
                *slot = v;
            }
            n += 1;
            if n == BATCH {
                a = Some(flush_array(ruby, a, &buf[..n])?);
                n = 0;
            }
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if self.opts.allow_trailing_comma {
                        self.skip_ws()?;
                        if self.peek() == Some(b']') {
                            self.pos += 1;
                            break;
                        }
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                None => return Err(self.error_here("unexpected end of input")),
                Some(_) => {
                    return Err(self.error_with_rest("expected ',' or ']' after array value"))
                }
            }
        }
        let a = if n > 0 || a.is_none() {
            flush_array(ruby, a, &buf[..n])?
        } else {
            a.ok_or_else(|| nupur::rb::error::internal_error("an Array not made"))?
        };
        self.finish(a.as_value())
    }

    fn object(&mut self, depth: u64) -> Result<Value, Error> {
        let object_start = self.pos;
        match self.object_body(depth, true) {
            Err(Dup) => {
                /* A duplicate key was in one of the batches. Read the object
                 * again pair by pair, which finds the first one and words
                 * the error with it; the text is the same, so it will. */
                self.pos = object_start;
                match self.object_body(depth, false) {
                    Ok(v) => Ok(v),
                    Err(Dup) => Err(nupur::rb::error::internal_error(
                        "a duplicate key found once and not again",
                    )),
                    Err(Failed(e)) => Err(e),
                }
            }
            Ok(v) => Ok(v),
            Err(Failed(e)) => Err(e),
        }
    }

    /// The object at the cursor, into a new Hash: BATCH pairs at a time
    /// (`batched`), or one at a time, which names a duplicate key.
    fn object_body(&mut self, depth: u64, batched: bool) -> Result<Value, ObjectError> {
        let ruby = self.ruby;
        let object_start = self.pos;
        self.pos += 1; // '{'
        let h = nupur::build::hash(ruby)?;
        self.skip_ws()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(self.finish(h.as_value())?);
        }
        self.check_depth(depth)?;
        let mut buf = [ruby.qnil(); 2 * BATCH];
        let mut n = 0; // values in `buf`, two a pair
        let mut expected = 0; // keys `h` holds once every pair so far is in
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some(b'"') => {}
                None => return Err(self.error_here("unexpected end of input").into()),
                Some(_) => return Err(self.error_with_rest("expected object key, got").into()),
            }
            self.string()?;
            let key = self.make_key()?;
            self.skip_ws()?;
            if self.peek() != Some(b':') {
                return Err(self.error_here("expected ':' after object key").into());
            }
            self.pos += 1;
            self.skip_ws()?;
            let v = self.value(depth)?;
            expected += 1;
            if batched {
                if let Some(k) = buf.get_mut(n) {
                    *k = key.value();
                }
                if let Some(slot) = buf.get_mut(n + 1) {
                    *slot = v;
                }
                n += 2;
                if n == 2 * BATCH {
                    self.flush_object(h, &buf[..n], expected)?;
                    n = 0;
                }
            } else {
                nupur::build::aset(h, key.value(), v)?;
                if !self.opts.allow_duplicate_key && h.len() != expected {
                    self.pos = object_start;
                    let name = key_name(key)?;
                    return Err(self.error_here(&format!("duplicate key {name:?}")).into());
                }
            }
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if self.opts.allow_trailing_comma {
                        self.skip_ws()?;
                        if self.peek() == Some(b'}') {
                            self.pos += 1;
                            break;
                        }
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                None => return Err(self.error_here("unexpected end of input").into()),
                Some(_) => {
                    return Err(self
                        .error_with_rest("expected ',' or '}' after object value")
                        .into())
                }
            }
        }
        if batched && n > 0 {
            self.flush_object(h, &buf[..n], expected)?;
        }
        Ok(self.finish(h.as_value())?)
    }

    /// `pairs` into `h`, which then holds `expected` keys unless one was a
    /// duplicate - refused, unless `allow_duplicate_key`.
    fn flush_object(&self, h: RHash, pairs: &[Value], expected: usize) -> Result<(), ObjectError> {
        nupur::build::hash_insert_pairs(h, pairs)?;
        if !self.opts.allow_duplicate_key && h.len() != expected {
            return Err(Dup);
        }
        Ok(())
    }

    /// A container, frozen when `freeze` asks.
    fn finish(&self, v: Value) -> Result<Value, Error> {
        if self.opts.freeze {
            nupur::rb::freeze(v)?;
        }
        Ok(v)
    }

    /* ---- strings ---- */

    /// The string at the cursor, decoded into `scratch`.
    fn string(&mut self) -> Result<(), Error> {
        let start = self.pos;
        self.pos += 1; // '"'
        self.scratch.clear();
        loop {
            /* A run with nothing to decode is copied in one step. */
            let run_start = self.pos;
            self.pos = plain_run(self.s, self.pos, !self.opts.allow_control_characters);
            let run = &self.s[run_start..self.pos];
            self.scratch
                .try_reserve(run.len())
                .map_err(|_| no_memory())?;
            self.scratch.extend_from_slice(run);
            match self.peek() {
                None => {
                    self.pos = start;
                    return Err(self.error_here("unexpected end of input, expected closing \""));
                }
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(());
                }
                Some(b'\\') => self.escape()?,
                Some(_) => {
                    return Err(self.error_with_rest("invalid ASCII control character in string:"))
                }
            }
        }
    }

    fn push_char(&mut self, c: char) -> Result<(), Error> {
        let mut buf = [0u8; 4];
        let enc = c.encode_utf8(&mut buf).as_bytes();
        self.scratch
            .try_reserve(enc.len())
            .map_err(|_| no_memory())?;
        self.scratch.extend_from_slice(enc);
        Ok(())
    }

    fn escape(&mut self) -> Result<(), Error> {
        let at = self.pos;
        let Some(&e) = self.s.get(self.pos + 1) else {
            return Err(self.error_here("unexpected end of input, expected closing \""));
        };
        self.pos += 2;
        let c = match e {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => return self.unicode_escape(at),
            _ if self.opts.allow_invalid_escape => {
                /* The escaped character itself, as the json gem keeps it:
                 * a whole UTF-8 character when it starts one. */
                self.pos -= 1;
                let rest = core::str::from_utf8(&self.s[self.pos..]).ok();
                let ch = rest.and_then(|r| r.chars().next()).unwrap_or('\u{fffd}');
                self.pos += ch.len_utf8();
                return self.push_char(ch);
            }
            _ => {
                self.pos = at;
                return Err(self.error_with_rest("invalid escape character in string:"));
            }
        };
        self.push_char(c)
    }

    fn hex4(&self, at: usize) -> Option<u32> {
        let h = self.s.get(at..at + 4)?;
        let mut n = 0u32;
        for &b in h {
            n = n * 16 + char::from(b).to_digit(16)?;
        }
        Some(n)
    }

    /// `\uXXXX` at `at`, the cursor past `\u`; a surrogate must come in a
    /// pair, as the json gem requires.
    fn unicode_escape(&mut self, at: usize) -> Result<(), Error> {
        let Some(u) = self.hex4(self.pos) else {
            self.pos = at;
            return Err(self.error_with_rest("incomplete unicode character escape sequence at"));
        };
        self.pos += 4;
        let c = match u {
            0xd800..=0xdbff => {
                let lo = if self.s.get(self.pos..self.pos + 2) == Some(b"\\u") {
                    self.hex4(self.pos + 2)
                } else {
                    None
                };
                match lo {
                    Some(lo @ 0xdc00..=0xdfff) => {
                        self.pos += 6;
                        0x10000 + ((u - 0xd800) << 10) + (lo - 0xdc00)
                    }
                    _ => {
                        self.pos = at;
                        return Err(self.error_with_rest("incomplete surrogate pair at"));
                    }
                }
            }
            0xdc00..=0xdfff => {
                self.pos = at;
                return Err(self.error_with_rest("unpaired trailing surrogate at"));
            }
            _ => u,
        };
        self.push_char(char::from_u32(c).unwrap_or('\u{fffd}'))
    }

    /// The decoded string as a Ruby String: frozen and deduplicated under
    /// `freeze`, as a key always is.
    fn make_string(&mut self, interned: bool) -> Result<Value, Error> {
        let ruby = self.ruby;
        let s = if interned || self.opts.freeze {
            nupur::string::interned_utf8(ruby, &self.scratch)?
        } else {
            nupur::string::utf8_str(ruby, &self.scratch)?
        };
        Ok(s.as_value())
    }

    /// The decoded string as a key: a Symbol under `symbolize_names`, else a
    /// frozen, deduplicated String (Ruby freezes a String key anyway).
    fn make_key(&mut self) -> Result<Key, Error> {
        if self.opts.symbolize_names {
            let name = core::str::from_utf8(&self.scratch)
                .map_err(|_| nupur::rb::error::internal_error("a key that is not UTF-8"))?;
            return Ok(Key::Sym(nupur::build::symbol(self.ruby, name)?));
        }
        Ok(Key::Str(nupur::string::interned_utf8(
            self.ruby,
            &self.scratch,
        )?))
    }

    /* ---- numbers ---- */

    fn number(&mut self) -> Result<Value, Error> {
        let ruby = self.ruby;
        let start = self.pos;
        let s = self.s;
        let mut i = self.pos;
        if s.get(i) == Some(&b'-') {
            i += 1;
            if self.opts.allow_nan && s.get(i..i + 8) == Some(b"Infinity") {
                self.pos = i + 8;
                return Ok(nupur::build::float(ruby, f64::NEG_INFINITY)?.as_value());
            }
        }
        let digits = |i: &mut usize| {
            let from = *i;
            while s.get(*i).is_some_and(u8::is_ascii_digit) {
                *i += 1;
            }
            *i - from
        };
        let int_start = i;
        let n = digits(&mut i);
        let bad = n == 0 || (n > 1 && s.get(int_start) == Some(&b'0'));
        let mut float = false;
        let mut bad_tail = false;
        if !bad && s.get(i) == Some(&b'.') {
            i += 1;
            float = true;
            bad_tail |= digits(&mut i) == 0;
        }
        if !bad && !bad_tail && matches!(s.get(i), Some(b'e' | b'E')) {
            i += 1;
            float = true;
            if matches!(s.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            bad_tail |= digits(&mut i) == 0;
        }
        if bad || bad_tail {
            self.pos = start;
            return Err(self.error_with_rest("invalid number:"));
        }
        self.pos = i;
        let text = &s[start..i];
        if float {
            /* Correctly rounded, as Ruby's own strtod is; past the range it
             * is an infinity, as the json gem answers. */
            let d = core::str::from_utf8(text)
                .ok()
                .and_then(|t| t.parse::<f64>().ok())
                .ok_or_else(|| {
                    nupur::rb::error::internal_error("a checked number did not parse")
                })?;
            return Ok(nupur::build::float(ruby, d)?.as_value());
        }
        /* Up to 18 digits always fit an i64: read here, with no String. */
        let (neg, digits) = match text.split_first() {
            Some((b'-', rest)) => (true, rest),
            _ => (false, text),
        };
        if digits.len() <= 18 {
            let mut n: i64 = 0;
            for &d in digits {
                n = n * 10 + i64::from(d - b'0');
            }
            return Ok(nupur::build::int(ruby, if neg { -n } else { n })?.as_value());
        }
        Ok(nupur::build::int_from_decimal(ruby, text)?.as_value())
    }
}

/// How many elements, or pairs, go into an Array or a Hash in one call.
const BATCH: usize = 16;

/// Why an object was not read: an error, or a duplicate key found in a
/// batch, whose name a second, pair-by-pair read finds.
#[allow(
    clippy::large_enum_variant,
    reason = "Nupur's Error holds its message inline, so it is never boxed"
)]
enum ObjectError {
    Dup,
    Failed(Error),
}
use ObjectError::{Dup, Failed};

impl From<Error> for ObjectError {
    fn from(e: Error) -> ObjectError {
        Failed(e)
    }
}

/// `vals` appended to `a`, or made the Array when there is none yet.
fn flush_array(
    ruby: &Ruby,
    a: Option<nupur::rb::RArray>,
    vals: &[Value],
) -> Result<nupur::rb::RArray, Error> {
    match a {
        None => nupur::build::ary_from(ruby, vals),
        Some(a) => {
            nupur::build::ary_cat(a, vals)?;
            Ok(a)
        }
    }
}

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGHS: u64 = 0x8080_8080_8080_8080;

#[inline(always)]
fn has_less(x: u64, n: u8) -> bool {
    x.wrapping_sub(ONES.wrapping_mul(u64::from(n))) & !x & HIGHS != 0
}

#[inline(always)]
fn has_byte(x: u64, b: u8) -> bool {
    has_less(x ^ ONES.wrapping_mul(u64::from(b)), 1)
}

/// The first index from `i` in a string's body that ends a run of plain
/// bytes - a `"`, a `\\`, or (with `controls`) a control character - or
/// `s.len()`. Eight bytes at a time, then one.
#[inline]
fn plain_run(s: &[u8], mut i: usize, controls: bool) -> usize {
    while let Some(chunk) = s.get(i..i + 8) {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        let x = u64::from_le_bytes(word);
        if has_byte(x, b'"') || has_byte(x, b'\\') || (controls && has_less(x, 0x20)) {
            break;
        }
        i += 8;
    }
    while let Some(&b) = s.get(i) {
        if b == b'"' || b == b'\\' || (controls && b < 0x20) {
            return i;
        }
        i += 1;
    }
    i
}

#[derive(Clone, Copy)]
enum Key {
    Str(nupur::rb::RString),
    Sym(nupur::rb::Symbol),
}

impl Key {
    fn value(self) -> Value {
        match self {
            Key::Str(s) => s.as_value(),
            Key::Sym(s) => s.as_value(),
        }
    }
}

fn key_name(key: Key) -> Result<String, Error> {
    let s = match key {
        Key::Str(s) => s,
        Key::Sym(s) => s.name()?,
    };
    Ok(String::from_utf8_lossy(&nupur::string::read_bytes(s)?).into_owned())
}
