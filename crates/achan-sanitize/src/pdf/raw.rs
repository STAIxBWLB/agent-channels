// Inspect physical records before selecting the active objects. In particular,
// neither "endobj" in a stream nor a percent sign in a string is a boundary.
mod decode;
mod objects;
mod syntax;
use super::{Dictionary, Document, Error, Object, ObjectId, Report, Result};
use std::collections::{BTreeMap, BTreeSet};
use syntax::{Input, Lengths};

const MAX_OBJECTS: usize = 16_384;
#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Free,
    At(usize, usize),
    Member(usize, usize),
}
type Entries = BTreeMap<usize, Entry>;

fn integer(dict: &Dictionary, key: &[u8]) -> Result<usize> {
    dict.get(key)
        .and_then(Object::as_i64)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or(Error::Invalid)
}

fn entry(
    entries: &mut Entries,
    id: usize,
    offset: usize,
    generation: usize,
    kind: usize,
) -> Result<()> {
    let value = match kind {
        0 => Entry::Free,
        1 if id != 0 => Entry::At(offset, generation),
        2 if id != 0 && (1..=100_000).contains(&offset) && generation < MAX_OBJECTS => {
            Entry::Member(offset, generation)
        }
        _ => return Err(Error::Invalid),
    };
    if id > 100_000 || generation > u16::MAX as usize || entries.insert(id, value).is_some() {
        return Err(Error::Invalid);
    }
    Ok(())
}

fn table(input: &mut Input, entries: &mut Entries) -> Result<Dictionary> {
    loop {
        input.skip();
        if input.eat(b"trailer") {
            break;
        }
        let first = input.number()?;
        let count = input.number()?;
        if first > 100_000 || count > MAX_OBJECTS - entries.len() {
            return Err(Error::Limit);
        }
        for id in first..first + count {
            let offset = input.number()?;
            let generation = input.number()?;
            let used = match input.token()? {
                b"n" => true,
                b"f" => false,
                _ => return Err(Error::Invalid),
            };
            entry(entries, id, offset, generation, usize::from(used))?;
        }
    }
    match input.value(0)? {
        Object::Dictionary(dict) => Ok(dict),
        _ => Err(Error::Invalid),
    }
}

fn integers(value: Object) -> Result<Vec<usize>> {
    let Object::Array(items) = value else {
        return Err(Error::Invalid);
    };
    items
        .iter()
        .map(|v| {
            v.as_i64()
                .ok()
                .and_then(|v| v.try_into().ok())
                .ok_or(Error::Invalid)
        })
        .collect()
}

fn stream(stream: lopdf::Stream, entries: &mut Entries, budget: &mut u64) -> Result<Dictionary> {
    let mut dict = stream.dict;
    let size = integer(&dict, b"Size")?;
    let widths = integers(dict.remove(b"W").ok_or(Error::Invalid)?)?;
    if widths.len() != 3 || widths.iter().any(|&w| w > 4) || widths[1] == 0 {
        return Err(Error::Invalid);
    }
    let index = match dict.remove(b"Index") {
        Some(index) => integers(index)?,
        None => vec![0, size],
    };
    if index.is_empty() || !index.len().is_multiple_of(2) || size > 100_001 {
        return Err(Error::Invalid);
    }
    let (mut end, mut rows) = (0, 0);
    for section in index.chunks_exact(2) {
        let (start, count) = (section[0], section[1]);
        if start < end
            || start >= size
            || count == 0
            || count > MAX_OBJECTS - rows
            || start + count > size
        {
            return Err(Error::Invalid);
        }
        end = start + count;
        rows += count;
    }
    let decoded = decode::decode(
        &mut dict,
        stream.content,
        Some((rows, widths.iter().sum())),
        budget,
    )?;
    let mut bytes = decoded.as_slice();
    for section in index.chunks_exact(2) {
        let (start, count) = (section[0], section[1]);
        for id in start..start + count {
            let mut fields = [1, 0, 0];
            for (field, &width) in fields.iter_mut().zip(&widths) {
                if width != 0 {
                    let (part, rest) = bytes.split_at_checked(width).ok_or(Error::Invalid)?;
                    *field = part.iter().fold(0usize, |n, &b| n * 256 + b as usize);
                    bytes = rest;
                }
            }
            let [kind, offset, generation] = fields;
            entry(entries, id, offset, generation, kind)?;
        }
    }
    if !bytes.is_empty() {
        return Err(Error::Invalid);
    }
    dict.remove(b"Length");
    dict.remove(b"Type");
    Ok(dict)
}

