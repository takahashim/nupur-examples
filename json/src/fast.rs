//! The parse as a program: each value an `Op` for a `nupur::machine::Machine`,
//! run a buffer at a time, one protected call each. What the program cannot
//! say - a nesting deeper than its stack, a duplicate key to name - sends
//! the parse back to the start, read by the parser value by value.

use super::*;
use nupur::machine::{Machine, Op, Program, Stopped};

/// Ops gathered before a run.
const OPS: usize = 256;
/// Values that need no making gathered before a run: a document holds
/// more of them than of the values a step makes.
const VALS: usize = 512;
/// The machine's stack: BATCH-sized runs for some thirty levels.
const MSTACK: usize = 1024;
/// Hashes open at once, as the machine allows.
const OPEN_MAX: usize = 64;

/// A step's count of values or pairs: at most `BATCH`, or the machine's
/// whole stack - one past `u32` is refused by the machine, never cut.
fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Why the program stopped: read the text again the other way, or an error.
pub(super) enum Back {
    Again,
    Failed(Error),
}

impl From<Error> for Back {
    fn from(e: Error) -> Back {
        Back::Failed(e)
    }
}

/// The program being written and the machine it runs on, both the
/// caller's locals, lent: made where they live, so neither is built
/// elsewhere and copied in, and neither cleared - 14KB a document.
pub(super) struct Emit<'s, 'r, 'm> {
    #[cfg(feature = "gc_probe")]
    ruby: &'r Ruby,
    m: &'m mut Machine<'r, MSTACK>,
    ops: &'m mut Program<'s, OPS, VALS>,
    /// The machine's stack height once every op so far has run.
    height: usize,
    nopen: usize,
}

impl<'s, 'r, 'm> Emit<'s, 'r, 'm> {
    pub(super) fn new(
        _ruby: &'r Ruby,
        m: &'m mut Machine<'r, MSTACK>,
        ops: &'m mut Program<'s, OPS, VALS>,
    ) -> Emit<'s, 'r, 'm> {
        Emit {
            #[cfg(feature = "gc_probe")]
            ruby: _ruby,
            m,
            ops,
            height: 0,
            nopen: 0,
        }
    }

    #[inline(always)]
    fn op(&mut self, op: Op<'s>) -> Result<(), Back> {
        if self.ops.is_full() {
            self.run()?;
        }
        self.ops.push(op);
        Ok(())
    }

    /// A value that needs no making - a literal, a number, a key made
    /// before - pushed: kept by the program as it is, which is a store,
    /// where a step for it was written here and read back by the machine.
    #[inline(always)]
    fn value(&mut self, v: Value) -> Result<(), Back> {
        if self.height + 1 >= MSTACK {
            return Err(Back::Again);
        }
        self.height += 1;
        if !self.ops.value(v) {
            /* The program holds all the values it can: run it, and this
             * one is the next program's first. */
            self.run()?;
            self.ops.value(v);
        }
        Ok(())
    }

    /// An op that pushes one value.
    #[inline(always)]
    fn push(&mut self, op: Op<'s>) -> Result<(), Back> {
        if self.height + 1 >= MSTACK {
            return Err(Back::Again);
        }
        self.height += 1;
        self.op(op)
    }

    fn run(&mut self) -> Result<(), Back> {
        #[cfg(feature = "gc_probe")]
        crate::probe::tick(self.ruby);
        let ran = self.m.run(&*self.ops);
        self.ops.clear();
        match ran? {
            None => Ok(()),
            Some(Stopped::Duplicate { .. }) => Err(Back::Again),
        }
    }

    pub(super) fn finish(&mut self) -> Result<Value, Back> {
        self.run()?;
        Ok(self.m.pop()?)
    }
}

impl<'a, const V: usize> Parser<'a, V> {
    /// The one value the whole text holds, as a program.
    pub(super) fn fast_document(&mut self) -> Result<Value, Back> {
        let mut m = Machine::new(self.ruby);
        let mut ops = Program::new();
        let mut e = Emit::new(self.ruby, &mut m, &mut ops);
        self.skip_ws()?;
        if self.pos >= self.s.len() {
            return Err(self.error_here("unexpected end of input").into());
        }
        self.fast_value(0, &mut e)?;
        self.skip_ws()?;
        if self.pos < self.s.len() {
            return Err(self
                .error_with_rest("unexpected token at end of stream")
                .into());
        }
        e.finish()
    }

