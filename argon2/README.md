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
`m_cost` is capped at 1 GiB, and the memory is reserved fallibly, so an
allocation that fails is `NoMemoryError`, not an abort. Nothing is
converted: a password or salt must be a String (any encoding, read as
bytes), a cost an Integer. A malformed or non-argon2id PHC string is
`NupurArgon2::Error`; a bug is `NupurArgon2::InternalError`, which a bare
`rescue` does not catch.

Lanes (`p_cost`) are computed in parallel, as the C reference
implementation computes them. Each call makes its own rayon pool, with one
thread per lane up to the number of CPUs, and drops it when the call
returns. Rayon's global pool is never made. That pool would live for the
whole process, and a process that forks after making it (Puma, Unicorn)
leaves the child with a pool whose threads it does not have: the next
hash in the child hangs. The specs check both: no thread outlives a call,
and a forked child hashes.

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
