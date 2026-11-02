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
//!   string that is not argon2id, or is malformed, is `NupurArgon2::Error`.
//!
//! The raw-bytes output is deliberately absent: Nupur makes UTF-8 Strings
//! only, and a hash's bytes would need an ASCII-8BIT one (see `gaps.md`).

#![deny(unsafe_code)]
#![warn(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use argon2::password_hash::phc::{Output, ParamsString, Salt};
use argon2::{Algorithm, Argon2, Block, Params, PasswordHash, Version, ARGON2ID_IDENT};
use nupur::args::{integer_arg, scan, string_arg, Kwargs, Shape};
use nupur::rb::{prelude::*, Builtin, Error, ExceptionClass, RString, RbConst, Ruby, Value};
use nupur::string::ReadError;
use nupur::{function, rb};
use zeroize::Zeroizing;

/// `NupurArgon2::Error`: a hash the caller gave that cannot be verified
/// (malformed, another algorithm), and a parameter Argon2 refuses.
static ERROR: RbConst<ExceptionClass> = RbConst::new();
/// `NupurArgon2::InternalError`: a broken invariant of this extension or of
/// Nupur; a panic reaches Ruby as one.
static INTERNAL: RbConst<ExceptionClass> = RbConst::new();

/// The most memory one call may ask for, in KiB (1 GiB). Argon2's own cap
/// is `u32::MAX` KiB; this extension fails closed well before that, and
/// reserves the blocks fallibly, so a refused allocation is `NoMemoryError`
/// rather than an abort.
const MAX_M_COST: u32 = 1 << 20;

/// Bytes of a secret: a copy, zeroed when dropped.
type Secret = Zeroizing<Vec<u8>>;

/* ---- reading arguments ---- */

/// `s`'s bytes, copied out of the String whatever its encoding, into memory
/// zeroed on drop. The reservation is fallible (`NoMemoryError`); the copy
/// itself cannot run short, since nothing runs between the length read and
/// the copy.
fn copy_bytes(s: RString) -> Result<Secret, Error> {
    let mut v = Vec::new();
    v.try_reserve_exact(s.len())
        .map_err(|_| Error::new(Builtin::NoMemoryError, "nupur_argon2: out of memory"))?;
    s.append_to(0, &mut v)
        .map_err(|_| rb::error::internal_error("nupur_argon2: a String grew under a copy"))?;
    Ok(Zeroizing::new(v))
}

/// Keyword `name` as a `u32`, or `default` when absent. An Integer out of
/// range is `ArgumentError`; anything but an Integer is `TypeError`.
fn u32_kw(ruby: &Ruby, kw: Kwargs, name: &str, default: u32) -> Result<u32, Error> {
    match kw.value(ruby, name)? {
        None => Ok(default),
        Some(v) => u32::try_from(integer_arg(v)?.to_u64()?)
            .map_err(|_| rb::error::arg_error(format_args!("{name} is out of range"))),
    }
}

fn read_error<P>(e: ReadError<P>) -> Error {
    match e {
        ReadError::Refused(_) => Error::new(&ERROR, "a PHC string holds no NUL"),
        ReadError::TooLong => Error::new(&ERROR, "a PHC string is shorter than that"),
        ReadError::NotUtf8 | ReadError::NoUtf8Form => Error::new(&ERROR, "a PHC string is ASCII"),
        ReadError::Oom => Error::new(Builtin::NoMemoryError, "nupur_argon2: out of memory"),
        ReadError::Raised(e) => e,
    }
}

/// A refusal of the argon2 crate's, or of the PHC parser's, as
/// `NupurArgon2::Error` worded as the crate words it. (The two crates have
/// an `Error` each, hence the bound rather than a type.)
fn phc_error(e: impl core::fmt::Display) -> Error {
    Error::new(&ERROR, format_args!("{e}"))
}

/// The memory Argon2 fills, reserved fallibly and zeroed when dropped.
fn blocks_for(params: &Params) -> Result<Zeroizing<Vec<Block>>, Error> {
    if params.m_cost() > MAX_M_COST {
        return Err(rb::error::arg_error(format_args!(
            "m_cost is above this extension's cap of {MAX_M_COST} KiB"
        )));
    }
    let n = params.block_count();
    let mut v: Vec<Block> = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| Error::new(Builtin::NoMemoryError, "nupur_argon2: out of memory"))?;
    v.resize(n, Block::new());
    Ok(Zeroizing::new(v))
}

/* ---- lanes ---- */

/// A rayon pool for one call's `lanes`: a thread a lane, up to the CPUs
/// there are. Made per call and dropped after it, because the argon2
/// crate's `parallel` runs its lanes on whatever pool it is installed in,
/// and outside one on rayon's global pool - which would live for the
/// process, threads made before a `fork` (Puma, Unicorn) that the child
/// does not have. A pool of this call's own leaves nothing behind; its
/// threads cost some tens of microseconds against a hash's milliseconds.
fn lanes_pool(lanes: u32) -> Result<rayon::ThreadPool, Error> {
    let cpus = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
    let threads = usize::try_from(lanes).unwrap_or(usize::MAX).clamp(1, cpus);
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("nupur-argon2-{i}"))
        .build()
        .map_err(|e| {
            Error::new(
                &ERROR,
                format_args!("could not start the lanes' threads: {e}"),
            )
        })
}

/* ---- the methods ---- */

