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

## Building

Nupur is taken by path from a Makiri checkout beside this repository
(`../makiri`). Then:

```bash
bundle install        # rake, rspec, rb_sys
bundle exec rake compile
bundle exec rake spec
bundle exec rake symbols   # only Init_nupur_argon2 and ruby_abi_version exported
```
