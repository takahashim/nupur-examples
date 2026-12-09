//! `NupurJSON.generate`: a Ruby value as JSON text, byte for byte what the
//! json gem (3.1.0) writes for it - its dispatch on the value's class, its
//! number and string forms, its layout options - for the values written
//! natively. Anything else is the general case: refused in strict mode, as
//! the json gem refuses it; otherwise (later) handed to its `to_json`.
//!
//! In strict mode no Ruby code of the caller's runs: the values are read
//! through Nupur by type and header class, a Hash walked in place.

use nupur::encoding::Encoding;
use nupur::rb::call::IdConst;
use nupur::rb::{
    prelude::*, Error, Integer, Kind, RArray, RClass, RHash, RModule, RString, Ruby, Symbol, Value,
};
use nupur::string::ReadError;

use crate::errors::{generator_error, nesting_error, no_memory};
use crate::escape::{self, Mode};
use crate::fpconv;

/// The generator's options, as the json gem's `State` reads them.
pub struct Options {
    pub indent: Vec<u8>,
    pub space: Vec<u8>,
    pub space_before: Vec<u8>,
    pub object_nl: Vec<u8>,
    pub array_nl: Vec<u8>,
    /// 0 is no limit, as in the json gem - but see [`HARD_DEPTH`].
    pub max_nesting: u64,
    pub depth: u64,
    pub allow_nan: bool,
    pub ascii_only: bool,
    pub script_safe: bool,
    pub strict: bool,
    pub allow_duplicate_key: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            indent: Vec::new(),
            space: Vec::new(),
            space_before: Vec::new(),
            object_nl: Vec::new(),
            array_nl: Vec::new(),
            max_nesting: 100,
            depth: 0,
            allow_nan: false,
            ascii_only: false,
            script_safe: false,
            strict: false,
            allow_duplicate_key: false,
        }
    }
}

/// The deepest nesting written whatever `max_nesting` says: `max_nesting: 0`
/// is "no limit" in the json gem, where a cycle ends in `SystemStackError`.
/// Here the native stack is asked at every level as well, so this is a
/// backstop, not the bound that usually stops a cycle.
const HARD_DEPTH: u64 = 100_000;

pub struct Generator<'a> {
    ruby: &'a Ruby,
    opts: &'a Options,
    out: Vec<u8>,
    depth: u64,
    stack_low: fn() -> bool,
    /// The native-stack check, asked at every container: see
    /// [`enter`](Self::enter).
    stack: nupur::stack::StackGuard,
    /// The tape recorded beside the text, for `Document.new`.
    rec: Option<crate::tape::Record>,
    /// Keys written so far, as written: see [`KeyCache`]. The caller's,
    /// made where it lives: 2KB, which a generator built by value would
    /// copy at each call.
    keys: &'a mut KeyCache,
    /// The state handed to `to_json`, made at the first call and kept for
    /// the rest of the generate - the json gem hands one state on, too - on
    /// the stack with the generator, where the GC's scan sees it.
    state: Option<Value>,
}

/// The keys one `generate` has written, each with where its text is in the
/// output (quoted and escaped, as written): a document repeats its keys,
/// and a hit is a copy of that text, the output's own. Keyed by the key's
/// identity - a frozen String or a Symbol never changes, so the same
/// object writes the same text - and only a frozen plain String or a Symbol
/// is kept, never one whose `to_s` is called. The keys are held here, in
/// the generator, which is a local of the call: on the stack, where the
/// GC's scan sees and pins them, so none is freed or moved and its identity
/// taken by another meanwhile. Two ways a set, the one used last first, as
/// the parser's cache.
pub struct KeyCache {
    /// Each entry a key, where its text is in the output, the text's
    /// length, and whether the key is a Symbol: a `nupur::stack::Table`'s,
    /// made without clearing them and read only once written.
    entries: nupur::stack::Table<(Value, u32, u8, bool), KEY_SLOTS>,
}

/// Two ways in each of 64 sets: the keys a document repeats are few (94 in
/// twitter.json, the 64 most used of citm_catalog's 321 are 99% of its
/// pairs). Making the cache clears a mark an entry, not the entries: 2KB
/// cleared at each call was a tenth of a small document's.
const KEY_SET_BITS: u32 = 6;
const KEY_SLOTS: usize = 2 << KEY_SET_BITS;
/// The longest key text kept.
const KEY_MAX: usize = 64;

impl KeyCache {
    #[inline(always)]
    pub fn new(_: &Ruby) -> KeyCache {
        KeyCache {
            entries: nupur::stack::Table::new(),
        }
    }

    #[inline]
    fn set(k: Value) -> usize {
        usize::try_from(k.identity_hash() >> (64 - KEY_SET_BITS)).unwrap_or(0) * 2
    }

    /// What the slot `i` holds of `k`, if it holds `k`.
    #[inline(always)]
    fn holds(&self, i: usize, k: Value) -> Option<(usize, usize, bool)> {
        let (key, at, len, sym) = self.entries.get(i)?;
        if !key.is(k) {
            return None;
        }
        Some((usize::try_from(at).ok()?, usize::from(len), sym))
    }

    /// Where the text written for `k` is in the output, its length, and
    /// whether it is a Symbol.
    #[inline]
    fn get(&mut self, k: Value) -> Option<(usize, usize, bool)> {
        let i = Self::set(k);
        if let Some(found) = self.holds(i, k) {
            return Some(found);
        }
        let found = self.holds(i + 1, k)?;
        /* Used last now: first in its set. */
        self.entries.swap(i, i + 1);
        Some(found)
    }

