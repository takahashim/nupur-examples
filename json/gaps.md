# Gaps: what this extension needed from Nupur

Each entry is something Nupur lacked or left to the extension, found while
writing `src/`. An entry is closed by a change in Nupur (a branch in the
Makiri repository), or by a decision that it is the extension's to keep.

## Closed

These are on Makiri's branch `nupur-json-prereqs`.

- **No exact-class check.** json writes a Hash natively only when
  `RBASIC_CLASS(obj) == rb_cHash`. Nupur now has `ReprValue::has_class` and
  the `Ruby::class_array` / `class_hash` / `class_float` / `class_integer`
  / `class_symbol` globals.
- **No Bignum to and from decimal.** Nupur now has `Integer::to_decimal`
  (over `rb_big2str`) and `build::int_from_decimal` (over `rb_str_to_inum`,
  with the digits checked first).
- **No public Symbol name.** Nupur now has `Symbol::name`.
- **No class name for a message.** `describe::ClassName` is now public.
- **No lints outside Makiri.** `NUPUR_LINTS_EXTENSION=nupur_json` runs the
  layer's lints over this crate.
- **No way to call a method of any object.** Nupur now has `rb::call`:
  `public_method` (`rb_funcallv_public`), `responds_to` (`rb_respond_to`)
  and `IdConst`, a name interned once. `runs_callers_ruby` reports each
  call site, so each one here carries an `allow` with its reason.
- **No test for a constant.** `Module::const_defined` tells whether
  `JSON::State` exists without loading anything, and `Ruby::class_object`
  is the root to ask.
- **No way to refuse an unknown keyword.** Nupur now has `Kwargs::only`;
  `load` refuses a misspelt `gvl:`.
- **A GVL-released body could not be stopped.** Nupur now has
  `gvl::without_gvl_cancellable`: a large `load` asks its `Cancel` every
  4,096 elements, and `to_json`'s writers every 65,536 entries, so a
  `Timeout` or `Thread#kill` stops them part-way.
- **`cfg_attr(dylint_lib = ...)` needs a check-cfg entry.** An extension
  that allows Nupur's lints must register `dylint_lib` in its
  `Cargo.toml`, or every allow warns. Nupur's README now says so, beside
  `large-error-threshold`.

- **One protected call per element.** Nupur now builds an Array or a
  Hash from many values in one call (`build::ary_from`, `ary_cat`,
  `hash_insert_pairs`), and makes a flonum from its bits, as it already
  made a Fixnum.
- **No cheap encoding check.** `RString::reads_as_utf8_bytes` and
  `is_binary` are now public: read from the String's flags, with no call.

## Open

- **Text held UTF-8 by an invariant, not as a `&str`.** Nupur's
  `utf8_str` takes a `&str` and marks the String valid, so Ruby never
  rescans it. This extension's text is a tape's bytes, UTF-8 by the tape's
  own invariant, so it uses `utf8_str_trusting` and Ruby scans when it
  needs to (as the json gem's strings are).

  Tried 2026-12-10, not kept: a `Utf8` proof type in the layer (made by a
  check, a `&str`, or an `unsafe` word for a slice of validated text), with
  `utf8_str_valid`, `utf8_strs_valid` and a machine `Op::Valid` marking
  each String `7BIT` or `VALID`. It worked - the strings of twitter.json
  read `ascii_only?` with the scan cost cut from 15.6% to 5.8% of
  parse-and-walk - but the `is_ascii` scan it adds at each String costs
  about 4% of twitter's parse (four alternating runs, always the same
  sign), and a parse that nothing then asks the coderange of pays it for
  nothing. Not worth it unless the parser's own string scan reports "all
  ASCII" for free (a flag ORed in `plain_end`); then a `Utf8` carrying that
  flag would be the way.

## The extension's to keep

- **A cache in front of key interning.** The parser keeps its own (256
  slots, for one parse, on the stack where the GC sees it). One in Nupur
  would have to keep Ruby values alive between calls, for a saving the
  extension already has.
- **The output is copied once more than it needs to be.** The generator
  writes into a `Vec<u8>` that is then copied into the String. Measured on
  twitter.json, the copy is 11 µs of a 591 µs `generate` (1.9%); writing
  into a growing Ruby String instead would need an `unsafe` writer over its
  buffer, not worth that.
- **Telling a Fixnum from a Bignum.** `Value::kind` answers `Fixnum` and
  `Bignum` apart, which is what the generator dispatches on; no
  `Integer::is_fixnum` is needed.
