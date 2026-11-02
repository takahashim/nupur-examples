//! `NupurJSON.generate`: a Ruby value as JSON text, byte for byte what the
//! json gem (3.1.0) writes for it - its dispatch on the value's class, its
//! number and string forms, its layout options - for the values written
//! natively. Anything else is the general case: refused in strict mode, as
//! the json gem refuses it; otherwise (later) handed to its `to_json`.
//!
//! In strict mode no Ruby code of the caller's runs: the values are read
//! through Nupur by type and header class, a Hash walked in place.

use nupur::encoding::Encoding;
use nupur::rb::{prelude::*, Error, Float, Integer, RArray, RHash, RString, Ruby, Symbol, Value};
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
}

impl<'a> Generator<'a> {
    pub fn new(ruby: &'a Ruby, opts: &'a Options) -> Generator<'a> {
        Generator {
            ruby,
            opts,
            out: Vec::new(),
            depth: opts.depth,
            stack_low: nupur::stack::stack_probe(ruby),
        }
    }

    pub fn finish(self) -> Vec<u8> {
        self.out
    }

    /// Room for `n` more bytes, reserved fallibly: `NoMemoryError`, never an
    /// abort.
    fn room(&mut self, n: usize) -> Result<(), Error> {
        self.out.try_reserve(n).map_err(|_| no_memory())
    }

    fn put(&mut self, b: &[u8]) -> Result<(), Error> {
        self.room(b.len())?;
        self.out.extend_from_slice(b);
        Ok(())
    }

    fn put_indent(&mut self, depth: u64) -> Result<(), Error> {
        if self.opts.indent.is_empty() {
            return Ok(());
        }
        let n = usize::try_from(depth).unwrap_or(usize::MAX);
        self.room(self.opts.indent.len().saturating_mul(n))?;
        for _ in 0..n {
            self.out.extend_from_slice(&self.opts.indent);
        }
        Ok(())
    }

    fn enter(&mut self) -> Result<u64, Error> {
        let max = self.opts.max_nesting;
        if max != 0 && self.depth >= max {
            return Err(nesting_error(format_args!(
                "nesting of {} is too deep. Did you try to serialize objects with circular references?",
                self.depth + 1
            )));
        }
        if self.depth >= HARD_DEPTH || (self.stack_low)() {
            return Err(nesting_error(format_args!(
                "nesting of {} is too deep for the native stack",
                self.depth + 1
            )));
        }
        self.depth += 1;
        Ok(self.depth)
    }

    /// Write `v`.
    pub fn value(&mut self, v: Value) -> Result<(), Error> {
        let ruby = self.ruby;
        if v.is_nil() {
            return self.put(b"null");
        }
        if nupur::rb::value::same_value(v, ruby.qtrue()) {
            return self.put(b"true");
        }
        if nupur::rb::value::same_value(v, ruby.qfalse()) {
            return self.put(b"false");
        }
        if let Some(n) = Integer::from_value(v) {
            return self.integer(n);
        }
        if let Some(f) = Float::from_value(v) {
            return self.float(f.to_f64());
        }
        /* A Hash, an Array or a String is written natively only when its
         * class is the builtin one exactly (`RBASIC_CLASS`, as the json gem
         * compares): a subclass's instance, or one with a singleton class,
         * may define its own `to_json`. */
        if let Some(h) = RHash::from_value(v) {
            if v.has_class(ruby.class_hash()) {
                return self.object(h);
            }
        } else if let Some(a) = RArray::from_value(v) {
            if v.has_class(ruby.class_array()) {
                return self.array(a);
            }
        } else if let Some(s) = RString::from_value(v) {
            if v.has_class(ruby.class_string()) {
                return self.string(s);
            }
        } else if let Some(sym) = Symbol::from_value(v) {
            if self.opts.strict {
                return self.string(sym.name()?);
            }
        }
        self.general(v)
    }

    /// A value with no native form: refused in strict mode, as the json gem
    /// refuses it.
    fn general(&mut self, v: Value) -> Result<(), Error> {
        Err(generator_error(format_args!(
            "{} not allowed in JSON",
            nupur::describe::ClassName(v)
        )))
    }

    fn integer(&mut self, n: Integer) -> Result<(), Error> {
        /* A Fixnum is an immediate, with no header: `has_class` is false for
         * it and true for a Bignum, which lives on the heap. */
        if !n.has_class(self.ruby.class_integer()) {
            let i = n.to_i64()?;
            let mut buf = itoa_buf();
            let s = itoa(i, &mut buf);
            return self.put(s);
        }
        let digits = nupur::string::read_bytes(n.to_decimal(self.ruby)?)?;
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
            return self.put(text);
        }
        self.room(32)?;
        fpconv::write(d, &mut self.out);
        Ok(())
    }

    /// `s` as a JSON string: its text read as UTF-8, as the json gem reads
    /// it - UTF-8 and US-ASCII as they are, valid or refused; ASCII-8BIT
    /// only when every byte is ASCII; any other encoding transcoded to
    /// UTF-8, or refused when it cannot be.
    fn string(&mut self, s: RString) -> Result<(), Error> {
        let text = utf8_text(self.ruby, s)?;
        let mode = Mode {
            script_safe: self.opts.script_safe,
            ascii_only: self.opts.ascii_only,
        };
        let bytes = text.as_str().as_bytes();
        self.room(escape::max_len(bytes).saturating_add(2))?;
        self.out.push(b'"');
        escape::write(bytes, mode, &mut self.out);
        self.out.push(b'"');
        Ok(())
    }

    fn array(&mut self, a: RArray) -> Result<(), Error> {
        let opts = self.opts;
        let depth = self.enter()?;
        if a.is_empty() {
            self.put(b"[]")?;
            self.depth -= 1;
            return Ok(());
        }
        self.put(b"[")?;
        let nl = !opts.array_nl.is_empty();
        if nl {
            self.put(&opts.array_nl)?;
        }
        /* The length is read again at every step, as the json gem reads it:
         * nothing in strict mode can change it, but a `to_json` could. */
        let mut i = 0;
        while i < a.len() {
            if i > 0 {
                self.put(b",")?;
                if nl {
                    self.put(&opts.array_nl)?;
                }
            }
            self.put_indent(depth)?;
            self.value(a.entry(i))?;
            i += 1;
        }
        self.depth -= 1;
        if nl {
            self.put(&opts.array_nl)?;
            self.put_indent(self.depth)?;
        }
        self.put(b"]")
    }

    fn object(&mut self, h: RHash) -> Result<(), Error> {
        let opts = self.opts;
        let depth = self.enter()?;
        if h.is_empty() {
            self.put(b"{}")?;
            self.depth -= 1;
            return Ok(());
        }
        self.put(b"{")?;
        let mut first = true;
        let mut kinds = KeyKinds::default();
        nupur::hash::hash_foreach(h, |k, v| {
            if !first {
                self.put(b",")?;
            }
            first = false;
            if !opts.object_nl.is_empty() {
                self.put(&opts.object_nl)?;
            }
            self.put_indent(depth)?;
            let key = self.key(k, &mut kinds)?;
            self.string_text(key.as_str().as_bytes())?;
            if !opts.space_before.is_empty() {
                self.put(&opts.space_before)?;
            }
            self.put(b":")?;
            if !opts.space.is_empty() {
                self.put(&opts.space)?;
            }
            self.value(v)
        })?;
        if kinds.mixed && !opts.allow_duplicate_key {
            self.check_duplicates(h)?;
        }
        self.depth -= 1;
        if !opts.object_nl.is_empty() {
            self.put(&opts.object_nl)?;
            self.put_indent(self.depth)?;
        }
        self.put(b"}")
    }

    /// A key's text. A String's - a subclass's read as its bytes, where the
    /// json gem calls its `to_s` (strict mode runs no Ruby) - or a Symbol's
    /// name; any other key is refused in strict mode, as the json gem
    /// refuses it.
    fn key(&mut self, k: Value, kinds: &mut KeyKinds) -> Result<nupur::utf8_copy::Utf8Copy, Error> {
        let (text, is_sym) = if let Some(s) = RString::from_value(k) {
            (utf8_text(self.ruby, s)?, false)
        } else if let Some(sym) = Symbol::from_value(k) {
            (utf8_text(self.ruby, sym.name()?)?, true)
        } else {
            return Err(generator_error(format_args!(
                "{} not allowed as object key in JSON",
                nupur::describe::ClassName(k)
            )));
        };
        kinds.note(is_sym);
        Ok(text)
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

    fn string_text(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let mode = Mode {
            script_safe: self.opts.script_safe,
            ascii_only: self.opts.ascii_only,
        };
        self.room(escape::max_len(bytes).saturating_add(2))?;
        self.out.push(b'"');
        escape::write(bytes, mode, &mut self.out);
        self.out.push(b'"');
        Ok(())
    }
}

/// Whether one Hash's keys are both Strings and Symbols, which could spell
/// one name twice.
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

fn itoa_buf() -> [u8; 24] {
    [0u8; 24]
}

fn itoa(n: i64, buf: &mut [u8; 24]) -> &[u8] {
    let mut m = n.unsigned_abs();
    let mut at = buf.len();
    loop {
        at -= 1;
        buf[at] = b'0' + u8::try_from(m % 10).unwrap_or(0);
        m /= 10;
        if m == 0 {
            break;
        }
    }
    if n < 0 {
        at -= 1;
        buf[at] = b'-';
    }
    &buf[at..]
}
