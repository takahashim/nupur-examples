//! `NupurJSON`: JSON for Ruby, written on Nupur - the second trial of the
//! layer outside Makiri. The json gem (3.1.0) is the reference: what is
//! written natively is written byte for byte as it writes it, and what is
//! parsed is parsed as it parses it, under the options of its that run none
//! of the caller's Ruby. Where it is departed from, the module that departs
//! says so (`parse.rs`, `generate.rs`); `README.md` lists every departure.
//!
//! - `NupurJSON.generate(obj, opts = nil)` and
//!   `NupurJSON.pretty_generate(obj, opts = nil)`
//! - `NupurJSON.parse(source, opts = nil)`
//!
//! Options are a Hash (keywords arrive as one), each name as the json gem
//! names it; a name it takes that this does not is an `ArgumentError`, as an
//! unknown one is.

#![deny(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod bytes;
mod doc;
mod edit;
mod eisel_lemire;
mod eisel_lemire_table;
mod errors;
mod escape;
mod fpconv;
mod generate;
mod parse;
#[cfg(feature = "gc_probe")]
mod probe;
mod tape;

use nupur::args::{scan, string_arg, Shape};
use nupur::function;
use nupur::rb::{prelude::*, Error, ExceptionClass, RHash, RbConst, Ruby, Symbol, Value};

use errors::{GENERATOR_ERROR, JSON_ERROR, NESTING_ERROR, PARSER_ERROR, PATH_ERROR};

/// `NupurJSON::InternalError`: a broken invariant; a panic reaches Ruby as
/// one. An `Exception`, so a bare `rescue` lets it through.
static INTERNAL: RbConst<ExceptionClass> = RbConst::new();

/* ---- options ---- */

/// The options Hash of a call, `nil` for none; anything else is a
/// `TypeError` - no `to_hash` is called.
fn options_hash(v: Option<Value>) -> Result<Option<RHash>, Error> {
    match v {
        None => Ok(None),
        Some(v) => RHash::from_value(v).map(Some).ok_or_else(|| {
            nupur::rb::error::type_error(format_args!(
                "wrong argument type {} (expected Hash)",
                nupur::describe::ClassName(v)
            ))
        }),
    }
}

/// Walk `h`'s options, handing each name and value to `f`. A key that is not
/// a Symbol is an unknown keyword, as Ruby words one.
fn each_option(
    h: RHash,
    mut f: impl FnMut(&[u8], Value) -> Result<(), Error>,
) -> Result<(), Error> {
    nupur::hash::hash_foreach(h, |k, v| {
        let Some(sym) = Symbol::from_value(k) else {
            return Err(nupur::rb::error::arg_error(format_args!(
                "unknown keyword: {}",
                nupur::describe::Describe(k)
            )));
        };
        let name = nupur::string::read_bytes(sym.name()?)?;
        f(&name, v)
    })
}

fn unknown(name: &[u8]) -> Error {
    nupur::rb::error::arg_error(format_args!(
        "unknown keyword: {}",
        String::from_utf8_lossy(name)
    ))
}

/// A json gem option this does not take: its work runs the caller's Ruby
/// (`as_json`, `sort_keys`, `on_load`, `decimal_class`) or is out of scope.
fn unsupported(name: &[u8]) -> Error {
    nupur::rb::error::arg_error(format_args!(
        "the json gem's {} option is not supported by NupurJSON",
        String::from_utf8_lossy(name)
    ))
}

/// A layout string option: falsy is none, anything else must be a String.
fn string_option(ruby: &Ruby, v: Value) -> Result<Vec<u8>, Error> {
    if !v.to_bool() {
        return Ok(Vec::new());
    }
    let s = string_arg(v)?;
    let text = generate::utf8_text(ruby, s)?;
    let mut out = Vec::new();
    out.try_reserve_exact(text.as_str().len())
        .map_err(|_| errors::no_memory())?;
    out.extend_from_slice(text.as_str().as_bytes());
    Ok(out)
}