    /// Keep where the text just written for `k` is.
    #[inline]
    fn put(&mut self, k: Value, at: usize, len: usize, sym: bool) {
        if len > KEY_MAX {
            return;
        }
        let (Ok(at), Ok(len)) = (u32::try_from(at), u8::try_from(len)) else {
            return;
        };
        let i = Self::set(k);
        self.entries.swap(i, i + 1);
        self.entries.set(i, (k, at, len, sym));
    }
}

/// A recorder's refusal, as the generator raises it.
fn recorded(r: Result<(), crate::tape::ParseError>) -> Result<(), Error> {
    r.map_err(|e| generator_error(e.0))
}

impl<'a> Generator<'a> {
    pub fn new(
        ruby: &'a Ruby,
        opts: &'a Options,
        out: Vec<u8>,
        keys: &'a mut KeyCache,
    ) -> Generator<'a> {
        Generator {
            ruby,
            opts,
            out,
            depth: opts.depth,
            stack_low: nupur::stack::stack_probe(ruby),
            stack: nupur::stack::StackGuard::new(ruby),
            rec: None,
            keys,
            state: None,
        }
    }

    /// A generator that records a tape of what it writes as well.
    pub fn recording(ruby: &'a Ruby, opts: &'a Options, keys: &'a mut KeyCache) -> Generator<'a> {
        let mut g = Generator::new(ruby, opts, Vec::new(), keys);
        g.rec = Some(crate::tape::Record::new());
        g
    }

    pub fn finish(self) -> Vec<u8> {
        self.out
    }

    /// The text and the tape [`recording`](Self::recording) made of it.
    pub fn finish_tape(self) -> Result<crate::tape::Tape, Error> {
        let Some(rec) = self.rec else {
            return Err(nupur::rb::error::internal_error(
                "finish_tape of a generator that did not record",
            ));
        };
        rec.finish(self.out).map_err(|e| generator_error(e.0))
    }

    /// A scalar's entry, when recording.
    #[inline(always)]
    fn note(&mut self, e: crate::tape::Entry) -> Result<(), Error> {
        match &mut self.rec {
            Some(r) => recorded(r.push(e)),
            None => Ok(()),
        }
    }

    /// Room for `n` more bytes, reserved fallibly: `NoMemoryError`, never an
    /// abort.
    #[inline(always)]
    fn room(&mut self, n: usize) -> Result<(), Error> {
        self.out.try_reserve(n).map_err(|_| no_memory())
    }

    /// One byte, appended: a store, where [`put`](Self::put) packs a block
    /// for it.
    #[inline(always)]
    fn put1(&mut self, c: u8) -> Result<(), Error> {
        if crate::bytes::put_block(&mut self.out, &[c], 1) {
            return Ok(());
        }
        self.put(&[c])
    }

    #[inline(always)]
    fn put(&mut self, b: &[u8]) -> Result<(), Error> {
        escape::append(&mut self.out, b).map_err(|()| no_memory())
    }

    #[inline(always)]
    fn put_indent(&mut self, depth: u64) -> Result<(), Error> {
        if self.opts.indent.is_empty() {
            return Ok(());
        }
        self.put_indent_run(depth)
    }

    #[inline(never)]
    fn put_indent_run(&mut self, depth: u64) -> Result<(), Error> {
        let n = usize::try_from(depth).unwrap_or(usize::MAX);
        self.room(self.opts.indent.len().saturating_mul(n))?;
        for _ in 0..n {
            self.out.extend_from_slice(&self.opts.indent);
        }
        Ok(())
    }

    /// The depth comes from the caller's `depth:` option, up to `u64::MAX`:
    /// the messages count one deeper saturating.
    #[inline(always)]
    fn enter(&mut self) -> Result<u64, Error> {
        let max = self.opts.max_nesting;
        if max != 0 && self.depth >= max {
            return Err(nesting_error(format_args!(
                "nesting of {} is too deep. Did you try to serialize objects with circular references?",
                self.depth.saturating_add(1)
            )));
        }
        if self.depth >= HARD_DEPTH {
            return Err(self.too_deep_for_stack());
        }
        /* The guard asks Ruby only as the stack goes deeper than it has
         * been, not at each of a document's many containers. */
        if self.stack.low() {
            return Err(self.too_deep_for_stack());
        }
        self.depth += 1;
        Ok(self.depth)
    }

    #[cold]
    fn too_deep_for_stack(&self) -> Error {
        nesting_error(format_args!(
            "nesting of {} is too deep for the native stack",
            self.depth.saturating_add(1)
        ))
    }

    /// Write `v`, an element or a pair's value: a scalar here, in the
    /// caller's loop, anything else by [`Self::nested`]. That one recurses,
    /// so it is a call with a large frame, which a document's many scalars
    /// would pay each.
    #[inline(always)]
    fn element(&mut self, v: Value) -> Result<(), Error> {
        let k = v.kind();
        match k {
            Kind::Nil => self.word(crate::tape::Entry::Null, b"null"),
            Kind::True => self.word(crate::tape::Entry::True, b"true"),
            Kind::False => self.word(crate::tape::Entry::False, b"false"),
            Kind::Fixnum(n) => self.fixnum(n),
            Kind::Float(f) => self.float(f.to_f64()),
            Kind::String(s) => self.plain_string(v, s, k),
            /* A container of the builtin class by its own writer, straight
             * from here: through [`Self::nested`], which holds every other
             * kind's writing too, each paid for that frame as well. */
            Kind::Array(a) if v.has_class(self.ruby.class_array()) => self.array(a),
            Kind::Hash(h) if v.has_class(self.ruby.class_hash()) => self.object(h),
            _ => self.nested(v, k),
        }
    }

    /// A String element: here when it is the common one - a String exactly,
    /// read as UTF-8 bytes, which Ruby has found valid already, with no tape
    /// to note it in - written in place as [`Self::string`] writes it; any
    /// other by [`Self::nested`], whose frame the common one does not pay.
    #[inline(always)]
    fn plain_string(&mut self, v: Value, s: RString, k: Kind) -> Result<(), Error> {
        if self.rec.is_some()
            || !s.reads_as_utf8_bytes()
            || !s.cached_utf8()
            || !v.has_class(self.ruby.class_string())
        {
            return self.nested(v, k);
        }
        let mode = Mode {
            script_safe: self.opts.script_safe,
            ascii_only: self.opts.ascii_only,
        };
        let out = &mut self.out;
        #[cfg_attr(
            dylint_lib = "nupur_lints",
            allow(
                ruby_in_gvl_released_body,
                reason = "escape.rs imports nothing of Nupur's or Ruby's: it reads bytes and writes bytes"
            )
        )]
        let written = s.with_bytes(|b| escape::write_quoted(b, mode, out));
        written.map_err(|()| no_memory())
    }

    /// `nil`, `true` or `false`: its entry noted and its text written.
    #[inline(always)]
    fn word(&mut self, e: crate::tape::Entry, text: &[u8]) -> Result<(), Error> {
        self.note(e)?;
        self.put(text)
    }

    /// Write `v`.
    pub fn value(&mut self, v: Value) -> Result<(), Error> {
        self.element(v)
    }

    /// `v`, of kind `k` (read once, by [`Self::element`]), when it is not
    /// one of the scalars written there. A Hash, an Array or a String is
    /// written natively only when its class is the builtin one exactly
    /// (`RBASIC_CLASS`, as the json gem compares): a subclass's instance,
    /// or one with a singleton class, may define its own `to_json`.
    #[inline(never)]
    fn nested(&mut self, v: Value, k: Kind) -> Result<(), Error> {
        let ruby = self.ruby;
        match k {
            Kind::Bignum(n) => self.bignum(n),
            Kind::String(s) if v.has_class(ruby.class_string()) => self.string(s),
            Kind::Array(a) if v.has_class(ruby.class_array()) => self.array(a),
            Kind::Hash(h) if v.has_class(ruby.class_hash()) => self.object(h),
            Kind::Symbol(sym) if self.opts.strict => self.string(sym.name()?),
            _ => self.general(v),
        }
    }

    /// A value with no native form: refused in strict mode, as the json gem
    /// refuses it. Otherwise its `to_json(state)`, when it has a public
    /// one, written as it answers - with the json gem loaded, every object
    /// has one (its `Object#to_json`) - or else its `to_s`, as a string.
    fn general(&mut self, v: Value) -> Result<(), Error> {
        if self.opts.strict {
            return Err(generator_error(format_args!(
                "{} not allowed in JSON",
                nupur::describe::ClassName(v)
            )));
        }
        let ruby = self.ruby;
        let to_json = TO_JSON.get(ruby)?;
        #[cfg_attr(
            dylint_lib = "nupur_lints",
            allow(
                runs_callers_ruby,
                reason = "non-strict generate calls an object's to_json, as the json gem does;                           the generator holds no borrow of Ruby state across it"
            )
        )]
        let responds = nupur::rb::call::responds_to(v, to_json)?;
        if !responds {
            let s = self.call_to_s(v)?;
            return self.string(s);
        }
        let state = self.state()?;
        #[cfg_attr(
            dylint_lib = "nupur_lints",
            allow(
                runs_callers_ruby,
                reason = "non-strict generate calls an object's to_json, as the json gem does; \
                          the generator holds no borrow of Ruby state across it"
            )
        )]
        let answer = nupur::rb::call::public_method(v, to_json, &[state])?;
        let Some(text) = RString::from_value(answer) else {
            return Err(nupur::rb::error::type_error(format_args!(
                "wrong argument type {} (expected String)",
                nupur::describe::ClassName(answer)
            )));
        };
        /* The json gem appends what `to_json` answered unchecked; here it
         * must at least be UTF-8, so the result is a valid String. */
        let bytes = nupur::string::read_bytes(text)?;
        if core::str::from_utf8(&bytes).is_err() {
            return Err(generator_error(
                "source sequence is illegal/malformed utf-8 (from to_json)",
            ));
        }
        let start = self.out.len();
        self.put(&bytes)?;
        /* A document must be JSON throughout: what `to_json` answered is
         * parsed into the tape, and refused if it is not one value. */
        match &mut self.rec {
            Some(r) => recorded(r.fragment(&self.out, start, self.stack_low)),
            None => Ok(()),
        }
    }

    /// `v.to_s`, which must be a String - no `to_str` is called.
    fn call_to_s(&mut self, v: Value) -> Result<RString, Error> {
        let to_s = TO_S.get(self.ruby)?;
        #[cfg_attr(
            dylint_lib = "nupur_lints",
            allow(
                runs_callers_ruby,
                reason = "non-strict generate writes an object with no to_json as its to_s, \
                          as the json gem does"
            )
        )]
        let s = nupur::rb::call::public_method(v, to_s, &[])?;
        RString::from_value(s).ok_or_else(|| {
            nupur::rb::error::type_error(format_args!(
                "can't convert {} to String ({}#to_s gives {})",
                nupur::describe::ClassName(v),
                nupur::describe::ClassName(v),
                nupur::describe::ClassName(s)
            ))
        })
    }

    /// The state a `to_json` is handed: a `JSON::State` when the json gem
    /// is loaded - a `to_json` that hands it on (`to_h.to_json(state)`)
    /// expects one, and ActiveSupport tells it from an options Hash - and
    /// else the options as a Hash, which the json gem's `to_json` reads the
    /// same way. Either carries the current depth, so a nested document
    /// keeps its indentation.
    fn state(&mut self) -> Result<Value, Error> {
        let ruby = self.ruby;
        let depth = nupur::build::int(ruby, i64::try_from(self.depth).unwrap_or(i64::MAX))?;
        if let Some(state) = self.state {
            /* The depth is written at each call, not only when it changed: a
             * `to_json` that generated with the state itself may have left
             * its own. */
            match RHash::from_value(state) {
                Some(h) => nupur::build::aset(h, DEPTH.symbol(ruby)?, depth)?,
                None => {
                    #[cfg_attr(
                        dylint_lib = "nupur_lints",
                        allow(
                            runs_callers_ruby,
                            reason = "JSON::State#depth= is the json gem's own, called only to give its to_json the depth"
                        )
                    )]
                    nupur::rb::call::public_method(
                        state,
                        SET_DEPTH.get(ruby)?,
                        &[depth.as_value()],
                    )?;
                }
            }
            return Ok(state);
        }
        let opts = self.opts;
        let h = nupur::build::hash(ruby)?;
        for (name, text) in [
            (&OPT_INDENT, &opts.indent),
            (&OPT_SPACE, &opts.space),
            (&OPT_SPACE_BEFORE, &opts.space_before),
            (&OPT_OBJECT_NL, &opts.object_nl),
            (&OPT_ARRAY_NL, &opts.array_nl),
        ] {
            /* Each option was read as checked UTF-8 text. */
            let s = nupur::string::utf8_str_trusting(ruby, text)?;
            nupur::build::aset(h, name.symbol(ruby)?, s)?;
        }
        let n = nupur::build::int(ruby, i64::try_from(opts.max_nesting).unwrap_or(i64::MAX))?;
        nupur::build::aset(h, OPT_MAX_NESTING.symbol(ruby)?, n)?;
        nupur::build::aset(h, DEPTH.symbol(ruby)?, depth)?;
        for (name, b) in [
            (&OPT_ALLOW_NAN, opts.allow_nan),
            (&OPT_ASCII_ONLY, opts.ascii_only),
            (&OPT_SCRIPT_SAFE, opts.script_safe),
            (&OPT_ALLOW_DUPLICATE_KEY, opts.allow_duplicate_key),
        ] {
            nupur::build::aset(h, name.symbol(ruby)?, ruby.boolean(b))?;
        }
        let state = match json_state_class(ruby)? {
            None => h.as_value(),
            Some(state_class) =>
            {
                #[cfg_attr(
                    dylint_lib = "nupur_lints",
                    allow(
                        runs_callers_ruby,
                        reason = "JSON::State.new is the json gem's own, called only to hand its to_json a state"
                    )
                )]
                nupur::rb::call::public_method(state_class, NEW.get(ruby)?, &[h.as_value()])?
            }
        };
        self.state = Some(state);
        Ok(state)
    }

    #[inline(always)]
    fn fixnum(&mut self, n: Integer) -> Result<(), Error> {
        let n = n.to_i64()?;
        self.note(crate::tape::Entry::Int(n))?;
        write_int(n, &mut self.out).map_err(|()| no_memory())
    }

    fn bignum(&mut self, n: Integer) -> Result<(), Error> {
        let digits = nupur::string::read_bytes(n.to_decimal(self.ruby)?)?;
        if let Some(r) = &mut self.rec {
            recorded(r.big(&digits))?;
        }
        self.put(&digits)
    }

    fn float(&mut self, d: f64) -> Result<(), Error> {
        if !d.is_finite() {
            let text: &[u8] = if d.is_nan() {
                b"NaN"
            } else if d > 0.0 {
                b"Infinity"
            } else {
                b"-Infinity"
            };
            if !self.opts.allow_nan {
                return Err(generator_error(format_args!(
                    "{} not allowed in JSON",
                    core::str::from_utf8(text).unwrap_or("NaN")
                )));
            }
            /* Not JSON, so no document holds it: `allow_nan` is a generate
             * option alone. */
            if self.rec.is_some() {
                return Err(generator_error(
                    "NaN and the infinities are not allowed in a document",
                ));
            }
            return self.put(text);
        }
        self.note(crate::tape::Entry::Float(d))?;
        self.room(32)?;
        fpconv::write(d, &mut self.out);
        Ok(())
    }

    /// `s` as a JSON string: its text read as UTF-8, as the json gem reads
    /// it - UTF-8 and US-ASCII as they are, valid or refused; ASCII-8BIT
    /// only when every byte is ASCII; any other encoding transcoded to
    /// UTF-8, or refused when it cannot be.
    ///
    /// The common case (the encoding is one of those three, read from the
    /// String's flags) copies the bytes into `scratch`, checks the copy and
    /// escapes from it: one copy and no allocation once `scratch` has room.
    fn string(&mut self, s: RString) -> Result<(), Error> {
        let mode = Mode {
            script_safe: self.opts.script_safe,
            ascii_only: self.opts.ascii_only,
        };
        if !s.reads_as_utf8_bytes() {
            let text = utf8_text(self.ruby, s)?;
            let before = self.out.len();
            self.escaped(text.as_str().as_bytes(), mode)?;
            let after = self.out.len();
            return match &mut self.rec {
                Some(r) => recorded(r.string(text.as_str().as_bytes(), before, after)),
                None => Ok(()),
            };
        }
        /* Ruby's answer for the String's UTF-8 (its cached coderange, or a
         * scan Ruby then keeps), as the json gem asks it. The coderange is
         * Ruby's own invariant, not outside input: were it wrong, the output
         * would hold the same bytes the String does, never a memory error. */
        if !s.scanned_utf8()? {
            if s.is_binary() {
                let b = s.with_bytes(|b| b.iter().find(|b| !b.is_ascii()).copied().unwrap_or(0));
                return Err(generator_error(format_args!(
                    "\"\\x{b:02X}\" from ASCII-8BIT to UTF-8"
                )));
            }
            return Err(generator_error(
                "source sequence is illegal/malformed utf-8",
            ));
        }
        /* Read in place and escaped as it is copied, in one pass: the bytes
         * are lent to a closure that can touch no Ruby (`with_bytes`). */
        let out = &mut self.out;
        let rec = &mut self.rec;
        #[cfg_attr(
            dylint_lib = "nupur_lints",
            allow(
                ruby_in_gvl_released_body,
                reason = "escape.rs imports nothing of Nupur's or Ruby's, and tape::Record nothing but bytes::find: they read bytes and write bytes"
            )
        )]
        let written = s.with_bytes(|b| -> Result<(), &'static str> {
            let before = out.len();
            escape::write_quoted(b, mode, out).map_err(|()| "out of memory")?;
            match rec {
                Some(r) => r.string(b, before, out.len()).map_err(|e| e.0),
                None => Ok(()),
            }
        });
        written.map_err(|e| {
            if e == "out of memory" {
                no_memory()
            } else {
                generator_error(e)
            }
        })
    }

    /// `bytes`, UTF-8, as a JSON string.
    fn escaped(&mut self, bytes: &[u8], mode: Mode) -> Result<(), Error> {
        self.room(escape::max_len(bytes).saturating_add(2))?;
        self.out.push(b'"');
        escape::write(bytes, mode, &mut self.out);
        self.out.push(b'"');
        Ok(())
    }

    #[inline(never)]
    fn array(&mut self, a: RArray) -> Result<(), Error> {
        let opts = self.opts;
        let depth = self.enter()?;
        let opened = match &mut self.rec {
            Some(r) => Some(
                r.open(false, self.out.len())
                    .map_err(|e| generator_error(e.0))?,
            ),
            None => None,
        };
        if a.is_empty() {
            self.put(b"[]")?;
            self.depth -= 1;
            return self.closed(opened, 0);
        }
        self.put1(b'[')?;
        let nl = !opts.array_nl.is_empty();
        if nl {
            self.put(&opts.array_nl)?;
        }
        /* The length is read again at every step, as the json gem reads it:
         * nothing in strict mode can change it, but a `to_json` could. */
        let mut i = 0;
        while i < a.len() {
            let v = a.entry(i);
            if let Some(h) = RHash::from_value(v)
                .filter(|h| h.len() <= RUN_PAIRS && v.has_class(self.ruby.class_hash()))
            {
                /* A run of Hashes - an Array of records - walked in one
                 * protected call, its separators its own; the live loop
                 * goes on from where it stopped. */
                let done = self.hash_run(a, i, h, depth)?;
                if done > 0 {
                    i += done;
                    continue;
                }
            }
            if i > 0 {
                self.put1(b',')?;
                if nl {
                    self.put(&opts.array_nl)?;
                }
            }
            self.put_indent(depth)?;
            self.element(v)?;
            i += 1;
        }
        self.depth -= 1;
        if nl {
            self.put(&opts.array_nl)?;
            self.put_indent(self.depth)?;
        }
        self.put1(b']')?;
        self.closed(opened, i)
    }

    /// A recorded container closed, its `len` children and its bracket
    /// written.
    #[inline(always)]
    fn closed(&mut self, opened: Option<crate::tape::Opened>, len: usize) -> Result<(), Error> {
        match (&mut self.rec, opened) {
            (Some(r), Some(o)) => recorded(r.close(o, len, self.out.len())),
            _ => Ok(()),
        }
    }

    #[inline(never)]
    fn object(&mut self, h: RHash) -> Result<(), Error> {
        let Some((depth, opened)) = self.object_open(h.is_empty())? else {
            return Ok(());
        };
        let mut st = Pairs::default();
        /* Walked in place, as the json gem walks it, in either mode: this is
         * `rb_hash_foreach`, the walk `Hash#each` is, so Ruby code a `to_json`
         * runs inside it is guarded as a block's is - adding a key raises
         * Ruby's "can't add a new key into hash during iteration". */
        nupur::hash::hash_foreach(h, |k, v| self.object_pair(&mut st, depth, k, v))?;
        self.object_close(h, &st, opened)
    }

    /// A Hash's opening, written: its depth and record, or `None` for an
    /// empty one, written whole.
    #[inline(always)]
    fn object_open(
        &mut self,
        empty: bool,
    ) -> Result<Option<(u64, Option<crate::tape::Opened>)>, Error> {
        let depth = self.enter()?;
        let opened = match &mut self.rec {
            Some(r) => Some(
                r.open(true, self.out.len())
                    .map_err(|e| generator_error(e.0))?,
            ),
            None => None,
        };
        if empty {
            self.put(b"{}")?;
            self.depth -= 1;
            self.closed(opened, 0)?;
            return Ok(None);
        }
        self.put1(b'{')?;
        Ok(Some((depth, opened)))
    }

    /// A pair of the Hash open at `depth`, written.
    #[inline(always)]
    fn object_pair(&mut self, st: &mut Pairs, depth: u64, k: Value, v: Value) -> Result<(), Error> {
        let opts = self.opts;
        if st.pairs > 0 {
            self.put1(b',')?;
        }
        if !opts.object_nl.is_empty() {
            self.put(&opts.object_nl)?;
        }
        self.put_indent(depth)?;
        self.write_key(k, &mut st.kinds)?;
        if !opts.space_before.is_empty() {
            self.put(&opts.space_before)?;
        }
        self.put1(b':')?;
        if !opts.space.is_empty() {
            self.put(&opts.space)?;
        }
        st.pairs += 1;
        self.element(v)
    }

    /// The Hash `h`, its pairs written, closed.
    #[inline(always)]
    fn object_close(
        &mut self,
        h: RHash,
        st: &Pairs,
        opened: Option<crate::tape::Opened>,
    ) -> Result<(), Error> {
        let opts = self.opts;
        if st.kinds.mixed && !opts.allow_duplicate_key {
            self.check_duplicates(h)?;
        }
        self.depth -= 1;
        if !opts.object_nl.is_empty() {
            self.put(&opts.object_nl)?;
            self.put_indent(self.depth)?;
        }
        self.put1(b'}')?;
        self.closed(opened, st.pairs)
    }

    /// The Hashes from `a[i]` on - `first`, `a[i]` itself, and those of the
    /// builtin class after it, up to [`RUN`] - written in one walk
    /// ([`nupur::hash::foreach_seq`]), which pays one protected call for
    /// them all, not one each. The Array is asked again at each Hash, as the
    /// live loop asks it, and the walk stops at one a `to_json` took away
    /// or changed. The Hashes written.
    fn hash_run(&mut self, a: RArray, i: usize, first: RHash, depth: u64) -> Result<usize, Error> {
        let hash_class = self.ruby.class_hash();
        let is_run = |v: Value| match RHash::from_value(v) {
            Some(h) if v.has_class(hash_class) && h.len() <= RUN_PAIRS => Some(h),
            _ => None,
        };
        /* On the stack, where the GC sees them. */
        let mut run = [first; RUN];
        let mut n = 1;
        while n < RUN && i + n < a.len() {
            match is_run(a.entry(i + n)) {
                Some(h) => run[n] = h,
                None => break,
            }
            n += 1;
        }
        if n < 2 {
            /* One Hash saves no call, and its pairs would pay the run's
             * steps: the live loop writes it. */
            return Ok(0);
        }
        let nl = !self.opts.array_nl.is_empty();
        let mut cur: Option<(u64, Option<crate::tape::Opened>, Pairs)> = None;
        nupur::hash::foreach_seq(self.ruby, &run[..n], |step| match step {
            nupur::hash::Step::Begin(j) => {
                let (at, h) = (i + j, run[j]);
                if at >= a.len() || !is_run(a.entry(at)).is_some_and(|e| e.is(h)) {
                    return Ok(false);
                }
                if at > 0 {
                    self.put1(b',')?;
                    if nl {
                        self.put(&self.opts.array_nl)?;
                    }
                }
                self.put_indent(depth)?;
                cur = self
                    .object_open(h.is_empty())?
                    .map(|(d, o)| (d, o, Pairs::default()));
                Ok(true)
            }
            nupur::hash::Step::Pair(k, v) => match &mut cur {
                Some((d, _, st)) => self.object_pair(st, *d, k, v).map(|()| true),
                None => Ok(false),
            },
            nupur::hash::Step::End(j) => match cur.take() {
                Some((_, o, st)) => self.object_close(run[j], &st, o).map(|()| true),
                None => Ok(true),
            },
        })
    }

    /// The key `k`, quoted: from the cache when it was written before (and
    /// no tape is recorded, which wants each string noted).
    #[inline(always)]
    fn write_key(&mut self, k: Value, kinds: &mut KeyKinds) -> Result<(), Error> {
        if self.rec.is_none() {
            if let Some((at, len, sym)) = self.keys.get(k) {
                if escape::append_within(&mut self.out, at, len).map_err(|()| no_memory())? {
                    kinds.note(sym);
                    return Ok(());
                }
            }
        }
        self.write_key_missed(k, kinds)
    }

    /// The key `k`, not in the cache: written, and cached when it may be.
    #[inline(never)]
    fn write_key_missed(&mut self, k: Value, kinds: &mut KeyKinds) -> Result<(), Error> {
        if self.rec.is_some() {
            let key = self.key(k, kinds)?;
            return self.string(key);
        }
        /* The usual key - a String exactly, or a Symbol, whose text is
         * read as UTF-8 and found valid already - written here as
         * [`Self::plain_string`] writes a value: what [`Self::key`] and
         * [`Self::string`] would do for it, without their frames, which a
         * document of many keys seen once paid for each. */
        let ruby = self.ruby;
        let usual = match (RString::from_value(k), Symbol::from_value(k)) {
            (Some(s), _) if k.has_class(ruby.class_string()) => Some((s, false)),
            (_, Some(sym)) => Some((sym.name()?, true)),
            _ => None,
        };
        if let Some((text, sym)) = usual {
            if text.reads_as_utf8_bytes() && text.cached_utf8() {
                kinds.note(sym);
                let mode = Mode {
                    script_safe: self.opts.script_safe,
                    ascii_only: self.opts.ascii_only,
                };
                let start = self.out.len();
                let out = &mut self.out;
                #[cfg_attr(
                    dylint_lib = "nupur_lints",
                    allow(
                        ruby_in_gvl_released_body,
                        reason = "escape.rs imports nothing of Nupur's or Ruby's: it reads bytes and writes bytes"
                    )
                )]
                let written = text.with_bytes(|b| escape::write_quoted(b, mode, out));
                written.map_err(|()| no_memory())?;
                /* A frozen String only, as below. */
                if sym || k.is_frozen() {
                    self.keys.put(k, start, self.out.len() - start, sym);
                }
                return Ok(());
            }
        }
        /* A frozen String only: a Hash compared by identity keeps its
         * String keys as they are, which a `to_json` could change. */
        let plain = k.has_class(ruby.class_string()) && k.is_frozen();
        let sym = Symbol::from_value(k).is_some();
        let key = self.key(k, kinds)?;
        let start = self.out.len();
        self.string(key)?;
        if plain || sym {
            self.keys.put(k, start, self.out.len() - start, sym);
        }
        Ok(())
    }

    /// A key's String. A String's own - a subclass's read as its bytes in
    /// strict mode, where the json gem calls its `to_s` (strict mode runs no
    /// Ruby), and its `to_s` otherwise - or a Symbol's name; any other key
    /// is its `to_s` outside strict mode and refused in it, as the json gem
    /// refuses it.
    fn key(&mut self, k: Value, kinds: &mut KeyKinds) -> Result<RString, Error> {
        let ruby = self.ruby;
        if let Some(s) = RString::from_value(k) {
            kinds.note(false);
            if !self.opts.strict && !k.has_class(ruby.class_string()) {
                return self.call_to_s(k);
            }
            return Ok(s);
        }
        if let Some(sym) = Symbol::from_value(k) {
            kinds.note(true);
            return sym.name();
        }
        if !self.opts.strict {
            kinds.note(false);
            return self.call_to_s(k);
        }
        Err(generator_error(format_args!(
            "{} not allowed as object key in JSON",
            nupur::describe::ClassName(k)
        )))
    }

    /// A Hash with both String and Symbol keys, walked again for its keys'
    /// names: two that spell the same are refused, as the json gem refuses
    /// them (`JSON.on_mixed_keys_hash`). Only such a Hash pays for the walk.
    fn check_duplicates(&mut self, h: RHash) -> Result<(), Error> {
        let mut names: Vec<Vec<u8>> = Vec::new();
        names.try_reserve_exact(h.len()).map_err(|_| no_memory())?;
        let ruby = self.ruby;
        nupur::hash::hash_foreach(h, |k, _| {
            let name = match Symbol::from_value(k) {
                Some(sym) => nupur::string::read_bytes(sym.name()?)?,
                None => match RString::from_value(k) {
                    Some(s) => utf8_text(ruby, s)?.as_str().as_bytes().to_vec(),
                    None => return Ok(()),
                },
            };
            names.try_reserve(1).map_err(|_| no_memory())?;
            names.push(name);
            Ok(())
        })?;
        names.sort_unstable();
        for pair in names.windows(2) {
            if let [a, b] = pair {
                if a == b {
                    return Err(generator_error(format_args!(
                        "detected duplicate key {:?} in a Hash with both String and Symbol keys",
                        String::from_utf8_lossy(a)
                    )));
                }
            }
        }
        Ok(())
    }
}

