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

/// Shareable between Ractors: a document never changes after `load`, and
/// its tape is plain data (`Sync`), so any Ractor may read it at once.
pub static DOC: TypedType<Doc, 0> = TypedType::shareable(c"NupurJSON::Document");
pub static DOC_CLASS: RbConst<DataClass> = RbConst::new();

/// The source size from which `load` releases the GVL by default: below
/// it, the switch costs more than the parse.
const RELEASE_AT: usize = 64 * 1024;

/// `NupurJSON.load(src, gvl: true)`: the tape, wrapped. With `gvl: false`
/// the source is copied and parsed with the GVL released.
pub fn load(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let a = nupur::args::scan(ruby, args, nupur::args::Shape::with_keywords(1, 0))?;
    let source = nupur::args::string_arg(a.required(0))?;
    /* `gvl:` true keeps the GVL, false releases it; by default a source
     * of RELEASE_AT bytes or more is parsed with it released. */
    let gvl = nupur::args::Kwargs::from_scan(a.keywords()).value(ruby, "gvl")?;
    if !source.reads_as_utf8_bytes() || !source.ruby_knows_utf8()? {
        return Err(parser_error("load takes a valid UTF-8 String"));
    }
    /* The tape holds positions in 32 bits: a longer source is refused
     * rather than read with its positions cut short. */
    if u32::try_from(source.len()).is_err() {
        return Err(parser_error("load takes a source under 4 GiB"));
    }
    let release = match gvl {
        Some(v) => !v.to_bool(),
        None => source.len() >= RELEASE_AT,
    };
    let probe = nupur::stack::stack_probe(ruby);
    /* The document owns its text: one copy, which the tape points into. */
    let copy = nupur::string::read_bytes(source)?;
    let tape = if release {
        #[cfg_attr(
            dylint_lib = "makiri_lints",
            allow(
                ruby_in_gvl_released_body,
                reason = "tape.rs names nothing of Nupur's but bytes::find, which is Ruby-free, and the stack probe, which Nupur hands out for GVL-released bodies"
            )
        )]
        let parsed = nupur::gvl::without_gvl(ruby, move || crate::tape::parse(copy, probe))?;
        parsed
    } else {
        crate::tape::parse(copy, probe)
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

/* ---- nodes: a place in a document ---- */

/// A container's place in a document: its tape index. Its one slot keeps
/// the document alive.
#[derive(Clone, Copy)]
pub struct At {
    index: u32,
}

impl Payload for At {}

/// Shareable, as its document is: a place is an index, and its slot holds
/// the (shareable) document.
pub static NODE: nupur::typed::EmbeddedType<At, 1> =
    nupur::typed::EmbeddedType::shareable(c"NupurJSON::Node");
pub static NODE_CLASS: RbConst<DataClass> = RbConst::new();

/// The document and the tape index a receiver - a `Document` (its root) or
/// a `Node` - stands for.
fn resolve(this: Value) -> Result<(nupur::typed::Typed<Doc, 0>, Value, usize), Error> {
    if DOC.is(this) {
        return Ok((DOC.check(this)?, this, 0));
    }
    let (at, [doc]) = NODE.read(this)?;
    Ok((DOC.check(doc)?, doc, at.index as usize))
}

/// The value at `i` as Ruby sees it: a scalar made, a container a `Node`.
fn node_or_value(ruby: &Ruby, doc_value: Value, tape: &Tape, i: usize) -> Result<Value, Error> {
    match tape.entries.get(i) {
        Some(Entry::Array { .. } | Entry::Object { .. }) => {
            let class = NODE_CLASS.defined(ruby)?;
            let index = u32::try_from(i)
                .map_err(|_| nupur::rb::error::internal_error("a tape index past u32"))?;
            NODE.wrap(
                ruby,
                Birth {
                    klass: class,
                    data: At { index },
                    roots: [doc_value],
                },
            )
        }
        Some(_) => Build::new(ruby, tape).value(i).map(|(v, _)| v),
        None => Err(nupur::rb::error::internal_error(
            "a tape index past its end",
        )),
    }
}

/// The index one step - a key (String or Symbol) of an object, an index
/// (Integer, negative from the end) of an array - reaches from `at`, or
/// `None` where it reaches nothing.
fn step(tape: &Tape, at: usize, key: Value) -> Result<Option<usize>, Error> {
    match tape.entries.get(at) {
        Some(Entry::Object { len, .. }) => {
            let key = nupur::string::read_bytes(nupur::args::name_arg(key)?)?;
            let mut i = at + 1;
            for _ in 0..*len {
                if let Some(e @ (Entry::Str { .. } | Entry::Esc { .. })) = tape.entries.get(i) {
                    if tape.text(e) == key.as_slice() {
                        return Ok(Some(i + 1));
                    }
                }
                i = skip(tape, i + 1);
            }
            Ok(None)
        }
        Some(Entry::Array { len, .. }) => {
            let mut n = nupur::args::index_arg(key)?;
            if n < 0 {
                n += i64::from(*len);
            }
            if n < 0 || n >= i64::from(*len) {
                return Ok(None);
            }
            let mut i = at + 1;
            for _ in 0..n {
                i = skip(tape, i);
            }
            Ok(Some(i))
        }
        _ => Ok(None),
    }
}

/// `#[](key)`: the value a key or index reaches, `nil` for none.
pub fn aref(ruby: &Ruby, this: Value, key: Value) -> Result<Value, Error> {
    let (doc, doc_value, at) = resolve(this)?;
    let tape = &doc.data().tape;
    match step(tape, at, key)? {
        Some(i) => node_or_value(ruby, doc_value, tape, i),
        None => Ok(ruby.qnil()),
    }
}

/// `#dig(*path)`: `[]` along a path, `nil` where it reaches nothing.
pub fn dig(ruby: &Ruby, this: Value, args: &[Value]) -> Result<Value, Error> {
    let (doc, doc_value, mut at) = resolve(this)?;
    let tape = &doc.data().tape;
    for &k in args {
        match step(tape, at, k)? {
            Some(i) => at = i,
            None => return Ok(ruby.qnil()),
        }
    }
    node_or_value(ruby, doc_value, tape, at)
}

/// `#to_ruby`: every value under this place, as Hashes and Arrays.
pub fn to_ruby(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let (doc, _, at) = resolve(this)?;
    Build::new(ruby, &doc.data().tape).value(at).map(|(v, _)| v)
}

/// `#size`: an array's elements or an object's pairs.
pub fn size(_: &Ruby, this: Value) -> Result<usize, Error> {
    let (doc, _, at) = resolve(this)?;
    Ok(match doc.data().tape.entries.get(at) {
        Some(Entry::Array { len, .. } | Entry::Object { len, .. }) => *len as usize,
        _ => 0,
    })
}

/// `#array?` and `#object?`.
pub fn is_array(_: &Ruby, this: Value) -> Result<bool, Error> {
    let (doc, _, at) = resolve(this)?;
    Ok(matches!(
        doc.data().tape.entries.get(at),
        Some(Entry::Array { .. })
    ))
}

pub fn is_object(_: &Ruby, this: Value) -> Result<bool, Error> {
    let (doc, _, at) = resolve(this)?;
    Ok(matches!(
        doc.data().tape.entries.get(at),
        Some(Entry::Object { .. })
    ))
}

/// `#keys`: an object's keys, as Strings (an empty Array for an array).
pub fn keys(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let (doc, _, at) = resolve(this)?;
    let tape = &doc.data().tape;
    let Some(&Entry::Object { len, .. }) = tape.entries.get(at) else {
        return Ok(nupur::build::ary(ruby, 0)?.as_value());
    };
    let mut b = Build::new(ruby, tape);
    let out = nupur::build::ary(ruby, len as usize)?;
    let mut i = at + 1;
    for _ in 0..len {
        let Some(&k) = tape.entries.get(i) else { break };
        nupur::build::push(out, b.key(k)?)?;
        i = skip(tape, i + 1);
    }
    Ok(out.as_value())
}

/// `#each`: an array's elements, or an object's `[key, value]` pairs, to
/// the block - a container as a `Node`.
pub fn each(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let (doc, doc_value, at) = resolve(this)?;
    let tape = &doc.data().tape;
    let (len, object) = match tape.entries.get(at) {
        Some(Entry::Array { len, .. }) => (*len, false),
        Some(Entry::Object { len, .. }) => (*len, true),
        _ => return Ok(this),
    };
    let mut keys = Build::new(ruby, tape);
    let mut i = at + 1;
    for _ in 0..len {
        let item = if object {
            let Some(&k) = tape.entries.get(i) else { break };
            let key = keys.key(k)?;
            let v = node_or_value(ruby, doc_value, tape, i + 1)?;
            i = skip(tape, i + 1);
            let pair = nupur::build::ary_from(ruby, &[key, v])?;
            pair.as_value()
        } else {
            let v = node_or_value(ruby, doc_value, tape, i)?;
            i = skip(tape, i);
            v
        };
        #[cfg_attr(
            dylint_lib = "makiri_lints",
            allow(
                runs_callers_ruby,
                reason = "#each yields to the caller's block, as Enumerable expects"
            )
        )]
        nupur::rb::method::yield_value(ruby, item)?;
    }
    Ok(this)
}