/// A count option: falsy is 0, anything else must be a non-negative
/// Integer.
fn count_option(v: Value, name: &str) -> Result<u64, Error> {
    if !v.to_bool() {
        return Ok(0);
    }
    let n = nupur::args::integer_arg(v)?;
    if n.is_negative() {
        return Err(nupur::rb::error::arg_error(format_args!(
            "{name} must be >= 0"
        )));
    }
    n.to_u64()
}

fn generator_options(
    ruby: &Ruby,
    h: Option<RHash>,
    o: &mut generate::Options,
) -> Result<(), Error> {
    let Some(h) = h else { return Ok(()) };
    each_option(h, |name, v| {
        match name {
            b"indent" => o.indent = string_option(ruby, v)?,
            b"space" => o.space = string_option(ruby, v)?,
            b"space_before" => o.space_before = string_option(ruby, v)?,
            b"object_nl" => o.object_nl = string_option(ruby, v)?,
            b"array_nl" => o.array_nl = string_option(ruby, v)?,
            b"max_nesting" => o.max_nesting = count_option(v, "max_nesting")?,
            b"depth" => o.depth = count_option(v, "depth")?,
            b"allow_nan" => o.allow_nan = v.to_bool(),
            b"ascii_only" => o.ascii_only = v.to_bool(),
            b"script_safe" => o.script_safe = v.to_bool(),
            b"strict" => o.strict = v.to_bool(),
            b"allow_duplicate_key" => o.allow_duplicate_key = v.to_bool(),
            /* A buffer size hint: the output grows as it needs. */
            b"buffer_initial_length" => {}
            b"as_json" | b"sort_keys" | b"rfc8785" => return Err(unsupported(name)),
            _ => return Err(unknown(name)),
        }
        Ok(())
    })
}

fn parser_options(h: Option<RHash>, o: &mut parse::Options) -> Result<(), Error> {
    let Some(h) = h else { return Ok(()) };
    each_option(h, |name, v| {
        match name {
            b"max_nesting" => o.max_nesting = count_option(v, "max_nesting")?,
            b"allow_nan" => o.allow_nan = v.to_bool(),
            b"allow_trailing_comma" => o.allow_trailing_comma = v.to_bool(),
            b"allow_comments" => o.allow_comments = v.to_bool(),
            b"allow_control_characters" => o.allow_control_characters = v.to_bool(),
            b"allow_invalid_escape" => o.allow_invalid_escape = v.to_bool(),
            b"allow_duplicate_key" => o.allow_duplicate_key = v.to_bool(),
            b"symbolize_names" => o.symbolize_names = v.to_bool(),
            b"freeze" => o.freeze = v.to_bool(),
            b"on_load" | b"decimal_class" | b"object_class" | b"array_class"
            | b"create_additions" => return Err(unsupported(name)),
            _ => return Err(unknown(name)),
        }
        Ok(())
    })
}

/* ---- the methods ---- */

fn run_generate(ruby: &Ruby, args: &[Value], pretty: bool) -> Result<Value, Error> {
    let a = scan(ruby, args, Shape::positional(1, 1))?;
    let mut opts = generate::Options::default();
    if pretty {
        opts.indent = b"  ".to_vec();
        opts.space = b" ".to_vec();
        opts.object_nl = b"\n".to_vec();
        opts.array_nl = b"\n".to_vec();
    }
    generator_options(ruby, options_hash(a.optional(0))?, &mut opts)?;
    /* The output buffer is this thread's, kept between calls so a run of
     * documents of a size grows it once. It is taken out while in use - a
     * `to_json` that generates again takes a fresh one - and put back
     * emptied, a buffer past `KEEP` bytes dropped rather than held. */
    let out = OUT.with(|cell| cell.take());
    let mut g = generate::Generator::new(ruby, &opts, out);
    g.value(a.required(0))?;
    let mut out = g.finish();
    /* The generator writes UTF-8: its strings checked or transcoded, a
     * `to_json`'s answer checked. */
    let s = nupur::string::utf8_str_trusting(ruby, &out)?;
    if out.capacity() <= KEEP {
        out.clear();
        OUT.with(|cell| cell.set(out));
    }
    Ok(s.as_value())
}

