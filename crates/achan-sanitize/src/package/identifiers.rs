// The inspector and writer select the same XML byte ranges. Never reserialize
// layout, formulas, style references or other unrelated settings.
use super::{Error, Report, Result};
use roxmltree::{Document, Node};
use std::ops::Range;

const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const WORD14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

fn identifier(n: Node) -> Option<(&'static str, Range<usize>)> {
    let tag = n.tag_name();
    let field = match (tag.namespace()?, tag.name()) {
        (WORD14, "docId") => "document_id",
        (WORD, "rsid" | "rsidRoot") => "revision_id",
        (WORD, "nsid" | "tmpl") => "numbering_id",
        (SHEET, "fileVersion") => "application_version",
        (SHEET, "calcPr") => return Some(("calculation_id", n.attribute_node("calcId")?.range())),
        (SHEET, "workbookPr") => {
            return Some((
                "theme_version",
                n.attribute_node("defaultThemeVersion")?.range(),
            ));
        }
        _ => return None,
    };
    Some((field, n.range()))
}

fn revisions(n: Node) -> bool {
    n.has_tag_name((WORD, "rsids"))
}

pub(super) fn inspect(n: Node, root: &str, report: &mut Report) {
    if revisions(n) {
        if root != "w:settings"
            || n.children()
                .filter(Node::is_element)
                .any(|c| !c.has_tag_name((WORD, "rsid")) && !c.has_tag_name((WORD, "rsidRoot")))
        {
            report.refuse("unchecked");
        }
    } else if let Some((field, span)) = identifier(n) {
        if root.starts_with('*') || (span == n.range() && n.children().any(|c| c.is_element())) {
            report.refuse("unchecked");
        }
        report.field(field);
    }
}

pub(super) fn strip(bytes: &[u8]) -> Result<Vec<u8>> {
    let doc = Document::parse(std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?;
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    for n in doc.descendants().filter(Node::is_element) {
        if n.range().start < cursor {
            continue;
        } // already removed with the revision list
        let span = if revisions(n) {
            n.range()
        } else if let Some((_, span)) = identifier(n) {
            span
        } else {
            continue;
        };
        out.extend_from_slice(&bytes[cursor..span.start]);
        cursor = span.end;
    }
    out.extend_from_slice(&bytes[cursor..]);
    Ok(out)
}
