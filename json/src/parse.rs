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

use nupur::rb::{prelude::*, Error, Ruby, Value};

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

#[path = "fast.rs"]
mod fast;

pub struct Parser<'a, const V: usize> {
    ruby: &'a Ruby,
    opts: &'a Options,
    s: &'a [u8],
    pos: usize,
    /// The native-stack check, asked at every container.
    guard: nupur::stack::StackGuard,
    /// A string's bytes, decoded; reused from one string to the next.
    scratch: Vec<u8>,
    /// The keys made so far, by their bytes in the input.
    keys: KeyCache,
    /// Values gathered for the containers being read, innermost last: on
    /// the stack of the `parse` call, inside the parser, where the GC's
    /// stack scan sees them. Each container's run starts where the stack
    /// stood when it began.
    stack: [Value; V],
    top: usize,
    /// Strings with no escape whose Strings are not made yet: each the
    /// stack slot it goes in and its bytes' offsets in the input, in the
    /// order of their slots. They are made a container at a time
    /// ([`make_pending`](Self::make_pending)), one protected call for all,
    /// before the container is.
    pend: [(u32, u32, u32); PEND],
    npend: usize,
}

/// A parser of a document: read by the machine ([`fast`]), which keeps no
/// value stack of its own (`V` = 0).
pub type DocumentParser<'a> = Parser<'a, 0>;

