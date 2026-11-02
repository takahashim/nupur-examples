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
| activitypub | parse | 11212.4 | 9595.6 | 5619.9 | 0.5x |
| activitypub | generate | 32591.9 | 26451.7 | 15271.3 | 0.47x |
| activitypub | generate strict | 33134.7 | - | 15055.8 | 0.45x |
| activitypub | pretty | 17646.0 | - | 11635.4 | 0.66x |
| canada | parse | 287.7 | 22.4 | 95.0 | 0.33x |
| canada | generate | 164.2 | 13.9 | 126.0 | 0.77x |
| canada | generate strict | 170.9 | - | 128.6 | 0.75x |
| canada | pretty | 91.4 | - | 81.4 | 0.89x |
| citm_catalog | parse | 553.7 | 326.0 | 234.8 | 0.42x |
| citm_catalog | generate | 1605.0 | 1098.6 | 578.2 | 0.36x |
| citm_catalog | generate strict | 1622.1 | - | 578.9 | 0.36x |
| citm_catalog | pretty | 640.7 | - | 395.9 | 0.62x |
| ohai | parse | 11895.9 | 10277.8 | 5955.1 | 0.5x |
| ohai | generate | 40998.7 | 33606.3 | 18155.3 | 0.44x |
| ohai | generate strict | 39417.1 | - | 18031.8 | 0.46x |
| ohai | pretty | 22638.2 | - | 13447.5 | 0.59x |
| twitter | parse | 1155.6 | 758.6 | 459.4 | 0.4x |
| twitter | generate | 3382.8 | 2594.5 | 1318.5 | 0.39x |
| twitter | generate strict | 3395.9 | - | 1330.3 | 0.39x |
| twitter | pretty | 1697.2 | - | 958.3 | 0.56x |

NupurJSON is about 2 to 3 times slower than json (0.33x to 0.89x). The
first version was 0.12x to 0.47x. The changes that closed most of the gap:

- **Escaping skips plain runs eight bytes at a time**, and a String is
  copied straight into the output, moved aside only when it needs escaping.
- **UTF-8 is checked only where a String is not all ASCII.** It is still
  checked there: Nupur never trusts a String's cached coderange.
- **A Hash is walked in place**, as json walks it, outside strict mode too.
- **Parse builds Arrays and Hashes sixteen at a time** (Nupur's
  `build::ary_from`, `ary_cat`, `hash_insert_pairs`): one protected call per
  batch instead of one per element. A duplicate key is told by the Hash not
  growing, so each key is hashed once.
- **A flonum is made from its bits** (Nupur's `build::float`), with no call.

What remains, by sampling: in parse, a protected call for every String and
key, the copy and UTF-8 check of the source, and Ruby's interning of each
key (json keeps a cache of its own in front of that). In generate on
canada.json, the ported Grisu2 itself.
