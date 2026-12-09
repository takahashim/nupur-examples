//! A debugging jig, built only with the `gc_probe` feature: which of Ruby's
//! GC roots hold the containers of the last document `parse` returned,
//! while the next parse runs.
//!
//! A parse records its result's containers by `object_id` - an address
//! would match the next document's objects made where the last one's were
//! freed - holding no value of them, so the record keeps nothing alive. At a chosen run of the next
//! parse's machine (`NUPUR_PROBE_AT`, the 400th by default), it asks
//! `ObjectSpace.reachable_objects_from_root` (the caller requires
//! `objspace`) and prints to stderr, for each root category, how many of
//! the objects it holds directly are the last document's containers. A
//! category that holds any keeps that part of the document alive through
//! the parse's GCs. A caller that defines `NupurProbe.at_run(root_id, ids,
//! phase)` is called there instead, and at the run after (phase 1), to
//! look further: a path from a root through other objects, or what a GC
//! the parse's own allocation starts (between the two calls) keeps.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;

use nupur::rb::call::call_method;
use nupur::rb::{prelude::*, Error, RArray, RHash, RString, Ruby, Value};

thread_local! {
    /// The last result's containers, by identity, and its root's.
    static LAST: RefCell<(HashSet<u64>, u64)> = RefCell::new((HashSet::new(), 0));
    /// The machine runs of the parse under way.
    static RUNS: Cell<u32> = const { Cell::new(0) };
}

/// Record `v`'s containers as the last result's; start the run count for
/// the next parse.
pub fn record(ruby: &Ruby, v: Value) -> Result<(), Error> {
    let mut seen = HashSet::new();
    walk(ruby, v, &mut seen)?;
    let root = id_of(ruby, v)?;
    LAST.with(|l| *l.borrow_mut() = (seen, root));
    RUNS.with(|r| r.set(0));
    /* `NupurProbe.on_result(doc)`, when the caller defines one: to keep it
     * weakly and see, mid parse, whether it survives a GC. */
    if let Ok(probe) = ruby.class_object().const_get(ruby, "NupurProbe") {
        on_result(ruby, probe, v)?;
    }
    Ok(())
}

#[cfg_attr(
    dylint_lib = "nupur_lints",
    allow(runs_callers_ruby, reason = "a debugging jig, built only on request")
)]
fn on_result(ruby: &Ruby, probe: Value, v: Value) -> Result<(), Error> {
    call_method(ruby, probe, "on_result", &[v]).map(|_| ())
}

#[cfg_attr(
    dylint_lib = "nupur_lints",
    allow(runs_callers_ruby, reason = "a debugging jig, built only on request")
)]
fn id_of(ruby: &Ruby, v: Value) -> Result<u64, Error> {
    nupur::rb::Integer::from_value(call_method(ruby, v, "object_id", &[])?)
        .ok_or_else(|| nupur::rb::error::type_error("an object_id"))?
        .to_u64()
}

fn walk(ruby: &Ruby, v: Value, seen: &mut HashSet<u64>) -> Result<(), Error> {
    if let Some(a) = RArray::from_value(v) {
        if seen.insert(id_of(ruby, v)?) {
            for i in 0..a.len() {
                walk(ruby, a.entry(i), seen)?;
            }
        }
    } else if let Some(h) = RHash::from_value(v) {
        if seen.insert(id_of(ruby, v)?) {
            nupur::hash::hash_foreach(h, |_, x| walk(ruby, x, seen))?;
        }
    }
    Ok(())
}

/// Count a machine run; at the chosen one, report the roots.
pub fn tick(ruby: &Ruby) {
    let at: u32 = std::env::var("NUPUR_PROBE_AT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let n = RUNS.with(|r| {
        let n = r.get() + 1;
        r.set(n);
        n
    });
    if n == at || n == at + 1 {
        if let Err(e) = report(ruby, n - at) {
            eprintln!("gc_probe: {e:?}");
        }
    }
}

#[cfg_attr(
    dylint_lib = "nupur_lints",
    allow(runs_callers_ruby, reason = "a debugging jig, built only on request")
)]
fn report(ruby: &Ruby, phase: u32) -> Result<(), Error> {
    let (last, root) = LAST.with(|l| l.borrow().clone());
    if last.is_empty() {
        return Ok(());
    }
    /* The caller's `NupurProbe.at_run(root_id, ids)`, when it defines one,
     * is handed the last document's object_ids and does the looking. */
    if let Ok(probe) = ruby.class_object().const_get(ruby, "NupurProbe") {
        let ids = nupur::build::ary(ruby, last.len())?;
        for id in &last {
            nupur::build::push(
                ids,
                nupur::build::int(ruby, i64::try_from(*id).unwrap_or(0))?,
            )?;
        }
        let r = nupur::build::int(ruby, i64::try_from(root).unwrap_or(0))?;
        let ph = nupur::build::int(ruby, i64::from(phase))?;
        call_method(
            ruby,
            probe,
            "at_run",
            &[r.as_value(), ids.as_value(), ph.as_value()],
        )?;
        return Ok(());
    }
    if phase != 0 {
        return Ok(());
    }
    let os = ruby.class_object().const_get(ruby, "ObjectSpace")?;
    let roots = call_method(ruby, os, "reachable_objects_from_root", &[])?;
    let Some(roots) = RHash::from_value(roots) else {
        return Ok(());
    };
    let mut lines = Vec::new();
    nupur::hash::hash_foreach(roots, |cat, objs| {
        let name = match RString::from_value(cat) {
            Some(s) => String::from_utf8_lossy(&nupur::string::read_bytes(s)?).into_owned(),
            None => String::from("?"),
        };
        let (mut held, mut has_root, mut total) = (0usize, false, 0usize);
        if let Some(a) = RArray::from_value(objs) {
            total = a.len();
            for i in 0..a.len() {
                let o = a.entry(i);
                /* Only a container can be one of the last document's. */
                if RArray::from_value(o).is_none() && RHash::from_value(o).is_none() {
                    continue;
                }
                let id = id_of(ruby, o)?;
                if last.contains(&id) {
                    held += 1;
                    has_root |= id == root;
                }
            }
        }
        lines.push(format!(
            "  {name:<24} {total:>7} objects, {held:>5} of the last document's{}",
            if has_root { " (its root)" } else { "" }
        ));
        Ok(())
    })?;
    eprintln!(
        "gc_probe: at run {} of a parse, the last document ({} containers) held by:",
        RUNS.with(Cell::get),
        last.len()
    );
    for l in lines {
        eprintln!("{l}");
    }
    Ok(())
}