/// `#to_json`: this place as compact JSON, written from the tape with no
/// Ruby value made - the text `NupurJSON.generate(to_ruby)` writes.
pub fn to_json(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let (doc, _, at) = resolve(this)?;
    let tape = &doc.data().tape;
    let mut out = Vec::new();
    out.try_reserve(tape.source.len().min(1 << 20))
        .map_err(|_| no_memory())?;
    write_json(tape, at, &mut out).map_err(|()| no_memory())?;
    Ok(nupur::string::utf8_str(ruby, &out)?.as_value())
}

fn write_json(tape: &Tape, i: usize, out: &mut Vec<u8>) -> Result<usize, ()> {
    let mode = crate::escape::Mode {
        script_safe: false,
        ascii_only: false,
    };
    let Some(e) = tape.entries.get(i) else {
        return Err(());
    };
    let put = |out: &mut Vec<u8>, b: &[u8]| -> Result<(), ()> {
        out.try_reserve(b.len()).map_err(|_| ())?;
        out.extend_from_slice(b);
        Ok(())
    };
    Ok(match *e {
        Entry::Null => {
            put(out, b"null")?;
            i + 1
        }
        Entry::True => {
            put(out, b"true")?;
            i + 1
        }
        Entry::False => {
            put(out, b"false")?;
            i + 1
        }
        Entry::Int(n) => {
            let mut buf = crate::generate::itoa_buf();
            put(out, crate::generate::itoa(n, &mut buf))?;
            i + 1
        }
        Entry::Float(d) => {
            out.try_reserve(32).map_err(|_| ())?;
            crate::fpconv::write(d, out);
            i + 1
        }
        Entry::Big { .. } => {
            put(out, tape.text(e))?;
            i + 1
        }
        /* A string with no escape in the source needs none written: it
         * holds no control character and no quote or backslash. */
        Entry::Str { .. } => {
            out.try_reserve(tape.text(e).len() + 2).map_err(|_| ())?;
            out.push(b'"');
            out.extend_from_slice(tape.text(e));
            out.push(b'"');
            i + 1
        }
        Entry::Esc { .. } => {
            crate::escape::write_quoted(tape.text(e), mode, out)?;
            i + 1
        }
        Entry::Array { len, end } => {
            put(out, b"[")?;
            let mut k = i + 1;
            for n in 0..len {
                if n > 0 {
                    put(out, b",")?;
                }
                k = write_json(tape, k, out)?;
            }
            put(out, b"]")?;
            end as usize
        }
        Entry::Object { len, end } => {
            put(out, b"{")?;
            let mut k = i + 1;
            for n in 0..len {
                if n > 0 {
                    put(out, b",")?;
                }
                k = write_json(tape, k, out)?;
                put(out, b":")?;
                k = write_json(tape, k, out)?;
            }
            put(out, b"}")?;
            end as usize
        }
    })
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
    /// The key entry each cached key was made from, compared by content.
    key_entries: [Entry; SLOTS],
    key_vals: [Value; SLOTS],
}

