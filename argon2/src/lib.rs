//! `NupurArgon2`: Argon2id for Ruby, written on Nupur and nothing of
//! Makiri's. The first trial of the layer outside the extension it was
//! written for, so the shape here is the layer's own: a method takes
//! `Value`s and checks their types (no conversion), a String is read by
//! copying, the work runs with the GVL released, and every error comes back
//! as a `Result` for the trampoline to raise.
//!
//! Two methods:
//!
//! - `NupurArgon2.hash(password, salt:, m_cost:, t_cost:, p_cost:,
//!   output_len:)` answers a PHC string (`$argon2id$v=19$m=..,t=..,p=..$
//!   <salt>$<hash>`). The salt is random (16 bytes) unless given.
//! - `NupurArgon2.verify(password, phc)` answers `true` or `false`; a PHC
//!   string that is not argon2id, is malformed, or asks for more work than
//!   this extension does, is `NupurArgon2::Error`.
//!
//! Every limit is checked before any memory is reserved or the GVL is
//! released: the work cannot be interrupted once it runs (the argon2 crate
//! offers no point to stop at), so what bounds its time is the cap on it.
//!
//! The raw-bytes output is deliberately absent: Nupur makes UTF-8 Strings
//! only, and a hash's bytes would need an ASCII-8BIT one (see `gaps.md`).

#![deny(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use argon2::password_hash::phc::{ParamsString, Salt};
use argon2::{Params, PasswordHash, Version, ARGON2ID_IDENT};
use nupur::args::{integer_arg, scan, string_arg, Kwargs, Shape};
use nupur::rb::{prelude::*, Builtin, Error, ExceptionClass, RHash, RbConst, Ruby, Symbol, Value};
use nupur::string::ReadError;
use nupur::{function, rb};

/// `NupurArgon2::Error`: a hash the caller gave that cannot be verified
/// (malformed, another algorithm, past this extension's limits). Never a
/// failure of the system's: those are other classes, so a `rescue` of this
/// one that answers "wrong password" cannot hide one.
static ERROR: RbConst<ExceptionClass> = RbConst::new();
/// Ruby's `ThreadError`: the lanes' threads could not be started.
pub(crate) static THREAD_ERROR: RbConst<ExceptionClass> = RbConst::new();

/// The longest PHC string `verify` reads: argon2id's, at the longest salt
/// and output, is under 200 bytes.
const MAX_PHC_LEN: usize = 512;

mod work;
use work::{Limited, Password};

pub(crate) fn no_memory() -> Error {
    Error::new(Builtin::NoMemoryError, "nupur_argon2: out of memory")
}

/* ---- reading arguments ---- */

/// The keywords `hash` takes. Any other is `ArgumentError`, as Ruby's own
/// keywords are: a misspelt cost must not quietly fall back to the default.
const HASH_KEYWORDS: [&str; 5] = ["salt", "m_cost", "t_cost", "p_cost", "output_len"];

fn only_keywords(h: Option<RHash>, known: &[&str]) -> Result<(), Error> {
    let Some(h) = h else { return Ok(()) };
    nupur::hash::hash_foreach(h, |k, _| {
        let name = match Symbol::from_value(k) {
            Some(sym) => nupur::string::read_bytes(sym.name()?)?,
            None => Vec::new(),
        };
        if known.iter().any(|n| n.as_bytes() == name.as_slice()) {
            return Ok(());
        }
        Err(match core::str::from_utf8(&name) {
            Ok(n) if !n.is_empty() => rb::error::arg_error(format_args!("unknown keyword: :{n}")),
            _ => rb::error::arg_error("unknown keyword"),
        })
    })
}

