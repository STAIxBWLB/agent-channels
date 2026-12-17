mod raw;
mod roles;

use super::{Error, Report, Result};
use lopdf::{Dictionary, Document, Object, ObjectId};
use roles::Role::{self, *};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn inspect(data: &[u8], report: &mut Report, budget: &mut u64) -> Result<()> {
    match prepare(data, report, budget) {
        Err(_) if !report.refusals.is_empty() => Ok(()),
        result => result.map(drop),
    }
}

// Inspection and publication use the same traversal and the same cuts.
fn prepare(data: &[u8], report: &mut Report, budget: &mut u64) -> Result<Document> {
    let raw::Parsed {
        mut doc,
        structural_lengths,
    } = raw::read(data, report, budget)?;
    let mut walker = Walker {
        doc: &doc,
        report,
        seen: BTreeSet::new(),
        xmp_owners: BTreeSet::new(),
    };
    let recognized = walker.dictionary(&doc.trailer, Trailer, 0, false).is_some();
    let owners = walker.xmp_owners;
    if !recognized || detach_metadata(&mut doc, owners, structural_lengths, report).is_err() {
        report.refuse("unchecked");
    }
    Ok(doc)
}

struct Walker<'a> {
    doc: &'a Document,
    report: &'a mut Report,
    // A reference validated in one position must be checked again in another.
    seen: BTreeSet<(ObjectId, Role)>,
    // Record actual XMP parents, never arbitrary resource names.
    xmp_owners: BTreeSet<ObjectId>,
}

