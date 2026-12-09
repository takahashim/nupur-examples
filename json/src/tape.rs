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
    /// An integer past an `i64`: its decimal digits, in `strings`.
    Big {
        off: u32,
        len: u32,
    },
    /// A string with no escape: its bytes, in the source (valid UTF-8).
    Str {
        off: u32,
        len: u32,
    },
    /// A string with an escape, or one an edit put in: its decoded bytes,
    /// in `strings`.
    Esc {
        off: u32,
        len: u32,
    },
    /// `span` is the container's index in [`Tape::spans`].
    Array {
        len: u32,
        end: u32,
        span: u32,
    },
    Object {
        len: u32,
        end: u32,
        span: u32,
    },
}

/* A container's third field fits beside the tag: the tape stays 16 bytes
 * an entry. */
const _: () = assert!(core::mem::size_of::<Entry>() == 16);

/// Where a container's text lies in the source, from its bracket to the one
/// past its closing bracket; whether it was given there at all (an edit
/// makes containers that were not, and changes those around them); and
/// whether that text is canonical - exactly the bytes the tape's writer
/// would write for it, so a writer may copy it.
#[derive(Clone, Copy, Debug)]
///
/// Its fields are this module's to write - by the parser, the generator's
/// recorder and the splice beside them - since `to_json` copies the source
/// text of whatever span says it is canonical.
pub struct Span {
    start: u32,
    stop: u32,
    given: bool,
    canonical: bool,
}

impl Span {
    /// Where the text starts in the source.
    pub fn start(&self) -> u32 {
        self.start
    }
    /// Where the text ends in the source.
    pub fn stop(&self) -> u32 {
        self.stop
    }
    /// Whether the source holds this container's text at all.
    pub fn given(&self) -> bool {
        self.given
    }
    /// Whether that text is the bytes the tape's writer would write.
    pub fn canonical(&self) -> bool {
        self.canonical
    }

    /// A container's span after an edit: no text of the source is it.
    const EDITED: Span = Span {
        start: 0,
        stop: 0,
        given: false,
        canonical: false,
    };
}

///
/// Made only here - by [`parse`], by [`Record::finish`] and by
/// [`Tape::spliced`] - so the invariants a reader relies on (a container's
/// `end` past its last descendant, its `len` its children, its span's
/// flags) are written in this module alone; outside it a tape is read.
pub struct Tape {
    entries: Vec<Entry>,
    /// The text parsed, owned - and shared by the documents edits make
    /// from this one: a string with no escape points into it.
    source: std::sync::Arc<Vec<u8>>,
    /// The decoded bytes of the strings that held an escape, and the digits
    /// of every Bignum.
    strings: Vec<u8>,
    /// Every container's [`Span`], in the order they open.
    spans: Vec<Span>,
    /// The top-level value's text, with no whitespace around it; `None`
    /// once an edit has changed it.
    root: Option<(u32, u32)>,
}

impl Tape {
    /// The entries, in document order.
    #[inline]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The source text.
    #[inline]
    pub fn source(&self) -> &[u8] {
        &self.source
    }

    /// The top-level value's text in the source, unless an edit changed it.
    pub fn root(&self) -> Option<(u32, u32)> {
        self.root
    }

    /// The bytes a string (or a Bignum's digits) entry stands for.
    #[inline]
    pub fn text(&self, e: &Entry) -> &[u8] {
        let (buf, off, len) = match *e {
            Entry::Str { off, len } => (&**self.source, off, len),
            Entry::Esc { off, len } | Entry::Big { off, len } => {
                (self.strings.as_slice(), off, len)
            }
            _ => return &[],
        };
        let (o, l) = (off as usize, len as usize);
        buf.get(o..o + l).unwrap_or_default()
    }

    /// Bytes the tape holds, for the GC's accounting (a source shared with
    /// other documents counted in each).
    pub fn heap_size(&self) -> usize {
        self.entries.capacity() * core::mem::size_of::<Entry>()
            + self.spans.capacity() * core::mem::size_of::<Span>()
            + self.source.capacity()
            + self.strings.capacity()
    }

