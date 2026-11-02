//! Edits: `Document#set` and `#delete` answer a new document and leave the
//! receiver as it was, so a document stays immutable and shareable.
//!
//! An edit splices one tape into a copy of another: the entries before the
//! place, the new value's, the entries after it, with every container
//! around the place given its new length and end. The copy costs one pass
//! over the entries (16 bytes each), and every read stays as fast as on a
//! loaded document, with no overlay to consult. The source text is shared
//! with the old document, not copied: what was not edited keeps its spans,
//! so `raw_json` and the whole-container copy of `to_json` still apply to
//! it. The containers around the place lose them.

use nupur::rb::{Error, RArray, Ruby, Value};

use crate::doc::{self, DOC};
use crate::errors::{no_memory, parser_error, path_error};
use crate::tape::{Entry, Span, Tape};

/// What an edit does at the end of its path.
enum Change {
    /// Puts the tape `value` in place of entries `at..skip(at)`.
    Replace { at: usize },
    /// Appends `value` (after the key, for an object) to the container.
    Append { key: Option<Vec<u8>> },
    /// Removes the element, or the pair, at `at` (an object's: its value).
    Delete { at: usize },
}

/// `#set(path, value)`: a new document with `value` where `path` reaches -
/// in place of what is there, or appended to the container the path's last
/// step names when that is a missing key or an index one past the end.
pub fn set(ruby: &Ruby, this: Value, path: Value, value: Value) -> Result<Value, Error> {
    let doc = DOC.check(this)?;
    let tape = &doc.data().tape;
    let (ancestors, change) = walk(tape, path, true)?;
    let insert = value_tape(ruby, value)?;
    let spliced = match (ancestors.last(), change) {
        /* An empty path: the value is the whole document. */
        (None, _) => insert,
        (Some(&parent), change) => splice(tape, &ancestors, parent, change, Some(&insert))?,
    };
    doc::wrap_tape(ruby, spliced)
}

/// `#delete(path)`: a new document without the element or pair `path`
/// reaches.
pub fn delete(ruby: &Ruby, this: Value, path: Value) -> Result<Value, Error> {
    let doc = DOC.check(this)?;
    let tape = &doc.data().tape;
    let (ancestors, change) = walk(tape, path, false)?;
    let Some(&parent) = ancestors.last() else {
        return Err(path_error(
            "delete takes a path to a place inside the document",
        ));
    };
    let spliced = splice(tape, &ancestors, parent, change, None)?;
    doc::wrap_tape(ruby, spliced)
}

/// The containers `path` passes through (the root first, the last step's
/// container last) and what to do at its end. `path` is one key or index,
/// or an Array of them; every step but the last must reach a container,
/// and the last must reach a value - or, when `append`, name one to add.
fn walk(tape: &Tape, path: Value, append: bool) -> Result<(Vec<usize>, Change), Error> {
    let mut ancestors: Vec<usize> = Vec::new();
    let mut at = 0usize;
    let mut last: Option<Change> = None;
    let mut one = |k: Value, ancestors: &mut Vec<usize>, at: &mut usize| -> Result<(), Error> {
        if last.is_some() {
            /* The previous step reached nothing, and this one goes past it. */
            return Err(path_error(
                "the path goes through a place that is not there",
            ));
        }
        if !matches!(
            tape.entries.get(*at),
            Some(Entry::Array { .. } | Entry::Object { .. })
        ) {
            return Err(path_error(
                "the path goes through a value that is not a container",
            ));
        }
        ancestors.try_reserve(1).map_err(|_| no_memory())?;
        ancestors.push(*at);
        match doc::step(tape, *at, k)? {
            Some(i) => *at = i,
            None if append => last = Some(appended(tape, *at, k)?),
            None => return Err(path_error("the path reaches nothing to delete")),
        }
        Ok(())
    };
    match RArray::from_value(path) {
        /* Each step is read as it is taken: no Ruby value is kept off the
         * stack, and an edit of the Array mid-walk changes nothing here. */
        Some(steps) => {
            for k in steps.each() {
                one(k, &mut ancestors, &mut at)?;
            }
        }
        None => one(path, &mut ancestors, &mut at)?,
    }
    let change = match last {
        Some(c) => c,
        None if append => Change::Replace { at },
        None => Change::Delete { at },
    };
    Ok((ancestors, change))
}

/// The append a missing last step names: a key of an object, or an array's
/// own length; any other index is refused, not padded.
fn appended(tape: &Tape, container: usize, k: Value) -> Result<Change, Error> {
    match tape.entries.get(container) {
        Some(Entry::Object { .. }) => {
            let key = nupur::string::read_bytes(nupur::args::name_arg(k)?)?;
            Ok(Change::Append { key: Some(key) })
        }
        Some(Entry::Array { len, .. }) if nupur::args::index_arg(k)? == i64::from(*len) => {
            Ok(Change::Append { key: None })
        }
        _ => Err(path_error("the index is past the end of the array")),
    }
}

/// `value` as a tape of its own: written as `NupurJSON.generate` writes it,
/// then parsed.
fn value_tape(ruby: &Ruby, value: Value) -> Result<Tape, Error> {
    let opts = crate::generate::Options::default();
    let mut g = crate::generate::Generator::new(ruby, &opts, Vec::new());
    g.value(value)?;
    let text = g.finish();
    crate::tape::parse(text, nupur::stack::stack_probe(ruby)).map_err(|e| parser_error(e.0))
}