impl<'a> Build<'a> {
    fn new(ruby: &'a Ruby, tape: &'a Tape) -> Build<'a> {
        Build {
            ruby,
            tape,
            stack: [ruby.qnil(); VSTACK],
            top: 0,
            key_entries: [Entry::Null; SLOTS],
            key_vals: [ruby.qnil(); SLOTS],
        }
    }

    pub fn key(&mut self, e: Entry) -> Result<Value, Error> {
        let bytes = self.tape.text(&e);
        let mut h: u32 = 0x811c_9dc5;
        for &b in bytes {
            h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
        }
        let slot = (h as usize) % SLOTS;
        let cached = self.key_entries[slot];
        if !matches!(cached, Entry::Null) && self.tape.text(&cached) == bytes {
            return Ok(self.key_vals[slot]);
        }
        let v = nupur::string::interned_utf8(self.ruby, bytes)?.as_value();
        self.key_entries[slot] = e;
        self.key_vals[slot] = v;
        Ok(v)
    }

    /// The value at `i`, and the index past it.
    fn value(&mut self, i: usize) -> Result<(Value, usize), Error> {
        let ruby = self.ruby;
        let Some(&e) = self.tape.entries.get(i) else {
            return Err(nupur::rb::error::internal_error(
                "a tape index past its end",
            ));
        };
        Ok(match e {
            Entry::Null => (ruby.qnil(), i + 1),
            Entry::True => (ruby.qtrue(), i + 1),
            Entry::False => (ruby.qfalse(), i + 1),
            Entry::Int(n) => (nupur::build::int(ruby, n)?.as_value(), i + 1),
            Entry::Float(d) => (nupur::build::float(ruby, d)?.as_value(), i + 1),
            Entry::Big { .. } => (
                nupur::build::int_from_decimal(ruby, self.tape.text(&e))?.as_value(),
                i + 1,
            ),
            Entry::Str { .. } | Entry::Esc { .. } => (
                nupur::string::utf8_str(ruby, self.tape.text(&e))?.as_value(),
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
            let Some(&ke @ (Entry::Str { .. } | Entry::Esc { .. })) = self.tape.entries.get(i)
            else {
                return Err(nupur::rb::error::internal_error(
                    "an object key that is not a string",
                ));
            };
            let k = self.key(ke)?;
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
        allow(
            runs_callers_ruby,
            reason = "a prototype: the class's own members list"
        )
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
    let path =
        RArray::from_value(path).ok_or_else(|| nupur::rb::error::type_error("a path Array"))?;
    let mut at = 0usize;
    for step in path.each() {
        match tape.entries.get(at) {
            Some(Entry::Object { len, .. }) => {
                let key = nupur::string::read_bytes(nupur::args::string_arg(step)?)?;
                let mut i = at + 1;
                let mut found = None;
                for _ in 0..*len {
                    if let Some(e @ (Entry::Str { .. } | Entry::Esc { .. })) = tape.entries.get(i) {
                        if tape.text(e) == key.as_slice() {
                            found = Some(i + 1);
                            break;
                        }
                    }
                    i = skip(tape, i + 1);
                }
                at = found.ok_or_else(|| nupur::rb::error::arg_error("no such key"))?;
            }
            _ => {
                return Err(nupur::rb::error::arg_error(
                    "the path does not reach an object",
                ))
            }
        }
    }
    let Some(&Entry::Array { len, .. }) = tape.entries.get(at) else {
        return Err(nupur::rb::error::arg_error(
            "the path does not reach an Array",
        ));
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
            let Some(ke @ (Entry::Str { .. } | Entry::Esc { .. })) = tape.entries.get(k) else {
                break;
            };
            let name = tape.text(ke);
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
