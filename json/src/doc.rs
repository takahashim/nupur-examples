//! A prototype: `NupurJSON.load(src)`, a document object over a tape
//! (`tape.rs`), and stage two - Ruby values made from the tape, all of them
//! (`Document#to_ruby`) or only the ones a path reaches (`Document#dig`).

use nupur::rb::{prelude::*, DataClass, Error, RArray, RbConst, Ruby, Value};
use nupur::typed::{Birth, External, Payload, TypedType};

use crate::errors::{no_memory, parser_error};
use crate::tape::{Entry, Tape};

pub struct Doc {
    pub(crate) tape: Tape,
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
    let kw = nupur::args::Kwargs::from_scan(a.keywords()).only(ruby, &["gvl"])?;
    let gvl = kw.value(ruby, "gvl")?;
    if !source.reads_as_utf8_bytes() {
        return Err(parser_error("load takes a valid UTF-8 String"));
    }
    /* Ruby's cached answer when it has one; otherwise std's validator
     * checks the copy (with the GVL released, when the parse is), which is
     * faster than Ruby's scan on multibyte text. */
    let check = !source.cached_utf8();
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
            dylint_lib = "nupur_lints",
            allow(
                ruby_in_gvl_released_body,
                reason = "tape.rs names nothing of Nupur's but bytes::find, which is Ruby-free, and the stack probe, which Nupur hands out for GVL-released bodies"
            )
        )]
        /* The body is run again when Ruby asked for the thread back and
         * raised nothing (a wakeup): the copy is the first run's, so a run
         * after it answers as the interrupted one did. */
        let mut copy = Some(copy);
        let parsed = nupur::gvl::without_gvl_cancellable(ruby, move |cancel| {
            let Some(copy) = copy.take() else {
                return Err(crate::tape::ParseError("parse interrupted"));
            };
            checked(&copy, check)?;
            crate::tape::parse(copy, probe, Some(cancel))
        })?;
        parsed
    } else {
        checked(&copy, check).and_then(|()| crate::tape::parse(copy, probe, None))
    }
    .map_err(crate::errors::tape_error)?;
    wrap_tape(ruby, tape)
}

/// `source` as UTF-8, checked by std when `check` asks.
fn checked(source: &[u8], check: bool) -> Result<(), crate::tape::ParseError> {
    if check && core::str::from_utf8(source).is_err() {
        return Err(crate::tape::ParseError("load takes a valid UTF-8 String"));
    }
    Ok(())
}

/// `NupurJSON::Document.new(obj)`: a document of a Ruby value, made in the
/// one walk that writes it as `NupurJSON.generate(obj)` does - the text
/// becomes the source, with the tape recorded beside it, so nothing is
/// parsed again (but what a `to_json` of the caller's answers).
pub fn new(ruby: &Ruby, _class: Value, value: Value) -> Result<Value, Error> {
    wrap_tape(ruby, crate::edit::value_tape(ruby, value)?)
}