/// The largest output buffer kept for the next call.
const KEEP: usize = 16 << 20;

thread_local! {
    static OUT: core::cell::Cell<Vec<u8>> = const { core::cell::Cell::new(Vec::new()) };
}

/// `generate(obj, opts = nil)`.
fn generate(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    run_generate(ruby, args, false)
}

/// `pretty_generate(obj, opts = nil)`: the json gem's pretty layout under
/// whatever `opts` sets.
fn pretty_generate(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    run_generate(ruby, args, true)
}

/// `parse(source, opts = nil)`.
///
/// Kept small, and with it the trampoline's frame this is inlined into: a
/// large source clears the stack below first ([`clear_stack_below`]), and
/// only then does the parse build its frames there ([`parse_source`]).
/// What this leaves is the layer's slot for the result in the trampoline's
/// frame, which keeps the last result until the next one is written over
/// it.
fn parse(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    if args
        .first()
        .and_then(|&v| nupur::rb::RString::from_value(v))
        .is_some_and(|s| s.len() >= CLEAR_FROM)
    {
        clear_stack_below();
    }
    parse_source(ruby, args)
}

#[inline(never)]
fn parse_source(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let a = scan(ruby, args, Shape::positional(1, 1))?;
    let source = string_arg(a.required(0))?;
    let mut opts = parse::Options::default();
    parser_options(options_hash(a.optional(0))?, &mut opts)?;
    /* Another encoding is transcoded to a UTF-8 copy first, as the json
     * gem transcodes it. */
    if !source.reads_as_utf8_bytes() {
        let text = nupur::string::read_utf8(ruby, source, |_| None::<()>).map_err(|e| match e {
            nupur::string::ReadError::Raised(e) => e,
            nupur::string::ReadError::Oom => errors::no_memory(),
            _ => errors::parser_error("source is not valid UTF-8"),
        })?;
        return parse::DocumentParser::new(ruby, &opts, text.as_str().as_bytes()).document();
    }
    /* Read in place, with no copy, while Ruby keeps the String from
     * changing (`with_locked_bytes`). Its UTF-8 is Ruby's answer when Ruby
     * has one (the coderange it caches, or keeps after a scan); an
     * ASCII-8BIT source, read as UTF-8 bytes as the json gem reads it, is
     * checked by std's validator. */
    let known = source.scanned_utf8()?;
    let doc = source.with_locked_bytes(|bytes| {
        if !known && core::str::from_utf8(bytes).is_err() {
            return Err(errors::parser_error("source is not valid UTF-8"));
        }
        parse::DocumentParser::new(ruby, &opts, bytes).document()
    })?;
    #[cfg(feature = "gc_probe")]
    if let Ok(v) = &doc {
        probe::record(ruby, *v)?;
    }
    doc
}

/// The source length from which a parse first clears the stack below it.
const CLEAR_FROM: usize = 16 * 1024;

/// How much: the frames a parse builds (about 45KB), with room.
const CLEAR_BYTES: usize = 64 * 1024;

/// Zero the stack below the caller, before a parse builds its frames there.
///
/// Ruby's GC scans the machine stack conservatively, every word between
/// its base and where it stands. The last parse left its result in that
/// memory - in a C function's spill as it made the last Hash, in a frame's
/// spare slot - and this parse's frames reach it without writing every
/// word: until they do, a GC marks the whole last document, as if it were
/// live. Cleared first, nothing of it is there. A small source is not
/// worth the clearing (about a microsecond); it leaves little to keep.
#[inline(never)]
fn clear_stack_below() {
    let mut a = [0u8; CLEAR_BYTES];
    core::hint::black_box(&mut a);
}

/* ---- Init ---- */