impl<'a, const V: usize> Parser<'a, V> {
    pub fn new(ruby: &'a Ruby, opts: &'a Options, s: &'a [u8]) -> Parser<'a, V> {
        Parser {
            ruby,
            opts,
            s,
            pos: 0,
            guard: nupur::stack::StackGuard::new(ruby),
            scratch: Vec::new(),
            keys: KeyCache::new(),
            stack: [ruby.qnil(); V],
            top: 0,
            pend: [(0, 0, 0); PEND],
            npend: 0,
        }
    }

    /// The one value the whole text holds.
    ///
    /// Read first as a program for a machine ([`fast`]), which builds the
    /// values a buffer of steps at a time; what it cannot say - a duplicate
    /// key to name, a nesting deeper than its stack - is read again from
    /// the start, value by value.
    ///
    /// The value-by-value reader is a parser of its own, with the value
    /// stack the machine's reader does without: made only when it is
    /// needed, so a document the machine reads pays for neither its frame
    /// nor its stack's filling.
    pub fn document(&mut self) -> Result<Value, Error> {
        match self.fast_document() {
            Ok(v) => Ok(v),
            Err(fast::Back::Failed(e)) => Err(e),
            Err(fast::Back::Again) => read_by_values(self.ruby, self.opts, self.s),
        }
    }

    /// The one value the whole text holds, read value by value.
    fn by_values(&mut self) -> Result<Value, Error> {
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

    /// Skip whitespace (and comments, under `allow_comments`). Most calls
    /// find none, so that case returns here, inlined; a run is
    /// [`skip_blank`]'s, and a comment `skip_ws_run`'s.
    #[inline(always)]
    fn skip_ws(&mut self) -> Result<(), Error> {
        match self.s.get(self.pos) {
            /* One space alone - the one after a colon, mostly. */
            Some(b' ')
                if !matches!(
                    self.s.get(self.pos + 1),
                    Some(b' ' | b'\t' | b'\n' | b'\r' | b'/')
                ) =>
            {
                self.pos += 1;
                Ok(())
            }
            /* A run of whitespace - a newline and its indentation, mostly:
             * skipped by a function that fails nothing and keeps no frame
             * ([`skip_blank`]). Only a comment after it needs the reader
             * that can fail. */
            Some(b' ' | b'\t' | b'\n' | b'\r') => {
                self.pos = skip_blank(self.s, self.pos);
                if self.opts.allow_comments && self.s.get(self.pos) == Some(&b'/') {
                    return self.skip_ws_run();
                }
                Ok(())
            }
            Some(b'/') if self.opts.allow_comments => self.skip_ws_run(),
            _ => Ok(()),
        }
    }

    #[inline(never)]
    fn skip_ws_run(&mut self) -> Result<(), Error> {
        let s = self.s;
        let mut i = self.pos;
        loop {
            /* A run of spaces - indentation - eight bytes at a time: the
             * first byte that is not a space is found in one step, from the
             * word's trailing zero bytes once spaces are xored away. */
            while let Some(chunk) = s.get(i..i + 8) {
                let mut word = [0u8; 8];
                word.copy_from_slice(chunk);
                let x = u64::from_le_bytes(word) ^ 0x2020_2020_2020_2020;
                if x == 0 {
                    i += 8;
                    continue;
                }
                i += usize::try_from(x.trailing_zeros() / 8).unwrap_or(0);
                break;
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
                let t = self.string()?;
                self.make_string(t)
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
    #[inline(always)]
    fn check_depth(&mut self, depth: u64) -> Result<(), Error> {
        let max = self.opts.max_nesting;
        if (max == 0 || depth <= max) && depth <= HARD_DEPTH && !self.guard.low() {
            return Ok(());
        }
        self.too_deep(depth)
    }

    /// [`check_depth`](Self::check_depth)'s refusal, out of line.
    #[cold]
    #[inline(never)]
    fn too_deep(&mut self, depth: u64) -> Result<(), Error> {
        let max = self.opts.max_nesting;
        if max != 0 && depth > max {
            return Err(nesting_error(format_args!(
                "nesting of {depth} is too deep"
            )));
        }
        /* The guard asks Ruby only as the stack goes deeper than it has
         * been, not at each of a document's many containers. */
        if depth > HARD_DEPTH || self.guard.low() {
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
        /* Elements go on the parser's value stack, where the GC sees them,
         * and into the Array BATCH at a time: one protected call per batch
         * rather than one per push. */
        let base = self.top;
        let mut a: Option<nupur::rb::RArray> = None;
        loop {
            self.skip_ws()?;
            let (mut v, span) = self.element(depth)?;
            if self.top - base == BATCH || self.top == V {
                self.make_pending(base)?;
                a = Some(flush_array(
                    ruby,
                    a,
                    self.stack.get(base..self.top).unwrap_or_default(),
                )?);
                self.top = base;
            }
            if let Some(span) = span {
                if self.top < V {
                    self.defer(self.top, span)?;
                } else {
                    v = self.make_span(span)?;
                }
            }
            self.push(v, &mut a)?;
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
        self.make_pending(base)?;
        let pending = self.stack.get(base..self.top).unwrap_or_default();
        let a = if !pending.is_empty() || a.is_none() {
            flush_array(ruby, a, pending)?
        } else {
            a.ok_or_else(|| nupur::rb::error::internal_error("an Array not made"))?
        };
        self.top = base;
        self.finish(a.as_value())
    }

    /// `v` onto the value stack - or, with no room left on it (a deep
    /// nesting, every level holding a batch), straight into the Array.
    #[inline]
    fn push(&mut self, v: Value, a: &mut Option<nupur::rb::RArray>) -> Result<(), Error> {
        if let Some(slot) = self.stack.get_mut(self.top) {
            *slot = v;
            self.top += 1;
            return Ok(());
        }
        match a {
            Some(a) => nupur::build::push(*a, v),
            None => {
                *a = Some(nupur::build::ary_from(self.ruby, &[v])?);
                Ok(())
            }
        }
    }

    fn object(&mut self, depth: u64) -> Result<Value, Error> {
        let object_start = self.pos;
        let base = self.top;
        match self.object_body(depth, true) {
            Err(Dup) => {
                self.top = base;
                self.drop_pending(base);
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
        let mut h = nupur::build::HashFill::new(ruby);
        self.skip_ws()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(self.finish(h.finish()?.as_value())?);
        }
        self.check_depth(depth)?;
        let base = self.top;
        let mut expected = 0; // keys `h` holds once every pair so far is in
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some(b'"') => {}
                None => return Err(self.error_here("unexpected end of input").into()),
                Some(_) => return Err(self.error_with_rest("expected object key, got").into()),
            }
            let t = self.string()?;
            let key = self.make_key(t)?;
            self.skip_ws()?;
            if self.peek() != Some(b':') {
                return Err(self.error_here("expected ':' after object key").into());
            }
            self.pos += 1;
            self.skip_ws()?;
            let on_stack = batched && self.top + 2 <= V;
            let (v, span) = if on_stack {
                self.element(depth)?
            } else {
                (self.value(depth)?, None)
            };
            expected += 1;
            if on_stack {
                if self.top - base == 2 * BATCH {
                    self.flush_object(&mut h, base, expected - 1)?;
                }
                if let Some(span) = span {
                    self.defer(self.top + 1, span)?;
                }
                self.stack[self.top] = key.value();
                self.stack[self.top + 1] = v;
                self.top += 2;
            } else {
                /* Pair by pair: to name a duplicate, or with no room left on
                 * the value stack. Anything batched goes in first. */
                if self.top > base {
                    self.flush_object(&mut h, base, expected - 1)?;
                }
                h.aset(key.value(), v)?;
                if !self.opts.allow_duplicate_key && h.len() != expected {
                    if !batched {
                        self.pos = object_start;
                        let name = key_name(key)?;
                        return Err(self.error_here(&format!("duplicate key {name:?}")).into());
                    }
                    return Err(Dup);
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
        /* The last batch goes in as the Hash is shown: one protected call. */
        self.make_pending(base)?;
        let pairs = self.stack.get(base..self.top).unwrap_or_default();
        let made = h.finish_with(pairs)?;
        self.top = base;
        if !self.opts.allow_duplicate_key && made.len() != expected {
            return Err(Dup);
        }
        Ok(self.finish(made.as_value())?)
    }

    /// The pairs on the value stack from `base` into `h`, which then holds
    /// `expected` keys unless one was a duplicate - refused, unless
    /// `allow_duplicate_key`. The stack is popped back to `base`.
    fn flush_object(
        &mut self,
        h: &mut nupur::build::HashFill<'_>,
        base: usize,
        expected: usize,
    ) -> Result<(), ObjectError> {
        self.make_pending(base)?;
        let pairs = self.stack.get(base..self.top).unwrap_or_default();
        h.insert_pairs(pairs)?;
        self.top = base;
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

    /// The string at the cursor, decoded: in place in the input when it
    /// holds no escape (the common case, with no copy), else into
    /// `scratch`.
    ///
    /// The common case is found here, in the caller: one scan, in a
    /// function that fails nothing ([`plain_end`]), and the offsets it
    /// answers. Only a string with an escape, or one that is not a string,
    /// reaches the reader that can fail, whose frame has room for an error.
    #[inline(always)]
    fn string(&mut self) -> Result<Text, Error> {
        let body = self.pos + 1;
        let end = plain_end(self.s, body, !self.opts.allow_control_characters);
        if self.s.get(end) == Some(&b'"') {
            self.pos = end + 1;
            return Ok(Text::Input(body, end));
        }
        self.string_decoded()
    }

    /// [`string`](Self::string), for a string that is not plain to its
    /// closing quote.
    #[inline(never)]
    fn string_decoded(&mut self) -> Result<Text, Error> {
        let start = self.pos;
        self.pos += 1; // '"'
        let body = self.pos;
        let controls = !self.opts.allow_control_characters;
        self.pos = plain_run(self.s, self.pos, controls);
        if self.peek() == Some(b'"') {
            self.pos += 1;
            return Ok(Text::Input(body, self.pos - 1));
        }
        self.scratch.clear();
        let mut run_start = body;
        loop {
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
                    return Ok(Text::Scratch);
                }
                Some(b'\\') => self.escape()?,
                Some(_) => {
                    return Err(self.error_with_rest("invalid ASCII control character in string:"))
                }
            }
            run_start = self.pos;
            self.pos = plain_run(self.s, self.pos, controls);
        }
    }

    /// The bytes a decoded string spells.
    #[inline]
    fn text(&self, t: Text) -> &[u8] {
        match t {
            Text::Input(a, b) => self.s.get(a..b).unwrap_or_default(),
            Text::Scratch => &self.scratch,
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
    /// `freeze`.
    fn make_string(&mut self, t: Text) -> Result<Value, Error> {
        let ruby = self.ruby;
        let bytes = self.text(t);
        let s = if self.opts.freeze {
            nupur::string::interned_utf8_trusting(ruby, bytes)?
        } else {
            /* The source is UTF-8, and an escape decodes to UTF-8. */
            nupur::string::utf8_str_trusting(ruby, bytes)?
        };
        Ok(s.as_value())
    }

    /// The value at the cursor, for a container that keeps it on the value
    /// stack: a string with no escape is answered as its bytes' offsets,
    /// its String left to be made with the container's others
    /// ([`defer`](Self::defer)), and anything else as made. A frozen
    /// parse's strings are interned, one at a time.
    #[inline(always)]
    fn element(&mut self, depth: u64) -> Result<(Value, Option<(u32, u32)>), Error> {
        if self.peek() == Some(b'"') && !self.opts.freeze {
            let t = self.string()?;
            if let Text::Input(a, b) = t {
                if let (Ok(a), Ok(b)) = (u32::try_from(a), u32::try_from(b)) {
                    return Ok((self.ruby.qnil(), Some((a, b))));
                }
            }
            return Ok((self.make_string(t)?, None));
        }
        Ok((self.value(depth)?, None))
    }

    /// The String of the input's bytes between `span`'s offsets.
    fn make_span(&mut self, (a, b): (u32, u32)) -> Result<Value, Error> {
        let bytes = span_bytes(self.s, a, b);
        /* The source is UTF-8. */
        Ok(nupur::string::utf8_str_trusting(self.ruby, bytes)?.as_value())
    }

    /// Note that the stack slot `slot` will hold the String of `span`: made
    /// with its container's others, or with every one pending now if there
    /// is no room for another.
    fn defer(&mut self, slot: usize, (a, b): (u32, u32)) -> Result<(), Error> {
        if self.npend == PEND {
            self.make_pending(0)?;
        }
        let slot = u32::try_from(slot)
            .map_err(|_| nupur::rb::error::internal_error("a stack slot past u32"))?;
        if let Some(p) = self.pend.get_mut(self.npend) {
            *p = (slot, a, b);
            self.npend += 1;
        }
        Ok(())
    }

    /// How many of the pending strings are for slots from `base` on: the
    /// last ones, as a container's slots follow its parent's.
    fn pending_from(&self, base: usize) -> usize {
        let mut from = self.npend;
        while from > 0
            && self
                .pend
                .get(from - 1)
                .is_some_and(|p| p.0 as usize >= base)
        {
            from -= 1;
        }
        from
    }

    /// Make the Strings pending for stack slots from `base` on, in one
    /// protected call, and put each in its slot.
    #[inline(always)]
    fn make_pending(&mut self, base: usize) -> Result<(), Error> {
        if self.npend == 0 {
            return Ok(());
        }
        self.make_pending_from(base)
    }

    #[inline(never)]
    fn make_pending_from(&mut self, base: usize) -> Result<(), Error> {
        let from = self.pending_from(base);
        let n = self.npend - from;
        if n == 0 {
            return Ok(());
        }
        if n == 1 {
            /* One String: made alone, with no tables to fill. */
            if let Some(&(slot, a, b)) = self.pend.get(from) {
                let v = self.make_span((a, b))?;
                if let Some(dst) = self.stack.get_mut(slot as usize) {
                    *dst = v;
                }
            }
            self.npend = from;
            return Ok(());
        }
        let s = self.s;
        let mut texts: [&[u8]; PEND] = [&[]; PEND];
        for (t, &(_, a, b)) in texts
            .iter_mut()
            .zip(self.pend.get(from..self.npend).unwrap_or_default())
        {
            *t = span_bytes(s, a, b);
        }
        /* On this frame, where the GC sees them, until each is in its slot. */
        let mut made = [self.ruby.qnil(); PEND];
        nupur::string::utf8_strs_trusting(
            self.ruby,
            texts.get(..n).unwrap_or_default(),
            made.get_mut(..n).unwrap_or_default(),
        )?;
        for (&(slot, _, _), &v) in self
            .pend
            .get(from..self.npend)
            .unwrap_or_default()
            .iter()
            .zip(&made)
        {
            if let Some(dst) = self.stack.get_mut(slot as usize) {
                *dst = v;
            }
        }
        self.npend = from;
        Ok(())
    }

    /// Forget the strings pending for stack slots from `base` on: the
    /// container they were for is read again.
    fn drop_pending(&mut self, base: usize) {
        self.npend = self.pending_from(base);
    }

    /// The decoded string as a key: a Symbol under `symbolize_names`, else a
    /// frozen, deduplicated String (Ruby freezes a String key anyway). A key
    /// with no escape is looked up in `keys` first, as the json gem keeps a
    /// cache of its own: a document repeats its keys, and a hit costs no
    /// call into Ruby at all.
    fn make_key(&mut self, t: Text) -> Result<Key, Error> {
        let found = match t {
            Text::Input(a, b) => self.keys.get(self.s, a, b),
            Text::Scratch => Found::Miss(NO_SET),
        };
        self.make_key_found(t, found)
    }

    /// [`make_key`](Self::make_key), what the cache holds of it looked up.
    fn make_key_found(&mut self, t: Text, found: Found) -> Result<Key, Error> {
        if let Found::Key(k) = found {
            return Ok(k);
        }
        let key = if self.opts.symbolize_names {
            let name = core::str::from_utf8(self.text(t))
                .map_err(|_| nupur::rb::error::internal_error("a key that is not UTF-8"))?;
            Key::Sym(nupur::build::symbol(self.ruby, name)?)
        } else {
            Key::Str(nupur::string::interned_utf8_trusting(
                self.ruby,
                self.text(t),
            )?)
        };
        if let Text::Input(a, b) = t {
            match found {
                Found::Seen(i) => self.keys.fill(i, key),
                Found::Miss(i) => self.keys.put(i, a, b, Some(key)),
                Found::Key(_) => {}
            }
        }
        Ok(key)
    }

    /* ---- numbers ---- */

    /// The number at the cursor, as the json gem reads one: the digits
    /// accumulated into a mantissa as they are scanned and the exponent
    /// worked out from the point and the `e`, with no text made again. A
    /// float of at most 18 digits is Eisel-Lemire's (json's own port of it);
    /// a longer one, std's correctly rounded parse, as json defers to
    /// Ruby's `strtod`. An integer of at most 18 digits is made from the
    /// mantissa; a longer one from its digits, which may make a Bignum.
    fn number(&mut self) -> Result<Value, Error> {
        let ruby = self.ruby;
        let s = self.s;
        let start = self.pos;
        let mut i = self.pos;
        let negative = s.get(i) == Some(&b'-');
        if negative {
            i += 1;
            if self.opts.allow_nan && s.get(i..i + 8) == Some(b"Infinity") {
                self.pos = i + 8;
                return Ok(nupur::build::float(ruby, f64::NEG_INFINITY)?.as_value());
            }
        }
        let mut mantissa: u64 = 0;
        let digits = |i: &mut usize, acc: &mut u64| scan_digits(s, i, acc);
        let int_start = i;
        let mut mantissa_digits = digits(&mut i, &mut mantissa);
        let bad = mantissa_digits == 0 || (mantissa_digits > 1 && s.get(int_start) == Some(&b'0'));
        if bad {
            self.pos = start;
            return Err(self.error_with_rest("invalid number:"));
        }
        let mut integer = true;
        let mut point = None;
        if s.get(i) == Some(&b'.') {
            integer = false;
            point = Some(mantissa_digits);
            i += 1;
            let frac = digits(&mut i, &mut mantissa);
            if frac == 0 {
                self.pos = start;
                return Err(self.error_with_rest("invalid number:"));
            }
            mantissa_digits += frac;
        }
        let mut exponent: i64 = 0;
        if matches!(s.get(i), Some(b'e' | b'E')) {
            integer = false;
            i += 1;
            let negative_exponent = s.get(i) == Some(&b'-');
            if matches!(s.get(i), Some(b'+' | b'-')) {
                i += 1;
            }
            let mut abs: u64 = 0;
            let n = digits(&mut i, &mut abs);
            if n == 0 {
                self.pos = start;
                return Err(self.error_with_rest("invalid number:"));
            }
            /* json's saturation: a huge exponent is past either end. */
            exponent = if n >= 20 || abs > i64::MAX as u64 {
                if negative_exponent {
                    i64::from(i32::MIN)
                } else {
                    i64::from(i32::MAX)
                }
            } else {
                let e = i64::try_from(abs).unwrap_or(i64::MAX);
                if negative_exponent {
                    -e
                } else {
                    e
                }
            };
        }
        self.pos = i;
        let text = &s[start..i];

        if integer {
            if mantissa_digits <= 18 {
                let n = i64::try_from(mantissa).unwrap_or(i64::MAX);
                return Ok(nupur::build::int(ruby, if negative { -n } else { n })?.as_value());
            }
            return Ok(nupur::build::int_from_decimal(ruby, text)?.as_value());
        }

        if let Some(p) = point {
            /* Saturating: a 19-digit negative exponent less the fraction's
             * digits goes past `i64::MIN`, which is "past the low end" as
             * the sentinel below is. */
            exponent = exponent.saturating_sub(i64::try_from(mantissa_digits - p).unwrap_or(0));
        }
        let digits_i = i64::try_from(mantissa_digits).unwrap_or(i64::MAX);
        let d = if exponent >= i64::from(i32::MAX) {
            if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        } else if exponent <= i64::from(i32::MIN) {
            if negative {
                -0.0
            } else {
                0.0
            }
        } else if mantissa_digits > 18 || digits_i + exponent < -307 {
            if digits_i + exponent < -324 {
                if negative {
                    -0.0
                } else {
                    0.0
                }
            } else {
                /* Correctly rounded, as Ruby's own strtod is. */
                core::str::from_utf8(text)
                    .ok()
                    .and_then(|t| t.parse::<f64>().ok())
                    .ok_or_else(|| {
                        nupur::rb::error::internal_error("a checked number did not parse")
                    })?
            }
        } else {
            crate::eisel_lemire::s2d(exponent, mantissa, negative)
        };
        Ok(nupur::build::float(ruby, d)?.as_value())
    }
}

/// How many elements, or pairs, go into an Array or a Hash in one call.
const BATCH: usize = 32;

/// The text read value by value ([`Parser::document`]'s fallback), by a
/// parser with a value stack: out of line, so its frame is on the stack
/// only while it runs.
#[inline(never)]
fn read_by_values(ruby: &Ruby, opts: &Options, s: &[u8]) -> Result<Value, Error> {
    Parser::<VSTACK>::new(ruby, opts, s).by_values()
}

/// The value stack's size: BATCH-sized runs for 32 levels of nesting
/// before a level falls back to one call per element.
const VSTACK: usize = 2048;

/// The most strings left to be made at once ([`Parser::make_pending`]).
const PEND: usize = 32;

/// The first index from `i` whose byte is not JSON whitespace, or
/// `s.len()`. After a newline, a run of spaces - indentation - is taken
/// eight bytes at a time, as the json gem takes it: the first byte that is
/// not a space is found in one step, from the word's trailing zero bytes
/// once spaces are xored away.
#[inline(never)]
fn skip_blank(s: &[u8], mut i: usize) -> usize {
    loop {
        match s.get(i) {
            Some(b'\n') => {
                i += 1;
                while let Some(chunk) = s.get(i..i + 8) {
                    let mut word = [0u8; 8];
                    word.copy_from_slice(chunk);
                    let x = u64::from_le_bytes(word) ^ 0x2020_2020_2020_2020;
                    if x == 0 {
                        i += 8;
                        continue;
                    }
                    i += usize::try_from(x.trailing_zeros() / 8).unwrap_or(0);
                    break;
                }
            }
            Some(b' ' | b'\t' | b'\r') => i += 1,
            _ => return i,
        }
    }
}

/// Set in [`plain_number`]'s end when the number is a Float.
const FLOAT: usize = 1 << (usize::BITS - 1);

/// The number of `s` at `pos`, when it is a plain one - an Integer of at
/// most 18 digits, or a Float of at most 18 in all with no exponent,
/// neither with a needless leading zero: where it ends, with [`FLOAT`] set
/// for a Float, and its value - an `i64`'s bits, or an `f64`'s. `(0, 0)`
/// for any other number, which [`Parser::number`] reads, or refuses.
///
/// Most numbers of a document are plain, and this reads one in registers
/// and answers in two, failing nothing, where the general reader keeps a
/// frame with room for an error. Its Float is the general reader's: the
/// same digits, the same exponent, the same conversion.
#[inline(never)]
fn plain_number(s: &[u8], pos: usize) -> (usize, u64) {
    let negative = s.get(pos) == Some(&b'-');
    let first = pos + usize::from(negative);
    let (mut i, mut mantissa) = (first, 0u64);
    let whole = scan_digits(s, &mut i, &mut mantissa);
    if whole == 0 || whole > 18 || (whole > 1 && s.get(first) == Some(&b'0')) {
        return (0, 0);
    }
    match s.get(i) {
        Some(b'.') => {
            i += 1;
            let frac = scan_digits(s, &mut i, &mut mantissa);
            if frac == 0 || whole + frac > 18 || matches!(s.get(i), Some(b'e' | b'E')) {
                return (0, 0);
            }
            /* At most 18 digits, so the mantissa is exact and `frac` small. */
            let exponent = -i64::try_from(frac).unwrap_or(0);
            let d = crate::eisel_lemire::s2d(exponent, mantissa, negative);
            (i | FLOAT, d.to_bits())
        }
        Some(b'e' | b'E') => (0, 0),
        _ => {
            /* Below 10^18, so an `i64` holds it and its negation. */
            let v = i64::try_from(mantissa).unwrap_or(0);
            (i, (if negative { -v } else { v }).cast_unsigned())
        }
    }
}

/// The run of digits of `s` at `*i`, added to `acc` (wrapping, as the json
/// gem's: a run too long for it is read again from its text), `*i` left
/// past it: how many there were.
///
/// Eight bytes at a time, as the json gem reads them (Lemire's "parsing
/// eight digits"): one test says whether all eight are digits, or how many
/// of the first are, and eight are valued with three multiplies.
#[inline(always)]
fn scan_digits(s: &[u8], i: &mut usize, acc: &mut u64) -> usize {
    const ALL: u64 = 0x3333_3333_3333_3333;
    const HI: u64 = 0xF0F0_F0F0_F0F0_F0F0;
    let from = *i;
    while let Some(chunk) = s.get(*i..*i + 8) {
        let mut b = [0u8; 8];
        b.copy_from_slice(chunk);
        let w = u64::from_le_bytes(b);
        /* A byte is a digit when its high nibble is 3 and adding 6 leaves
         * it 3. */
        let m = (w & HI) | ((w.wrapping_add(0x0606_0606_0606_0606) & HI) >> 4);
        if m == ALL {
            *acc = acc.wrapping_mul(100_000_000).wrapping_add(eight_digits(w));
            *i += 8;
            continue;
        }
        /* The first `n` are digits, fewer than eight: moved to the end of a
         * word whose start is filled with '0's, they are valued as eight,
         * with no multiply a digit. */
        let n = (m ^ ALL).trailing_zeros() / 8;
        if n > 0 {
            let x = (w << (64 - 8 * n)) | (0x3030_3030_3030_3030 >> (8 * n));
            let scale = POW10.get(n as usize).copied().unwrap_or(1);
            *acc = acc.wrapping_mul(scale).wrapping_add(eight_digits(x));
            *i += n as usize;
        }
        return *i - from;
    }
    /* Fewer than eight bytes of input left. */
    while let Some(&d) = s.get(*i) {
        if !d.is_ascii_digit() {
            break;
        }
        *acc = acc.wrapping_mul(10).wrapping_add(u64::from(d - b'0'));
        *i += 1;
    }
    *i - from
}

/// The value of eight ASCII digits loaded little-endian, the first lowest.
#[inline(always)]
fn eight_digits(w: u64) -> u64 {
    const MASK: u64 = 0x0000_00FF_0000_00FF;
    const MUL1: u64 = 0x000F_4240_0000_0064; // 100 + (1_000_000 << 32)
    const MUL2: u64 = 0x0000_2710_0000_0001; // 1 + (10_000 << 32)
    let v = w.wrapping_sub(0x3030_3030_3030_3030);
    let v = v.wrapping_mul(10).wrapping_add(v >> 8);
    ((v & MASK).wrapping_mul(MUL1)).wrapping_add(((v >> 16) & MASK).wrapping_mul(MUL2)) >> 32
}

const POW10: [u64; 8] = [1, 10, 100, 1_000, 10_000, 100_000, 1_000_000, 10_000_000];

/// The input's bytes between offsets `a` and `b`.
#[inline]
fn span_bytes(s: &[u8], a: u32, b: u32) -> &[u8] {
    s.get(a as usize..b as usize).unwrap_or_default()
}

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

/// What ends a run of plain bytes in a string's body: a `"`, a `\\`, and -
/// unless `allow_control_characters` - a control character.
const STRING_END: crate::bytes::ByteSet = crate::bytes::ByteSet::new(0x20, b"\"\\", false);
const STRING_END_CONTROLS_ALLOWED: crate::bytes::ByteSet =
    crate::bytes::ByteSet::new(0, b"\"\\", false);

/// The first index from `i` that ends a run of plain bytes in a string's
/// body, or `s.len()`: sixteen bytes at a time (Nupur's `bytes::find`).
#[inline]
fn plain_run(s: &[u8], i: usize, controls: bool) -> usize {
    /* Each scan named with its set, so each is compiled for its bytes: a
     * set chosen here and handed on is tested for every way a set can be,
     * each block. */
    if controls {
        crate::bytes::find(s, i, &STRING_END)
    } else {
        crate::bytes::find(s, i, &STRING_END_CONTROLS_ALLOWED)
    }
}

/// [`plain_run`], as a function of its own: registers in, an index out, for
/// the scan every string starts with.
#[inline(never)]
fn plain_end(s: &[u8], i: usize, controls: bool) -> usize {
    plain_run(s, i, controls)
}

/// Where a decoded string's bytes are.
#[derive(Clone, Copy)]
enum Text {
    /// In the input, between these offsets: it held no escape.
    Input(usize, usize),
    /// In the parser's `scratch`.
    Scratch,
}

/// The keys of one parse, by their bytes in the input: a two-way
/// set-associative table of `SLOTS` entries, each the offsets of a key's
/// bytes and the String or Symbol made for it. A set holds its last two
/// keys, the one used last first, so two keys of a document that fall in
/// one set do not push each other out in turn (one slot each, they missed
/// a fifth of twitter.json's keys). It lives in the parser, on the stack of
/// the `parse` call, where the GC sees the values; a key past `MAX_KEY`
/// bytes is not kept.
///
/// Its entries are a `nupur::stack::Table`'s, made without clearing them,
/// each read only once written.
struct KeyCache {
    /// A key's bytes' offsets in the input, and the key, typed as made: a
    /// hit reads nothing of the object. `None` for a key seen once and not
    /// made here: the machine made it, with its Hash.
    entries: nupur::stack::Table<(u32, u32, Option<Key>), SLOTS>,
}

const SET_BITS: u32 = 7;
const SLOTS: usize = 2 << SET_BITS;
const MAX_KEY: usize = 48;

impl KeyCache {
    fn new() -> KeyCache {
        KeyCache {
            entries: nupur::stack::Table::new(),
        }
    }

    /// The first slot of the set the key at `a..b` of the input `s` falls
    /// in: its first and last eight bytes (the first alone, masked to its
    /// length, for a shorter key) and its length, multiplied once, the top
    /// bits taken. A hash of every byte is a multiply a byte, each waiting
    /// on the last: it took longer than the rest of a lookup.
    #[inline]
    fn set(s: &[u8], a: usize, b: usize) -> usize {
        let len = b - a;
        let word = |at: usize| -> u64 {
            let mut w = [0u8; 8];
            match s.get(at..at + 8) {
                Some(c) => w.copy_from_slice(c),
                /* Near the input's end: as much as there is. */
                None => {
                    let rest = s.get(at..).unwrap_or_default();
                    w.iter_mut().zip(rest).for_each(|(d, &c)| *d = c);
                }
            }
            u64::from_le_bytes(w)
        };
        let first = word(a);
        let h = if len >= 8 {
            first ^ word(b - 8).rotate_left(29)
        } else {
            first & (u64::MAX >> (64 - 8 * len))
        };
        let h = (h ^ len as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        usize::try_from(h >> (64 - SET_BITS)).unwrap_or(0) * 2
    }

    /// The key at entry `i`, if it is the key of `n` bytes at `a` of the
    /// input `s`.
    #[inline(always)]
    fn holds(&self, i: usize, s: &[u8], a: usize, n: usize) -> Option<Option<Key>> {
        let (ca, cb, k) = self.entries.get(i)?;
        let (Ok(ca), Ok(cb)) = (usize::try_from(ca), usize::try_from(cb)) else {
            return None;
        };
        (cb - ca == n && same_bytes(s, ca, a, n)).then_some(k)
    }

    /// What the cache holds of the key at `a..b` of the input `s`. The
    /// set's first entry - the key used last, most often this one - is
    /// looked at here, in the caller; its second out of line.
    #[inline(always)]
    fn get(&mut self, s: &[u8], a: usize, b: usize) -> Found {
        let n = b.wrapping_sub(a);
        if n == 0 || n > MAX_KEY || b > s.len() {
            return Found::Miss(NO_SET);
        }
        let i = Self::set(s, a, b);
        match self.holds(i, s, a, n) {
            Some(Some(k)) => Found::Key(k),
            Some(None) => Found::Seen(i),
            None => self.get_second(i, s, a, n),
        }
    }

    #[inline(never)]
    fn get_second(&mut self, i: usize, s: &[u8], a: usize, n: usize) -> Found {
        match self.holds(i + 1, s, a, n) {
            Some(k) => {
                /* Used last now: first in its set. */
                self.entries.swap(i, i + 1);
                match k {
                    Some(k) => Found::Key(k),
                    None => Found::Seen(i),
                }
            }
            None => Found::Miss(i),
        }
    }

    /// The key of the entry `i`, which [`get`](Self::get) found seen.
    #[inline]
    fn fill(&mut self, i: usize, key: Key) {
        if let Some((ca, cb, _)) = self.entries.get(i) {
            self.entries.set(i, (ca, cb, Some(key)));
        }
    }

    /// Keep the key at `a..b` of the input, first in the set `i` that
    /// [`get`](Self::get) missed it in ([`NO_SET`]: a key not kept).
    #[inline]
    fn put(&mut self, i: usize, a: usize, b: usize, key: Option<Key>) {
        if i == NO_SET {
            return;
        }
        let (Ok(ca), Ok(cb)) = (u32::try_from(a), u32::try_from(b)) else {
            return;
        };
        /* The set's first entry moves second, its second is dropped. */
        self.entries.swap(i, i + 1);
        self.entries.set(i, (ca, cb, key));
    }
}

/// The set of a key the cache does not keep: empty, or past `MAX_KEY`.
const NO_SET: usize = usize::MAX;

/// Whether the `n` bytes of `s` at `x` and at `y` are the same: compared a
/// word at a time, the last word the one that ends at the key's end -
/// `memcmp` was a call a key. A key shorter than a word is one masked
/// word, or a slice where the input ends within it.
#[inline(always)]
fn same_bytes(s: &[u8], x: usize, y: usize, n: usize) -> bool {
    let word = |at: usize| -> Option<u64> {
        let c: [u8; 8] = s.get(at..at + 8)?.try_into().ok()?;
        Some(u64::from_le_bytes(c))
    };
    if n >= 8 {
        let mut k = 0;
        while k + 8 < n {
            if word(x + k) != word(y + k) {
                return false;
            }
            k += 8;
        }
        let (p, q) = (word(x + n - 8), word(y + n - 8));
        return p.is_some() && p == q;
    }
    match (word(x), word(y)) {
        (Some(p), Some(q)) => (p ^ q) & ((1u64 << (8 * n)) - 1) == 0,
        _ => s.get(x..x + n) == s.get(y..y + n),
    }
}

/// What the key cache holds of a key.
#[derive(Clone, Copy)]
enum Found {
    /// The key, made.
    Key(Key),
    /// That it was seen, at this entry, and not made here.
    Seen(usize),
    /// Nothing: it would go in this set ([`NO_SET`] when it is not kept).
    Miss(usize),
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