/// The tape `base` with `change` made in `parent` - the last of
/// `ancestors` - putting in `insert`'s entries (for a delete, none).
fn splice(
    base: &Tape,
    ancestors: &[usize],
    parent: usize,
    change: Change,
    insert: Option<&Tape>,
) -> Result<Tape, Error> {
    let parent_end = doc::skip(base, parent);
    let object = matches!(base.entries.get(parent), Some(Entry::Object { .. }));
    /* The entries a..b go; `key` and `insert`'s entries come in their
     * place; the parent gains or loses `grow` children. */
    let (a, b, key, grow): (usize, usize, Option<Vec<u8>>, i64) = match change {
        Change::Replace { at } => (at, doc::skip(base, at), None, 0),
        Change::Append { key } => (parent_end, parent_end, key, 1),
        Change::Delete { at } => {
            let from = if object { at - 1 } else { at };
            (from, doc::skip(base, at), None, -1)
        }
    };
    let ins = insert.map_or(&[][..], |t| t.entries.as_slice());
    let added = ins.len() + usize::from(key.is_some());
    let count = base.entries.len() - (b - a) + added;
    if u32::try_from(count).is_err() {
        return Err(parser_error(
            "an edit would make a document past 2^32 entries",
        ));
    }
    let delta = i64::try_from(added).unwrap_or(i64::MAX) - i64::try_from(b - a).unwrap_or(i64::MAX);
    let shift = |end: u32| -> u32 {
        /* Within u32: the new count is, and every end is at most it. */
        u32::try_from(i64::from(end) + delta).unwrap_or(u32::MAX)
    };

    let mut strings = Vec::new();
    strings
        .try_reserve(
            base.strings.len()
                + insert.map_or(0, |t| t.strings.len() + t.source.len())
                + key.as_ref().map_or(0, Vec::len),
        )
        .map_err(|_| no_memory())?;
    strings.extend_from_slice(&base.strings);
    let mut spans = Vec::new();
    spans
        .try_reserve(base.spans.len() + insert.map_or(0, |t| t.spans.len()))
        .map_err(|_| no_memory())?;
    spans.extend_from_slice(&base.spans);
    let mut entries = Vec::new();
    entries.try_reserve_exact(count).map_err(|_| no_memory())?;

    /* Before the place: the containers around it end later, and the
     * parent holds one more or one fewer; none of their text is theirs. */
    entries.extend_from_slice(base.entries.get(..a).unwrap_or_default());
    for &c in ancestors {
        let Some(e) = entries.get_mut(c) else {
            continue;
        };
        let span = match e {
            Entry::Array { len, end, span } | Entry::Object { len, end, span } => {
                *end = shift(*end);
                if c == parent {
                    *len = u32::try_from(i64::from(*len) + grow).unwrap_or(0);
                }
                *span
            }
            _ => continue,
        };
        if let Some(sp) = spans.get_mut(span as usize) {
            *sp = Span::EDITED;
        }
    }

    /* The new key and value, their strings moved into this tape's. */
    let text = |bytes: &[u8], strings: &mut Vec<u8>| -> (u32, u32) {
        let off = strings.len();
        strings.extend_from_slice(bytes);
        (
            u32::try_from(off).unwrap_or(u32::MAX),
            u32::try_from(bytes.len()).unwrap_or(u32::MAX),
        )
    };
    if u32::try_from(strings.capacity()).is_err() {
        return Err(parser_error(
            "an edit would make a document's strings past 4 GiB",
        ));
    }
    if let Some(k) = &key {
        let (off, len) = text(k, &mut strings);
        entries.push(Entry::Esc { off, len });
    }
    if let Some(t) = insert {
        let at = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let first_span = u32::try_from(spans.len()).unwrap_or(u32::MAX);
        spans.extend(t.spans.iter().map(|_| Span::EDITED));
        for e in &t.entries {
            entries.push(match *e {
                Entry::Str { .. } | Entry::Esc { .. } | Entry::Big { .. } => {
                    let (off, len) = text(t.text(e), &mut strings);
                    if matches!(e, Entry::Big { .. }) {
                        Entry::Big { off, len }
                    } else {
                        Entry::Esc { off, len }
                    }
                }
                Entry::Array { len, end, span } => Entry::Array {
                    len,
                    end: end + at,
                    span: span + first_span,
                },
                Entry::Object { len, end, span } => Entry::Object {
                    len,
                    end: end + at,
                    span: span + first_span,
                },
                other => other,
            });
        }
    }

    /* After the place: every container ends `delta` entries along. */
    let from = entries.len();
    entries.extend_from_slice(base.entries.get(b..).unwrap_or_default());
    if delta != 0 {
        for e in entries.get_mut(from..).unwrap_or_default() {
            if let Entry::Array { end, .. } | Entry::Object { end, .. } = e {
                *end = shift(*end);
            }
        }
    }

    Ok(Tape {
        entries,
        source: std::sync::Arc::clone(&base.source),
        strings,
        spans,
        root: None,
    })
}
