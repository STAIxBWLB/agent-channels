// Inspect physical records before selecting the active objects. In particular,
// neither "endobj" in a stream nor a percent sign in a string is a boundary.
mod syntax;
use super::{Dictionary, Document, Error, Object, ObjectId, Report, Result};
use std::collections::BTreeMap;
use syntax::Input;

const MAX_OBJECTS: usize = 16_384;
type Entries = BTreeMap<usize, Option<(usize, usize)>>;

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
    used: bool,
) -> Result<()> {
    if id > 100_000
        || generation > u16::MAX as usize
        || (used && id == 0)
        || entries
            .insert(id, used.then_some((offset, generation)))
            .is_some()
    {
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
            entry(entries, id, offset, generation, used)?;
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

// Support direct, fixed-width entries. Object streams and hybrid references
// are refused rather than allowing an uninspected second object namespace.
fn stream(stream: lopdf::Stream, entries: &mut Entries) -> Result<Dictionary> {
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
    if !index.len().is_multiple_of(2) {
        return Err(Error::Invalid);
    }
    let mut bytes = stream.content.as_slice();
    if dict.has(b"Filter") || dict.has(b"DecodeParms") {
        return Err(Error::Refused);
    }
    for section in index.chunks_exact(2) {
        let (start, count) = (section[0], section[1]);
        if start > 100_000 || count > MAX_OBJECTS - entries.len() {
            return Err(Error::Limit);
        }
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
            if kind > 1 {
                return Err(Error::Refused);
            }
            entry(entries, id, offset, generation, kind == 1)?;
        }
    }
    if !bytes.is_empty() {
        return Err(Error::Invalid);
    }
    dict.remove(b"Length");
    dict.remove(b"Type");
    Ok(dict)
}

pub(super) fn read(data: &[u8], report: &mut Report) -> Result<Document> {
    let prefix = data
        .windows(5)
        .position(|w| w == b"%PDF-")
        .ok_or(Error::Invalid)?;
    let data = &data[prefix..];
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
    let mut objects = BTreeMap::new();
    let mut xrefs = BTreeMap::new();
    let mut active = BTreeMap::new();
    let mut previous = None;
    let mut base = None;
    let mut doc = Document::with_version("1.7");
    doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceTable;
    loop {
        input.skip();
        let at = data.len() - input.rest.len();
        let mut entries = Entries::new();
        let mut trailer = if input.eat(b"xref") {
            table(&mut input, &mut entries)?
        } else {
            let id: ObjectId = (
                input.number()?.try_into().map_err(|_| Error::Invalid)?,
                input.number()?.try_into().map_err(|_| Error::Invalid)?,
            );
            if id.0 == 0 || id.0 > 100_000 || objects.len() >= MAX_OBJECTS {
                return Err(Error::Limit);
            }
            let object = input.indirect()?;
            if object.type_name().ok() != Some(b"XRef") {
                objects.insert(at, (id, object));
                continue;
            }
            let Object::Stream(s) = object else {
                return Err(Error::Invalid);
            };
            xrefs.insert(at, id);
            stream(s, &mut entries)?
        };
        if trailer.has(b"Encrypt") || trailer.has(b"XRefStm") {
            return Err(Error::Refused);
        }
        let size = integer(&trailer, b"Size")?;
        if size > 100_001 || entries.keys().any(|&n| n >= size) {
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
        for (number, selected) in entries {
            if let Some((offset, generation)) = selected {
                let offset = offset.checked_sub(shift).ok_or(Error::Invalid)?;
                let expected = (number as u32, generation as u16);
                if objects
                    .get(&offset)
                    .map(|(id, _)| *id)
                    .or_else(|| xrefs.get(&offset).copied())
                    != Some(expected)
                {
                    return Err(Error::Invalid);
                }
                active.insert(number, (offset, generation));
            } else {
                active.remove(&number);
            }
        }
        if xrefs.len() > MAX_OBJECTS || active.len() > MAX_OBJECTS {
            return Err(Error::Limit);
        }
        if data.len() - input.rest.len() > last_start {
            input.discarded += usize::from(!input.rest.is_empty());
            doc.trailer = trailer;
            break;
        }
        previous = Some(declared as i64);
        input.discarded += 1;
    }
    for (number, (offset, generation)) in active {
        let id = (number as u32, generation as u16);
        if xrefs.get(&offset) == Some(&id) {
            continue;
        }
        let (_, value) = objects.remove(&offset).ok_or(Error::Invalid)?;
        doc.objects.insert(id, value);
    }
    if doc.page_iter().next().is_none() {
        return Err(Error::Invalid);
    }
    // Physical objects missing from the active xref include superseded versions.
    let discarded = input.discarded + objects.len();
    if discarded > 0 {
        *report.fields.entry("container_data").or_default() += discarded as u64;
    }
    Ok(doc)
}