    /// A value: the common scalars here, inlined into each container's
    /// loop; a container and the rest out of line
    /// ([`fast_other`](Self::fast_other)), whose frame - the size of the
    /// general reader's - a scalar no longer pays for.
    #[inline(always)]
    fn fast_value(&mut self, depth: u64, e: &mut Emit<'a, '_, '_>) -> Result<(), Back> {
        let ruby = self.ruby;
        /* A literal is told by four of its bytes, loaded as one word: the
         * four of `null` and `true`, the four after the `f` of `false`. A
         * slice compared with a slice chosen here was a call to `memcmp`. */
        let four = |at: usize| {
            self.s
                .get(at..at + 4)
                .and_then(|b| <[u8; 4]>::try_from(b).ok())
        };
        let (len, v): (usize, Value) = match self.peek() {
            Some(b'n') if four(self.pos) == Some(*b"null") => (4, ruby.qnil()),
            Some(b't') if four(self.pos) == Some(*b"true") => (4, ruby.qtrue()),
            Some(b'f') if four(self.pos + 1) == Some(*b"alse") => (5, ruby.qfalse()),
            Some(b'-' | b'0'..=b'9') => {
                /* A plain number, read with no frame and made here - a
                 * Fixnum or a flonum is its bits; any other, and one that
                 * needs a call to make, by the general reader. */
                let (end, bits) = plain_number(self.s, self.pos);
                if end != 0 {
                    let made = if end & FLOAT != 0 {
                        nupur::build::float(ruby, f64::from_bits(bits)).map(|f| f.as_value())
                    } else {
                        nupur::build::int(ruby, bits.cast_signed()).map(|n| n.as_value())
                    };
                    if let Ok(v) = made {
                        self.pos = end & !FLOAT;
                        return e.value(v);
                    }
                }
                let v = self.number()?;
                return e.value(v);
            }
            Some(b'"') => {
                let t = self.string()?;
                if let Text::Input(a, b) = t {
                    let s: &'a [u8] = self.s;
                    let bytes = s.get(a..b).unwrap_or_default();
                    return e.push(if self.opts.freeze {
                        Op::Interned(bytes)
                    } else {
                        Op::Str(bytes)
                    });
                }
                let v = self.make_string(t)?;
                return e.value(v);
            }
            /* A container by its own reader, straight from here: through
             * the rest's ([`fast_other`](Self::fast_other)) an Array paid
             * for two frames. */
            /* An empty one, written with nothing between its brackets, is
             * made here: its reader's frame is for the loop it has none of. */
            Some(b'[') if self.s.get(self.pos + 1) == Some(&b']') => {
                self.pos += 2;
                e.push(Op::Array(0))?;
                return self.fast_finish(e);
            }
            Some(b'{') if self.s.get(self.pos + 1) == Some(&b'}') => {
                self.pos += 2;
                let unique = !self.opts.allow_duplicate_key;
                e.push(Op::Hash { pairs: 0, unique })?;
                return self.fast_finish(e);
            }
            Some(b'[') => return self.fast_array(depth + 1, e),
            Some(b'{') => return self.fast_object(depth + 1, e),
            _ => return self.fast_other(depth, e),
        };
        self.pos += len;
        e.value(v)
    }

    #[inline(never)]
    fn fast_other(&mut self, depth: u64, e: &mut Emit<'a, '_, '_>) -> Result<(), Back> {
        let v = self.value(depth)?;
        e.value(v)
    }