/// A document over `tape`, its heap reported to the GC.
pub(crate) fn wrap_tape(ruby: &Ruby, tape: Tape) -> Result<Value, Error> {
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
    match tape.entries().get(i) {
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
/// A key as UTF-8 text: a String or Symbol's name in another encoding
/// transcoded, `None` for one with no UTF-8 form - which no key of a
/// document can be, since a tape holds UTF-8 text alone.
pub(crate) fn key_text(
    ruby: &Ruby,
    key: Value,
) -> Result<Option<nupur::utf8_copy::Utf8Copy>, Error> {
    use nupur::string::ReadError;
    match nupur::string::read_utf8(ruby, nupur::args::name_arg(key)?, |_| None::<()>) {
        Ok(text) => Ok(Some(text)),
        Err(ReadError::NotUtf8 | ReadError::NoUtf8Form) => Ok(None),
        Err(ReadError::Oom) => Err(no_memory()),
        Err(ReadError::Raised(e)) => Err(e),
        Err(ReadError::TooLong | ReadError::Refused(())) => Err(nupur::rb::error::internal_error(
            "a key refused by a check it was not given",
        )),
    }
}

pub(crate) fn step(
    ruby: &Ruby,
    tape: &Tape,
    at: usize,
    key: Value,
) -> Result<Option<usize>, Error> {
    match tape.entries().get(at) {
        Some(Entry::Object { len, .. }) => {
            let Some(key) = key_text(ruby, key)? else {
                return Ok(None);
            };
            let key = key.as_bytes();
            let mut i = at + 1;
            for _ in 0..*len {
                if let Some(e @ (Entry::Str { .. } | Entry::Esc { .. })) = tape.entries().get(i) {
                    if tape.text(e) == key {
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
    match step(ruby, tape, at, key)? {
        Some(i) => node_or_value(ruby, doc_value, tape, i),
        None => Ok(ruby.qnil()),
    }
}

/// `#dig(*path)`: `[]` along a path, `nil` where it reaches nothing.
pub fn dig(ruby: &Ruby, this: Value, args: &[Value]) -> Result<Value, Error> {
    let (doc, doc_value, mut at) = resolve(this)?;
    let tape = &doc.data().tape;
    for &k in args {
        match step(ruby, tape, at, k)? {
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
    Ok(match doc.data().tape.entries().get(at) {
        Some(Entry::Array { len, .. } | Entry::Object { len, .. }) => *len as usize,
        _ => 0,
    })
}

/// `#array?` and `#object?`.
pub fn is_array(_: &Ruby, this: Value) -> Result<bool, Error> {
    let (doc, _, at) = resolve(this)?;
    Ok(matches!(
        doc.data().tape.entries().get(at),
        Some(Entry::Array { .. })
    ))
}

pub fn is_object(_: &Ruby, this: Value) -> Result<bool, Error> {
    let (doc, _, at) = resolve(this)?;
    Ok(matches!(
        doc.data().tape.entries().get(at),
        Some(Entry::Object { .. })
    ))
}

/// `#keys`: an object's keys, as Strings (an empty Array for an array).
pub fn keys(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let (doc, _, at) = resolve(this)?;
    let tape = &doc.data().tape;
    let Some(&Entry::Object { len, .. }) = tape.entries().get(at) else {
        return Ok(nupur::build::ary(ruby, 0)?.as_value());
    };
    let mut b = Build::new(ruby, tape);
    let out = nupur::build::ary(ruby, len as usize)?;
    let mut i = at + 1;
    for _ in 0..len {
        let Some(&k) = tape.entries().get(i) else {
            break;
        };
        nupur::build::push(out, b.key(k)?)?;
        i = skip(tape, i + 1);
    }
    Ok(out.as_value())
}

/// `#each`: an array's elements, or an object's `[key, value]` pairs, to
/// the block - a container as a `Node`.
pub fn each(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    /* No block: an Enumerator over `each`, as Ruby's own `each` answers. */
    if !nupur::rb::method::block_given(ruby) {
        return nupur::build::enumerator(ruby, this, "each");
    }
    let (doc, doc_value, at) = resolve(this)?;
    let tape = &doc.data().tape;
    let (len, object) = match tape.entries().get(at) {
        Some(Entry::Array { len, .. }) => (*len, false),
        Some(Entry::Object { len, .. }) => (*len, true),
        _ => return Ok(this),
    };
    let mut keys = Build::new(ruby, tape);
    let mut i = at + 1;
    for _ in 0..len {
        let item = if object {
            let Some(&k) = tape.entries().get(i) else {
                break;
            };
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
            dylint_lib = "nupur_lints",
            allow(
                runs_callers_ruby,
                reason = "#each yields to the caller's block, as Enumerable expects"
            )
        )]
        nupur::rb::method::yield_value(ruby, item)?;
    }
    Ok(this)
}

/// `#raw_json`: this place's text as it was given - its whitespace, number
/// forms and escapes kept - with none around it. A place an edit changed
/// has no such text, and raises.
pub fn raw_json(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let (doc, _, at) = resolve(this)?;
    let tape: &Tape = &doc.data().tape;
    let given = if at == 0 {
        tape.root()
    } else {
        let sp = tape.entries().get(at).and_then(|e| tape.span(e));
        let sp =
            sp.ok_or_else(|| nupur::rb::error::internal_error("a Node that is not a container"))?;
        sp.given().then_some((sp.start(), sp.stop()))
    };
    let (start, stop) = given.ok_or_else(|| {
        crate::errors::json_error("raw_json: an edit changed this place, so no source text is it")
    })?;
    /* The source is UTF-8 (checked at load, or written by the generator),
     * and a span runs bracket to bracket, so its text is too. */
    Ok(nupur::string::utf8_str_trusting(ruby, tape.source_text(start, stop))?.as_value())
}

/// `#to_json`: this place as compact JSON, written from the tape with no
/// Ruby value made - the text `NupurJSON.generate(to_ruby)` writes.
pub fn to_json(ruby: &Ruby, this: Value) -> Result<Value, Error> {
    let (doc, _, at) = resolve(this)?;
    let tape: &Tape = &doc.data().tape;
    /* A canonical place is its own source text, copied once. */
    if let Some(sp) = tape
        .entries()
        .get(at)
        .and_then(|e| tape.span(e))
        .filter(|sp| sp.canonical())
    {
        return Ok(nupur::string::utf8_str_trusting(
            ruby,
            tape.source_text(sp.start(), sp.stop()),
        )?
        .as_value());
    }
    let size = skip(tape, at) - at;
    let parts = if size < PARALLEL_ENTRIES {
        write_parts(tape, at, 1, None)
    } else {
        /* The tape is plain data, immutable, in an allocation of its own
         * that compaction does not move, and `doc` keeps its object alive
         * on this frame: it is read with the GVL released, by several
         * threads at once. */
        static CORES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let threads = *CORES.get_or_init(|| {
            std::thread::available_parallelism().map_or(1, |n| n.get()).min(MAX_THREADS)
        });
        #[cfg_attr(
            dylint_lib = "nupur_lints",
            allow(
                ruby_in_gvl_released_body,
                reason = "write_parts reads the tape and writes bytes: escape.rs, fpconv.rs and itoa name nothing of Ruby's"
            )
        )]
        let written = nupur::gvl::without_gvl_cancellable(ruby, move |cancel| {
            (write_parts(tape, at, threads, Some(cancel)), cancel.requested())
        })?;
        /* Stopped, with Ruby then raising nothing (a trap handler that
         * returned): no text, and not for want of memory. */
        match written {
            (Err(()), true) => {
                return Err(nupur::rb::error::Error::new(
                    nupur::rb::Builtin::RuntimeError,
                    "to_json was interrupted",
                ))
            }
            (parts, _) => parts,
        }
    }
    .map_err(|()| no_memory())?;
    let total = parts.iter().map(Vec::len).sum();
    Ok(
        nupur::string::utf8_str_from_slices(ruby, parts.iter().map(Vec::as_slice), total)?
            .as_value(),
    )
}

/// How many entries the writer passes between two asks of the `Cancel`.
const CANCEL_EVERY: usize = 64 * 1024;

/// A subtree of this many entries is written with the GVL released, by
/// several threads: below it, a thread costs more than it saves.
const PARALLEL_ENTRIES: usize = 8 * 1024;
const MAX_THREADS: usize = 8;

/// The subtree at `at` as compact JSON, in parts to concatenate: one part,
/// or - given `threads` > 1 and a container to split - the text before the
/// split, its children in `threads` runs written at once, and the text
/// after it.
fn write_parts(
    tape: &Tape,
    at: usize,
    threads: usize,
    cancel: Option<&nupur::gvl::Cancel>,
) -> Result<Vec<Vec<u8>>, ()> {
    let one = |at| -> Result<Vec<Vec<u8>>, ()> {
        let mut out = Vec::new();
        out.try_reserve(tape.source().len().min(1 << 20))
            .map_err(|_| ())?;
        write_json(tape, at, &mut out, cancel)?;
        Ok(vec![out])
    };
    if threads < 2 {
        return one(at);
    }
    let Some(split) = heavy(tape, at, threads) else {
        return one(at);
    };
    /* Before the split container's children, and after them. */
    let mut prefix = Vec::new();
    let mut suffix = Vec::new();
    let mut hole = Hole {
        at: split,
        after: false,
    };
    write_holed(tape, at, &mut prefix, &mut suffix, &mut hole, cancel)?;
    /* The children in runs of about equal entries. */
    let (children, object) = children_of(tape, split)?;
    let total: usize = skip(tape, split) - split - 1;
    let mut runs: Vec<(usize, usize)> = Vec::new();
    runs.try_reserve_exact(threads).map_err(|_| ())?;
    let (mut from, mut acc) = (0usize, 0usize);
    for (n, &(start, end)) in children.iter().enumerate() {
        acc += end - start;
        if acc * threads >= total * (runs.len() + 1)
            && n + 1 < children.len()
            && runs.len() + 1 < threads
        {
            runs.push((from, n + 1));
            from = n + 1;
        }
    }
    runs.push((from, children.len()));
    let run = |(a, b): (usize, usize)| -> Result<Vec<u8>, ()> {
        let mut out = Vec::new();
        for (n, &(start, _)) in children.get(a..b).ok_or(())?.iter().enumerate() {
            if a + n > 0 {
                out.try_reserve(1).map_err(|_| ())?;
                out.push(b',');
            }
            let next = write_json(tape, start, &mut out, cancel)?;
            if object {
                out.try_reserve(1).map_err(|_| ())?;
                out.push(b':');
                write_json(tape, next, &mut out, cancel)?;
            }
        }
        Ok(out)
    };
    let mut parts: Vec<Vec<u8>> = Vec::new();
    parts.try_reserve_exact(runs.len() + 2).map_err(|_| ())?;
    parts.push(prefix);
    std::thread::scope(|scope| -> Result<(), ()> {
        /* The first run is this thread's; a thread the system will not
         * make leaves its run to this one too, after. */
        let mut handles = Vec::new();
        handles.try_reserve_exact(runs.len()).map_err(|_| ())?;
        for &r in runs.iter().skip(1) {
            let spawned = std::thread::Builder::new().spawn_scoped(scope, move || run(r));
            handles.push((r, spawned.ok()));
        }
        parts.push(run(runs.first().copied().ok_or(())?)?);
        for (r, handle) in handles {
            parts.push(match handle {
                Some(h) => h.join().unwrap_or(Err(()))?,
                None => run(r)?,
            });
        }
        Ok(())
    })?;
    parts.push(suffix);
    Ok(parts)
}

/// The container under `at` to split among `threads`: down the heaviest
/// child while it holds more than half the entries, and then the container
/// reached, if it has enough children to share out.
fn heavy(tape: &Tape, at: usize, threads: usize) -> Option<usize> {
    let mut c = at;
    /* [`write_holed`] recurses down to the split: a few levels, not the
     * tape's 10,000. */
    for _ in 0..MAX_SPLIT_DEPTH {
        /* A canonical container is copied whole, faster than threads. */
        match tape.entries().get(c) {
            Some(e @ (Entry::Array { .. } | Entry::Object { .. }))
                if !tape.span(e)?.canonical() => {}
            _ => return None,
        }
        let (children, object) = children_of(tape, c).ok()?;
        let total = skip(tape, c) - c - 1;
        let heaviest = children
            .iter()
            .map(|&(start, end)| (end - start, if object { start + 1 } else { start }))
            .max();
        match heaviest {
            Some((size, value)) if size * 2 > total => match tape.entries().get(value) {
                Some(Entry::Array { .. } | Entry::Object { .. }) => c = value,
                _ => return None,
            },
            _ if children.len() >= threads * 2 => return Some(c),
            _ => return None,
        }
    }
    None
}

/// How far [`heavy`] goes down looking for a container to split.
const MAX_SPLIT_DEPTH: usize = 16;

/// A container's children as tape ranges: an array's elements, or an
/// object's pairs (key and value together); and whether it is an object.
fn children_of(tape: &Tape, c: usize) -> Result<(Vec<(usize, usize)>, bool), ()> {
    let (len, object) = match tape.entries().get(c) {
        Some(Entry::Array { len, .. }) => (*len as usize, false),
        Some(Entry::Object { len, .. }) => (*len as usize, true),
        _ => return Ok((Vec::new(), false)),
    };
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| ())?;
    let mut i = c + 1;
    for _ in 0..len {
        let start = i;
        i = if object {
            skip(tape, skip(tape, i))
        } else {
            skip(tape, i)
        };
        out.push((start, i));
    }
    Ok((out, object))
}

/// Where [`write_holed`] leaves a container's children out: the container's
/// index, and whether its children have been passed (from then on the text
/// goes to the suffix).
struct Hole {
    at: usize,
    after: bool,
}

/// The subtree at `i` written as [`write_json`] writes it, but for the
/// children of the container `hole.at`: what comes before them goes to
/// `prefix`, what comes after to `suffix`.
fn write_holed(
    tape: &Tape,
    i: usize,
    prefix: &mut Vec<u8>,
    suffix: &mut Vec<u8>,
    hole: &mut Hole,
    cancel: Option<&nupur::gvl::Cancel>,
) -> Result<usize, ()> {
    let Some(&e) = tape.entries().get(i) else {
        return Err(());
    };
    let (len, end, open, close, object) = match e {
        Entry::Array { len, end, .. } => (len, end, b'[', b']', false),
        Entry::Object { len, end, .. } => (len, end, b'{', b'}', true),
        _ => {
            let out = if hole.after { suffix } else { prefix };
            return write_json(tape, i, out, cancel);
        }
    };
    let push = |out: &mut Vec<u8>, b: u8| -> Result<(), ()> {
        out.try_reserve(1).map_err(|_| ())?;
        out.push(b);
        Ok(())
    };
    if i == hole.at {
        push(prefix, open)?;
        hole.after = true;
        push(suffix, close)?;
        return Ok(end as usize);
    }
    push(
        if hole.after {
            &mut *suffix
        } else {
            &mut *prefix
        },
        open,
    )?;
    let mut k = i + 1;
    for n in 0..len {
        if n > 0 {
            push(
                if hole.after {
                    &mut *suffix
                } else {
                    &mut *prefix
                },
                b',',
            )?;
        }
        if object {
            let out = if hole.after {
                &mut *suffix
            } else {
                &mut *prefix
            };
            k = write_json(tape, k, out, cancel)?;
            push(out, b':')?;
        }
        k = write_holed(tape, k, prefix, suffix, hole, cancel)?;
    }
    push(
        if hole.after {
            &mut *suffix
        } else {
            &mut *prefix
        },
        close,
    )?;
    Ok(end as usize)
}

/// The subtree at `i` as compact JSON onto `out`; the index past it. A walk
/// down the tape in order, its open containers on a heap stack rather than
/// the native one: the tape nests 10,000 deep, and this runs on threads of
/// its own as well as on Ruby's, whatever stack that has.
fn write_json(
    tape: &Tape,
    i: usize,
    out: &mut Vec<u8>,
    cancel: Option<&nupur::gvl::Cancel>,
) -> Result<usize, ()> {
    /// An open container: its children still to write (an object's count
    /// keys and values apart), whether it is an object, and how many of
    /// them are written.
    struct Open {
        items: u64,
        written: u64,
        object: bool,
    }
    let put = |out: &mut Vec<u8>, b: u8| -> Result<(), ()> {
        out.try_reserve(1).map_err(|_| ())?;
        out.push(b);
        Ok(())
    };
    let mut open: Vec<Open> = Vec::new();
    let mut k = i;
    loop {
        /* Ruby's request for the thread back, asked every so many entries:
         * a stop is an `Err` as a failed reservation is, and `to_json`
         * tells them apart by asking the `Cancel` itself. */
        if (k - i).is_multiple_of(CANCEL_EVERY) && cancel.is_some_and(nupur::gvl::Cancel::requested)
        {
            return Err(());
        }
        /* The separator before this child of the container open above. */
        if let Some(top) = open.last_mut() {
            if top.written > 0 {
                put(
                    out,
                    if top.object && top.written % 2 == 1 {
                        b':'
                    } else {
                        b','
                    },
                )?;
            }
            top.written += 1;
        }
        let Some(&e) = tape.entries().get(k) else {
            return Err(());
        };
        k += 1;
        match e {
            /* Canonical text is what this walk would write: copied whole. */
            Entry::Array { end, .. } | Entry::Object { end, .. }
                if tape.span(&e).is_some_and(|sp| sp.canonical()) =>
            {
                let text = tape
                    .span(&e)
                    .map_or(&[][..], |sp| tape.source_text(sp.start(), sp.stop()));
                out.try_reserve(text.len()).map_err(|_| ())?;
                out.extend_from_slice(text);
                k = end as usize;
            }
            Entry::Array { len, .. } | Entry::Object { len, .. } => {
                let object = matches!(e, Entry::Object { .. });
                put(out, if object { b'{' } else { b'[' })?;
                open.try_reserve(1).map_err(|_| ())?;
                open.push(Open {
                    items: u64::from(len) * if object { 2 } else { 1 },
                    written: 0,
                    object,
                });
            }
            _ => write_scalar(tape, &e, out)?,
        }
        /* Close every container this child finished. */
        while let Some(top) = open.last() {
            if top.written < top.items {
                break;
            }
            put(out, if top.object { b'}' } else { b']' })?;
            open.pop();
        }
        if open.is_empty() {
            return Ok(k);
        }
    }
}

/// A scalar entry as JSON onto `out`.
fn write_scalar(tape: &Tape, e: &Entry, out: &mut Vec<u8>) -> Result<(), ()> {
    let mode = crate::escape::Mode {
        script_safe: false,
        ascii_only: false,
    };
    let put = |out: &mut Vec<u8>, b: &[u8]| -> Result<(), ()> {
        out.try_reserve(b.len()).map_err(|_| ())?;
        out.extend_from_slice(b);
        Ok(())
    };
    match *e {
        Entry::Null => put(out, b"null"),
        Entry::True => put(out, b"true"),
        Entry::False => put(out, b"false"),
        Entry::Int(n) => {
            let mut buf = crate::generate::itoa_buf();
            put(out, crate::generate::itoa(n, &mut buf))
        }
        Entry::Float(d) => {
            out.try_reserve(32).map_err(|_| ())?;
            crate::fpconv::write(d, out);
            Ok(())
        }
        Entry::Big { .. } => put(out, tape.text(e)),
        /* A string with no escape in the source needs none written: it
         * holds no control character and no quote or backslash. */
        Entry::Str { .. } => {
            let text = tape.text(e);
            out.try_reserve(text.len() + 2).map_err(|_| ())?;
            out.push(b'"');
            out.extend_from_slice(text);
            out.push(b'"');
            Ok(())
        }
        Entry::Esc { .. } => crate::escape::write_quoted(tape.text(e), mode, out),
        Entry::Array { .. } | Entry::Object { .. } => Err(()),
    }
}

/// The index past the value at `i`.
pub(crate) fn skip(tape: &Tape, i: usize) -> usize {
    match tape.entries().get(i) {
        Some(Entry::Array { end, .. } | Entry::Object { end, .. }) => *end as usize,
        _ => i + 1,
    }
}

const SET_BITS: u32 = 7;
const SLOTS: usize = 2 << SET_BITS;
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
        /* Two-way, the one used last first, as the parser's key cache. */
        let set = h.wrapping_mul(0x9e37_79b1) >> (32 - SET_BITS);
        let i = usize::try_from(set).unwrap_or(0) * 2;
        for way in [i, i + 1] {
            let cached = self.key_entries[way];
            if !matches!(cached, Entry::Null) && self.tape.text(&cached) == bytes {
                if way != i {
                    self.key_entries.swap(i, way);
                    self.key_vals.swap(i, way);
                }
                return Ok(self.key_vals[i]);
            }
        }
        let v = nupur::string::interned_utf8_trusting(self.ruby, bytes)?.as_value();
        self.key_entries.swap(i, i + 1);
        self.key_vals.swap(i, i + 1);
        self.key_entries[i] = e;
        self.key_vals[i] = v;
        Ok(v)
    }

    /// The value at `i`, and the index past it.
    fn value(&mut self, i: usize) -> Result<(Value, usize), Error> {
        let ruby = self.ruby;
        let Some(&e) = self.tape.entries().get(i) else {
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
                /* A tape holds UTF-8 text alone (tape.rs). */
                nupur::string::utf8_str_trusting(ruby, self.tape.text(&e))?.as_value(),
                i + 1,
            ),
            Entry::Array { len, end, .. } => (self.array(i + 1, len as usize)?, end as usize),
            Entry::Object { len, end, .. } => (self.object(i + 1, len as usize)?, end as usize),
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
        let mut h = nupur::build::HashFill::new(self.ruby);
        let base = self.top;
        for _ in 0..len {
            let Some(&ke @ (Entry::Str { .. } | Entry::Esc { .. })) = self.tape.entries().get(i)
            else {
                return Err(nupur::rb::error::internal_error(
                    "an object key that is not a string",
                ));
            };
            let k = self.key(ke)?;
            let (v, next) = self.value(i + 1)?;
            i = next;
            if self.top + 2 > VSTACK {
                self.flush_object(&mut h, base)?;
            }
            if self.top + 2 <= VSTACK {
                self.stack[self.top] = k;
                self.stack[self.top + 1] = v;
                self.top += 2;
            } else {
                h.aset(k, v)?;
            }
        }
        let pairs = self.stack.get(base..self.top).unwrap_or_default();
        let made = h.finish_with(pairs)?;
        self.top = base;
        Ok(made.as_value())
    }

    fn flush_object(
        &mut self,
        h: &mut nupur::build::HashFill<'_>,
        base: usize,
    ) -> Result<(), Error> {
        let pairs = self.stack.get(base..self.top).unwrap_or_default();
        if !pairs.is_empty() {
            h.insert_pairs(pairs)?;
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
    let doc = DOC.check(this)?;
    let tape = &doc.data().tape;
    let klass = nupur::rb::RClass::from_value(klass)
        .ok_or_else(|| nupur::rb::error::type_error("a Struct or Data class"))?;
    /* The members' names, as bytes. */
    #[cfg_attr(
        dylint_lib = "nupur_lints",
        allow(
            runs_callers_ruby,
            reason = "a prototype: the class's own members list"
        )
    )]
    let members = nupur::rb::call::call_method(ruby, klass, "members", &[])?;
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
        match tape.entries().get(at) {
            Some(Entry::Object { len, .. }) => {
                let key = nupur::string::read_bytes(nupur::args::string_arg(step)?)?;
                let mut i = at + 1;
                let mut found = None;
                for _ in 0..*len {
                    if let Some(e @ (Entry::Str { .. } | Entry::Esc { .. })) = tape.entries().get(i)
                    {
                        if tape.text(e) == key {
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
    let Some(&Entry::Array { len, .. }) = tape.entries().get(at) else {
        return Err(nupur::rb::error::arg_error(
            "the path does not reach an Array",
        ));
    };
    let mut b = Build::new(ruby, tape);
    let out = nupur::build::ary(ruby, len as usize)?;
    let mut i = at + 1;
    let mut vals = [ruby.qnil(); 64];
    for _ in 0..len {
        let Some(&Entry::Object { len: olen, end, .. }) = tape.entries().get(i) else {
            return Err(nupur::rb::error::arg_error("an element is not an object"));
        };
        for v in vals.iter_mut() {
            *v = ruby.qnil();
        }
        let mut k = i + 1;
        for _ in 0..olen {
            let Some(ke @ (Entry::Str { .. } | Entry::Esc { .. })) = tape.entries().get(k) else {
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
            dylint_lib = "nupur_lints",
            allow(runs_callers_ruby, reason = "a prototype: Struct.new / Data.new")
        )]
        let obj = nupur::rb::call::call_method(ruby, klass, "new", &vals[..names.len().min(64)])?;
        nupur::build::push(out, obj)?;
        i = end as usize;
    }
    Ok(out.as_value())
}
