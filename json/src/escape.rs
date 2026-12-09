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

/// `b` in a 32-byte buffer, when it fits: two fixed-size loads that may
/// overlap, rather than a copy of `b`'s length - which is a call to
/// `memmove`, and the keys and values of a document are mostly short.
#[inline(always)]
fn pack(b: &[u8]) -> Option<[u8; 32]> {
    let n = b.len();
    let mut buf = [0u8; 32];
    if n > 32 {
        return None;
    } else if n >= 16 {
        buf[..16].copy_from_slice(&b[..16]);
        buf[n - 16..n].copy_from_slice(&b[n - 16..]);
    } else if n >= 8 {
        buf[..8].copy_from_slice(&b[..8]);
        buf[n - 8..n].copy_from_slice(&b[n - 8..]);
    } else if n >= 4 {
        buf[..4].copy_from_slice(&b[..4]);
        buf[n - 4..n].copy_from_slice(&b[n - 4..]);
    } else if n > 0 {
        buf[0] = b[0];
        buf[n / 2] = b[n / 2];
        buf[n - 1] = b[n - 1];
    }
    Some(buf)
}

/// `b` appended to `out`, its room reserved fallibly: up to 32 bytes, with
/// that much room already, as one block ([`pack`], `bytes::put_block`) and
/// no call.
#[inline(always)]
pub fn append(out: &mut Vec<u8>, b: &[u8]) -> Result<(), ()> {
    let n = b.len();
    if n <= 32 && out.capacity() - out.len() >= 32 {
        /* From 8 bytes on, its first block and its last, which may
         * overlap, each stored straight from `b`; a shorter one is packed
         * first. */
        if let (Some(head), Some(tail)) = (b.first_chunk::<16>(), b.last_chunk::<16>()) {
            if crate::bytes::put_block(out, head, n - 16) && crate::bytes::put_block(out, tail, 16)
            {
                return Ok(());
            }
        } else if let (Some(head), Some(tail)) = (b.first_chunk::<8>(), b.last_chunk::<8>()) {
            if crate::bytes::put_block(out, head, n - 8) && crate::bytes::put_block(out, tail, 8) {
                return Ok(());
            }
        } else if let Some(buf) = pack(b) {
            if crate::bytes::put_block(out, &buf, n) {
                return Ok(());
            }
        }
    }
    out.try_reserve(b.len()).map_err(|_| ())?;
    out.extend_from_slice(b);
    Ok(())
}

/// `out[from..from + n]` appended to `out` again, as [`append`] appends:
/// `false`, nothing appended, when `out` does not hold those bytes.
#[inline(always)]
pub fn append_within(out: &mut Vec<u8>, from: usize, n: usize) -> Result<bool, ()> {
    let Some(end) = from.checked_add(n).filter(|&e| e <= out.len()) else {
        return Ok(false);
    };
    /* Straight from where the bytes are, when 32 of them are there. */
    if crate::bytes::put_again(out, from, n) {
        return Ok(true);
    }
    if out.capacity() - out.len() >= 32 {
        if let Some(buf) = out.get(from..end).and_then(pack) {
            if crate::bytes::put_block(out, &buf, n) {
                return Ok(true);
            }
        }
    }
    out.try_reserve(n).map_err(|_| ())?;
    out.extend_from_within(from..end);
    Ok(true)
}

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

/// The bytes that may need escaping, one set per mode: a control, `"` and
/// `\\` always; `/` and U+2028's lead byte (0xE2) under `script_safe`;
/// every byte past ASCII under `ascii_only`.
const SETS: [crate::bytes::ByteSet; 4] = [
    crate::bytes::ByteSet::new(0x20, b"\"\\", false),
    crate::bytes::ByteSet::new(0x20, b"\"\\/\xe2", false),
    crate::bytes::ByteSet::new(0x20, b"\"\\", true),
    crate::bytes::ByteSet::new(0x20, b"\"\\/\xe2", true),
];

/// The set of the mode with neither option, the usual one: named apart,
/// so the scan for it is compiled for its bytes - a set chosen as the scan
/// starts is tested for every way a set can be, each block.
const PLAIN: crate::bytes::ByteSet = SETS[0];

/// The first index from `i` whose byte may need escaping, or `s.len()`:
/// sixteen bytes at a time (Nupur's `bytes::find`).
#[inline]
fn skip_plain(s: &[u8], i: usize, mode: Mode) -> usize {
    if !mode.script_safe && !mode.ascii_only {
        return crate::bytes::find(s, i, &PLAIN);
    }
    let set = &SETS[usize::from(mode.script_safe) | (usize::from(mode.ascii_only) << 1)];
    crate::bytes::find(s, i, set)
}

/// `s` as a quoted JSON string, appended to `out`: its room reserved
/// fallibly as it goes - the string's length up front, twelve more bytes
/// for each escape - so a failed allocation is `Err`, never an abort, and
/// no string reserves six times its length at once.
#[inline(always)]
pub fn write_quoted(s: &[u8], mode: Mode, out: &mut Vec<u8>) -> Result<(), ()> {
    /* A string of at most 14 bytes with nothing to escape, the common key
     * and value, in the usual mode: its quotes put around it in a register,
     * and all of it stored as one block. Inlined into the caller: the rest
     * is a function of its own, whose frame a short string does not pay
     * for. */
    if s.len() <= 14 && !mode.script_safe && !mode.ascii_only && out.capacity() - out.len() >= 16 {
        if let Some(block) = crate::bytes::plain_block(s, &PLAIN) {
            let n = s.len();
            let close = u32::try_from(8 * (n + 1)).unwrap_or(0);
            let quoted =
                (u128::from_le_bytes(block) << 8) | u128::from(b'"') | (u128::from(b'"') << close);
            if crate::bytes::put_block(out, &quoted.to_le_bytes(), n + 2) {
                return Ok(());
            }
        }
    }
    write_quoted_long(s, mode, out)
}

/// [`write_quoted`], for a string longer than a block or with a byte to
/// escape.
#[inline(never)]
fn write_quoted_long(s: &[u8], mode: Mode, out: &mut Vec<u8>) -> Result<(), ()> {
    out.try_reserve(s.len().saturating_add(2)).map_err(|_| ())?;
    out.push(b'"');
    let mut run = 0;
    let mut i = 0;
    loop {
        i = skip_plain(s, i, mode);
        let Some(&b) = s.get(i) else { break };
        append(out, &s[run..i])?;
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
    append(out, &s[run..])?;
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
