//! The hash itself, behind the types that let a caller reach it only with
//! checked input. The fields here are private to this module, so outside
//! it a [`Limited`] is made only by [`Limited::check`] and a [`Password`]
//! only by [`Password::copy`] - and [`compute`] takes nothing else:
//!
//! - costs past the caps cannot be computed for, whichever method read
//!   them (the caps are what bound a call's time: once it runs it cannot
//!   be interrupted);
//! - a password is always a copy zeroed on drop;
//! - a salt is a PHC `Salt`, whose length its own constructor checks;
//! - the answer is an `Output`, whose `==` is constant-time, so a caller
//!   has no bytes to compare any other way.

use argon2::password_hash::phc::{Output, Salt};
use argon2::{Algorithm, Argon2, Block, Params, Version};
use nupur::rb::{Error, RString, Ruby};
use zeroize::Zeroizing;

use crate::{no_memory, phc_error};

/// The most memory one call may ask for, in KiB (1 GiB). Argon2's own cap
/// is `u32::MAX` KiB; this extension fails closed well before that, and
/// reserves the blocks fallibly, so a refused allocation is `NoMemoryError`
/// rather than an abort.
const MAX_M_COST: u32 = 1 << 20;
/// The most work one call may do: `m_cost * t_cost`, in KiB-passes - every
/// block of 1 GiB sixteen times, about five seconds of one core.
const MAX_WORK: u64 = 1 << 24;
/// The most lanes one call may ask for. Lanes past the CPUs share threads,
/// so this bounds no thread count; it keeps a hash string from asking for a
/// shape no one sets.
const MAX_P_COST: u32 = 64;

/// The output lengths a PHC string holds: narrower than Argon2's own 4...
pub const OUTPUT_LENS: core::ops::RangeInclusive<usize> = Output::MIN_LENGTH..=Output::MAX_LENGTH;

/// Argon2 parameters within this extension's caps.
pub struct Limited(Params);

impl Limited {
    /// `params`, or why they ask for more than this extension computes: the
    /// caller words the refusal as its own (`ArgumentError` for `hash`'s
    /// keywords, `NupurArgon2::Error` for a hash string's costs).
    pub fn check(params: Params) -> Result<Limited, &'static str> {
        if params.m_cost() > MAX_M_COST {
            return Err("m_cost is above this extension's cap of 1 GiB");
        }
        if u64::from(params.m_cost()) * u64::from(params.t_cost()) > MAX_WORK {
            return Err("m_cost * t_cost is above this extension's cap of 2**24 KiB-passes");
        }
        if params.p_cost() > MAX_P_COST {
            return Err("p_cost is above this extension's cap of 64");
        }
        /* `hash`'s output_len, or the length of a hash string's hash. */
        if !params
            .output_len()
            .is_some_and(|n| OUTPUT_LENS.contains(&n))
        {
            return Err("output_len must be 10..=64 for a PHC string");
        }
        Ok(Limited(params))
    }

    pub fn params(&self) -> &Params {
        &self.0
    }
}

/// A password: its bytes copied out of the String, zeroed when dropped.
pub struct Password(Zeroizing<Vec<u8>>);

impl Password {
    /// `s`'s bytes, whatever its encoding. The reservation is fallible
    /// (`NoMemoryError`); the copy itself cannot run short, since nothing
    /// runs between the length read and the copy.
    pub fn copy(s: RString) -> Result<Password, Error> {
        let mut v = Zeroizing::new(Vec::new());
        v.try_reserve_exact(s.len()).map_err(|_| no_memory())?;
        s.append_to(0, &mut v).map_err(|_| {
            nupur::rb::error::internal_error("nupur_argon2: a String grew under a copy")
        })?;
        Ok(Password(v))
    }
}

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

/// Argon2id of `password` and `salt` under `limited`: the blocks reserved
/// with the GVL held, then the pool made and the hash computed with it
/// released (copies and plain data only). The working copy of the hash is
/// zeroed; the answer is an `Output`.
pub fn compute(
    ruby: &Ruby,
    limited: &Limited,
    version: Version,
    password: &Password,
    salt: Salt,
) -> Result<Output, Error> {
    let params = limited.params();
    let n = params.block_count();
    let mut blocks: Zeroizing<Vec<Block>> = Zeroizing::new(Vec::new());
    blocks.try_reserve_exact(n).map_err(|_| no_memory())?;
    blocks.resize(n, Block::new());
    let mut out = Zeroizing::new([0u8; Output::MAX_LENGTH]);
    let out = out
        .get_mut(..params.output_len().unwrap_or(0))
        .ok_or_else(|| nupur::rb::error::internal_error("nupur_argon2: an unchecked output_len"))?;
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
                    .hash_password_into_with_memory(
                        &password.0,
                        salt.as_ref(),
                        &mut *out,
                        blocks.as_mut_slice(),
                    )
            }))
        },
    )?;
    match ran {
        Ok(hashed) => hashed.map_err(phc_error)?,
        Err(e) => {
            return Err(Error::new(
                nupur::rb::Builtin::ThreadError,
                format_args!("nupur_argon2: could not start the lanes' threads: {e}"),
            ))
        }
    }
    Output::new(out).map_err(phc_error)
}