impl Walker<'_> {
    fn walk(&mut self, value: &Object, role: Role, depth: usize) -> Option<()> {
        if depth > 96 {
            return None;
        }
        let (id, value) = self.doc.dereference(value).ok()?;
        if let Some(id) = id
            && !self.seen.insert((id, role))
        {
            return Some(());
        }
        let depth = depth + 1;
        match role {
            Integer => return value.as_i64().ok().filter(|n| *n >= 0).map(|_| ()),
            DocumentId => {
                self.report.field("document_id");
                let ids = value.as_array().ok()?;
                return (ids.len() == 2 && ids.iter().all(|id| id.as_str().is_ok())).then_some(());
            }
            Info => {
                let info = value.as_dict().ok()?;
                if info.is_empty() {
                    self.report.field("other_property");
                }
                for (key, _) in info.iter() {
                    self.report.field(match key.as_slice() {
                        b"Author" => "author",
                        b"Creator" => "creator",
                        b"Producer" => "producer",
                        b"Title" => "title",
                        b"Subject" => "subject",
                        b"Keywords" => "keywords",
                        b"CreationDate" => "created",
                        b"ModDate" => "modified",
                        _ => "other_property",
                    });
                }
                return Some(());
            }
            Scalar => {
                return matches!(
                    value,
                    Object::Null
                        | Object::Boolean(_)
                        | Object::Integer(_)
                        | Object::Real(_)
                        | Object::Name(_)
                        | Object::String(..)
                )
                .then_some(());
            }
            Name(expected) => {
                let name = value.as_name().ok()?;
                return expected
                    .split_ascii_whitespace()
                    .any(|s| s.as_bytes() == name)
                    .then_some(());
            }
            PdfName => return value.as_name().ok().map(|_| ()),
            Code(codes) => return codes.contains(&value.as_i64().ok()?).then_some(()),
            Array(child) => {
                for item in value.as_array().ok()? {
                    self.walk(item, *child, depth)?;
                }
                return Some(());
            }
            Map(child) => {
                for (_, item) in value.as_dict().ok()?.iter() {
                    self.walk(item, *child, depth)?;
                }
                return Some(());
            }
            Numbers => {
                return match value {
                    Object::Integer(_) | Object::Real(_) => Some(()),
                    Object::Array(items) => {
                        items.iter().try_for_each(|v| self.walk(v, Numbers, depth))
                    }
                    _ => None,
                };
            }
            Encoding | CIDMap => {
                let role = match (role, value) {
                    (CIDMap, Object::Name(_)) => Name("Identity"),
                    (CIDMap, _) => Content,
                    (_, Object::Name(_)) => PdfName,
                    (_, Object::Stream(_)) => CMap,
                    _ => EncodingDict,
                };
                return self.walk(value, role, depth);
            }
            Color => return self.color(value, depth),
            ParentPairs => {
                let (pairs, remainder) = value.as_array().ok()?.as_chunks::<2>();
                if !remainder.is_empty() {
                    return None;
                }
                for pair in pairs {
                    pair[0].as_i64().ok()?;
                    self.walk(&pair[1], StructChild, depth)?;
                }
                return Some(());
            }
            StructChild | StructParent => {
                if role == StructChild {
                    match value {
                        Object::Integer(_) | Object::Null => return Some(()),
                        Object::Array(items) => {
                            return items
                                .iter()
                                .try_for_each(|o| self.walk(o, StructChild, depth));
                        }
                        _ => {}
                    }
                }
                let dict = value.as_dict().ok()?;
                let target = match dict
                    .get_deref(b"Type", self.doc)
                    .and_then(Object::as_name)
                    .ok()
                {
                    Some(b"StructTreeRoot") if role == StructParent => Structure,
                    Some(b"MCR") if role == StructChild => ContentRef,
                    Some(b"OBJR") if role == StructChild => ObjectRef,
                    _ => StructElement,
                };
                return self.walk(value, target, depth);
            }
            Uri => {
                crate::external(std::str::from_utf8(value.as_str().ok()?).ok()?, self.report);
                return Some(());
            }
            Values | Procedures | Kids | Annotations | Trees | Pairs => {
                let items = value.as_array().ok()?;
                if role == Pairs && !items.len().is_multiple_of(2) {
                    return None;
                }
                for (index, item) in items.iter().enumerate() {
                    let (_, object) = self.doc.dereference(item).ok()?;
                    let kind = match role {
                        Kids => match object
                            .as_dict()
                            .ok()?
                            .get_deref(b"Type", self.doc)
                            .ok()?
                            .as_name()
                            .ok()?
                        {
                            b"Page" => Page,
                            b"Pages" => Pages,
                            _ => return None,
                        },
                        Procedures => match object.as_name().ok()? {
                            b"PDF" | b"Text" | b"ImageB" | b"ImageC" | b"ImageI" => continue,
                            _ => return None,
                        },
                        Annotations => Link,
                        Trees => Tree,
                        Pairs if index % 2 == 1 => {
                            if object.as_dict().is_ok() {
                                NamedDestination
                            } else {
                                Destination
                            }
                        }
                        _ => Scalar,
                    };
                    self.walk(item, kind, depth)?;
                }
                return Some(());
            }
            Destination => {
                match value {
                    Object::String(..) | Object::Name(_) => {}
                    Object::Array(items) => {
                        let (page, args) = items.split_first()?;
                        self.walk(page, Page, depth)?;
                        for arg in args {
                            self.walk(arg, Scalar, depth)?;
                        }
                    }
                    _ => return None,
                }
                return Some(());
            }
            Open => {
                return self.walk(
                    value,
                    if value.as_dict().is_ok() {
                        Action
                    } else {
                        Destination
                    },
                    depth,
                );
            }
            Next | Contents => {
                let kind = if role == Next { Action } else { Content };
                if let Object::Array(items) = value {
                    for item in items {
                        self.walk(item, kind, depth)?;
                    }
                    return Some(());
                }
                return self.walk(value, kind, depth);
            }
            Objects => {
                for (_, item) in value.as_dict().ok()?.iter() {
                    let stream = self.doc.dereference(item).ok()?.1.as_stream().ok()?;
                    let kind = match stream
                        .dict
                        .get_deref(b"Subtype", self.doc)
                        .ok()?
                        .as_name()
                        .ok()?
                    {
                        b"Image" => Image,
                        b"Form" => Form,
                        _ => return None,
                    };
                    self.walk(item, kind, depth)?;
                }
                return Some(());
            }
            OutlineParent => {
                let d = value.as_dict().ok()?;
                return self.walk(
                    value,
                    if d.has(b"Parent") || d.has(b"Title") {
                        Outline
                    } else {
                        Outlines
                    },
                    depth,
                );
            }
            _ => {}
        }
        let stream_role = matches!(
            role,
            Content | Image | Form | Metadata | CMap | FontProgram | Profile
        ) || (role == Pattern && value.as_stream().is_ok());
        let dict = if stream_role {
            let stream = value.as_stream().ok()?;
            if role == Metadata {
                self.report.field("xmp");
            }
            if stream.dict.has(b"Filter") {
                let filter = stream.dict.get_deref(b"Filter", self.doc).ok()?;
                let filters = match filter {
                    Object::Array(items) => items.as_slice(),
                    one => std::slice::from_ref(one),
                };
                if filters.is_empty() {
                    return None;
                }
                for filter in filters {
                    match self.doc.dereference(filter).ok()?.1.as_name().ok()? {
                        b"DCTDecode" if role == Image && filters.len() == 1 => {
                            crate::raster::embedded(&stream.content, "jpeg", self.report)
                        }
                        b"FlateDecode" | b"ASCII85Decode" | b"ASCIIHexDecode" => {}
                        _ => return None,
                    }
                }
            }
            &stream.dict
        } else {
            value.as_dict().ok()?
        };
        self.dictionary(dict, role, depth, stream_role)?;
        // Map roles returned above. In the key table only XMP has this key.
        if dict.has(b"Metadata") {
            self.xmp_owners.insert(id?);
        }
        Some(())
    }

    fn color(&mut self, value: &Object, depth: usize) -> Option<()> {
        if value.as_name().is_ok() {
            return self.walk(
                value,
                Name("DeviceRGB DeviceCMYK DeviceGray Pattern"),
                depth,
            );
        }
        let (kind, params) = value.as_array().ok()?.split_first()?;
        let roles: &[Role] = match self.doc.dereference(kind).ok()?.1.as_name().ok()? {
            b"ICCBased" => &[Profile],
            b"CalGray" | b"CalRGB" | b"Lab" => &[ColorParams],
            b"Pattern" => &[Color],
            b"Indexed" => &[Color, Scalar, Scalar],
            b"Separation" => &[PdfName, Color, Function],
            _ => return None,
        };
        if roles.len() != params.len() {
            return None;
        }
        params
            .iter()
            .zip(roles)
            .try_for_each(|(param, role)| self.walk(param, *role, depth))
    }

    fn dictionary(
        &mut self,
        dict: &Dictionary,
        role: Role,
        depth: usize,
        stream_role: bool,
    ) -> Option<()> {
        let name = |key: &[u8]| dict.get_deref(key, self.doc).ok()?.as_name().ok();
        if role != Trailer {
            if dict.has(b"Perms")
                || dict.has(b"ByteRange")
                || matches!(name(b"Type"), Some(b"Sig" | b"DocTimeStamp"))
                || name(b"FT") == Some(b"Sig")
            {
                self.report.refuse("signed");
            }
            if dict.has(b"EmbeddedFiles")
                || dict.has(b"AF")
                || dict.has(b"EF")
                || name(b"Subtype") == Some(b"FileAttachment")
            {
                self.report.refuse("attachments");
            }
            if dict.has(b"PieceInfo") {
                self.report.refuse("piece_info");
            }
        }
        match role {
            Link if name(b"Subtype") != Some(b"Link") => {
                self.report.refuse("annotations");
                return None;
            }
            Action => match name(b"S")? {
                b"GoTo" if dict.has(b"D") && !dict.has(b"URI") && !dict.has(b"IsMap") => {}
                b"URI" if dict.has(b"URI") && !dict.has(b"D") => {}
                _ => return None,
            },
            Font | Image | Form if !dict.has(b"Subtype") => return None,
            Catalog | Pages | Page if !dict.has(b"Type") => return None,
            _ => {}
        }
        let (_, keys) = roles::DICTIONARIES.iter().find(|(r, _)| *r == role)?;
        for (key, item) in dict.iter() {
            if stream_role {
                match key.as_slice() {
                    b"Filter" => continue,
                    b"Length" => {
                        self.walk(item, Integer, depth)?;
                        continue;
                    }
                    _ => {}
                }
            }
            let Some((_, child)) = keys
                .iter()
                .find(|(keys, _)| keys.split_ascii_whitespace().any(|k| k.as_bytes() == key))
            else {
                if role == Trailer && key != b"Encrypt" {
                    self.report.field("container_data");
                    continue;
                }
                if role == Link {
                    self.report.refuse("annotations");
                }
                return None;
            };
            self.walk(item, *child, depth)?;
        }
        Some(())
    }
}

