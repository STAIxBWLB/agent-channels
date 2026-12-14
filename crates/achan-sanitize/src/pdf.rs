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

pub(super) fn inspect(data: &[u8], report: &mut Report) -> Result<()> {
    let doc = load(data)?;
    if doc.trailer.has(b"ID") {
        report.field("document_id")
    }
    if doc.trailer.has(b"Info") {
        let info = doc
            .trailer
            .get_deref(b"Info", &doc)
            .and_then(Object::as_dict)
            .map_err(|_| Error::Invalid)?;
        for (key, _) in info.iter() {
            report.field(match key.as_slice() {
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
    }
    let root = doc.trailer.get(b"Root").map_err(|_| Error::Invalid)?;
    let mut walker = Walker {
        doc: &doc,
        report,
        seen: BTreeSet::new(),
    };
    if walker.walk(root, Catalog, 0).is_none() {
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
            Name(expected) => return (value.as_name().ok()? == expected.as_bytes()).then_some(()),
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
            Fonts | Objects => {
                for (_, item) in value.as_dict().ok()?.iter() {
                    let kind = if role == Fonts {
                        Font
                    } else {
                        let stream = self.doc.dereference(item).ok()?.1.as_stream().ok()?;
                        match stream
                            .dict
                            .get_deref(b"Subtype", self.doc)
                            .ok()?
                            .as_name()
                            .ok()?
                        {
                            b"Image" => Image,
                            b"Form" => Form,
                            _ => return None,
                        }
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
        let dict = if matches!(role, Content | Image | Form | Metadata) {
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
        self.dictionary(dict, role, depth)
    }

    fn dictionary(&mut self, dict: &Dictionary, role: Role, depth: usize) -> Option<()> {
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
        for (key, item) in dict.iter() {
            if matches!(role, Content | Image | Form | Metadata) {
                match key.as_slice() {
                    b"Filter" => continue,
                    b"Length" => {
                        self.walk(item, Scalar, depth)?;
                        continue;
                    }
                    _ => {}
                }
            }
            let Some((_, child)) = role
                .keys()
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