    /// The source text of the container entry `e`, if it is one.
    pub fn span(&self, e: &Entry) -> Option<&Span> {
        match *e {
            Entry::Array { span, .. } | Entry::Object { span, .. } => self.spans.get(span as usize),
            _ => None,
        }
    }

    /// The source bytes from `start` to `stop`.
    pub fn source_text(&self, start: u32, stop: u32) -> &[u8] {
        self.source
            .get(start as usize..stop as usize)
            .unwrap_or_default()
    }
}

/// A tape made beside the text a generator writes (`Document.new`): each
/// value is recorded as it is written, so nothing is parsed again. The
/// text is the source; every container's span is given; and as long as the
/// generator writes as `to_json` would (no layout, the default escapes),
/// every container is canonical but one that holds text a `to_json` of the
/// caller's answered, which is parsed as a fragment.
pub struct Record {
    entries: Vec<Entry>,
    strings: Vec<u8>,
    spans: Vec<Span>,
    clean: bool,
}

/// A container [`Record::open`] began.
pub struct Opened {
    at: usize,
    span: u32,
    outer: bool,
    object: bool,
}

/// A position or length in the text being written, which a document holds
/// in 32 bits.
fn pos32(n: usize) -> Result<u32, ParseError> {
    u32::try_from(n).map_err(|_| ParseError("a document past 4 GiB"))
}

impl Record {
    pub fn new() -> Record {
        Record {
            entries: Vec::new(),
            strings: Vec::new(),
            spans: Vec::new(),
            clean: true,
        }
    }

    pub fn push(&mut self, e: Entry) -> Result<(), ParseError> {
        self.entries
            .try_reserve(1)
            .map_err(|_| ParseError("out of memory"))?;
        self.entries.push(e);
        Ok(())
    }

    /// A Bignum's digits.
    pub fn big(&mut self, digits: &[u8]) -> Result<(), ParseError> {
        let (off, len) = self.keep(digits)?;
        self.push(Entry::Big { off, len })
    }

    /// A string whose text `raw` was written quoted at `before..after`: in
    /// place when it was written with no escape, else its bytes kept.
    pub fn string(&mut self, raw: &[u8], before: usize, after: usize) -> Result<(), ParseError> {
        if after - before == raw.len() + 2 {
            let (off, len) = (pos32(before + 1)?, pos32(raw.len())?);
            return self.push(Entry::Str { off, len });
        }
        let (off, len) = self.keep(raw)?;
        self.push(Entry::Esc { off, len })
    }

    fn keep(&mut self, bytes: &[u8]) -> Result<(u32, u32), ParseError> {
        let off = pos32(self.strings.len())?;
        self.strings
            .try_reserve(bytes.len())
            .map_err(|_| ParseError("out of memory"))?;
        self.strings.extend_from_slice(bytes);
        Ok((off, pos32(bytes.len())?))
    }

    /// A container whose bracket is about to be written at `pos`.
    pub fn open(&mut self, object: bool, pos: usize) -> Result<Opened, ParseError> {
        let span = pos32(self.spans.len())?;
        self.spans
            .try_reserve(1)
            .map_err(|_| ParseError("out of memory"))?;
        self.spans.push(Span {
            start: pos32(pos)?,
            stop: 0,
            given: true,
            canonical: false,
        });
        let at = self.entries.len();
        self.push(if object {
            Entry::Object {
                len: 0,
                end: 0,
                span,
            }
        } else {
            Entry::Array {
                len: 0,
                end: 0,
                span,
            }
        })?;
        let outer = core::mem::replace(&mut self.clean, true);
        Ok(Opened {
            at,
            span,
            outer,
            object,
        })
    }

    /// The container `o`, its `len` children written and its closing
    /// bracket ending at `pos`.
    pub fn close(&mut self, o: Opened, len: usize, pos: usize) -> Result<(), ParseError> {
        let (len, end) = (pos32(len)?, pos32(self.entries.len())?);
        let span = o.span;
        if let Some(e) = self.entries.get_mut(o.at) {
            *e = if o.object {
                Entry::Object { len, end, span }
            } else {
                Entry::Array { len, end, span }
            };
        }
        let canonical = self.clean;
        if let Some(sp) = self.spans.get_mut(span as usize) {
            sp.stop = pos32(pos)?;
            sp.canonical = canonical;
        }
        self.clean = o.outer && canonical;
        Ok(())
    }