/// Keyword `name` as a `u32`, or `default` when absent. An Integer out of
/// range - negative, or past `u32` - is `ArgumentError`; anything but an
/// Integer is `TypeError`.
fn u32_kw(ruby: &Ruby, kw: Kwargs, name: &str, default: u32) -> Result<u32, Error> {
    match kw.value(ruby, name)? {
        None => Ok(default),
        Some(v) => {
            let out_of_range = || rb::error::arg_error(format_args!("{name} is out of range"));
            /* to_u64's RangeError (negative, past u64) becomes the same
             * ArgumentError as a value past u32. */
            let n = match integer_arg(v)?.to_u64() {
                Ok(n) => n,
                Err(e) => {
                    e.rescue(ruby, &[Builtin::RangeError])?;
                    return Err(out_of_range());
                }
            };
            u32::try_from(n).map_err(|_| out_of_range())
        }
    }
}

fn read_error<P>(e: ReadError<P>) -> Error {
    match e {
        ReadError::Refused(_) => Error::new(&ERROR, "a PHC string holds no NUL"),
        ReadError::TooLong => Error::new(
            &ERROR,
            format_args!("a PHC string is at most {MAX_PHC_LEN} bytes"),
        ),
        ReadError::NotUtf8 | ReadError::NoUtf8Form => Error::new(&ERROR, "a PHC string is ASCII"),
        ReadError::Oom => no_memory(),
        ReadError::Raised(e) => e,
    }
}

/// A refusal of the argon2 crate's, or of the PHC parser's, as
/// `NupurArgon2::Error` worded as the crate words it. (The two crates have
/// an `Error` each, hence the bound rather than a type.)
pub(crate) fn phc_error(e: impl core::fmt::Display) -> Error {
    Error::new(&ERROR, format_args!("{e}"))
}

/* ---- the methods ---- */

/// `hash(password, salt: nil, m_cost:, t_cost:, p_cost:, output_len:)`.
fn hash(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let a = scan(ruby, args, Shape::with_keywords(1, 0))?;
    only_keywords(a.keywords(), &HASH_KEYWORDS)?;
    let password = Password::copy(string_arg(a.required(0))?)?;
    let kw = Kwargs::from_scan(a.keywords());

    let m_cost = u32_kw(ruby, kw, "m_cost", Params::DEFAULT_M_COST)?;
    let t_cost = u32_kw(ruby, kw, "t_cost", Params::DEFAULT_T_COST)?;
    let p_cost = u32_kw(ruby, kw, "p_cost", Params::DEFAULT_P_COST)?;
    let output_len = match kw.value(ruby, "output_len")? {
        None => Params::DEFAULT_OUTPUT_LEN,
        /* Past usize is past the range below: the same ArgumentError. */
        Some(v) => match integer_arg(v)?.to_usize() {
            Ok(n) => n,
            Err(e) => {
                e.rescue(ruby, &[Builtin::RangeError])?;
                usize::MAX
            }
        },
    };
    /* Asked before Argon2's own check, whose words name no keyword. */
    if !work::OUTPUT_LENS.contains(&output_len) {
        return Err(rb::error::arg_error(
            "output_len must be 10..=64 for a PHC string",
        ));
    }
    /* A PHC `Salt` checks its own length (8..=48 bytes), before the work. */
    let mut drawn = [0u8; argon2::RECOMMENDED_SALT_LEN];
    let given = match kw.value(ruby, "salt")? {
        Some(v) => Some(nupur::string::read_bytes(string_arg(v)?)?),
        None => {
            getrandom::fill(&mut drawn).map_err(|_| {
                Error::new(
                    Builtin::RuntimeError,
                    "nupur_argon2: the system's random source gave no bytes",
                )
            })?;
            None
        }
    };
    let salt = Salt::new(given.as_deref().unwrap_or(&drawn)).map_err(|_| {
        rb::error::arg_error(format_args!(
            "salt must be {}..={} bytes for a PHC string",
            Salt::MIN_LENGTH,
            Salt::MAX_LENGTH
        ))
    })?;
    let params = Params::new(m_cost, t_cost, p_cost, Some(output_len))
        .map_err(|e| rb::error::arg_error(format_args!("{e}")))?;
    let limited = Limited::check(params).map_err(rb::error::arg_error)?;

    let hash = work::compute(ruby, &limited, Version::V0x13, &password, salt)?;
    let phc = PasswordHash {
        algorithm: ARGON2ID_IDENT,
        version: Some(Version::V0x13.into()),
        params: ParamsString::try_from(limited.params()).map_err(phc_error)?,
        salt: Some(salt),
        hash: Some(hash),
    }
    .to_string();
    Ok(nupur::string::utf8_str(ruby, phc.as_bytes())?.as_value())
}