// Keep the complete file separate from the revision being validated. Only
// ordinary objects may be superseded. Stream boundaries, member locations
// and alias targets must stay bound to the definitions we validated.
#[derive(Default)]
struct Index {
    physical: BTreeMap<usize, (ObjectId, Option<Object>)>,
    numbers: BTreeSet<usize>,
    packed: BTreeMap<ObjectId, Object>,
    active: BTreeMap<usize, usize>,
    pinned: BTreeMap<usize, (usize, &'static str)>,
    lengths: Lengths,
    structural_lengths: BTreeSet<ObjectId>,
}

#[derive(Default)]
struct Revision {
    definitions: BTreeMap<usize, usize>,
    members: Entries,
    entries: Entries,
}

impl Index {
    fn section(
        &mut self,
        input: &mut Input,
        data: &[u8],
        rev: &mut Revision,
        budget: &mut u64,
        label: &mut &'static str,
    ) -> Result<(usize, Dictionary)> {
        loop {
            *label = "pdf_structure";
            input.skip();
            let at = data.len() - input.rest.len();
            if input.eat(b"xref") {
                return Ok((at, table(input, &mut rev.entries)?));
            }
            let number = input.number()?;
            let generation = input.number()?;
            if !(1..=100_000).contains(&number)
                || generation > u16::MAX as usize
                || self.physical.len() + self.packed.len() >= MAX_OBJECTS
            {
                return Err(Error::Limit);
            }
            let id = (number as u32, generation as u16);
            if let Some(&(_, reason)) = self.pinned.get(&number) {
                *label = reason;
                return Err(Error::Invalid);
            }
            if rev.definitions.insert(number, at).is_some() {
                if self.lengths.used.contains_key(&id) {
                    *label = "indirect_length";
                }
                return Err(Error::Invalid);
            }
            if self.packed.contains_key(&(id.0, 0)) {
                *label = "object_stream";
                return Err(Error::Invalid);
            }
            self.numbers.insert(number);
            let object = input.indirect(data, &mut self.lengths, label)?;
            let xref = match object.type_name().ok() {
                Some(b"XRef") => true,
                Some(b"ObjStm") => false,
                _ => {
                    self.physical.insert(at, (id, Some(object)));
                    continue;
                }
            };
            let Object::Stream(s) = object else {
                return Err(Error::Invalid);
            };
            if let Ok(reference) = s.dict.get(b"Length").and_then(Object::as_reference) {
                self.structural_lengths.insert(reference);
            }
            // Structural records participate in offset checks, never in output.
            self.physical.insert(at, (id, None));
            if xref {
                if s.dict.has(b"Encrypt") {
                    return Err(Error::Refused);
                }
                return Ok((at, stream(s, &mut rev.entries, budget)?));
            }
            if generation != 0 || self.active.contains_key(&number) {
                return Err(Error::Invalid);
            }
            self.pinned.insert(number, (at, "object_stream"));
            let remaining = MAX_OBJECTS - self.physical.len() - self.packed.len();
            let expanded = objects::expand(s, input, remaining, budget)?;
            for (index, (member, value)) in expanded.into_iter().enumerate() {
                if self.numbers.contains(&member)
                    || self.packed.insert((member as u32, 0), value).is_some()
                {
                    return Err(Error::Invalid);
                }
                rev.members.insert(member, Entry::Member(number, index));
            }
        }
    }