    /// Text the generator did not write itself - a `to_json`'s answer, now
    /// `s[start..]` - parsed into the tape: one value, which must be JSON.
    pub fn fragment(
        &mut self,
        s: &[u8],
        start: usize,
        stack_low: fn() -> bool,
    ) -> Result<(), ParseError> {
        let mut b = Builder {
            s,
            pos: start,
            entries: core::mem::take(&mut self.entries),
            strings: core::mem::take(&mut self.strings),
            spans: core::mem::take(&mut self.spans),
            clean: true,
            stack_low,
            cancel: None,
        };
        b.ws();
        let parsed = b.value(0);
        b.ws();
        let whole = b.pos == s.len();
        self.entries = b.entries;
        self.strings = b.strings;
        self.spans = b.spans;
        self.clean &= b.clean;
        parsed?;
        if !whole {
            return Err(ParseError("unexpected token after the value"));
        }
        Ok(())
    }

    /// The tape, its source the text written.
    pub fn finish(self, source: Vec<u8>) -> Result<Tape, ParseError> {
        let len = pos32(source.len())?;
        Ok(Tape {
            entries: self.entries,
            source: std::sync::Arc::new(source),
            strings: self.strings,
            spans: self.spans,
            root: Some((0, len)),
        })
    }
}

/// An edit for [`Tape::spliced`]: the entries `cut` go, and `key` (an
/// object's new key) and `insert`'s entries come in their place; `parent`,
/// the last of `ancestors` (the containers from the root down to it),
/// gains or loses `grow` children. A key is a `&str`: only UTF-8 text
/// enters a tape.
pub struct Splice<'a> {
    pub ancestors: &'a [usize],
    pub parent: usize,
    pub cut: core::ops::Range<usize>,
    pub grow: i64,
    pub key: Option<&'a str>,
    pub insert: Option<&'a Tape>,
}

fn out_of_memory<E>(_: E) -> ParseError {
    ParseError("out of memory")
}

