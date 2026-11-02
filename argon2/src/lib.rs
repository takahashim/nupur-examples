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

use argon2::password_hash::phc::{Output, ParamsString, Salt};
use argon2::{Algorithm, Argon2, Block, Params, PasswordHash, Version, ARGON2ID_IDENT};
use nupur::args::{integer_arg, scan, string_arg, Kwargs, Shape};
use nupur::rb::{
    prelude::*, Builtin, Error, ExceptionClass, RHash, RString, RbConst, Ruby, Symbol, Value,
};
use nupur::string::ReadError;
use nupur::{function, rb};
use zeroize::Zeroizing;

/// `NupurArgon2::Error`: a hash the caller gave that cannot be verified
/// (malformed, another algorithm, past this extension's limits). Never a
/// failure of the system's: those are other classes, so a `rescue` of this
/// one that answers "wrong password" cannot hide one.
static ERROR: RbConst<ExceptionClass> = RbConst::new();
/// Ruby's `ThreadError`: the lanes' threads could not be started.
static THREAD_ERROR: RbConst<ExceptionClass> = RbConst::new();

/// The most memory one call may ask for, in KiB (1 GiB). Argon2's own cap
/// is `u32::MAX` KiB; this extension fails closed well before that, and
/// reserves the blocks fallibly, so a refused allocation is `NoMemoryError`
/// rather than an abort.
const MAX_M_COST: u32 = 1 << 20;
/// The most work one call may do: `m_cost * t_cost`, in KiB-passes - every
/// block of 1 GiB sixteen times, about five seconds of one core. The work
/// cannot be stopped once it runs, so this is what bounds its time.
const MAX_WORK: u64 = 1 << 24;
/// The most lanes one call may ask for. Lanes past the CPUs share threads,
/// so this bounds no thread count; it keeps a hash string from asking for a
/// shape no one sets.
const MAX_P_COST: u32 = 64;
/// The longest PHC string `verify` reads: argon2id's, at the longest salt
/// and output, is under 200 bytes.
const MAX_PHC_LEN: usize = 512;

/// Bytes of a secret: a copy, zeroed when dropped.
type Secret = Zeroizing<Vec<u8>>;

fn no_memory() -> Error {
    Error::new(Builtin::NoMemoryError, "nupur_argon2: out of memory")
}

/* ---- reading arguments ---- */

/// `s`'s bytes, copied out of the String whatever its encoding, into memory
/// zeroed on drop. The reservation is fallible (`NoMemoryError`); the copy
/// itself cannot run short, since nothing runs between the length read and
/// the copy.
fn copy_bytes(s: RString) -> Result<Secret, Error> {
    let mut v = Vec::new();
    v.try_reserve_exact(s.len()).map_err(|_| no_memory())?;
    s.append_to(0, &mut v)
        .map_err(|_| rb::error::internal_error("nupur_argon2: a String grew under a copy"))?;
    Ok(Zeroizing::new(v))
}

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
fn phc_error(e: impl core::fmt::Display) -> Error {
    Error::new(&ERROR, format_args!("{e}"))
}

/// Why `params` ask for more than this extension does, if they do.
fn over_limits(params: &Params) -> Option<&'static str> {
    if params.m_cost() > MAX_M_COST {
        return Some("m_cost is above this extension's cap of 1 GiB");
    }
    if u64::from(params.m_cost()) * u64::from(params.t_cost()) > MAX_WORK {
        return Some("m_cost * t_cost is above this extension's cap of 2**24 KiB-passes");
    }
    if params.p_cost() > MAX_P_COST {
        return Some("p_cost is above this extension's cap of 64");
    }
    None
}

/* ---- the work ---- */

/// The CPUs, asked once: on Linux the answer reads cgroup files.
fn cpus() -> usize {
    static CPUS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CPUS.get_or_init(|| std::thread::available_parallelism().map_or(1, std::num::NonZero::get))
}

/// A rayon pool for one call's `lanes`: a thread a lane, up to the CPUs
/// there are. The argon2 crate's `parallel` runs its lanes on whatever pool
/// it is installed in, and outside one on rayon's global pool, which lives
/// for the process: a process that forks after making it (Puma, Unicorn)
/// leaves the child a pool whose threads it does not have, and the child's
/// next hash hangs. A pool made for the call is not used again once it
/// returns, so a fork at any time leaves nothing to hang on. (Its threads
/// exit soon after it is dropped, not before the call returns: rayon does
/// not wait for them.)
fn lanes_pool(lanes: u32) -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
    let threads = if lanes <= 1 {
        1
    } else {
        usize::try_from(lanes).unwrap_or(usize::MAX).min(cpus())
    };
    rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("nupur-argon2-{i}"))
        .build()
}

