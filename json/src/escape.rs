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

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGHS: u64 = 0x8080_8080_8080_8080;

/// Whether some byte of the eight in `x` is below `n` (`n` <= 128): the
/// classic SWAR test, exact as a yes or no.
#[inline(always)]
fn has_less(x: u64, n: u8) -> bool {
    x.wrapping_sub(ONES.wrapping_mul(u64::from(n))) & !x & HIGHS != 0
}

/// Whether some byte of the eight in `x` is `b`.
#[inline(always)]
fn has_byte(x: u64, b: u8) -> bool {
    has_less(x ^ ONES.wrapping_mul(u64::from(b)), 1)
}

/// Whether one of eight bytes may need escaping under `mode`: a control,
/// `"` or `\` always; `/` and U+2028's lead byte under `script_safe`;
/// anything past ASCII under `ascii_only`. A yes is checked byte by byte.
#[inline(always)]
fn chunk_needs(x: u64, mode: Mode) -> bool {
    if has_less(x, 0x20) || has_byte(x, b'"') || has_byte(x, b'\\') {
        return true;
    }
    if mode.ascii_only && x & HIGHS != 0 {
        return true;
    }
    mode.script_safe && (has_byte(x, b'/') || has_byte(x, 0xe2))
}

/// Which bytes may need escaping, one table per mode: a control, `"` and
/// `\\` always; `/` and U+2028's lead byte (0xE2) under `script_safe`;
/// every byte past ASCII under `ascii_only`. Built at compile time, read
/// with one load a byte, as the json gem's own tables are.
const fn table(script_safe: bool, ascii_only: bool) -> [bool; 256] {
    let mut t = [false; 256];
    let mut b = 0;
    while b < 256 {
        let c = b as u8;
        t[b] = c < 0x20
            || c == b'"'
            || c == b'\\'
            || (ascii_only && c >= 0x80)
            || (script_safe && (c == b'/' || c == 0xe2));
        b += 1;
    }
    t
}

static TABLES: [[bool; 256]; 4] = [
    table(false, false),
    table(true, false),
    table(false, true),
    table(true, true),
];

#[inline(always)]
fn table_for(mode: Mode) -> &'static [bool; 256] {
    &TABLES[usize::from(mode.script_safe) | (usize::from(mode.ascii_only) << 1)]
}

/// The first index from `i` whose byte may need escaping, or `s.len()`.
#[inline]
fn skip_plain(s: &[u8], mut i: usize, mode: Mode) -> usize {
    while let Some(chunk) = s.get(i..i + 8) {
        let mut word = [0u8; 8];
        word.copy_from_slice(chunk);
        if chunk_needs(u64::from_le_bytes(word), mode) {
            break;
        }
        i += 8;
    }
    let t = table_for(mode);
    while let Some(&b) = s.get(i) {
        if t[usize::from(b)] {
            return i;
        }
        i += 1;
    }
    i
}

/// `s` as a quoted JSON string, appended to `out`: its room reserved
/// fallibly as it goes - the string's length up front, twelve more bytes
/// for each escape - so a failed allocation is `Err`, never an abort, and
/// no string reserves six times its length at once.
pub fn write_quoted(s: &[u8], mode: Mode, out: &mut Vec<u8>) -> Result<(), ()> {
    out.try_reserve(s.len().saturating_add(2)).map_err(|_| ())?;
    out.push(b'"');
    let mut run = 0;
    let mut i = 0;
    loop {
        i = skip_plain(s, i, mode);
        let Some(&b) = s.get(i) else { break };
        out.extend_from_slice(&s[run..i]);
        out.try_reserve(12).map_err(|_| ())?;
        let next = escape_one(s, i, mode, out);
        if next == i {
            /* A lead byte that is not escaped (U+2028's under script_safe,
             * when the character is another): copied with its run. */
            run = i;
            i += 1;
            continue;
        }
        i = next;
        run = i;
        let _ = b;
    }
    out.extend_from_slice(&s[run..]);
    out.try_reserve(1).map_err(|_| ())?;
    out.push(b'"');
    Ok(())
}

/// The escape of the character at `i` - a byte [`byte_needs`] flagged -
/// appended to `out` (at most twelve bytes, reserved by the caller); the
/// index past it, or `i` itself when it needs no escape after all.
#[inline]
fn escape_one(s: &[u8], i: usize, mode: Mode, out: &mut Vec<u8>) -> usize {
    let b = s[i];
    if b < 0x80 {
        let esc: Option<&[u8]> = match b {
            b'"' => Some(b"\\\""),
            b'\\' => Some(b"\\\\"),
            b'/' => Some(b"\\/"),
            0x08 => Some(b"\\b"),
            0x0c => Some(b"\\f"),
            b'\n' => Some(b"\\n"),
            b'\r' => Some(b"\\r"),
            b'\t' => Some(b"\\t"),
            _ => None,
        };
        match esc {
            Some(e) => out.extend_from_slice(e),
            None => push_u(out, u32::from(b)),
        }
        return i + 1;
    }
    let len = match b {
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    };
    let end = (i + len).min(s.len());
    if mode.ascii_only {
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
        return end;
    }
    if s.get(i + 1) == Some(&0x80) {
        if let Some(&c) = s.get(i + 2) {
            if c == 0xa8 || c == 0xa9 {
                out.extend_from_slice(if c == 0xa8 { b"\\u2028" } else { b"\\u2029" });
                return end;
            }
        }
    }
    i
}

/// Append `s`, escaped, to `out`, whose room the caller reserved
/// ([`max_len`]). Runs that need no escaping - found eight bytes at a time
/// - are copied whole.
pub fn write(s: &[u8], mode: Mode, out: &mut Vec<u8>) {
    let mut run = 0; // start of the bytes not yet copied
    let mut i = 0;
    loop {
        i = skip_plain(s, i, mode);
        let Some(&b) = s.get(i) else { break };
        if b < 0x80 {
            let esc: Option<&[u8]> = match b {
                b'"' => Some(b"\\\""),
                b'\\' => Some(b"\\\\"),
                b'/' => Some(b"\\/"),
                0x08 => Some(b"\\b"),
                0x0c => Some(b"\\f"),
                b'\n' => Some(b"\\n"),
                b'\r' => Some(b"\\r"),
                b'\t' => Some(b"\\t"),
                _ => None,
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
        /* script_safe, and a 0xE2 lead byte: U+2028 or U+2029 is escaped,
         * any other character starting with it is not. */
        if s.get(i + 1) == Some(&0x80) {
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
    use super::{write, write_quoted, Mode};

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
    fn write_quoted_matches_write_quoted_by_hand() {
        let alphabet: Vec<&str> = vec![
            "a", "Z", " ", "\"", "\\", "/", "\u{0}", "\u{1f}", "\u{7f}", "\n", "\t", "é", "日",
            "😀", "\u{2028}", "\u{2029}", "\u{2027}", "\u{e2}", "abcdefgh", "        ",
        ];
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        for _ in 0..20_000 {
            let mut s = String::new();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = (x % 24) as usize;
            for k in 0..n {
                let pick = ((x >> (k % 50)) as usize + k * 7) % alphabet.len();
                s.push_str(alphabet[pick]);
            }
            for (script_safe, ascii_only) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let mode = Mode {
                    script_safe,
                    ascii_only,
                };
                let mut want = vec![b'"'];
                write(s.as_bytes(), mode, &mut want);
                want.push(b'"');
                let mut got = Vec::new();
                write_quoted(s.as_bytes(), mode, &mut got).unwrap();
                assert_eq!(got, want, "{s:?} {script_safe} {ascii_only}");
            }
        }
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
