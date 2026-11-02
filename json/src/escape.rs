//! A JSON string's body, escaped as the json gem escapes it (3.1.0,
//! `generator.c`): `"` and `\`, the C0 controls (`\b \f \n \r \t` by name,
//! the rest `\u00XX` in lower-case hex), and nothing else - not DEL, not
//! `/`. `script_safe` adds `/`, U+2028 and U+2029; `ascii_only` writes every
//! non-ASCII character as `\uXXXX`, a surrogate pair past the BMP.
//!
//! The input is UTF-8, checked by the caller (a String read by Nupur as
//! checked UTF-8), so a character's length is read from its first byte.

/// How a string is escaped.
#[derive(Clone, Copy)]
pub struct Mode {
    pub script_safe: bool,
    pub ascii_only: bool,
}

const HEX: &[u8; 16] = b"0123456789abcdef";

fn push_u(out: &mut Vec<u8>, unit: u32) {
    out.extend_from_slice(b"\\u");
    for shift in [12, 8, 4, 0] {
        out.push(HEX[usize::try_from((unit >> shift) & 0xf).unwrap_or(0)]);
    }
}

/// Bytes `s` will take escaped, at most: six for any byte (`\u00XX`), twelve
/// for a four-byte character under `ascii_only` (two `\uXXXX`) - three a
/// byte either way.
pub fn max_len(s: &[u8]) -> usize {
    s.len().saturating_mul(6)
}

/// Append `s`, escaped, to `out`, whose room the caller reserved
/// ([`max_len`]).
pub fn write(s: &[u8], mode: Mode, out: &mut Vec<u8>) {
    let mut i = 0;
    let mut run = 0; // start of the bytes not yet copied
    while i < s.len() {
        let b = s[i];
        if b < 0x80 {
            let esc: Option<&[u8]> = match b {
                b'"' => Some(b"\\\""),
                b'\\' => Some(b"\\\\"),
                b'/' if mode.script_safe => Some(b"\\/"),
                0x08 => Some(b"\\b"),
                0x0c => Some(b"\\f"),
                b'\n' => Some(b"\\n"),
                b'\r' => Some(b"\\r"),
                b'\t' => Some(b"\\t"),
                0..=0x1f => None,
                _ => {
                    i += 1;
                    continue;
                }
            };
            out.extend_from_slice(&s[run..i]);
            match esc {
                Some(e) => out.extend_from_slice(e),
                None => push_u(out, u32::from(b)),
            }
            i += 1;
            run = i;
            continue;
        }
        let len = match b {
            0xc0..=0xdf => 2,
            0xe0..=0xef => 3,
            _ => 4,
        };
        let end = (i + len).min(s.len());
        if mode.ascii_only {
            out.extend_from_slice(&s[run..i]);
            let mut cp = u32::from(b) & [0, 0, 0x1f, 0x0f, 0x07][len];
            for &c in &s[i + 1..end] {
                cp = (cp << 6) | (u32::from(c) & 0x3f);
            }
            if cp <= 0xffff {
                push_u(out, cp);
            } else {
                let v = cp - 0x10000;
                push_u(out, 0xd800 | (v >> 10));
                push_u(out, 0xdc00 | (v & 0x3ff));
            }
            i = end;
            run = i;
            continue;
        }
        if mode.script_safe && len == 3 && b == 0xe2 && s.get(i + 1) == Some(&0x80) {
            if let Some(&c) = s.get(i + 2) {
                if c == 0xa8 || c == 0xa9 {
                    out.extend_from_slice(&s[run..i]);
                    out.extend_from_slice(if c == 0xa8 { b"\\u2028" } else { b"\\u2029" });
                    i = end;
                    run = i;
                    continue;
                }
            }
        }
        i = end;
    }
    out.extend_from_slice(&s[run..]);
}

#[cfg(test)]
mod tests {
    use super::{write, Mode};

    fn esc(s: &str, script_safe: bool, ascii_only: bool) -> String {
        let mut v = Vec::new();
        write(
            s.as_bytes(),
            Mode {
                script_safe,
                ascii_only,
            },
            &mut v,
        );
        String::from_utf8(v).unwrap()
    }

    #[test]
    fn escapes_as_the_json_gem() {
        /* Each answer is what json 3.1.0 wrote, quotes left off. */
        assert_eq!(
            esc("\u{0}\u{1f}\u{7f}\u{8}\u{c}\n\r\t\"\\/", false, false),
            "\\u0000\\u001f\u{7f}\\b\\f\\n\\r\\t\\\"\\\\/"
        );
        assert_eq!(
            esc("é😀\u{2028}", false, true),
            "\\u00e9\\ud83d\\ude00\\u2028"
        );
        assert_eq!(esc("\u{2028}\u{2029}/é", true, false), "\\u2028\\u2029\\/é");
        assert_eq!(esc("\u{2028}", false, false), "\u{2028}");
        assert_eq!(esc("/", true, true), "\\/");
        assert_eq!(esc("plain", false, false), "plain");
    }
}
