//! A prototype: `NupurJSON.load(src)`, a document object over a tape
//! (`tape.rs`), and stage two - Ruby values made from the tape, all of them
//! (`Document#to_ruby`) or only the ones a path reaches (`Document#dig`).

use nupur::rb::{prelude::*, DataClass, Error, RArray, RbConst, Ruby, Value};
use nupur::typed::{Birth, External, Payload, TypedType};

use crate::errors::{no_memory, parser_error};
use crate::tape::{Entry, Tape};

pub struct Doc {
    tape: Tape,
    external: External,
}

impl Payload for Doc {
    fn memsize(&self) -> usize {
        core::mem::size_of::<Self>() + self.tape.heap_size()
    }
    fn reported_external(&self) -> usize {
        self.external.reported()
    }
}

pub static DOC: TypedType<Doc, 0> = TypedType::base(c"NupurJSON::Document");
pub static DOC_CLASS: RbConst<DataClass> = RbConst::new();

/// `NupurJSON.load(src, gvl: true)`: the tape, wrapped. With `gvl: false`
/// the source is copied and parsed with the GVL released.
pub fn load(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let a = nupur::args::scan(ruby, args, nupur::args::Shape::with_keywords(1, 0))?;
    let source = nupur::args::string_arg(a.required(0))?;
    let release = !nupur::args::Kwargs::from_scan(a.keywords()).value(ruby, "gvl")?.is_none_or(|v| v.to_bool());
    if !source.reads_as_utf8_bytes() || !source.ruby_knows_utf8()? {
        return Err(parser_error("load takes a valid UTF-8 String (prototype)"));
    }
    let probe = nupur::stack::stack_probe(ruby);
    let tape = if release {
        let copy = nupur::string::read_bytes(source)?;
        nupur::gvl::without_gvl(ruby, move || crate::tape::parse(&copy, probe))?
    } else {
        source.with_locked_bytes(|b| crate::tape::parse(b, probe))?
    }
    .map_err(|e| parser_error(e.0))?;
    let class = DOC_CLASS.defined(ruby)?;
    let heap = tape.heap_size();
    let roots: [Value; 0] = [];
    let made = DOC.wrap(
        ruby,
        Birth {
            klass: class,
            data: Doc {
                tape,
                external: External::new(),
            },
            roots,
        },
    )?;
    made.data().external.report(ruby, heap);
    Ok(made.value())
}

/// `Document#to_ruby`: every value, as Hashes and Arrays.
pub fn to_ruby(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let doc = DOC.check(this)?;
    let mut b = Build::new(ruby, &doc.data().tape);
    b.value(0).map(|(v, _)| v)
}

/// `Document#dig(*path)`: the value a path of keys (Strings) and indices
/// (Integers) reaches, made into Ruby; `nil` where it reaches nothing.
pub fn dig(ruby: &Ruby, this: Value, args: &[Value]) -> Result<Value, Error> {
    let doc = DOC.check(this)?;
    let tape = &doc.data().tape;
    let mut at = 0usize;
    for &step in args {
        let next = match tape.entries.get(at) {
            Some(Entry::Object { len, .. }) => {
                let key = nupur::string::read_bytes(nupur::args::string_arg(step)?)?;
                let mut i = at + 1;
                let mut found = None;
                for _ in 0..*len {
                    if let Some(Entry::Str { off, len }) = tape.entries.get(i) {
                        if tape.bytes(*off, *len) == key.as_slice() {
                            found = Some(i + 1);
                            break;
                        }
                    }
                    i = skip(tape, i + 1);
                }
                found
            }
            Some(Entry::Array { len, .. }) => {
                let n = nupur::args::index_arg(step)?;
                if n < 0 || n >= i64::from(*len) {
                    None
                } else {
                    let mut i = at + 1;
                    for _ in 0..n {
                        i = skip(tape, i);
                    }
                    Some(i)
                }
            }
            _ => None,
        };
        match next {
            Some(n) => at = n,
            None => return Ok(ruby.qnil()),
        }
    }
    let mut b = Build::new(ruby, tape);
    b.value(at).map(|(v, _)| v)
}

/// The index past the value at `i`.
fn skip(tape: &Tape, i: usize) -> usize {
    match tape.entries.get(i) {
        Some(Entry::Array { end, .. } | Entry::Object { end, .. }) => *end as usize,
        _ => i + 1,
    }
}

const SLOTS: usize = 256;
const VSTACK: usize = 4096;