static TO_JSON: IdConst = IdConst::new(c"to_json");
static TO_S: IdConst = IdConst::new(c"to_s");
static NEW: IdConst = IdConst::new(c"new");
static SET_DEPTH: IdConst = IdConst::new(c"depth=");
static DEPTH: IdConst = IdConst::new(c"depth");
static OPT_INDENT: IdConst = IdConst::new(c"indent");
static OPT_SPACE: IdConst = IdConst::new(c"space");
static OPT_SPACE_BEFORE: IdConst = IdConst::new(c"space_before");
static OPT_OBJECT_NL: IdConst = IdConst::new(c"object_nl");
static OPT_ARRAY_NL: IdConst = IdConst::new(c"array_nl");
static OPT_MAX_NESTING: IdConst = IdConst::new(c"max_nesting");
static OPT_ALLOW_NAN: IdConst = IdConst::new(c"allow_nan");
static OPT_ASCII_ONLY: IdConst = IdConst::new(c"ascii_only");
static OPT_SCRIPT_SAFE: IdConst = IdConst::new(c"script_safe");
static OPT_ALLOW_DUPLICATE_KEY: IdConst = IdConst::new(c"allow_duplicate_key");

/// `JSON::State`, when the json gem is loaded (or set to autoload); `None`
/// when it is not, and nothing is loaded to find out.
fn json_state_class(ruby: &Ruby) -> Result<Option<RClass>, Error> {
    let object = ruby.class_object();
    if !object.const_defined(ruby, "JSON")? {
        return Ok(None);
    }
    let Some(json) = RModule::from_value(object.const_get(ruby, "JSON")?) else {
        return Ok(None);
    };
    if !json.const_defined(ruby, "State")? {
        return Ok(None);
    }
    Ok(RClass::from_value(json.const_get(ruby, "State")?))
}