// Follow each reference once, including references inside discarded values.
// No recursion through indirect cycles or dependence on traversal order.
fn reachable(doc: &Document, root: &Dictionary) -> Result<BTreeSet<ObjectId>> {
    let mut seen = BTreeSet::new();
    let mut pending: Vec<_> = root.iter().map(|(_, v)| v).collect();
    while let Some(value) = pending.pop() {
        match value {
            Object::Reference(id) if seen.insert(*id) => {
                pending.push(doc.objects.get(id).ok_or(Error::Invalid)?);
            }
            Object::Array(items) => pending.extend(items),
            Object::Dictionary(dict) => pending.extend(dict.iter().map(|(_, v)| v)),
            Object::Stream(stream) => pending.extend(stream.dict.iter().map(|(_, v)| v)),
            _ => {}
        }
    }
    Ok(seen)
}

// Partition the graph using exactly the edges the writer cuts. A metadata
// value can itself point at more objects. Reject overlap anywhere in the two
// transitive closures, even for type-less streams and indirect Info values.
fn detach_metadata(
    doc: &mut Document,
    owners: BTreeSet<ObjectId>,
    structural_lengths: BTreeSet<ObjectId>,
    report: &mut Report,
) -> Result<()> {
    let mut discarded = std::mem::take(&mut doc.trailer);
    let root = discarded.remove(b"Root").ok_or(Error::Invalid)?;
    doc.trailer.set("Root", root);
    let mut streams = Vec::new();
    for id in owners {
        let dict = match doc.objects.get_mut(&id) {
            Some(Object::Dictionary(d)) => d,
            Some(Object::Stream(s)) => &mut s.dict,
            _ => return Err(Error::Invalid),
        };
        streams.push(dict.remove(b"Metadata").ok_or(Error::Invalid)?);
    }
    discarded.set("Root", Object::Array(streams));
    let metadata = reachable(doc, &discarded)?;
    let kept = reachable(doc, &doc.trailer)?;
    if !metadata.is_disjoint(&kept) {
        return Err(Error::Refused);
    }
    // Even the active xref can index objects that have no incoming edge.
    // A length consumed by a discarded structural stream is accounted for.
    let orphans = doc
        .objects
        .keys()
        .filter(|id| {
            !kept.contains(id) && !metadata.contains(id) && !structural_lengths.contains(id)
        })
        .count();
    if orphans != 0 {
        *report.fields.entry("container_data").or_default() += orphans as u64;
    }
    doc.objects.retain(|id, _| kept.contains(id));
    doc.max_id = kept.last().ok_or(Error::Invalid)?.0;
    Ok(())
}