/// Argon2id of `password` and `salt` under `params` into `out`: the blocks
/// reserved with the GVL held, then the pool made and the hash computed
/// with it released (copies and plain data only).
fn compute(
    ruby: &Ruby,
    params: &Params,
    version: Version,
    password: &[u8],
    salt: &[u8],
    out: &mut [u8],
) -> Result<(), Error> {
    let n = params.block_count();
    let mut blocks: Zeroizing<Vec<Block>> = Zeroizing::new(Vec::new());
    blocks.try_reserve_exact(n).map_err(|_| no_memory())?;
    blocks.resize(n, Block::new());
    let lanes = params.p_cost();
    #[cfg_attr(
        dylint_lib = "makiri_lints",
        allow(
            ruby_in_gvl_released_body,
            reason = "lanes_pool builds a rayon pool and the argon2 crate hashes: std threads and arithmetic, nothing of Ruby's or Nupur's"
        )
    )]
    let ran = nupur::gvl::without_gvl(
        ruby,
        || -> Result<Result<(), argon2::Error>, rayon::ThreadPoolBuildError> {
            let pool = lanes_pool(lanes)?;
            Ok(pool.install(|| {
                Argon2::new(Algorithm::Argon2id, version, params.clone())
                    .hash_password_into_with_memory(password, salt, out, blocks.as_mut_slice())
            }))
        },
    )?;
    match ran {
        Ok(hashed) => hashed.map_err(phc_error),
        Err(e) => Err(Error::new(
            &THREAD_ERROR,
            format_args!("nupur_argon2: could not start the lanes' threads: {e}"),
        )),
    }
}

/* ---- the methods ---- */

/// `hash(password, salt: nil, m_cost:, t_cost:, p_cost:, output_len:)`.
fn hash(ruby: &Ruby, args: &[Value]) -> Result<Value, Error> {
    let a = scan(ruby, args, Shape::with_keywords(1, 0))?;
    only_keywords(a.keywords(), &HASH_KEYWORDS)?;
    let password = copy_bytes(string_arg(a.required(0))?)?;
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
    /* A PHC string's output is 10..=64 bytes, narrower than Argon2's own
     * 4.. - refused here, not after the work. */
    if !(Output::MIN_LENGTH..=Output::MAX_LENGTH).contains(&output_len) {
        return Err(rb::error::arg_error(format_args!(
            "output_len must be {}..={} for a PHC string",
            Output::MIN_LENGTH,
            Output::MAX_LENGTH
        )));
    }
    let salt: Secret = match kw.value(ruby, "salt")? {
        Some(v) => {
            let s = copy_bytes(string_arg(v)?)?;
            if !(Salt::MIN_LENGTH..=Salt::MAX_LENGTH).contains(&s.len()) {
                return Err(rb::error::arg_error(format_args!(
                    "salt must be {}..={} bytes for a PHC string",
                    Salt::MIN_LENGTH,
                    Salt::MAX_LENGTH
                )));
            }
            s
        }
        None => {
            let mut s = Zeroizing::new(vec![0u8; argon2::RECOMMENDED_SALT_LEN]);
            getrandom::fill(&mut s).map_err(|_| {
                Error::new(
                    Builtin::RuntimeError,
                    "nupur_argon2: the system's random source gave no bytes",
                )
            })?;
            s
        }
    };
    let params = Params::new(m_cost, t_cost, p_cost, Some(output_len))
        .map_err(|e| rb::error::arg_error(format_args!("{e}")))?;
    if let Some(why) = over_limits(&params) {
        return Err(rb::error::arg_error(why));
    }

    let mut out = Zeroizing::new([0u8; Output::MAX_LENGTH]);
    let out = out.get_mut(..output_len).ok_or_else(|| {
        rb::error::internal_error("nupur_argon2: output_len past its checked range")
    })?;
    compute(ruby, &params, Version::V0x13, &password, &salt, out)?;
    let phc = PasswordHash {
        algorithm: ARGON2ID_IDENT,
        version: Some(Version::V0x13.into()),
        params: ParamsString::try_from(&params).map_err(phc_error)?,
        salt: Some(Salt::new(&salt).map_err(phc_error)?),
        hash: Some(Output::new(out).map_err(phc_error)?),
    }
    .to_string();
    Ok(nupur::string::utf8_str(ruby, phc.as_bytes())?.as_value())
}

/// `verify(password, phc)`: whether `password` hashes to the PHC string.
fn verify(ruby: &Ruby, password: Value, phc: Value) -> Result<bool, Error> {
    let password = copy_bytes(string_arg(password)?)?;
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
    /* A hash string's costs are input like any other: past the limits it
     * is refused, not computed for as long as it asks. */
    if let Some(why) = over_limits(&params) {
        return Err(Error::new(&ERROR, why));
    }
    let expected = parsed
        .hash
        .ok_or_else(|| Error::new(&ERROR, "the PHC string has no hash"))?;
    let salt = parsed
        .salt
        .ok_or_else(|| Error::new(&ERROR, "the PHC string has no salt"))?;

    let mut out = Zeroizing::new([0u8; Output::MAX_LENGTH]);
    let out = out
        .get_mut(..expected.len())
        .ok_or_else(|| Error::new(&ERROR, "the PHC string's hash is too long"))?;
    compute(ruby, &params, version, &password, salt.as_ref(), out)?;
    /* `Output`'s equality is constant-time. */
    Ok(Output::new(out).map_err(phc_error)? == expected)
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
