use super::{Error, Report, Result};
use lopdf::{Document, Object};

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
    for object in doc.objects.values() {
        visit(&doc, object, report)
    }
    Ok(())
}

fn plain_link(dict: &lopdf::Dictionary) -> bool {
    dict.get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|s| s == b"Link")
        && ![b"Contents".as_slice(), b"T", b"M", b"RC", b"Popup", b"IRT"]
            .iter()
            .any(|k| dict.has(k))
}

// Resolve single filter names and filter arrays, including indirect objects.
// Additional filters around a JPEG would require decoding the chain first.
fn check_dct(doc: &Document, stream: &lopdf::Stream, report: &mut Report) {
    let Ok(filter) = stream.dict.get_deref(b"Filter", doc) else {
        if stream.dict.has(b"Filter") {
            report.refuse("unchecked");
        }
        return;
    };
    let filters = match filter {
        Object::Array(items) => items.as_slice(),
        one => std::slice::from_ref(one),
    };
    for item in filters {
        match doc.dereference(item).and_then(|(_, o)| o.as_name()) {
            Ok(b"DCTDecode" | b"DCT") if filters.len() == 1 => {
                super::raster::embedded(&stream.content, "jpeg", report)
            }
            Ok(b"DCTDecode" | b"DCT" | b"JPXDecode") | Err(_) => report.refuse("unchecked"),
            _ => {}
        }
    }
}

fn visit(doc: &Document, object: &Object, report: &mut Report) {
    let dict = match object {
        Object::Dictionary(d) => d,
        Object::Stream(s) => {
            check_dct(doc, s, report);
            &s.dict
        }
        Object::Array(items) => {
            for item in items {
                visit(doc, item, report)
            }
            return;
        }
        _ => return,
    };
    if dict.has(b"EmbeddedFiles")
        || dict.has(b"EF")
        || dict.has(b"AF")
        || dict
            .get_deref(b"Type", doc)
            .and_then(Object::as_name)
            .is_ok_and(|t| matches!(t, b"EmbeddedFile" | b"Filespec"))
        || dict
            .get_deref(b"Subtype", doc)
            .and_then(Object::as_name)
            .is_ok_and(|t| t == b"FileAttachment")
    {
        report.refuse("attachments");
    }
    if dict.has(b"PieceInfo") {
        report.refuse("piece_info");
    }
    if dict.has(b"Metadata") {
        report.field("xmp")
    }
    if dict.has(b"ByteRange")
        || dict.has(b"Perms")
        || [b"FT".as_slice(), b"Type"].iter().any(|key| {
            dict.get(key)
                .and_then(Object::as_name)
                .is_ok_and(|name| matches!(name, b"Sig" | b"DocTimeStamp"))
        })
    {
        report.refuse("signed");
    }
    if dict.has(b"Annots")
        && !dict
            .get_deref(b"Annots", doc)
            .and_then(Object::as_array)
            .is_ok_and(|annotations| {
                annotations.iter().all(|a| {
                    doc.dereference(a)
                        .and_then(|(_, obj)| obj.as_dict())
                        .is_ok_and(plain_link)
                })
            })
    {
        report.refuse("annotations");
    }
    if dict
        .get(b"Type")
        .and_then(Object::as_name)
        .is_ok_and(|name| name == b"Annot")
        && !plain_link(dict)
    {
        report.refuse("annotations");
    }
    for (_, item) in dict.iter() {
        visit(doc, item, report)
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
