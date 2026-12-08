# nupur-json

JSON for Ruby, written on [Nupur](https://github.com/takahashim/nupur),
the Ruby binding layer for extensions in Rust. It is the second trial of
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

## Documents (`NupurJSON.load`)

`load` parses into a tape, a flat array of entries, and returns a frozen
`NupurJSON::Document`: no Hash, Array or String is made until a part is
read. Reading a place answers a scalar as its Ruby value and a container
as a `NupurJSON::Node`, which keeps its document alive.

```ruby
doc = NupurJSON.load(src)            # a source of 64 KiB or more is parsed with the GVL released
doc["statuses"][0]["text"]           # => "..."
doc.dig("statuses", 0, "user", "id") # => 1186275104
doc["statuses"].size                 # => 100
doc["statuses"].map { |s| s["id"] }  # Enumerable over elements, or [key, value] pairs
doc["search_metadata"].to_ruby       # the Hashes and Arrays under a place
doc.to_json                          # written from the tape: the text JSON.generate(to_ruby) writes
doc["search_metadata"].raw_json      # the place's text as given, whitespace and number forms kept
```

The source is a UTF-8 or ASCII-8BIT String. Ruby's coderange is used
when Ruby has one; otherwise the extension checks the copy it keeps,
with the GVL released when the parse is, faster than Ruby's scan of
multibyte text. So a file is best read with `File.binread`: `File.read`
scans the text as it reads it. On twitter.json, `load(File.binread(f))`
takes 550 µs and `load(File.read(f))` 853 µs.

`NupurJSON::Document.new(obj)` makes a document of a Ruby value in the
one walk that writes it as `NupurJSON.generate` does. The written text
becomes the source and the tape is recorded beside it, so nothing is
parsed again, except what a caller's `to_json` answers. That text must be
one JSON value, or `GeneratorError` is raised. Every container of such a
document is canonical, so its `to_json` is a single copy. Times in µs:

| corpus | generate | generate, then load | Document.new | its to_json |
| --- | ---: | ---: | ---: | ---: |
| twitter | 621 | 1301 | 645 | 15 |
| citm_catalog | 1447 | 2118 | 1589 | 16 |
| canada | 7698 | 10746 | 8101 | 84 |

`set` and `delete` answer a new document and leave the receiver as it
was. A path is a key, an index, or an Array of them, as `dig` takes. `set`
replaces what the path reaches. It appends when the last step is a key
the object lacks, or an index equal to the array's size. A path through
nothing raises `NupurJSON::PathError`; nothing is padded or created on the
way.

```ruby
doc2 = doc.set(["statuses", 0, "text"], "edited") # the value written as generate writes it
doc3 = doc2.delete(["statuses", 1])
doc3["search_metadata"].raw_json                  # untouched: still the source's text
doc3.raw_json                                     # raises NupurJSON::JSONError: an edit changed it
```

An edit copies the tape's entries once, with the new value's spliced in,
and shares the source text with the old document. Reads cost what they
cost on a loaded document. A place no edit touched keeps its `raw_json`
and its whole-container copy in `to_json`. The containers around an
edited place lose both. On twitter.json, one `set` takes about 33 µs.
`load`, `set` and `to_json` together run 2.7 to 3.0 times faster than
json's `parse`, the same change to the Hash, and `generate`.

A document never changes after `load`, and both classes are shareable
between Ractors as made: one document is read from several Ractors at
once, with no copy. Speed, as a share of json's `JSON.parse` (higher is
faster; 2026-11-02, Apple M2, Ruby 3.4.9, json 3.1.0):

| corpus | load | load, then three digs | load, then to_ruby |
| --- | ---: | ---: | ---: |
| twitter | 2.36 | 2.35 | 0.63 |
| citm_catalog | 2.05 | 1.98 | 0.66 |
| canada | 1.83 | 1.75 | 0.74 |
| ohai | 3.53 | 2.92 | 0.56 |
| activitypub | 2.48 | 2.40 | 0.74 |
| longtext | 2.03 | 1.94 | 0.53 |