/// Whether one Hash's keys are both Strings and Symbols, which could spell
/// one name twice.
/// The most Hashes of an Array written in one walk.
const RUN: usize = 32;

/// The most pairs of a Hash written in a run: the protected call a run
/// saves is worth a small Hash's walk, not a large one's, whose pairs pay
/// the run's steps.
const RUN_PAIRS: usize = 16;

/// The pairs of the Hash being written, counted, and its keys' kinds.
#[derive(Default)]
struct Pairs {
    pairs: usize,
    kinds: KeyKinds,
}

#[derive(Default)]
struct KeyKinds {
    first_sym: Option<bool>,
    mixed: bool,
}

impl KeyKinds {
    fn note(&mut self, is_sym: bool) {
        match self.first_sym {
            None => self.first_sym = Some(is_sym),
            Some(s) if s != is_sym => self.mixed = true,
            _ => {}
        }
    }
}

/// `s`'s text as UTF-8, as the json gem accepts it.
pub fn utf8_text(ruby: &Ruby, s: RString) -> Result<nupur::utf8_copy::Utf8Copy, Error> {
    /* ASCII-8BIT is read as UTF-8 bytes by Nupur, but the json gem
     * transcodes it, which fails on any byte past ASCII. */
    if Encoding::of(s).is_ascii8bit() {
        let bytes = nupur::string::read_bytes(s)?;
        if let Some(b) = bytes.iter().find(|b| !b.is_ascii()) {
            return Err(generator_error(format_args!(
                "\"\\x{b:02X}\" from ASCII-8BIT to UTF-8"
            )));
        }
    }
    nupur::string::read_utf8(ruby, s, |_| None::<()>).map_err(|e| match e {
        ReadError::Raised(e) => e,
        ReadError::Oom => no_memory(),
        ReadError::NoUtf8Form => {
            generator_error("source sequence is illegal/malformed utf-8 (no UTF-8 form)")
        }
        _ => generator_error("source sequence is illegal/malformed utf-8"),
    })
}

