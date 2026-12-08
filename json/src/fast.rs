//! The parse as a program: each value an `Op` for a `nupur::build::Machine`,
//! run a buffer at a time, one protected call each. What the program cannot
//! say - a nesting deeper than its stack, a duplicate key to name - sends
//! the parse back to the start, read by the parser value by value.

use super::*;
use nupur::build::{Machine, Op, Stopped};

/// Ops gathered before a run.
const OPS: usize = 256;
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
#[allow(
    clippy::large_enum_variant,
    reason = "Nupur's Error holds its message inline, so it is never boxed"
)]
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
/// elsewhere and copied in - 14KB a document.
pub(super) struct Emit<'s, 'r, 'm> {
    #[cfg(feature = "gc_probe")]
    ruby: &'r Ruby,
    m: &'m mut Machine<'r, MSTACK>,
    ops: &'m mut [Op<'s>; OPS],
    n: usize,
    /// The machine's stack height once every op so far has run.
    height: usize,
    nopen: usize,
}

impl<'s, 'r, 'm> Emit<'s, 'r, 'm> {
    pub(super) fn new(
        _ruby: &'r Ruby,
        m: &'m mut Machine<'r, MSTACK>,
        ops: &'m mut [Op<'s>; OPS],
    ) -> Emit<'s, 'r, 'm> {
        Emit {
            #[cfg(feature = "gc_probe")]
            ruby: _ruby,
            m,
            ops,
            n: 0,
            height: 0,
            nopen: 0,
        }
    }

    #[inline]
    fn op(&mut self, op: Op<'s>) -> Result<(), Back> {
        if self.n == OPS {
            self.run()?;
        }
        if let Some(slot) = self.ops.get_mut(self.n) {
            *slot = op;
            self.n += 1;
        }
        Ok(())
    }

    /// An op that pushes one value.
    #[inline]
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
        let n = core::mem::replace(&mut self.n, 0);
        match self.m.run(self.ops.get(..n).unwrap_or_default())? {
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
        /* A push of `false`, all of whose bytes are zero: cleared in place. */
        let mut ops = [Op::Value(self.ruby.qfalse()); OPS];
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

    fn fast_value(&mut self, depth: u64, e: &mut Emit<'a, '_, '_>) -> Result<(), Back> {
        match self.peek() {
            Some(b'{') => self.fast_object(depth + 1, e),
            Some(b'[') => self.fast_array(depth + 1, e),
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
                e.push(Op::Value(v))
            }
            _ => {
                let v = self.value(depth)?;
                e.push(Op::Value(v))
            }
        }
    }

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
        let mut made = false;
        loop {
            self.skip_ws()?;
            self.fast_value(depth, e)?;
            let pending = e.height - start - usize::from(made);
            if pending == BATCH {
                e.op(if made {
                    Op::ArrayExtend(count(BATCH))
                } else {
                    Op::Array(count(BATCH))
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
        let mut opened = false;
        loop {
            self.skip_ws()?;
            match self.peek() {
                Some(b'"') => {}
                None => return Err(self.error_here("unexpected end of input").into()),
                Some(_) => return Err(self.error_with_rest("expected object key, got").into()),
            }
            let t = self.string()?;
            let key = self.make_key(t)?;
            e.push(Op::Value(key.value()))?;
            self.skip_ws()?;
            if self.peek() != Some(b':') {
                return Err(self.error_here("expected ':' after object key").into());
            }
            self.pos += 1;
            self.skip_ws()?;
            self.fast_value(depth, e)?;
            let pending = (e.height - start - usize::from(opened)) / 2;
            if pending == BATCH {
                let pairs = count(BATCH);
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

    #[inline]
    fn fast_finish(&mut self, e: &mut Emit<'a, '_, '_>) -> Result<(), Back> {
        if self.opts.freeze {
            e.op(Op::Freeze)?;
        }
        Ok(())
    }
}