    #[inline(never)]
    fn fast_array(&mut self, depth: u64, e: &mut Emit<'a, '_, '_>) -> Result<(), Back> {
        self.pos += 1; // '['
        self.skip_ws()?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            e.push(Op::Array(0))?;
            return self.fast_finish(e);
        }
        self.check_depth(depth)?;
        let start = e.height;
        /* Elements gathered before they go into the Array: as many as a
         * quarter of the stack left, the rest left for what they nest. An
         * Array extended by `BATCH` elements grew, and was copied, each few
         * batches; gathered, a long one is made in a few steps. */
        let limit = ((MSTACK - start) / 4).max(BATCH);
        let mut made = false;
        loop {
            self.skip_ws()?;
            self.fast_value(depth, e)?;
            let pending = e.height - start - usize::from(made);
            if pending == limit {
                e.op(if made {
                    Op::ArrayExtend(count(limit))
                } else {
                    Op::Array(count(limit))
                })?;
                made = true;
                e.height = start + 1;
            }
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if self.opts.allow_trailing_comma {
                        self.skip_ws()?;
                        if self.peek() == Some(b']') {
                            self.pos += 1;
                            break;
                        }
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                None => return Err(self.error_here("unexpected end of input").into()),
                Some(_) => {
                    return Err(self
                        .error_with_rest("expected ',' or ']' after array value")
                        .into())
                }
            }
        }
        let rest = count(e.height - start - usize::from(made));
        if !made {
            e.op(Op::Array(rest))?;
        } else if rest > 0 {
            e.op(Op::ArrayExtend(rest))?;
        }
        e.height = start + 1;
        self.fast_finish(e)
    }

    #[inline(never)]
    fn fast_object(&mut self, depth: u64, e: &mut Emit<'a, '_, '_>) -> Result<(), Back> {
        let unique = !self.opts.allow_duplicate_key;
        self.pos += 1; // '{'
        self.skip_ws()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            e.push(Op::Hash { pairs: 0, unique })?;
            return self.fast_finish(e);
        }
        self.check_depth(depth)?;
        let start = e.height;
        /* Pairs gathered before they go into the Hash: as many as a quarter
         * of the stack left, the rest left for what they nest. Ruby rehashes
         * a Hash whole as a batch goes into one that has keys, so a large
         * Hash put in by `BATCH` pairs paid a rehash each 32. */
        let limit = ((MSTACK - start) / 4).max(BATCH);
        let mut opened = false;
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some(b'"') => {}
                None => return Err(self.error_here("unexpected end of input").into()),
                Some(_) => return Err(self.error_with_rest("expected object key, got").into()),
            }
            let t = self.string()?;
            let found = match t {
                Text::Input(a, b) => self.keys.get(self.s, a, b),
                Text::Scratch => Found::Miss(NO_SET),
            };
            /* A key seen first is made by the machine, with the rest of the
             * run, not by a protected call of its own: most of a document's
             * distinct keys are seen once. The cache marks it seen; seen
             * again, it is made here and kept. */
            match (t, found) {
                (_, Found::Key(k)) => e.value(k.value())?,
                (Text::Input(a, b), Found::Miss(i)) => {
                    self.keys.put(i, a, b, None);
                    let s: &'a [u8] = self.s;
                    let bytes = s.get(a..b).unwrap_or_default();
                    e.push(if self.opts.symbolize_names {
                        Op::Symbol(bytes)
                    } else {
                        Op::Interned(bytes)
                    })?;
                }
                _ => e.value(self.make_key_found(t, found)?.value())?,
            }
            self.skip_ws()?;
            if self.peek() != Some(b':') {
                return Err(self.error_here("expected ':' after object key").into());
            }
            self.pos += 1;
            self.skip_ws()?;
            self.fast_value(depth, e)?;
            let pending = (e.height - start - usize::from(opened)) / 2;
            if pending == limit {
                let pairs = count(limit);
                if opened {
                    e.op(Op::HashExtend { pairs, unique })?;
                } else {
                    if e.nopen == OPEN_MAX {
                        return Err(Back::Again);
                    }
                    e.nopen += 1;
                    e.op(Op::HashOpen { pairs, unique })?;
                    opened = true;
                }
                e.height = start + 1;
            }
            self.skip_ws()?;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    if self.opts.allow_trailing_comma {
                        self.skip_ws()?;
                        if self.peek() == Some(b'}') {
                            self.pos += 1;
                            break;
                        }
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                None => return Err(self.error_here("unexpected end of input").into()),
                Some(_) => {
                    return Err(self
                        .error_with_rest("expected ',' or '}' after object value")
                        .into())
                }
            }
        }
        let pairs = count((e.height - start - usize::from(opened)) / 2);
        if !opened {
            e.op(Op::Hash { pairs, unique })?;
        } else {
            if pairs > 0 {
                e.op(Op::HashExtend { pairs, unique })?;
            }
            e.op(Op::HashClose)?;
            e.nopen -= 1;
        }
        e.height = start + 1;
        self.fast_finish(e)
    }

    #[inline(always)]
    fn fast_finish(&mut self, e: &mut Emit<'a, '_, '_>) -> Result<(), Back> {
        if self.opts.freeze {
            e.op(Op::Freeze)?;
        }
        Ok(())
    }
}