// The raw reader ruled out chains and the metadata checks used the original
// graph. Visit each retained value once, without following references or
// interpreting bytes inside a stream.
fn redirect_aliases(doc: &mut Document) -> Result<()> {
    let mut aliases = BTreeMap::new();
    doc.objects.retain(|&id, value| {
        if let Object::Reference(target) = value {
            aliases.insert(id, *target);
            return false;
        }
        true
    });
    if aliases.is_empty() {
        return Ok(());
    }
    doc.max_id = doc.objects.keys().next_back().ok_or(Error::Invalid)?.0;
    let mut pending: Vec<_> = doc.objects.values_mut().collect();
    pending.extend(doc.trailer.iter_mut().map(|(_, v)| v));
    while let Some(value) = pending.pop() {
        match value {
            Object::Reference(id) => {
                if let Some(target) = aliases.get(id) {
                    *id = *target;
                }
            }
            Object::Array(items) => pending.extend(items),
            Object::Dictionary(dict) => pending.extend(dict.iter_mut().map(|(_, v)| v)),
            Object::Stream(stream) => pending.extend(stream.dict.iter_mut().map(|(_, v)| v)),
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn strip(data: &[u8]) -> Result<Vec<u8>> {
    let mut report = Report::new("pdf");
    let mut budget = crate::LIMIT;
    let mut doc = prepare(data, &mut report, &mut budget)?;
    if !report.refusals.is_empty() {
        return Err(Error::Refused);
    }
    redirect_aliases(&mut doc)?;
    let mut bytes = vec![];
    doc.save_to(&mut bytes).map_err(|_| Error::Io)?;
    // Check the fresh serialization with a second reader before the caller
    // reopens the staged file with the complete sanitizer.
    let copy = Document::load_mem(&bytes).map_err(|_| Error::Verification)?;
    if !copy.page_iter().eq(doc.page_iter())
        || doc.objects.iter().any(|(id, obj)| match obj {
            Object::Stream(stream) => !matches!(copy.objects.get(id), Some(Object::Stream(other)) if other.content == stream.content),
            _ => false,
        }) {
        return Err(Error::Verification);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    #[test]
    fn structural_streams_charge_the_enclosing_archive() {
        use std::io::{Cursor, Write};
        use zip::{ZipWriter, write::SimpleFileOptions};
        let data = include_bytes!("../../../tests/fixtures/sanitize/modern.pdf");
        let mut zip = ZipWriter::new(Cursor::new(vec![]));
        zip.start_file("nested.pdf", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
        let archive = zip.finish().unwrap().into_inner();
        // 242 object bytes and eight 4-byte xref records with PNG row tags.
        // The page stream stays opaque.
        let exact = data.len() as u64 + 242 + 8 * 5;
        let mut budget = exact;
        let full = crate::analyze("zip", &archive, &mut budget, 0).unwrap();
        assert_eq!(budget, 0);
        assert_eq!(full.fields["author"], 1);
        assert_eq!(full.refusals, BTreeSet::from(["zip_container"]));
        let mut short = exact - 1;
        let limited = crate::analyze("zip", &archive, &mut short, 0).unwrap();
        assert!(limited.refusals.contains("xref_stream"));
        assert_eq!(short, 0);
    }

    #[test]
    fn every_dictionary_role_classifies_an_invented_key() {
        let doc = Document::new();
        let mut report = Report::new("pdf");
        let mut walker = Walker {
            doc: &doc,
            report: &mut report,
            seen: BTreeSet::new(),
            xmp_owners: BTreeSet::new(),
        };
        for &(role, _) in roles::DICTIONARIES {
            let mut dict = match role {
                Catalog => dictionary! {"Type"=>"Catalog"},
                Pages => dictionary! {"Type"=>"Pages"},
                Page => dictionary! {"Type"=>"Page"},
                Font => dictionary! {"Subtype"=>"TrueType"},
                Link => dictionary! {"Subtype"=>"Link"},
                Image => dictionary! {"Subtype"=>"Image"},
                Form => dictionary! {"Subtype"=>"Form"},
                Action => dictionary! {"S"=>"GoTo","D"=>Object::string_literal("top")},
                _ => dictionary! {},
            };
            let stream = matches!(
                role,
                Content | Image | Form | Metadata | CMap | FontProgram | Profile
            );
            assert!(
                walker.dictionary(&dict, role, 0, stream).is_some(),
                "{role:?} control"
            );
            dict.set("Invented", 1);
            let accepted = walker.dictionary(&dict, role, 0, stream).is_some();
            assert_eq!(accepted, role == Trailer, "{role:?}");
            if role == Trailer {
                assert_eq!(walker.report.fields.get("container_data"), Some(&1));
            }
        }
    }
}
