// The inspector and writer select the same XML byte ranges. Never reserialize
// layout, formulas, style references or other unrelated settings.
use super::{Error, Report, Result};
use roxmltree::{Document, Node};
use std::ops::Range;

const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const WORD14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";
const WORD15: &str = "http://schemas.microsoft.com/office/word/2012/wordml";
const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const XR: &str = "http://schemas.microsoft.com/office/spreadsheetml/2014/revision";
const XR2: &str = "http://schemas.microsoft.com/office/spreadsheetml/2015/revision2";
const AC: &str = "http://schemas.microsoft.com/office/spreadsheetml/2010/11/ac";
const MC: &str = "http://schemas.openxmlformats.org/markup-compatibility/2006";
const CHART: &str = "http://schemas.openxmlformats.org/drawingml/2006/chart";
const C16: &str = "http://schemas.microsoft.com/office/drawing/2014/chart";
const THEME: &str = "http://schemas.microsoft.com/office/thememl/2012/main";
const DRAWING: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const A16: &str = "http://schemas.microsoft.com/office/drawing/2014/main";
const SLIDES: &str = "http://schemas.openxmlformats.org/presentationml/2006/main";
const P14: &str = "http://schemas.microsoft.com/office/powerpoint/2010/main";

fn identifier(n: Node) -> Option<(&'static str, Range<usize>)> {
    let tag = n.tag_name();
    let attr = |ns: &str| {
        n.attribute_node((ns, "uid"))
            .map(|a| ("sheet_uid", a.range()))
    };
    let field = match (tag.namespace()?, tag.name()) {
        (WORD14 | WORD15, "docId") => "document_id",
        (THEME, "themeFamily") => "theme_family_id",
        (WORD, "guid") => "glossary_id",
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
        (SHEET, "worksheet" | "sheet") => return attr(XR),
        (SHEET, "workbookView") => return attr(XR2),
        (AC, "absPath") => "saved_folder_path",
        (XR, "revisionPtr") => "revision_pointer",
        (C16, "uniqueId" | "uniqueID") => "chart_tracking_id",
        (P14 | A16, "creationId") => "creation_id",
        (P14, "modId") => "modification_id",
        _ => return None,
    };
    Some((field, n.range()))
}

fn revisions(n: Node) -> bool {
    n.has_tag_name((WORD, "rsids"))
}

// Only discard a complete alternate-content block when no unrelated content
// or fallback would be lost. A bare absPath is not the desktop wrapper.
fn folder_block<'a, 'i>(n: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    let choice = n.parent_element()?;
    let block = choice.parent_element()?;
    (choice.has_tag_name((MC, "Choice"))
        && choice.children().filter(Node::is_element).take(2).count() == 1
        && block.has_tag_name((MC, "AlternateContent"))
        && block.parent_element()?.has_tag_name((SHEET, "workbook"))
        && block.children().filter(Node::is_element).all(|c| {
            c == choice
                || (c.has_tag_name((MC, "Fallback")) && !c.children().any(|v| v.is_element()))
        }))
    .then_some(block)
}

fn whitespace(n: Node) -> bool {
    n.is_text()
        && n.text()
            .is_some_and(|s| s.trim_matches([' ', '\t', '\r', '\n']).is_empty())
}

// Extension payloads must not leave empty extension records behind.
fn extension<'a, 'i>(n: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    let ns = match n.tag_name().namespace()? {
        C16 => CHART,
        P14 => SLIDES,
        THEME | A16 => DRAWING,
        _ => return None,
    };
    let parent = n.parent_element()?;
    (parent.has_tag_name((ns, "ext"))
        && parent
            .children()
            .all(|child| child == n || whitespace(child)))
    .then_some(parent)
}

pub(super) fn inspect(n: Node, root: &str, report: &mut Report) {
    if (n.has_attribute((XR, "uid"))
        && !(n.has_tag_name((SHEET, "sheet")) || n.has_tag_name((SHEET, "worksheet"))))
        || (n.has_attribute((XR2, "uid")) && !n.has_tag_name((SHEET, "workbookView")))
    {
        report.refuse("unchecked");
    }
    if revisions(n) {
        if root != "w:settings"
            || n.children()
                .filter(Node::is_element)
                .any(|c| !c.has_tag_name((WORD, "rsid")) && !c.has_tag_name((WORD, "rsidRoot")))
        {
            report.refuse("unchecked");
        }
    } else if let Some((field, span)) = identifier(n) {
        let valid = match field {
            "saved_folder_path" => {
                if root != "x:workbook" || folder_block(n).is_none() {
                    report.refuse("local_path");
                    return;
                }
                true
            }
            "document_id" => {
                root == "w:settings" && n.parent_element() == Some(n.document().root_element())
            }
            "revision_pointer" => {
                root == "x:workbook" && n.parent_element() == Some(n.document().root_element())
            }
            "sheet_uid" => {
                if n.has_tag_name((SHEET, "worksheet")) {
                    root == "*x:worksheet" && n == n.document().root_element()
                } else {
                    root == "x:workbook"
                }
            }
            "theme_family_id" => root == "a:theme" && extension(n).is_some(),
            "glossary_id" => {
                root == "*w:glossaryDocument"
                    && n.parent_element()
                        .is_some_and(|p| p.has_tag_name((WORD, "docPartPr")))
            }
            "chart_tracking_id" => root == "*c:chartSpace" && extension(n).is_some(),
            "creation_id" | "modification_id" => extension(n).is_some(),
            _ => !root.starts_with('*'),
        };
        if !valid || (span == n.range() && !n.children().all(whitespace)) {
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
        } else if let Some((field, span)) = identifier(n) {
            match field {
                "saved_folder_path" => folder_block(n).ok_or(Error::Invalid)?.range(),
                "theme_family_id" | "chart_tracking_id" | "creation_id" | "modification_id" => {
                    extension(n).ok_or(Error::Invalid)?.range()
                }
                _ => span,
            }
        } else {
            continue;
        };
        out.extend_from_slice(bytes.get(cursor..span.start).ok_or(Error::Invalid)?);
        cursor = span.end;
    }
    out.extend_from_slice(&bytes[cursor..]);
    Ok(out)
}