/// `n` in decimal, appended to `out`: eight digits at a time, worked out
/// in a register and stored as one word. Digits written to a buffer two at
/// a time and copied from it a word at a time wait for the small stores to
/// land, which cost an integer more than its division.
#[inline(always)]
pub fn write_int(n: i64, out: &mut Vec<u8>) -> Result<(), ()> {
    const E8: u64 = 100_000_000;
    /* A sign and at most 20 digits; each store below is 8 bytes. */
    out.try_reserve(32).map_err(|_| ())?;
    if n < 0 {
        out.push(b'-');
    }
    let m = n.unsigned_abs();
    if m < E8 {
        put_head(out, m);
    } else if m < E8 * E8 {
        put_head(out, m / E8);
        put_eight(out, m % E8);
    } else {
        let low = m % (E8 * E8);
        put_head(out, m / (E8 * E8));
        put_eight(out, low / E8);
        put_eight(out, low % E8);
    }
    Ok(())
}

/// The eight decimal digits of `v`, below 10^8, a byte each, the first in
/// the lowest byte: `v` split in halves three times, each a multiply and a
/// shift that divide every lane of the word at once.
#[inline(always)]
fn digits8(v: u64) -> u64 {
    /* Two numbers below 10^4, in 32-bit lanes. */
    let y = (v / 10_000) | ((v % 10_000) << 32);
    /* Four below 100, in 16-bit lanes: 10486 / 2^20 is 1/100 for them. */
    let t = ((y.wrapping_mul(10_486)) >> 20) & 0x0000_007F_0000_007F;
    let y = t | (y.wrapping_sub(t.wrapping_mul(100)) << 16);
    /* Eight digits, in bytes: 103 / 2^10 is 1/10 below 100. */
    let t = ((y.wrapping_mul(103)) >> 10) & 0x000F_000F_000F_000F;
    t | (y.wrapping_sub(t.wrapping_mul(10)) << 8)
}