/// `verify(password, phc)`: whether `password` hashes to the PHC string.
fn verify(ruby: &Ruby, password: Value, phc: Value) -> Result<bool, Error> {
    let password = Password::copy(string_arg(password)?)?;
    let phc = nupur::string::read_utf8_within(ruby, string_arg(phc)?, MAX_PHC_LEN, |b| {
        b.contains(&0).then_some(())
    })
    .map_err(read_error)?;
    let parsed = PasswordHash::new(phc.as_str()).map_err(phc_error)?;
    if parsed.algorithm != ARGON2ID_IDENT {
        return Err(Error::new(&ERROR, "not an argon2id hash"));
    }
    let version = match parsed.version {
        None => Version::V0x13,
        Some(v) => Version::try_from(v).map_err(phc_error)?,
    };
    let params = Params::try_from(&parsed).map_err(phc_error)?;
    let expected = parsed
        .hash
        .ok_or_else(|| Error::new(&ERROR, "the PHC string has no hash"))?;
    let salt = parsed
        .salt
        .ok_or_else(|| Error::new(&ERROR, "the PHC string has no salt"))?;
    /* A hash string's costs are input like any other: past the limits it
     * is refused, not computed for as long as it asks. */
    let limited = Limited::check(params).map_err(|why| Error::new(&ERROR, why))?;
    /* `Output`'s equality is constant-time. */
    Ok(work::compute(ruby, &limited, version, &password, salt)? == expected)
}

/* ---- Init ---- */

fn check(ruby: &Ruby) -> Result<(), Error> {
    nupur::abi::check_running_api("nupur_argon2", "rake compile")?;
    nupur::abi::check_raise_state(ruby)
}

fn init(ruby: &Ruby) -> Result<(), Error> {
    /* No state of this extension's is shared between Ractors: the statics
     * hold classes and the CPU count, and each call works on its own
     * copies. */
    rb::method::declare_ractor_safe(ruby);
    let m = ruby.define_module("NupurArgon2")?;
    let internal = m.define_error("InternalError", ruby.exception_exception())?;
    rb::error::INTERNAL_ERROR.set(internal)?;
    ERROR.set(m.define_error("Error", ruby.exception_standard_error())?)?;
    let thread_error = ruby.class_object().const_get(ruby, "ThreadError")?;
    THREAD_ERROR.set(
        ExceptionClass::from_value(thread_error)
            .ok_or_else(|| rb::error::internal_error("ThreadError is not an exception class"))?,
    )?;

    m.define_module_function("hash", function!(hash, -1))?;
    m.define_module_function("verify", function!(verify, 2))?;
    Ok(())
}

/* The one `unsafe` of the extension, and the one exported name: Nupur's
 * `run_init` is called from here alone, with the GVL Ruby holds for an
 * `Init_`. */
#[allow(
    unsafe_code,
    reason = "Ruby's entry point: `no_mangle` so Ruby finds it, `run_init` under the GVL Ruby holds"
)]
#[no_mangle]
#[allow(non_snake_case)]
pub extern "C" fn Init_nupur_argon2() {
    // SAFETY: Ruby calls `Init_nupur_argon2` on its thread, with the GVL held.
    unsafe { rb::method::run_init(check, init) };
}
