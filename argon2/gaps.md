# Gaps: what this extension needed from Nupur and did not find

Each entry is something Nupur lacks or leaves to the extension, found while
writing `src/lib.rs`. An entry is closed by a change in Nupur (a PR in the
Makiri repository), or by a decision that it is the extension's to keep.

## Open

- **No binary String builder.** `nupur::string` makes UTF-8 Strings only
  (`utf8_str`, `utf8_str_filled`, `utf8_str_from_slices`). A hash's raw
  bytes need an ASCII-8BIT String, so this extension answers a PHC string
  and has no `hash_raw`.
- **Zeroing a copied secret is the extension's.** Nupur reads a String by
  copying (`RString::append_to`), which is right for a password, but the
  copy is a plain `Vec<u8>`; the extension wraps it in `zeroize::Zeroizing`.
  Whether Nupur should offer a zeroing copy, or a `read_bytes` that hands
  the bytes to a closure and zeroes them after, is open.
- **No `read_bytes` for a String of any encoding.** `read_utf8` transcodes
  and checks UTF-8; for bytes as they are there is only the two-step
  `len()` + `append_to` over a reserved `Vec`, which every extension would
  write the same way (`copy_bytes` here).
- **No way to refuse unknown keywords.** `Kwargs::value` is a plain
  lookup, so a misspelt keyword (`mcost:`) is ignored and its default
  used. The extension walks the keyword Hash itself (`only_keywords`);
  Nupur could offer that check, as Ruby does for a method's own keywords.

- **`result_large_err` fires on every method.** `rb::Error` is 280 bytes by
  design (its message is inline), so a consumer's `cargo clippy -D warnings`
  fails until it copies Makiri's `large-error-threshold = 288` into its own
  `clippy.toml`. Nupur's README could say so, or Nupur could ship the
  setting some other way.

## Closed

- **No lints outside Makiri.** `MAKIRI_LINTS_EXTENSION=nupur_argon2 cargo
  dylint --path ../makiri/ext/makiri/rust/lints/makiri_lints --no-deps`
  runs them over this crate; their allows sit under
  `cfg_attr(dylint_lib = "makiri_lints", ...)`.
