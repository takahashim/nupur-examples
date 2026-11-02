# nupur-json

JSON for Ruby, written on [Nupur](https://github.com/takahashim/makiri/tree/main/ext/makiri/rust/nupur),
the Ruby binding layer under Makiri's extension. It is the second trial of
Nupur outside Makiri, after nupur-argon2. What it found missing in the layer
is listed in `gaps.md`.

The json gem (3.1.0) is the reference. The specs run every case through
both and compare the answers: the same String, or an exception of the
corresponding class. That covers random documents in every layout and
escaping mode, 20,000 random Floats, json's own output parsed back, and
objects with their own `to_json`.

```ruby
require "nupur_json"

NupurJSON.generate({ "a" => [1, 2.5, nil] })        # => "{\"a\":[1,2.5,null]}"
NupurJSON.pretty_generate({ a: 1 }, strict: true)
NupurJSON.parse('{"a":[1,2.5,null]}', symbolize_names: true)
```

## Strict and non-strict

`strict: true` writes the native kinds only and runs none of the caller's
Ruby. The default is `strict: false`, as in json. A value with no native
form is then handed to its public `to_json(state)`, or written as its
`to_s` when it has none. With the json gem loaded, every object has a
`to_json` (json's `Object#to_json`), so the result is what json writes.

The state handed on is a `JSON::State` when the json gem is loaded, and an
options Hash when it is not. Either carries the current depth, so a
`to_json` that hands the state on (`to_h.to_json(state)`) keeps the
indentation of pretty output. A key that is not a String or Symbol is read
through its `to_s`.

## What matches the json gem

- **generate:** the native kinds (nil, true, false, Integer including
  Bignum, Float, String, Array, Hash, and Symbol in strict mode). A Hash,
  Array or String is written natively only when its class is exactly the
  builtin one, as json compares `RBASIC_CLASS`. Floats are written with a
  port of json's Grisu2, so they match byte for byte. The options are
  `indent`, `space`, `space_before`, `object_nl`, `array_nl`, `max_nesting`,
  `depth`, `allow_nan`, `ascii_only`, `script_safe`, `strict` and
  `allow_duplicate_key`. String encodings are read as json reads them.
- **parse:** the grammar, numbers and Bignums, escapes and surrogate pairs,
  the nesting count, duplicate keys, interned frozen keys. The options are
  `max_nesting`, `allow_nan`, `allow_trailing_comma`, `allow_comments`,
  `allow_control_characters`, `allow_invalid_escape`,
  `allow_duplicate_key`, `symbolize_names` and `freeze`.
- The exception classes are `NupurJSON::JSONError` (a `StandardError`),
  `GeneratorError`, `ParserError` and `NestingError` (a `ParserError`).
  Classes match json's; messages are close, not identical.

## Where it departs, on purpose

- **Text that is not UTF-8 is refused by parse.** json passes such bytes
  through and returns a String that is invalid in its own encoding.
- **`max_nesting: 0` is still bounded.** json treats 0 as no limit, so a
  cycle overflows the stack. Here the native stack is checked at every
  level, and running out is a `NestingError`.
- **A String-subclass key is read as its bytes in strict mode.** json calls
  its `to_s`, but strict mode here runs no Ruby code of the caller's.
- **Options that run the caller's Ruby are refused** with an
  `ArgumentError`. For generate these are `as_json`, `sort_keys` and
  `rfc8785`. For parse they are `on_load`, `decimal_class`,
  `object_class`, `array_class` and `create_additions`. An unknown option
  is an `ArgumentError` too, as in json.
- **A Hash is walked as a copy of its pairs outside strict mode.** If a
  `to_json` adds a key to the Hash being written, json raises Ruby's "can't
  add a new key into hash during iteration". Here the pairs are copied
  first and written as they were. An Array is read by index, its length
  again at each step, as json reads it.
- **What a `to_json` answers must be UTF-8.** json appends it unchecked.
- **No conversion.** Options must be a Hash, and a `JSON::State` is not
  accepted. A layout option must be a String and a count an Integer.
  `generate(obj, io)` is not supported.

## Building

Nupur is taken by path from a Makiri checkout beside this repository.

```bash
bundle install
bundle exec rake compile
bundle exec rake spec       # against json 3.1.0
bundle exec rake symbols    # only Init_nupur_json and ruby_abi_version exported
MAKIRI_LINTS_EXTENSION=nupur_json cargo dylint --path ../makiri/ext/makiri/rust/lints/makiri_lints --no-deps
```

## Performance

Measured 2026-11-02 on an Apple M2 with Ruby 3.4.9, json 3.1.0 and Oj 3.17.7
(`bench/bench.rb`, over json's own corpora). Higher is better. NupurJSON
answers byte for byte as json does on every corpus. Oj differs from json
on canada.json (Float digits), so that row is not like for like.

| corpus | operation | json (i/s) | oj (i/s) | nupur (i/s) | nupur / json |
| --- | --- | ---: | ---: | ---: | ---: |
| activitypub | parse | 11624.2 | 9917.9 | 4739.5 | 0.41x |
| activitypub | generate | 34056.6 | 28212.5 | 4130.0 | 0.12x |
| activitypub | generate strict | 33652.5 | - | 4895.2 | 0.15x |
| activitypub | pretty | 19626.1 | - | 3956.8 | 0.2x |
| canada | parse | 290.9 | 27.4 | 84.6 | 0.29x |
| canada | generate | 170.8 | 13.9 | 133.2 | 0.78x |
| canada | generate strict | 170.7 | - | 133.6 | 0.78x |
| canada | pretty | 89.0 | - | 82.2 | 0.92x |
| citm_catalog | parse | 593.1 | 347.6 | 190.3 | 0.32x |
| citm_catalog | generate | 1649.6 | 1207.9 | 286.9 | 0.17x |
| citm_catalog | generate strict | 1640.7 | - | 428.4 | 0.26x |
| citm_catalog | pretty | 670.3 | - | 235.6 | 0.35x |
| ohai | parse | 11924.9 | 10575.3 | 5550.9 | 0.47x |
| ohai | generate | 41873.9 | 35260.1 | 6942.1 | 0.17x |
| ohai | generate strict | 41848.3 | - | 9098.2 | 0.22x |
| ohai | pretty | 23512.9 | - | 6260.3 | 0.27x |
| twitter | parse | 1188.4 | 779.9 | 362.6 | 0.31x |
| twitter | generate | 3453.1 | 2697.2 | 452.0 | 0.13x |
| twitter | generate strict | 3454.0 | - | 565.1 | 0.16x |
| twitter | pretty | 1706.6 | - | 397.3 | 0.23x |

NupurJSON is 2 to 8 times slower than json. Sampling twitter.json shows
where the time goes:

- **generate:** escaping a string byte by byte (34%; json scans with a
  table and SIMD), copying every String out and validating it as UTF-8
  again (11%; Nupur never trusts the cached coderange), and copying each
  Hash's pairs before the walk outside strict mode (14%).
- **parse:** `rb_protect` around every call that allocates (21%; each
  push, `[]=` and String is a protected call in Nupur), hashing each key
  twice for the duplicate-key check (23%), and scanning strings and
  whitespace byte by byte (18%).