/// `hash(password, salt: nil, m_cost:, t_cost:, p_cost:, output_len:)`.
fn hash(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let a = scan(ruby, args, Shape::with_keywords(1, 0))?;
    let password = copy_bytes(string_arg(a.required(0))?)?;
    let kw = Kwargs::from_scan(a.keywords());

    let m_cost = u32_kw(ruby, kw, "m_cost", Params::DEFAULT_M_COST)?;
    let t_cost = u32_kw(ruby, kw, "t_cost", Params::DEFAULT_T_COST)?;
    let p_cost = u32_kw(ruby, kw, "p_cost", Params::DEFAULT_P_COST)?;
    let output_len = match kw.value(ruby, "output_len")? {
        None => Params::DEFAULT_OUTPUT_LEN,
        Some(v) => integer_arg(v)?.to_usize()?,
    };
    if !(Params::MIN_OUTPUT_LEN..=Output::MAX_LENGTH).contains(&output_len) {
        return Err(rb::error::arg_error(format_args!(
            "output_len must be {}..={} for a PHC string",
            Params::MIN_OUTPUT_LEN,
            Output::MAX_LENGTH
        )));
    }
    let salt: Secret = match kw.value(ruby, "salt")? {
        Some(v) => copy_bytes(string_arg(v)?)?,
        None => {
            let mut s = Zeroizing::new(vec![0u8; argon2::RECOMMENDED_SALT_LEN]);
            getrandom::fill(&mut s)
                .map_err(|_| Error::new(&ERROR, "the system's random source gave no bytes"))?;
            s
        }
    };
    let params = Params::new(m_cost, t_cost, p_cost, Some(output_len))
        .map_err(|e| rb::error::arg_error(format_args!("{e}")))?;
    let mut blocks = blocks_for(&params)?;
    let pool = lanes_pool(params.p_cost())?;

    /* The work, with the GVL released: copies and plain data only, on
     * this call's own pool. */
    let phc = nupur::gvl::without_gvl(ruby, move || {
        pool.install(|| -> argon2::password_hash::Result<String> {
            let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params.clone());
            let mut out = Zeroizing::new([0u8; Output::MAX_LENGTH]);
            let out = out
                .get_mut(..output_len)
                .ok_or(argon2::Error::OutputTooLong)?;
            argon.hash_password_into_with_memory(&password, &salt, out, blocks.as_mut_slice())?;
            let hash = PasswordHash {
                algorithm: ARGON2ID_IDENT,
                version: Some(Version::V0x13.into()),
                params: ParamsString::try_from(&params)?,
                salt: Some(Salt::new(&salt)?),
                hash: Some(Output::new(out)?),
            };
            Ok(hash.to_string())
        })
    })?
    .map_err(phc_error)?;

    Ok(nupur::string::utf8_str(ruby, phc.as_bytes())?.as_value())
}

/// `verify(password, phc)`: whether `password` hashes to the PHC string.
fn verify(ruby: &Ruby, password: Value, phc: Value) -> Result<bool, Error> {
    let password = copy_bytes(string_arg(password)?)?;
    let phc = nupur::string::read_utf8(ruby, string_arg(phc)?, |b| b.contains(&0).then_some(()))
        .map_err(read_error)?;
    let parsed = PasswordHash::new(phc.as_str()).map_err(phc_error)?;
    if parsed.algorithm != ARGON2ID_IDENT {
        return Err(Error::new(&ERROR, "not an argon2id hash"));
    }
    let version = match parsed.version {
        None => Version::V0x13,
        Some(v) => Version::try_from(v).map_err(|e| Error::new(&ERROR, format_args!("{e}")))?,
    };
    let params = Params::try_from(&parsed).map_err(phc_error)?;
    let expected = parsed
        .hash
        .ok_or_else(|| Error::new(&ERROR, "the PHC string has no hash"))?;
    let salt: Vec<u8> = parsed
        .salt
        .ok_or_else(|| Error::new(&ERROR, "the PHC string has no salt"))?
        .to_vec();
    let mut blocks = blocks_for(&params)?;
    let pool = lanes_pool(params.p_cost())?;

    nupur::gvl::without_gvl(ruby, move || {
        pool.install(|| -> argon2::password_hash::Result<bool> {
            let argon = Argon2::new(Algorithm::Argon2id, version, params);
            let mut out = Zeroizing::new([0u8; Output::MAX_LENGTH]);
            let out = out
                .get_mut(..expected.len())
                .ok_or(argon2::Error::OutputTooLong)?;
            argon.hash_password_into_with_memory(&password, &salt, out, blocks.as_mut_slice())?;
            /* `Output`'s equality is constant-time. */
            Ok(Output::new(out)? == expected)
        })
    })?
    .map_err(phc_error)
}

/* ---- Init ---- */

fn check(ruby: &Ruby) -> Result<(), Error> {
    nupur::abi::check_running_api("nupur_argon2", "rake compile")?;
    nupur::abi::check_raise_state(ruby)
}

fn init(ruby: &Ruby) -> Result<(), Error> {
    /* No state of this extension's is shared between Ractors: the two
     * statics hold classes, and each call works on its own copies. */
    rb::method::declare_ractor_safe(ruby);
    let m = ruby.define_module("NupurArgon2")?;
    let internal = m.define_error("InternalError", ruby.exception_exception())?;
    INTERNAL.set(internal)?;
    rb::error::INTERNAL_ERROR.set(internal)?;
    ERROR.set(m.define_error("Error", ruby.exception_standard_error())?)?;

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
