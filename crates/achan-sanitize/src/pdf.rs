use super::{Error, Report, Result};
use lopdf::{Document, Object};

fn load(data: &[u8]) -> Result<Document> {
    let doc = Document::load_mem(data).map_err(|_| Error::Invalid)?;
    if doc.was_encrypted() || doc.trailer.has(b"Encrypt") {
        return Err(Error::Refused);
    }
    if doc.catalog().is_err() || doc.get_pages().is_empty() {
        return Err(Error::Invalid);
    }
    Ok(doc)
}

pub(super) fn inspect(data: &[u8], report: &mut Report) -> Result<()> {
    let doc = load(data)?;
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
        visit(object, report)
    }
    Ok(())
}

fn visit(object: &Object, report: &mut Report) {
    let dict = match object {
        Object::Dictionary(d) => d,
        Object::Stream(s) => &s.dict,
        Object::Array(items) => {
            for item in items {
                visit(item, report)
            }
            return;
        }
        _ => return,
    };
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
    if dict.has(b"Annots") {
        report.refuse("annotations");
    }
    for (_, item) in dict.iter() {
        visit(item, report)
    }
}
