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

## Open

- **A Fixnum is told from a Bignum by `has_class`.** A Fixnum is an
  immediate, so it has no header and `has_class(class_integer())` is false
  for it. That works, but it reads as a trick: an `Integer::is_fixnum`
  would say what it means.
- **The output is copied once more than it needs to be.** The generator
  writes into a `Vec<u8>`, and `utf8_str` copies it into the String.
  `utf8_str_filled` writes in place but needs the length up front, which a
  generator does not know.
