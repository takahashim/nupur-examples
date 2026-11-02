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
- **No lints outside Makiri.** `MAKIRI_LINTS_EXTENSION=nupur_json` runs the
  layer's lints over this crate.
- **No way to call a method of any object.** Nupur now has `rb::call`:
  `public_method` (`rb_funcallv_public`), `responds_to` (`rb_respond_to`)
  and `IdConst`, a name interned once. `runs_callers_ruby` reports each
  call site, so each one here carries an `allow` with its reason.
- **No test for a constant.** `Module::const_defined` tells whether
  `JSON::State` exists without loading anything, and `Ruby::class_object`
  is the root to ask.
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

- **A String's coderange cannot be set.** Every String made from checked
  UTF-8 is scanned again by Ruby when it is interned or hashed
  (`coderange_scan`). A constructor that marks the String valid, for bytes
  the caller has checked, would save that.
- **No cache in front of key interning.** json keeps one; Nupur's
  `interned_utf8` asks Ruby's fstring table each time.

- **A Fixnum is told from a Bignum by `has_class`.** A Fixnum is an
  immediate, so it has no header and `has_class(class_integer())` is false
  for it. That works, but it reads as a trick: an `Integer::is_fixnum`
  would say what it means.
- **The output is copied once more than it needs to be.** The generator
  writes into a `Vec<u8>`, and `utf8_str` copies it into the String.
  `utf8_str_filled` writes in place but needs the length up front, which a
  generator does not know.