    fn select(&mut self, mut rev: Revision, shift: usize, label: &mut &'static str) -> Result<()> {
        let section = *label;
        // Every tentative length needs one real integer in this revision and
        // the matching direct entry. A string or binary payload cannot supply it.
        *label = "indirect_length";
        for (id, expected) in std::mem::take(&mut self.lengths.used) {
            let number = id.0 as usize;
            let offset = *rev.definitions.get(&number).ok_or(Error::Invalid)?;
            if rev.entries.get(&number) != Some(&Entry::At(offset + shift, id.1 as usize))
                || !matches!(self.physical.get(&offset), Some((actual, Some(Object::Integer(n))))
                    if id == *actual && *n >= 0 && *n as usize == expected)
            {
                return Err(Error::Invalid);
            }
            self.pinned.insert(number, (offset, "indirect_length"));
        }
        // Require a bijection, including slots, with the type-2 entries.
        *label = "object_stream";
        for (&member, &expected) in &rev.members {
            if rev.entries.remove(&member) != Some(expected) {
                return Err(Error::Invalid);
            }
        }
        for (&number, &offset) in &rev.definitions {
            if self.pinned.get(&number) == Some(&(offset, "object_stream"))
                && rev.entries.get(&number) != Some(&Entry::At(offset + shift, 0))
            {
                return Err(Error::Invalid);
            }
        }
        objects::validate_aliases(self, &rev, shift)?;
        for (number, selected) in rev.entries {
            *label = section;
            if let Some(&(offset, reason)) = self.pinned.get(&number) {
                *label = reason;
                if !matches!(selected, Entry::At(pos, _) if pos == offset + shift) {
                    return Err(Error::Invalid);
                }
            }
            if self.packed.contains_key(&(number as u32, 0))
                || matches!(selected, Entry::Member(..))
            {
                *label = "object_stream";
                return Err(Error::Invalid);
            }
            if let Entry::At(offset, generation) = selected {
                let offset = offset.checked_sub(shift).ok_or(Error::Invalid)?;
                let expected = (number as u32, generation as u16);
                if self.physical.get(&offset).map(|(id, _)| *id) != Some(expected) {
                    return Err(Error::Invalid);
                }
                self.active.insert(number, offset);
            } else {
                self.active.remove(&number);
            }
        }
        Ok(())
    }
}

pub(super) struct Parsed {
    pub doc: Document,
    pub structural_lengths: BTreeSet<ObjectId>,
}

pub(super) fn read(data: &[u8], report: &mut Report, budget: &mut u64) -> Result<Parsed> {
    let prefix = data
        .windows(5)
        .position(|w| w == b"%PDF-")
        .ok_or(Error::Invalid)?;
    let mut label = "pdf_structure";
    match parse(&data[prefix..], prefix, report, budget, &mut label) {
        // Encryption leaves no inspectable document.
        Err(Error::Refused) => Err(Error::Invalid),
        Err(error) => {
            report.refuse(label);
            Err(error)
        }
        ok => ok,
    }
}

fn parse(
    data: &[u8],
    prefix: usize,
    report: &mut Report,
    budget: &mut u64,
    label: &mut &'static str,
) -> Result<Parsed> {
    // A page can itself contain %%EOF. Only a marker parsed after a complete
    // section terminates a revision. A later startxref requires another one.
    let last_eof = data
        .windows(5)
        .rposition(|w| w == b"%%EOF")
        .ok_or(Error::Invalid)?;
    let last_start = data[..last_eof]
        .windows(9)
        .rposition(|w| w == b"startxref")
        .ok_or(Error::Invalid)?;
    let mut input = Input {
        rest: data,
        discarded: usize::from(prefix != 0),
        tokens: 0,
    };
    input.header()?;
    let mut index = Index::default();
    let mut previous = None;
    let mut base = None;
    let trailer = loop {
        let mut rev = Revision::default();
        let (at, mut trailer) = index.section(&mut input, data, &mut rev, budget, label)?;
        if trailer.has(b"Encrypt") {
            return Err(Error::Refused);
        }
        if trailer.has(b"XRefStm") {
            *label = "xref_stream";
            return Err(Error::Invalid);
        }
        let size = integer(&trailer, b"Size")?;
        if size > 100_001 || rev.entries.keys().any(|&n| n >= size) {
            return Err(Error::Invalid);
        }
        if previous
            != trailer
                .remove(b"Prev")
                .map(|v| v.as_i64().map_err(|_| Error::Invalid))
                .transpose()?
        {
            return Err(Error::Invalid);
        }
        if input.token()? != b"startxref" {
            return Err(Error::Invalid);
        }
        // Offsets in prefixed files can be relative to the file or the
        // header. Require one convention throughout, including Prev.
        let declared = input.number()?;
        let shift = declared.checked_sub(at).ok_or(Error::Invalid)?;
        if (shift != 0 && shift != prefix) || *base.get_or_insert(shift) != shift {
            return Err(Error::Invalid);
        }
        input.finish_revision()?;
        if let Some((id, _)) = index.physical.get(&at)
            && rev.entries.get(&(id.0 as usize)) != Some(&Entry::At(declared, id.1 as usize))
        {
            return Err(Error::Invalid);
        }

        index.select(rev, shift, label)?;
        if data.len() - input.rest.len() > last_start {
            input.discarded += usize::from(!input.rest.is_empty());
            break trailer;
        }
        previous = Some(declared as i64);
        input.discarded += 1;
    };
    *label = "pdf_structure";
    let mut doc = Document::with_version("1.7");
    doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    doc.trailer = trailer;
    for offset in index.active.into_values() {
        let (id, value) = index.physical.remove(&offset).ok_or(Error::Invalid)?;
        if let Some(value) = value {
            // Packed aliases were checked in their revision. Detect a chain
            // entering one before we lose track of which objects were packed.
            if let Object::Reference(target) = &value
                && matches!(index.packed.get(target), Some(Object::Reference(_)))
            {
                *label = "object_stream";
                return Err(Error::Invalid);
            }
            doc.objects.insert(id, value);
        }
    }
    doc.objects.append(&mut index.packed);
    // Remaining missing targets and chains are ordinary PDF structure errors.
    for value in doc.objects.values() {
        if let Object::Reference(target) = value
            && matches!(doc.objects.get(target), None | Some(Object::Reference(_)))
        {
            return Err(Error::Invalid);
        }
    }
    if doc.page_iter().next().is_none() {
        return Err(Error::Invalid);
    }
    // Physical objects missing from the active xref include superseded versions.
    let discarded = input.discarded + index.physical.len();
    if discarded > 0 {
        *report.fields.entry("container_data").or_default() += discarded as u64;
    }
    Ok(Parsed {
        doc,
        structural_lengths: index.structural_lengths,
    })
}