impl Tape {
    /// This tape with `edit` made: one copy of the entries, the source
    /// shared. The containers around the place keep no span; what came in
    /// has none; what was not touched keeps its own.
    pub fn spliced(&self, edit: Splice<'_>) -> Result<Tape, ParseError> {
        let Splice {
            ancestors,
            parent,
            cut,
            grow,
            key,
            insert,
        } = edit;
        let (a, b) = (cut.start, cut.end);
        if a > b || b > self.entries.len() {
            return Err(ParseError("an edit past the tape"));
        }
        let ins = insert.map_or(&[][..], |t| t.entries.as_slice());
        let added = ins.len() + usize::from(key.is_some());
        let count = self.entries.len() - (b - a) + added;
        pos32(count)?;
        let delta = i64::try_from(added).map_err(|_| ParseError("an edit past the tape"))?
            - i64::try_from(b - a).map_err(|_| ParseError("an edit past the tape"))?;
        /* Within u32: the new count is, and every end is at most it. */
        let shift = |end: u32| -> Result<u32, ParseError> {
            u32::try_from(i64::from(end) + delta).map_err(|_| ParseError("an edit past the tape"))
        };

        let mut strings = Vec::new();
        strings
            .try_reserve(
                self.strings.len()
                    + insert.map_or(0, |t| t.strings.len() + t.source.len())
                    + key.map_or(0, str::len),
            )
            .map_err(out_of_memory)?;
        strings.extend_from_slice(&self.strings);
        let mut spans = Vec::new();
        spans
            .try_reserve(self.spans.len() + insert.map_or(0, |t| t.spans.len()))
            .map_err(out_of_memory)?;
        spans.extend_from_slice(&self.spans);
        let mut entries = Vec::new();
        entries.try_reserve_exact(count).map_err(out_of_memory)?;

        /* Before the place: the containers around it end later, and the
         * parent holds one more or one fewer; none of their text is theirs. */
        entries.extend_from_slice(self.entries.get(..a).unwrap_or_default());
        for &c in ancestors {
            let span = match entries.get_mut(c) {
                Some(Entry::Array { len, end, span } | Entry::Object { len, end, span }) => {
                    *end = shift(*end)?;
                    if c == parent {
                        *len = u32::try_from(i64::from(*len) + grow)
                            .map_err(|_| ParseError("an edit past the tape"))?;
                    }
                    *span
                }
                _ => return Err(ParseError("an edit's ancestor is not a container")),
            };
            if let Some(sp) = spans.get_mut(span as usize) {
                *sp = Span::EDITED;
            }
        }

        /* The new key and value, their strings moved into this tape's. */
        let text = |bytes: &[u8], strings: &mut Vec<u8>| -> Result<(u32, u32), ParseError> {
            let off = pos32(strings.len())?;
            strings.extend_from_slice(bytes);
            Ok((off, pos32(bytes.len())?))
        };
        if let Some(k) = key {
            let (off, len) = text(k.as_bytes(), &mut strings)?;
            entries.push(Entry::Esc { off, len });
        }
        if let Some(t) = insert {
            let at = pos32(entries.len())?;
            let first_span = pos32(spans.len())?;
            spans.extend(t.spans.iter().map(|_| Span::EDITED));
            let past = || ParseError("an edit past the tape");
            for e in &t.entries {
                entries.push(match *e {
                    Entry::Str { .. } | Entry::Esc { .. } => {
                        let (off, len) = text(t.text(e), &mut strings)?;
                        Entry::Esc { off, len }
                    }
                    Entry::Big { .. } => {
                        let (off, len) = text(t.text(e), &mut strings)?;
                        Entry::Big { off, len }
                    }
                    Entry::Array { len, end, span } => Entry::Array {
                        len,
                        end: end.checked_add(at).ok_or_else(past)?,
                        span: span.checked_add(first_span).ok_or_else(past)?,
                    },
                    Entry::Object { len, end, span } => Entry::Object {
                        len,
                        end: end.checked_add(at).ok_or_else(past)?,
                        span: span.checked_add(first_span).ok_or_else(past)?,
                    },
                    other => other,
                });
            }
        }

        /* After the place: every container ends `delta` entries along. */
        let from = entries.len();
        entries.extend_from_slice(self.entries.get(b..).unwrap_or_default());
        if delta != 0 {
            for e in entries.get_mut(from..).unwrap_or_default() {
                if let Entry::Array { end, .. } | Entry::Object { end, .. } = e {
                    *end = shift(*end)?;
                }
            }
        }

        Ok(Tape {
            entries,
            source: std::sync::Arc::clone(&self.source),
            strings,
            spans,
            root: None,
        })
    }
}

pub struct ParseError(pub &'static str);

const MAX_DEPTH: u32 = 10_000;

const STRING_END: crate::bytes::ByteSet = crate::bytes::ByteSet::new(0x20, b"\"\\", false);

struct Builder<'a> {
    s: &'a [u8],
    pos: usize,
    entries: Vec<Entry>,
    strings: Vec<u8>,
    spans: Vec<Span>,
    /// Whether the container being read is canonical so far.
    clean: bool,
    stack_low: fn() -> bool,
    /// Asked every [`CANCEL_EVERY`] elements, when the parse runs with the
    /// GVL released: Ruby's request for the thread back stops it.
    cancel: Option<&'a nupur::gvl::Cancel>,
}

/// How many elements of an array or object pass between two asks of the
/// `Cancel`: one atomic load each time, a few microseconds of parsing.
const CANCEL_EVERY: u32 = 4096;

/// Parse `source` (valid UTF-8, checked by the caller) into a tape, which
/// keeps it; with `cancel`, stopped part-way when Ruby asks.
pub fn parse(
    source: Vec<u8>,
    stack_low: fn() -> bool,
    cancel: Option<&nupur::gvl::Cancel>,
) -> Result<Tape, ParseError> {
    if u32::try_from(source.len()).is_err() {
        return Err(ParseError("source too long"));
    }
    let b = build(&source, stack_low, cancel)?;
    Ok(Tape {
        entries: b.entries,
        source: std::sync::Arc::new(source),
        strings: b.strings,
        spans: b.spans,
        root: Some(b.root),
    })
}

struct Built {
    entries: Vec<Entry>,
    strings: Vec<u8>,
    spans: Vec<Span>,
    root: (u32, u32),
}

