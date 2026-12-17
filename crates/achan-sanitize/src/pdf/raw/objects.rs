use super::{Entry, Error, Index, Input, Object, Result, Revision, decode, integer};
use lopdf::Stream;
use std::collections::BTreeSet;

// Decode and parse with the same grammar and cumulative limits as physical
// objects. Offsets are assertions about the cursor, never permission to skip.
pub(super) fn expand(
    mut stream: Stream,
    parent: &mut Input,
    remaining: usize,
    budget: &mut u64,
) -> Result<Vec<(usize, Object)>> {
    let dict = &mut stream.dict;
    let n = integer(dict, b"N")?;
    let first = integer(dict, b"First")?;
    if n == 0 || n > remaining {
        return Err(Error::Limit);
    }
    if dict.iter().any(|(k, _)| {
        !matches!(
            k.as_slice(),
            b"Type" | b"N" | b"First" | b"Length" | b"Filter" | b"DecodeParms"
        )
    }) {
        // In particular, /Extends would introduce another object namespace.
        return Err(Error::Invalid);
    }
    let bytes = decode::decode(dict, stream.content, None, budget)?;
    let mut input = Input {
        rest: &bytes,
        discarded: 0,
        tokens: parent.tokens,
    };
    let mut index = Vec::with_capacity(n);
    let mut seen = BTreeSet::new();
    for _ in 0..n {
        let id = input.number()?;
        let offset = input.number()?;
        if (index.is_empty() && offset != 0) || !(1..=100_000).contains(&id) || !seen.insert(id) {
            return Err(Error::Invalid);
        }
        index.push((id, first.checked_add(offset).ok_or(Error::Invalid)?));
    }
    if bytes.len() - input.rest.len() > first {
        return Err(Error::Invalid);
    }
    let mut members = Vec::with_capacity(n);
    for (id, at) in index {
        input.skip();
        if bytes.len() - input.rest.len() != at {
            return Err(Error::Invalid);
        }
        let value = input.value(0)?;
        if matches!(value.type_name().ok(), Some(b"ObjStm" | b"XRef")) {
            return Err(Error::Invalid);
        }
        members.push((id, value));
    }
    input.skip();
    if !input.rest.is_empty() {
        return Err(Error::Invalid);
    }
    parent.discarded += input.discarded;
    parent.tokens = input.tokens;
    Ok(members)
}

// All member slots have matched this revision's xref. Check even unreachable
// aliases, and keep the reference itself until metadata has been detached.
pub(super) fn validate_aliases(index: &mut Index, rev: &Revision, shift: usize) -> Result<()> {
    for &member in rev.members.keys() {
        let Some(Object::Reference(target)) = index.packed.get(&(member as u32, 0)) else {
            continue;
        };
        let number = target.0 as usize;
        let value = if rev.members.contains_key(&number) {
            index.packed.get(target).ok_or(Error::Invalid)?
        } else {
            let &offset = rev.definitions.get(&number).ok_or(Error::Invalid)?;
            let Some((id, Some(value))) = index.physical.get(&offset) else {
                return Err(Error::Invalid);
            };
            if id != target
                || rev.entries.get(&number) != Some(&Entry::At(offset + shift, target.1 as usize))
            {
                return Err(Error::Invalid);
            }
            // A later update must not free or replace the checked definition.
            index
                .pinned
                .entry(number)
                .or_insert((offset, "object_stream"));
            value
        };
        // A second hop includes self-references and every alias cycle.
        if matches!(value, Object::Reference(_)) {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}