const ASCII_ZEROS: u64 = 0x3030_3030_3030_3030;

/// `v`, below 10^8, as its digits with no leading zero (one digit for 0),
/// appended to `out`, which has room for eight bytes.
#[inline(always)]
fn put_head(out: &mut Vec<u8>, v: u64) {
    let d = digits8(v);
    let skip = if d == 0 { 7 } else { d.trailing_zeros() / 8 };
    let text = ((d + ASCII_ZEROS) >> (8 * skip)).to_le_bytes();
    let keep = 8 - skip as usize;
    if !crate::bytes::put_block(out, &text, keep) {
        out.extend_from_slice(text.get(..keep).unwrap_or_default());
    }
}

/// `v`, below 10^8, as all eight digits, appended to `out`.
#[inline(always)]
fn put_eight(out: &mut Vec<u8>, v: u64) {
    let text = (digits8(v) + ASCII_ZEROS).to_le_bytes();
    if !crate::bytes::put_block(out, &text, 8) {
        out.extend_from_slice(&text);
    }
}

pub fn itoa_buf() -> [u8; 24] {
    [0u8; 24]
}

/// The two-digit numbers 00 to 99, each two ASCII digits.
const PAIRS: &[u8; 200] = b"\
0001020304050607080910111213141516171819\
2021222324252627282930313233343536373839\
4041424344454647484950515253545556575859\
6061626364656667686970717273747576777879\
8081828384858687888990919293949596979899";