/// Stage two: Ruby values from the tape. Values gather on a stack on this
/// frame, where the GC sees them, and each container is made once, at its
/// exact size.
struct Build<'a> {
    ruby: &'a Ruby,
    tape: &'a Tape,
    stack: [Value; VSTACK],
    top: usize,
    key_spans: [(u32, u32); SLOTS],
    key_vals: [Value; SLOTS],
}

impl<'a> Build<'a> {
    fn new(ruby: &'a Ruby, tape: &'a Tape) -> Build<'a> {
        Build {
            ruby,
            tape,
            stack: [ruby.qnil(); VSTACK],
            top: 0,
            key_spans: [(0, u32::MAX); SLOTS],
            key_vals: [ruby.qnil(); SLOTS],
        }
    }

    fn key(&mut self, off: u32, len: u32) -> Result<Value, Error> {
        let bytes = self.tape.bytes(off, len);
        let mut h: u32 = 0x811c_9dc5;
        for &b in bytes {
            h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
        }
        let slot = (h as usize) % SLOTS;
        let (co, cl) = self.key_spans[slot];
        if cl != u32::MAX && self.tape.bytes(co, cl) == bytes {
            return Ok(self.key_vals[slot]);
        }
        let v = nupur::string::interned_utf8(self.ruby, bytes)?.as_value();
        self.key_spans[slot] = (off, len);
        self.key_vals[slot] = v;
        Ok(v)
    }

    /// The value at `i`, and the index past it.
    fn value(&mut self, i: usize) -> Result<(Value, usize), Error> {
        let ruby = self.ruby;
        let Some(&e) = self.tape.entries.get(i) else {
            return Err(nupur::rb::error::internal_error("a tape index past its end"));
        };
        Ok(match e {
            Entry::Null => (ruby.qnil(), i + 1),
            Entry::True => (ruby.qtrue(), i + 1),
            Entry::False => (ruby.qfalse(), i + 1),
            Entry::Int(n) => (nupur::build::int(ruby, n)?.as_value(), i + 1),
            Entry::Float(d) => (nupur::build::float(ruby, d)?.as_value(), i + 1),
            Entry::Big { off, len } => (
                nupur::build::int_from_decimal(ruby, self.tape.bytes(off, len))?.as_value(),
                i + 1,
            ),
            Entry::Str { off, len } => (
                nupur::string::utf8_str(ruby, self.tape.bytes(off, len))?.as_value(),
                i + 1,
            ),
            Entry::Array { len, end } => (self.array(i + 1, len as usize)?, end as usize),
            Entry::Object { len, end } => (self.object(i + 1, len as usize)?, end as usize),
        })
    }

    fn array(&mut self, mut i: usize, len: usize) -> Result<Value, Error> {
        let base = self.top;
        let mut a: Option<RArray> = None;
        for _ in 0..len {
            let (v, next) = self.value(i)?;
            i = next;
            if self.top == VSTACK {
                a = Some(self.flush_array(a, base)?);
            }
            match (self.stack.get_mut(self.top), a) {
                (Some(slot), _) => {
                    *slot = v;
                    self.top += 1;
                }
                /* No room even after this Array's own values went in: the
                 * stack is its ancestors'. One push for this value. */
                (None, Some(arr)) => nupur::build::push(arr, v)?,
                (None, None) => a = Some(nupur::build::ary_from(self.ruby, &[v])?),
            }
        }
        let a = self.flush_array(a, base)?;
        Ok(a.as_value())
    }

    fn flush_array(&mut self, a: Option<RArray>, base: usize) -> Result<RArray, Error> {
        let vals = self.stack.get(base..self.top).unwrap_or_default();
        let a = match a {
            None => nupur::build::ary_from(self.ruby, vals)?,
            Some(a) => {
                nupur::build::ary_cat(a, vals)?;
                a
            }
        };
        self.top = base;
        Ok(a)
    }

    fn object(&mut self, mut i: usize, len: usize) -> Result<Value, Error> {
        let h = nupur::build::hash(self.ruby)?;
        let base = self.top;
        for _ in 0..len {
            let Some(&Entry::Str { off, len: kl }) = self.tape.entries.get(i) else {
                return Err(nupur::rb::error::internal_error("an object key that is not a string"));
            };
            let k = self.key(off, kl)?;
            let (v, next) = self.value(i + 1)?;
            i = next;
            if self.top + 2 > VSTACK {
                self.flush_object(h, base)?;
            }
            if self.top + 2 <= VSTACK {
                self.stack[self.top] = k;
                self.stack[self.top + 1] = v;
                self.top += 2;
            } else {
                nupur::build::aset(h, k, v)?;
            }
        }
        self.flush_object(h, base)?;
        Ok(h.as_value())
    }

    fn flush_object(&mut self, h: nupur::rb::RHash, base: usize) -> Result<(), Error> {
        let pairs = self.stack.get(base..self.top).unwrap_or_default();
        if !pairs.is_empty() {
            nupur::build::hash_insert_pairs(h, pairs)?;
        }
        self.top = base;
        Ok(())
    }
}

