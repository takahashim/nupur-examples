# Gaps: what this extension needed from Nupur and did not find

Each entry is something Nupur lacks or leaves to the extension, found while
writing `src/`. An entry is closed by a change in Nupur (a branch in the
Makiri repository), or by a decision that it is the extension's to keep.

## Open

None.

## The extension's to keep

- **Zeroing a copied secret.** Nupur's `string::read_bytes` reserves
  exactly, copies once, and hands over the `Vec` it copied into; the
  extension wraps it in `zeroize::Zeroizing` (`work::Password`), a move,
  so no unzeroed copy of the password is left in the extension or in
  Nupur. Only the extension knows the bytes are a secret. A zeroing read
  in Nupur would cost it a dependency (or volatile writes of its own) for
  one consumer, and would read as a promise it cannot keep: the Ruby
  String the password came from is freed by the GC unzeroed. A read that
  lends a zeroed copy to a closure fits Argon2 worse, as the password has
  to outlive the release of the GVL.

- **A hash cannot be stopped part-way.** Nupur's
  `gvl::without_gvl_cancellable` lends a body a `Cancel` to ask, but the
  argon2 crate runs its passes without a point to ask it at. The caps
  (`m_cost * t_cost`, `p_cost`) are what bound a call's time instead.

## Closed

- **No binary String builder.** Nupur has `string::binary_str` (PR #174).
  This extension still answers a PHC string only; a `hash_raw` would use it.
- **No `read_bytes` for a String of any encoding.** Nupur has
  `string::read_bytes` (PR #174).
- **`result_large_err` fires on every method.** Nupur's README says to
  copy Makiri's `large-error-threshold = 288` into a consumer's
  `clippy.toml`, as this crate does.
- **No lints outside Makiri.** `NUPUR_LINTS_EXTENSION=nupur_argon2 cargo
  dylint --path ../makiri/ext/makiri/rust/lints/nupur_lints --no-deps`
  runs them over this crate; their allows sit under
  `cfg_attr(dylint_lib = "nupur_lints", ...)`.
- **No way to refuse unknown keywords.** Nupur has `Kwargs::only`, which
  `hash` calls first.
- **No `ThreadError`.** Nupur's `Builtin` names it now, with `KeyError`,
  `IndexError` and three more; the extension no longer looks it up.
- **A String of text was not marked valid.** Nupur's `utf8_str` takes a
  `&str` and marks it, so the PHC string a hash answers is never rescanned.