/// `n` in decimal, at the end of `buf`: two digits per division, from the
/// table of pairs, as the json gem's writer takes them.
pub fn itoa(n: i64, buf: &mut [u8; 24]) -> &[u8] {
    let mut m = n.unsigned_abs();
    let mut at = buf.len();
    /* At most 20 digits, so `at` stays above 2 throughout. */
    while m >= 100 {
        let r = usize::try_from(m % 100).unwrap_or(0) * 2;
        m /= 100;
        at -= 2;
        buf[at..at + 2].copy_from_slice(&PAIRS[r..r + 2]);
    }
    let r = usize::try_from(m).unwrap_or(0) * 2;
    if m >= 10 {
        at -= 2;
        buf[at..at + 2].copy_from_slice(&PAIRS[r..r + 2]);
    } else {
        at -= 1;
        buf[at] = PAIRS[r + 1];
    }
    if n < 0 {
        at -= 1;
        buf[at] = b'-';
    }
    &buf[at..]
}

#[cfg(test)]
mod tests {
    use super::write_int;

    fn text(n: i64) -> String {
        let mut out = Vec::new();
        write_int(n, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn write_int_is_the_decimal_form() {
        for n in [
            0,
            1,
            9,
            10,
            99,
            100,
            99_999_999,
            100_000_000,
            100_000_001,
            9_999_999_999_999_999,
            10_000_000_000_000_000,
            10_000_000_000_000_001,
            i64::MAX,
            i64::MIN,
            i64::MIN + 1,
            -1,
            -100_000_000,
        ] {
            assert_eq!(text(n), n.to_string());
        }
        /* Every length, and every digit in every place of a block. */
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..2_000_000 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = (x >> (x % 64)) as i64;
            assert_eq!(text(n), n.to_string());
            assert_eq!(text(n.wrapping_neg()), n.wrapping_neg().to_string());
        }
        for v in (0..100_000_000i64).step_by(7) {
            assert_eq!(text(v), v.to_string());
        }
    }
}
