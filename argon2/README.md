# nupur-argon2

Argon2id for Ruby, written on [Nupur](https://github.com/takahashim/makiri/tree/main/ext/makiri/rust/nupur),
the Ruby binding layer under Makiri's extension. This is a trial of Nupur
outside Makiri, not a password-hashing gem to depend on: what it finds
missing in the layer is listed in `gaps.md`.

```ruby
require "nupur_argon2"

phc = NupurArgon2.hash("hunter2")
# => "$argon2id$v=19$m=19456,t=2,p=1$<salt>$<hash>"
NupurArgon2.verify("hunter2", phc)   # => true
NupurArgon2.verify("hunter3", phc)   # => false

NupurArgon2.hash("hunter2", salt: salt_bytes, m_cost: 65_536, t_cost: 3, p_cost: 4, output_len: 32)
```

Costs default to the argon2 crate's (19 MiB, 2 passes, 1 lane, 32 bytes).
Once a hash runs it cannot be interrupted: the argon2 crate has no point
to stop at, and `Timeout` or `Thread#kill` take effect only when it
returns. What bounds a call is its caps, checked before any memory is
reserved, for `hash`'s keywords and for the costs a PHC string given to
`verify` asks for alike:

- `m_cost` at most 1 GiB;
- `m_cost * t_cost` at most 2^24 KiB-passes (1 GiB sixteen times, about
  five seconds of one core);
- `p_cost` at most 64.

The memory is reserved fallibly, so an allocation that fails is
`NoMemoryError`, not an abort. A salt must be 8 to 48 bytes and
`output_len` 10 to 64, the lengths a PHC string holds. Both are checked
before the work, as is a PHC string's own length (at most 512 bytes).

Nothing is converted: a password or salt must be a String (any encoding,
read as bytes), a cost an Integer. An unknown keyword, a cost out of
range, or one past a cap is `ArgumentError`. A malformed or
non-argon2id PHC string, or one past the caps, is `NupurArgon2::Error`.
A failure of the system's is another class, so that
`rescue NupurArgon2::Error` around `verify` cannot read it as a wrong
password: `ThreadError` when the lanes' threads cannot start, and
`RuntimeError` when the random source gives no salt. A bug is
`NupurArgon2::InternalError`, which a bare `rescue` does not catch.

Lanes (`p_cost`) are computed in parallel, as the C reference
implementation computes them. Each call makes its own rayon pool, with one
thread per lane up to the number of CPUs, with the GVL released, and drops
it when the call returns. Rayon's global pool is never made. That pool
would live for the whole process, and a process that forks after making it
(Puma, Unicorn) leaves the child with a pool whose threads it does not
have: the next hash in the child hangs. A call's own pool is never used
again, so a fork at any moment leaves nothing to hang on. Its threads exit
shortly after the call returns, not before: rayon does not wait for them.
The specs check that a forked child hashes, and that the threads are gone
soon after.

Against the C reference implementation (the argon2id gem 0.10.0; Apple M2,
Ruby 3.4.9, median of five; the machine was under load, so read these as
rough):

| m_cost, t_cost, p_cost | nupur-argon2 | argon2id gem |
| --- | ---: | ---: |
| 19 MiB, 2, 1 (default) | 15.4 ms | 16.3 ms |
| 64 MiB, 3, 1 | 84.3 ms | 89.4 ms |
| 64 MiB, 3, 4 | 29.4 ms | 34.6 ms |
| 256 MiB, 3, 4 | 133.4 ms | 142.4 ms |

## Building

Nupur is taken by path from a Makiri checkout beside this repository
(`../makiri`). Then:

```bash
bundle install        # rake, rspec, rb_sys
bundle exec rake compile
bundle exec rake spec
bundle exec rake symbols   # only Init_nupur_argon2 and ruby_abi_version exported
```