/// An offset in the source, which [`parse`] holds under `u32::MAX` bytes.
#[allow(
    clippy::cast_possible_truncation,
    reason = "parse refuses a source of u32::MAX bytes or more"
)]
#[cfg_attr(
    dylint_lib = "nupur_lints",
    allow(
        c_integer_outside_int,
        reason = "a source offset, under u32::MAX by parse's check"
    )
)]
fn off(i: usize) -> u32 {
    i as u32
}

fn build(
    s: &[u8],
    stack_low: fn() -> bool,
    cancel: Option<&nupur::gvl::Cancel>,
) -> Result<Built, ParseError> {
    let mut b = Builder {
        s,
        pos: 0,
        entries: Vec::new(),
        strings: Vec::new(),
        spans: Vec::new(),
        clean: true,
        stack_low,
        cancel,
    };
    /* A guess from the size, so most documents never regrow. */
    b.entries
        .try_reserve(s.len() / 6 + 16)
        .map_err(|_| ParseError("out of memory"))?;
    b.ws();
    let start = b.pos;
    b.value(0)?;
    let root = (off(start), off(b.pos));
    b.ws();
    if b.pos != s.len() {
        return Err(ParseError("unexpected token at end of stream"));
    }
    Ok(Built {
        entries: b.entries,
        strings: b.strings,
        spans: b.spans,
        root,
    })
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
        /* Whitespace skipped makes the container being read other than the
         * writer's text (outside one, `clean` answers nothing). */
        self.clean &= i == self.pos;
        self.pos = i;
    }

    /// Opens a container at the cursor: its span's slot and the outer
    /// container's cleanness, for [`close`](Self::close).
    fn open(&mut self) -> Result<(u32, bool), ParseError> {
        self.spans
            .try_reserve(1)
            .map_err(|_| ParseError("out of memory"))?;
        self.spans.push(Span {
            start: off(self.pos),
            stop: 0,
            given: true,
            canonical: false,
        });
        let outer = core::mem::replace(&mut self.clean, true);
        Ok((off(self.spans.len() - 1), outer))
    }

    /// Closes the container [`open`](Self::open) began, the cursor past its
    /// closing bracket: an outer container is canonical only if this is.
    fn close(&mut self, span: u32, outer: bool) {
        let canonical = self.clean;
        if let Some(sp) = self.spans.get_mut(span as usize) {
            sp.stop = off(self.pos);
            sp.canonical = canonical;
        }
        self.clean = outer && canonical;
    }

    fn push(&mut self, e: Entry) -> Result<usize, ParseError> {
        self.entries
            .try_reserve(1)
            .map_err(|_| ParseError("out of memory"))?;
        self.entries.push(e);
        Ok(self.entries.len() - 1)
    }

    fn value(&mut self, depth: u32) -> Result<(), ParseError> {
        match self.peek() {
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => {
                let e = self.string()?;
                self.push(e).map(|_| ())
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

    /// Stops the parse when Ruby has asked for the thread back, every
    /// [`CANCEL_EVERY`] elements.
    #[inline(always)]
    fn ask_cancel(&self, len: u32) -> Result<(), ParseError> {
        if len.is_multiple_of(CANCEL_EVERY)
            && self.cancel.is_some_and(nupur::gvl::Cancel::requested)
        {
            return Err(ParseError("parse interrupted"));
        }
        Ok(())
    }

    fn enter(&self, depth: u32) -> Result<(), ParseError> {
        if depth > MAX_DEPTH || (depth.is_multiple_of(8) && (self.stack_low)()) {
            return Err(ParseError("nesting too deep"));
        }
        Ok(())
    }

    fn array(&mut self, depth: u32) -> Result<(), ParseError> {
        self.enter(depth)?;
        let (span, outer) = self.open()?;
        self.pos += 1;
        let at = self.push(Entry::Array {
            len: 0,
            end: 0,
            span,
        })?;
        let mut len: u32 = 0;
        self.ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
        } else {
            loop {
                self.ws();
                self.value(depth)?;
                len += 1;
                self.ask_cancel(len)?;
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
        let end = self.entries.len() as u32;
        self.entries[at] = Entry::Array { len, end, span };
        self.close(span, outer);
        Ok(())
    }

    fn object(&mut self, depth: u32) -> Result<(), ParseError> {
        self.enter(depth)?;
        let (span, outer) = self.open()?;
        self.pos += 1;
        let at = self.push(Entry::Object {
            len: 0,
            end: 0,
            span,
        })?;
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
                let e = self.string()?;
                self.push(e)?;
                self.ws();
                if self.peek() != Some(b':') {
                    return Err(ParseError("expected ':'"));
                }
                self.pos += 1;
                self.ws();
                self.value(depth)?;
                len += 1;
                self.ask_cancel(len)?;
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
        let end = self.entries.len() as u32;
        self.entries[at] = Entry::Object { len, end, span };
        self.close(span, outer);
        Ok(())
    }

    /// The string at the cursor: in place in the source when it holds no
    /// escape, else decoded onto the end of `strings`.
    fn string(&mut self) -> Result<Entry, ParseError> {
        let s = self.s;
        let start = self.pos + 1;
        let run_end = crate::bytes::find(s, start, &STRING_END);
        if s.get(run_end) == Some(&b'"') {
            self.pos = run_end + 1;
            return Ok(Entry::Str {
                off: start as u32,
                len: (run_end - start) as u32,
            });
        }
        let out = &mut self.strings;
        let off = out.len();
        let mut i = start;
        loop {
            let run_end = crate::bytes::find(s, i, &STRING_END);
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
        self.clean = false;
        Ok(Entry::Esc {
            off: off as u32,
            len: (out.len() - off) as u32,
        })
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
        let digits = |i: &mut usize, acc: &mut u64| digits_swar(s, i, acc);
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
                if neg_e {
                    i64::from(i32::MIN)
                } else {
                    i64::from(i32::MAX)
                }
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
                /* "-0" is written "0". */
                self.clean &= !(negative && n == 0);
                return self
                    .push(Entry::Int(if negative { -n } else { n }))
                    .map(|_| ());
            }
            /* The digits go with the decoded strings, so a Bignum an edit
             * brings in is stored as one parsed here is. */
            let off = self.strings.len();
            self.strings
                .try_reserve(text.len())
                .map_err(|_| ParseError("out of memory"))?;
            self.strings.extend_from_slice(text);
            return self
                .push(Entry::Big {
                    off: off as u32,
                    len: text.len() as u32,
                })
                .map(|_| ());
        }
        if let Some(p) = point {
            /* Saturating, as `parse`'s: past `i64::MIN` is past the low end. */
            exponent = exponent.saturating_sub((nd - p) as i64);
        }
        let ndi = nd as i64;
        let d = if exponent >= i64::from(i32::MAX) {
            if negative {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            }
        } else if exponent <= i64::from(i32::MIN) || (nd <= 18 && ndi + exponent < -324) {
            if negative {
                -0.0
            } else {
                0.0
            }
        } else if nd > 18 || ndi + exponent < -307 {
            core::str::from_utf8(text)
                .ok()
                .and_then(|t| t.parse::<f64>().ok())
                .ok_or(ParseError("invalid number"))?
        } else {
            crate::eisel_lemire::s2d(exponent, mantissa, negative)
        };
        /* A float is written in json's shortest form, whatever its text. */
        self.clean = false;
        self.push(Entry::Float(d)).map(|_| ())
    }
}

/// The decimal digits at `*i`, accumulated into `*acc` - wrapping, as the
/// json gem's accumulator wraps, which a mantissa of more than 19 digits
/// does not use - and how many there were. Eight at a time where eight are
/// digits (json's SWAR test and conversion), then one at a time.
#[inline(always)]
fn digits_swar(s: &[u8], i: &mut usize, acc: &mut u64) -> usize {
    let from = *i;
    while let Some(chunk) = s.get(*i..*i + 8) {
        let mut w = [0u8; 8];
        w.copy_from_slice(chunk);
        let x = u64::from_le_bytes(w);
        /* Each byte 0x30..=0x39 maps to a nibble pair 0x33. */
        let m = (x & 0xF0F0_F0F0_F0F0_F0F0)
            | ((x.wrapping_add(0x0606_0606_0606_0606) & 0xF0F0_F0F0_F0F0_F0F0) >> 4);
        if m != 0x3333_3333_3333_3333 {
            break;
        }
        *acc = acc.wrapping_mul(100_000_000).wrapping_add(eight_digits(x));
        *i += 8;
    }
    while let Some(&d) = s.get(*i) {
        if !d.is_ascii_digit() {
            break;
        }
        *acc = acc.wrapping_mul(10).wrapping_add(u64::from(d - b'0'));
        *i += 1;
    }
    *i - from
}

/// Eight ASCII digits, the first in the lowest byte, as their value
/// (simdjson's `parse_eight_digits_unrolled`).
#[inline(always)]
fn eight_digits(x: u64) -> u64 {
    const MASK: u64 = 0x0000_00FF_0000_00FF;
    const MUL1: u64 = 0x000F_4240_0000_0064; // 100 + (1000000 << 32)
    const MUL2: u64 = 0x0000_2710_0000_0001; // 1 + (10000 << 32)
    let v = x.wrapping_sub(0x3030_3030_3030_3030);
    let v = v.wrapping_mul(10).wrapping_add(v >> 8);
    ((v & MASK)
        .wrapping_mul(MUL1)
        .wrapping_add(((v >> 16) & MASK).wrapping_mul(MUL2)))
        >> 32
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

#[cfg(test)]
mod tests {
    use super::{digits_swar, parse, Entry};

    /// Each container's text and whether it is canonical, in tape order.
    fn spans(text: &str) -> Vec<(String, bool)> {
        let tape = parse(text.as_bytes().to_vec(), || false, None)
            .ok()
            .unwrap();
        tape.entries
            .iter()
            .filter_map(|e| tape.span(e))
            .map(|sp| {
                let t = std::str::from_utf8(tape.source_text(sp.start, sp.stop)).unwrap();
                (t.to_owned(), sp.canonical)
            })
            .collect()
    }

    #[test]
    fn spans_cover_each_container_and_say_when_it_is_canonical() {
        let c = |t: &str, k: bool| (t.to_owned(), k);
        assert_eq!(
            spans(r#"[1,"a",[true,null],{}]"#),
            [
                c(r#"[1,"a",[true,null],{}]"#, true),
                c("[true,null]", true),
                c("{}", true),
            ]
        );
        /* Whitespace, a float, an escape or "-0" spoils the container that
         * holds it and every one around it, never a sibling. */
        for (text, inner) in [
            (r#"{"a":[1, 2],"b":[3]}"#, "[1, 2]"),
            (r#"{"a":[1.5],"b":[3]}"#, "[1.5]"),
            (r#"{"a":["\n"],"b":[3]}"#, r#"["\n"]"#),
            (r#"{"a":[-0],"b":[3]}"#, "[-0]"),
            (r#"{"a":[ ],"b":[3]}"#, "[ ]"),
        ] {
            assert_eq!(
                spans(text),
                [c(text, false), c(inner, false), c("[3]", true)],
                "{text}"
            );
        }
        assert_eq!(spans(r#"{"\u0041":1}"#), [c(r#"{"\u0041":1}"#, false)]);
        assert_eq!(
            spans("[-1,0,12345678901234567890]"),
            [c("[-1,0,12345678901234567890]", true)]
        );
        let tape = parse(b" \n [1] \t".to_vec(), || false, None).ok().unwrap();
        assert_eq!(tape.root, Some((3, 6)));
        assert!(matches!(tape.entries[0], Entry::Array { span: 0, .. }));
    }

    #[test]
    fn swar_digits_match_one_at_a_time() {
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..200_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = (x % 30) as usize;
            let mut s: Vec<u8> = (0..n)
                .map(|k| b'0' + ((x >> (k % 60)) % 10) as u8)
                .collect();
            s.push(if x & 1 == 0 { b'.' } else { b',' });
            s.extend_from_slice(b"123");
            let (mut i, mut acc) = (0usize, 7u64);
            let got = digits_swar(&s, &mut i, &mut acc);
            let mut want_acc = 7u64;
            for &d in &s[..n] {
                want_acc = want_acc.wrapping_mul(10).wrapping_add(u64::from(d - b'0'));
            }
            assert_eq!(
                (got, i, acc),
                (n, n, want_acc),
                "{:?}",
                String::from_utf8_lossy(&s)
            );
        }
    }
}