/// `Document#size`: the tape's entry count (for checking the prototype).
pub fn size(_: &Ruby, this: Value) -> Result<usize, Error> {
    Ok(DOC.check(this)?.data().tape.entries.len())
}

#[allow(dead_code)]
fn _unused() -> Error {
    no_memory()
}

/// `Document#__to_structs(path, klass)`: the Array at `path`, its objects
/// made as `klass` instances - each member read from the object's key of
/// that name, nil where none - through `klass.new(*values)`. A prototype of
/// a typed parse: no Hash is made for the objects themselves.
pub fn to_structs(ruby: &Ruby, this: Value, path: Value, klass: Value) -> Result<Value, Error> {
    use nupur::rb::Module;
    let doc = DOC.check(this)?;
    let tape = &doc.data().tape;
    let klass = nupur::rb::RClass::from_value(klass)
        .ok_or_else(|| nupur::rb::error::type_error("a Struct or Data class"))?;
    /* The members' names, as bytes. */
    #[cfg_attr(
        dylint_lib = "makiri_lints",
        allow(runs_callers_ruby, reason = "a prototype: the class's own members list")
    )]
    let members = klass.call_method(ruby, "members", &[])?;
    let members = RArray::from_value(members)
        .ok_or_else(|| nupur::rb::error::type_error("members is not an Array"))?;
    let mut names: Vec<Vec<u8>> = Vec::new();
    for m in members.each() {
        let sym = nupur::rb::Symbol::from_value(m)
            .ok_or_else(|| nupur::rb::error::type_error("a member is not a Symbol"))?;
        names.push(nupur::string::read_bytes(sym.name()?)?);
    }
    /* The Array the path reaches. */
    let path = RArray::from_value(path).ok_or_else(|| nupur::rb::error::type_error("a path Array"))?;
    let mut at = 0usize;
    for step in path.each() {
        match tape.entries.get(at) {
            Some(Entry::Object { len, .. }) => {
                let key = nupur::string::read_bytes(nupur::args::string_arg(step)?)?;
                let mut i = at + 1;
                let mut found = None;
                for _ in 0..*len {
                    if let Some(Entry::Str { off, len }) = tape.entries.get(i) {
                        if tape.bytes(*off, *len) == key.as_slice() {
                            found = Some(i + 1);
                            break;
                        }
                    }
                    i = skip(tape, i + 1);
                }
                at = found.ok_or_else(|| nupur::rb::error::arg_error("no such key"))?;
            }
            _ => return Err(nupur::rb::error::arg_error("the path does not reach an object")),
        }
    }
    let Some(&Entry::Array { len, .. }) = tape.entries.get(at) else {
        return Err(nupur::rb::error::arg_error("the path does not reach an Array"));
    };
    let mut b = Build::new(ruby, tape);
    let out = nupur::build::ary(ruby, len as usize)?;
    let mut i = at + 1;
    let mut vals = [ruby.qnil(); 64];
    for _ in 0..len {
        let Some(&Entry::Object { len: olen, end }) = tape.entries.get(i) else {
            return Err(nupur::rb::error::arg_error("an element is not an object"));
        };
        for v in vals.iter_mut() {
            *v = ruby.qnil();
        }
        let mut k = i + 1;
        for _ in 0..olen {
            let Some(&Entry::Str { off, len: kl }) = tape.entries.get(k) else { break };
            let name = tape.bytes(off, kl);
            let slot = names.iter().position(|n| n.as_slice() == name);
            match slot {
                Some(s) if s < 64 => {
                    let (v, next) = b.value(k + 1)?;
                    vals[s] = v;
                    k = next;
                }
                _ => k = skip(tape, k + 1),
            }
        }
        #[cfg_attr(
            dylint_lib = "makiri_lints",
            allow(runs_callers_ruby, reason = "a prototype: Struct.new / Data.new")
        )]
        let obj = klass.call_method(ruby, "new", &vals[..names.len().min(64)])?;
        nupur::build::push(out, obj)?;
        i = end as usize;
    }
    Ok(out.as_value())
}