Through Ractors (`bench/ractors.rb`: 2,000 one-line documents, three
fields read from each), `load` in four Ractors is 4.9 times json's
`parse` in one; `parse` that makes every object - json's or this one's -
gets slower with more Ractors, as they contend for allocation and GC.

A document reads only what it is asked for, so it is the faster way when
a part is read; making everything (`to_ruby`) is not faster than `parse`.
`to_json` writes from the tape with no Ruby value made. `load` marks a
container whose source text is exactly what `to_json` would write: no
whitespace, no float, no escaped string, no `-0`. Such a container is
copied whole. Any other place of 8,192 entries or more is written with
the GVL released, split across up to eight threads (the tape is
immutable, so they share it). As a share of json's `generate` of the
same data:

| corpus | from the file | from minified text |
| --- | ---: | ---: |
| twitter | 1.74 | 2.18 |
| citm_catalog | 2.06 | 22.8 |
| canada | 2.71 | 2.86 |
| ohai | 1.70 | 14.8 |
| activitypub | 1.63 | 1.87 |
| longtext | 8.09 | 8.16 |

The corpus files are pretty-printed, apart from longtext's, so their
outer containers are written rather than copied. Floats keep canada's
containers from being copied either way.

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
- **A fraction under a 19-digit negative exponent is zero.** In
  `0.12e-9223372036854775807` the exponent, less the fraction's digits,
  goes past the low end of a 64-bit integer; json's wraps round to the top,
  and it answers `Infinity`.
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

Nupur is taken by path from a Nupur checkout beside this repository
(`../../nupur`, see the top-level README).

```bash
bundle install
bundle exec rake compile    # release: no overflow checks, for benchmarks
bundle exec rake spec       # against json 3.1.0, built with overflow checks on
bundle exec rake symbols    # only Init_nupur_json and ruby_abi_version exported
NUPUR_LINTS_EXTENSION=nupur_json cargo dylint --path ../../nupur/lints/nupur_lints --no-deps
```

## Performance

NupurJSON's speed as a share of json 3.1.0's (1.0 is as fast; higher is
faster), measured 2026-11-02 on an Apple M2 with Ruby 3.4.9: the median of
seven interleaved rounds, so a busy machine moves both sides alike. The
corpora are json's own, plus a synthetic document of long text values.
The answers are json's, byte for byte, on every one.

| corpus | parse | generate | pretty |
| --- | ---: | ---: | ---: |
| twitter | 0.64 | 0.55 | 0.71 |
| citm_catalog | 0.69 | 0.47 | 0.70 |
| canada | 0.71 | 0.79 | 1.04 |
| ohai | 0.68 | 0.57 | 0.73 |
| activitypub | 0.83 | 0.63 | 0.78 |
| longtext | 0.82 | 0.76 | 0.83 |

What got it here, beyond the first round (escaping in runs, batched
building, flonums):

- **Ruby's coderange is trusted** for a String's UTF-8, scanned by Ruby once
  where it is not known yet, as json does. A wrong coderange can only put
  the String's own bytes in the output, never cause a memory error.
- **Strings are read in place.** Generate escapes straight from a String's
  bytes, lent to a closure that cannot touch Ruby (Nupur's `with_bytes`);
  parse reads the source while Ruby keeps it locked (`with_locked_bytes`).
- **Parse keeps a key cache** in front of Ruby's interning, as json does,
  and gathers values on one stack for the batched builds.
- **Floats are decoded with json's own Eisel-Lemire**, ported, from a
  mantissa and exponent built during the scan: no text is made again.
- **Byte scans are SIMD** (Nupur's `bytes::find`): it pays on long strings.
- **The output buffer is kept per thread** between calls, up to 16 MiB.

What remains is mostly per-call cost json does not pay: a protected call
(`rb_protect`) around every String Ruby makes, and the layer's per-value
dispatch and Hash walk.
