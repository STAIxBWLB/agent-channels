mod roles;

use super::{Error, Report, Result};
use lopdf::{Dictionary, Document, Object, ObjectId};
use roles::Role::{self, *};
use std::collections::BTreeSet;

fn load(data: &[u8]) -> Result<Document> {
    let mut doc = Document::load_mem(data).map_err(|_| Error::Invalid)?;
    if doc.was_encrypted() || doc.trailer.has(b"Encrypt") {
        return Err(Error::Refused);
    }
    if doc.catalog().is_err()
        || doc.get_pages().is_empty()
        || doc
            .traverse_objects(|_| {})
            .iter()
            .any(|id| !doc.objects.contains_key(id))
    {
        return Err(Error::Invalid);
    }
    Ok(doc)
}

// lopdf accepts leading bytes and searches backwards for an EOF marker.
// Require a complete final startxref record at the actual file boundary.
// Earlier incremental revisions precede the final cross-reference section.
fn framed(data: &[u8], xref: usize) -> Option<()> {
    data.strip_prefix(b"%PDF-")?;
    let section = data.get(xref..)?;
    let end = section
        .strip_suffix(b"\r\n")
        .or_else(|| section.strip_suffix(b"\n"))
        .or_else(|| section.strip_suffix(b"\r"))
        .unwrap_or(section);
    let tail = end.strip_suffix(b"%%EOF")?;
    if tail.windows(5).any(|part| part == b"%%EOF") {
        return None;
    }
    let mut tokens = tail
        .rsplit(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty());
    let offset = tokens.next()?;
    if !offset.iter().all(u8::is_ascii_digit)
        || std::str::from_utf8(offset).ok()?.parse::<usize>().ok()? != xref
        || tokens.next()? != b"startxref"
    {
        return None;
    }
    Some(())
}

pub(super) fn inspect(data: &[u8], report: &mut Report) -> Result<()> {
    let doc = load(data)?;
    if framed(data, doc.xref_start).is_none() {
        report.refuse("unchecked");
    }
    let mut walker = Walker {
        doc: &doc,
        report,
        seen: BTreeSet::new(),
    };
    if walker.dictionary(&doc.trailer, Trailer, 0, false).is_none() {
        walker.report.refuse("unchecked");
    }
    Ok(())
}

struct Walker<'a> {
    doc: &'a Document,
    report: &'a mut Report,
    // A reference validated in one position must be checked again in another.
    seen: BTreeSet<(ObjectId, Role)>,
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
                for filter in filters {
                    match self.doc.dereference(filter).ok()?.1.as_name().ok()? {
                        b"DCTDecode" | b"DCT" if role == Image && filters.len() == 1 => {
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
        self.dictionary(dict, role, depth, stream_role)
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
                        self.walk(item, Scalar, depth)?;
                        continue;
                    }
                    _ => {}
                }
            }
            let Some((_, child)) = keys
                .iter()
                .find(|(keys, _)| keys.split_ascii_whitespace().any(|k| k.as_bytes() == key))
            else {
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

pub(super) fn strip(data: &[u8]) -> Result<Vec<u8>> {
    let mut doc = load(data)?;
    // Never append an incremental update. Start a new trailer and remove
    // metadata references before pruning unreachable objects and old revisions.
    let root = doc
        .trailer
        .get(b"Root")
        .map_err(|_| Error::Invalid)?
        .clone();
    let info_id = doc.trailer.get(b"Info").and_then(Object::as_reference).ok();
    doc.trailer = lopdf::Dictionary::new();
    doc.trailer.set("Root", root);
    doc.traverse_objects(|o| match o {
        Object::Dictionary(d) => {
            d.remove(b"Metadata");
        }
        Object::Stream(s) => {
            s.dict.remove(b"Metadata");
        }
        _ => {}
    });
    doc.prune_objects();
    // A second reference to an Info object or metadata stream could leave
    // the old values reachable after removing their normal references.
    if info_id.is_some_and(|id| doc.objects.contains_key(&id))
        || doc
            .objects
            .values()
            .any(|obj| obj.type_name().is_ok_and(|name| name == b"Metadata"))
    {
        return Err(Error::Verification);
    }
    let mut bytes = vec![];
    doc.save_to(&mut bytes).map_err(|_| Error::Io)?;
    if load(&bytes)?.get_pages().len() != doc.get_pages().len() {
        return Err(Error::Verification);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lopdf::dictionary;

    #[test]
    fn every_dictionary_role_rejects_an_invented_key() {
        let doc = Document::new();
        let mut report = Report::new("pdf");
        let mut walker = Walker {
            doc: &doc,
            report: &mut report,
            seen: BTreeSet::new(),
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
            assert!(
                walker.dictionary(&dict, role, 0, stream).is_none(),
                "{role:?}"
            );
        }
    }
}
