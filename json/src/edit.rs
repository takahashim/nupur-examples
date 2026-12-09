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
use nupur::utf8_copy::Utf8Copy;

use crate::errors::{no_memory, path_error, tape_error};
use crate::tape::{Entry, Splice, Tape};

/// What an edit does at the end of its path.
enum Change {
    /// Puts the tape `value` in place of entries `at..skip(at)`.
    Replace { at: usize },
    /// Appends `value` (after the key, for an object) to the container.
    /// The key is UTF-8 text, read as such ([`doc::key_text`]).
    Append { key: Option<Utf8Copy> },
    /// Removes the element, or the pair, at `at` (an object's: its value).
    Delete { at: usize },
}

/// `#set(path, value)`: a new document with `value` where `path` reaches -
/// in place of what is there, or appended to the container the path's last
/// step names when that is a missing key or an index one past the end.
pub fn set(ruby: &Ruby, this: Value, path: Value, value: Value) -> Result<Value, Error> {
    let doc = DOC.check(this)?;
    let tape = &doc.data().tape;
    let (ancestors, change) = walk(ruby, tape, path, true)?;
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
    let (ancestors, change) = walk(ruby, tape, path, false)?;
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
fn walk(
    ruby: &Ruby,
    tape: &Tape,
    path: Value,
    append: bool,
) -> Result<(Vec<usize>, Change), Error> {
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
            tape.entries().get(*at),
            Some(Entry::Array { .. } | Entry::Object { .. })
        ) {
            return Err(path_error(
                "the path goes through a value that is not a container",
            ));
        }
        ancestors.try_reserve(1).map_err(|_| no_memory())?;
        ancestors.push(*at);
        match doc::step(ruby, tape, *at, k)? {
            Some(i) => *at = i,
            None if append => last = Some(appended(ruby, tape, *at, k)?),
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
fn appended(ruby: &Ruby, tape: &Tape, container: usize, k: Value) -> Result<Change, Error> {
    match tape.entries().get(container) {
        Some(Entry::Object { .. }) => {
            let key = doc::key_text(ruby, k)?.ok_or_else(|| {
                nupur::rb::error::arg_error("a key to add must be text that has a UTF-8 form")
            })?;
            Ok(Change::Append { key: Some(key) })
        }
        Some(Entry::Array { len, .. }) if nupur::args::index_arg(k)? == i64::from(*len) => {
            Ok(Change::Append { key: None })
        }
        _ => Err(path_error("the index is past the end of the array")),
    }
}

/// `value` as a tape of its own: written as `NupurJSON.generate` writes it,
/// the tape recorded as it is written.
pub(crate) fn value_tape(ruby: &Ruby, value: Value) -> Result<Tape, Error> {
    let opts = crate::generate::Options::default();
    let mut keys = crate::generate::KeyCache::new(ruby);
    let mut g = crate::generate::Generator::recording(ruby, &opts, &mut keys);
    g.value(value)?;
    g.finish_tape()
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
    let object = matches!(base.entries().get(parent), Some(Entry::Object { .. }));
    let parent_end = doc::skip(base, parent);
    let (cut, key, grow) = match change {
        Change::Replace { at } => (at..doc::skip(base, at), None, 0),
        Change::Append { key } => (parent_end..parent_end, key, 1),
        /* An object's pair goes with its key, the entry before the value. */
        Change::Delete { at } => (
            (if object { at - 1 } else { at })..doc::skip(base, at),
            None,
            -1,
        ),
    };
    base.spliced(Splice {
        ancestors,
        parent,
        cut,
        grow,
        key: key.as_ref().map(Utf8Copy::as_str),
        insert,
    })
    .map_err(tape_error)
}