fn check(ruby: &Ruby) -> Result<(), Error> {
    nupur::abi::check_running_api("nupur_json", "rake compile")?;
    nupur::abi::check_raise_state(ruby)?;
    /* Its first class, there before `init`: a `require` an exit cut short. */
    nupur::abi::check_undefined(ruby, &["NupurJSON", "InternalError"])
}

fn init(ruby: &Ruby) -> Result<(), Error> {
    /* Nothing of this extension's is shared between Ractors but its
     * classes; each call works on its own copies. */
    nupur::rb::method::declare_ractor_safe(ruby);
    let m = ruby.define_module("NupurJSON")?;
    let internal = m.define_error("InternalError", ruby.exception_exception())?;
    INTERNAL.set(internal)?;
    nupur::rb::error::INTERNAL_ERROR.set(internal)?;

    let json_error = m.define_error("JSONError", ruby.exception_standard_error())?;
    JSON_ERROR.set(json_error)?;
    GENERATOR_ERROR.set(m.define_error("GeneratorError", json_error)?)?;
    PATH_ERROR.set(m.define_error("PathError", json_error)?)?;
    let parser_error = m.define_error("ParserError", json_error)?;
    PARSER_ERROR.set(parser_error)?;
    NESTING_ERROR.set(m.define_error("NestingError", parser_error)?)?;

    m.define_module_function("generate", function!(generate, -1))?;
    m.define_module_function("pretty_generate", function!(pretty_generate, -1))?;
    m.define_module_function("parse", function!(parse, -1))?;

    /* Documents: a parse into a tape, read where it is asked. */
    let doc_class = m.define_data_class(ruby, "Document", None)?;
    doc::DOC_CLASS.set(doc_class)?;
    let node_class = m.define_data_class(ruby, "Node", None)?;
    doc::NODE_CLASS.set(node_class)?;
    m.define_module_function("load", function!(doc::load, -1))?;
    let enumerable =
        nupur::rb::RModule::from_value(ruby.class_object().const_get(ruby, "Enumerable")?)
            .ok_or_else(|| nupur::rb::error::internal_error("Enumerable is not a module"))?;
    for class in [doc_class, node_class] {
        class.include_module(enumerable)?;
        class.define_method("[]", nupur::method!(doc::aref, 1))?;
        class.define_method("dig", nupur::method!(doc::dig, -1))?;
        class.define_method("to_ruby", nupur::method!(doc::to_ruby, 0))?;
        class.define_method("to_json", nupur::method!(doc::to_json, 0))?;
        class.define_method("raw_json", nupur::method!(doc::raw_json, 0))?;
        class.define_method("size", nupur::method!(doc::size, 0))?;
        class.define_method("keys", nupur::method!(doc::keys, 0))?;
        class.define_method("each", nupur::method!(doc::each, 0))?;
        class.define_method("array?", nupur::method!(doc::is_array, 0))?;
        class.define_method("object?", nupur::method!(doc::is_object, 0))?;
    }
    doc_class.define_method("__to_structs", nupur::method!(doc::to_structs, 2))?;
    /* `Document.new(obj)`, a method of the class alone. */
    doc_class.define_singleton_method("new", nupur::method!(doc::new, 1))?;
    doc_class.define_method("set", nupur::method!(edit::set, 2))?;
    doc_class.define_method("delete", nupur::method!(edit::delete, 1))?;
    Ok(())
}

/* The extension's one exported name, and its one `unsafe` beside `bytes`'s
 * 16-byte loads. */
#[allow(
    unsafe_code,
    reason = "Ruby's entry point: `no_mangle` so Ruby finds it, `run_init` under the GVL Ruby holds"
)]
#[no_mangle]
#[allow(non_snake_case)]
pub extern "C" fn Init_nupur_json() {
    // SAFETY: Ruby calls `Init_nupur_json` on its thread, with the GVL held.
    unsafe { nupur::rb::method::run_init(check, init) };
}
