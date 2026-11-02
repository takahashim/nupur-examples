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
    prelude::*, Error, Float, Integer, RArray, RClass, RHash, RModule, RString, Ruby, Symbol, Value,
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
    /// A String's bytes, copied out to be checked and escaped; reused from
    /// one String to the next.
    scratch: Vec<u8>,
    depth: u64,
    stack_low: fn() -> bool,
}

impl<'a> Generator<'a> {
    pub fn new(ruby: &'a Ruby, opts: &'a Options) -> Generator<'a> {
        Generator {
            ruby,
            opts,
            out: Vec::new(),
            scratch: Vec::new(),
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
            dylint_lib = "makiri_lints",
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
            dylint_lib = "makiri_lints",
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
        self.put(&bytes)
    }

    /// `v.to_s`, which must be a String - no `to_str` is called.
    fn call_to_s(&mut self, v: Value) -> Result<RString, Error> {
        let to_s = TO_S.get(self.ruby)?;
        #[cfg_attr(
            dylint_lib = "makiri_lints",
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
        let opts = self.opts;
        let h = nupur::build::hash(ruby)?;
        for (name, bytes) in [
            ("indent", &opts.indent),
            ("space", &opts.space),
            ("space_before", &opts.space_before),
            ("object_nl", &opts.object_nl),
            ("array_nl", &opts.array_nl),
        ] {
            let s = nupur::string::utf8_str(ruby, bytes)?;
            nupur::build::aset(h, nupur::build::symbol(ruby, name)?, s)?;
        }
        for (name, n) in [("max_nesting", opts.max_nesting), ("depth", self.depth)] {
            let n = nupur::build::int(ruby, i64::try_from(n).unwrap_or(i64::MAX))?;
            nupur::build::aset(h, nupur::build::symbol(ruby, name)?, n)?;
        }
        for (name, b) in [
            ("allow_nan", opts.allow_nan),
            ("ascii_only", opts.ascii_only),
            ("script_safe", opts.script_safe),
            ("allow_duplicate_key", opts.allow_duplicate_key),
        ] {
            let v = nupur::rb::value::boolean(ruby, b);
            nupur::build::aset(h, nupur::build::symbol(ruby, name)?, v)?;
        }
        let Some(state_class) = json_state_class(ruby)? else {
            return Ok(h.as_value());
        };
        #[cfg_attr(
            dylint_lib = "makiri_lints",
            allow(
                runs_callers_ruby,
                reason = "JSON::State.new is the json gem's own, called only to hand its to_json a state"
            )
        )]
        let state = state_class.call_method(ruby, "new", &[h.as_value()])?;
        Ok(state)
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
            return self.escaped(text.as_str().as_bytes(), mode);
        }
        /* The bytes go straight into the output, between the quotes; they
         * are checked there, and only a string that needs escaping is
         * moved out to `scratch` and escaped back from it. */
        let n = s.len();
        self.out
            .try_reserve(n.saturating_add(2))
            .map_err(|_| no_memory())?;
        self.out.push(b'"');
        let start = self.out.len();
        match s.append_to(0, &mut self.out) {
            Ok(got) if got == n => {}
            _ => {
                return Err(nupur::rb::error::internal_error(
                    "a String changed under a copy",
                ))
            }
        }
        let body = &self.out[start..];
        if !body.is_ascii() {
            if s.is_binary() {
                let b = body.iter().find(|b| !b.is_ascii()).copied().unwrap_or(0);
                return Err(generator_error(format_args!(
                    "\"\\x{b:02X}\" from ASCII-8BIT to UTF-8"
                )));
            }
            if core::str::from_utf8(body).is_err() {
                return Err(generator_error(
                    "source sequence is illegal/malformed utf-8",
                ));
            }
        }
        let first = escape::first_needing(body, mode);
        if first < body.len() {
            self.scratch.clear();
            let rest = &self.out[start + first..];
            self.scratch
                .try_reserve(rest.len())
                .map_err(|_| no_memory())?;
            self.scratch.extend_from_slice(rest);
            self.out.truncate(start + first);
            let need = escape::max_len(&self.scratch).saturating_add(1);
            self.out.try_reserve(need).map_err(|_| no_memory())?;
            escape::write(&self.scratch, mode, &mut self.out);
        } else {
            self.room(1)?;
        }
        self.out.push(b'"');
        Ok(())
    }

    /// `bytes`, UTF-8, as a JSON string.
    fn escaped(&mut self, bytes: &[u8], mode: Mode) -> Result<(), Error> {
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
        /* Walked in place, as the json gem walks it, in either mode: this is
         * `rb_hash_foreach`, the walk `Hash#each` is, so Ruby code a `to_json`
         * runs inside it is guarded as a block's is - adding a key raises
         * Ruby's "can't add a new key into hash during iteration". */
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
            self.string(key)?;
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
