//! Only reached after the original OPC graph, part types and XML were checked.
//! Preserve retained bytes exactly, including the source namespace prefixes.
use super::{Error, Files, Report, Result, office};
use roxmltree::{Document, Node};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const WORD: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const SHEET: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";

fn printer_source(format: &str, source: &str) -> bool {
    matches!(
        office::root(format, source),
        Some("*w:document" | "*w:glossaryDocument" | "*x:worksheet" | "p:presentation")
    )
}

fn edit(
    bytes: &mut Vec<u8>,
    mut remove: impl FnMut(Node) -> Result<Option<Range<usize>>>,
) -> Result<()> {
    let doc = Document::parse(std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?)
        .map_err(|_| Error::Invalid)?;
    let mut kept = Vec::new();
    let mut start = 0;
    for node in doc.descendants().filter(Node::is_element) {
        if let Some(span) = remove(node)? {
            if node.has_children() || node == doc.root_element() {
                return Err(Error::Invalid);
            }
            kept.extend_from_slice(&bytes[start..span.start]);
            start = span.end;
        }
    }
    if start != 0 {
        kept.extend_from_slice(&bytes[start..]);
        *bytes = kept;
    }
    Ok(())
}

pub(super) fn apply(files: &mut Files, report: &mut Report) -> Result<()> {
    let mut removed = BTreeSet::new();
    let mut printers = BTreeMap::<String, BTreeSet<String>>::new();
    for (name, bytes) in files.iter_mut() {
        let Some(source) = office::source_of(name) else {
            continue;
        };
        edit(bytes, |node| {
            if node.tag_name().name() != "Relationship"
                || node.attribute("TargetMode") == Some("External")
            {
                return Ok(None);
            }
            let target = office::resolve(&source, node.attribute("Target").ok_or(Error::Invalid)?)
                .ok_or(Error::Invalid)?;
            match office::root(report.format, &target) {
                Some("thumbnail") if source.is_empty() => {}
                Some("printer") => {
                    if !printer_source(report.format, &source) {
                        return Err(Error::Invalid);
                    }
                    let id = node.attribute("Id").ok_or(Error::Invalid)?;
                    printers
                        .entry(source.clone())
                        .or_default()
                        .insert(id.to_owned());
                }
                _ => return Ok(None),
            }
            removed.insert(target);
            Ok(Some(node.range()))
        })?;
    }
    // A page setup may stand alone. A printer ID must point to a printer,
    // and no unrelated element may use that edge (e.g. a hyperlink).
    for (source, bytes) in files.iter_mut() {
        if !printer_source(report.format, source) {
            continue;
        }
        let ids = printers.get(source);
        edit(bytes, |node| {
            let word = node.has_tag_name((WORD, "printerSettings"));
            let sheet = node.has_tag_name((SHEET, "pageSetup"));
            let reference = node.attribute((REL, "id"));
            let remove = word || (sheet && reference.is_some());
            if remove && !reference.is_some_and(|id| ids.is_some_and(|set| set.contains(id))) {
                return Err(Error::Invalid);
            }
            if node.attributes().any(|a| {
                a.namespace() == Some(REL)
                    && ids.is_some_and(|set| set.contains(a.value()))
                    && (!remove || a.name() != "id")
            }) {
                return Err(Error::Invalid);
            }
            if sheet && remove && node.attributes().len() > 1 {
                // Preserve unrelated page layout and the original XML formatting.
                return Ok(node.attribute_node((REL, "id")).map(|a| a.range()));
            }
            Ok(remove.then(|| node.range()))
        })?;
    }
    if removed.is_empty() {
        return Ok(());
    }
    edit(
        files.get_mut("[Content_Types].xml").ok_or(Error::Invalid)?,
        |node| {
            let remove = match node.tag_name().name() {
                "Override" => node
                    .attribute("PartName")
                    .and_then(|n| n.strip_prefix('/'))
                    .is_some_and(|part| removed.contains(part)),
                "Default" => node.attribute("Extension").is_some_and(|ext| {
                    (ext.eq_ignore_ascii_case("bin")
                        || ext.eq_ignore_ascii_case("wmf")
                        || ext.eq_ignore_ascii_case("emf"))
                        && removed.iter().any(|name| {
                            name.rsplit_once('.')
                                .is_some_and(|(_, suffix)| ext.eq_ignore_ascii_case(suffix))
                        })
                }),
                _ => false,
            };
            Ok(remove.then(|| node.range()))
        },
    )?;
    for name in removed {
        files.remove(&name).ok_or(Error::Invalid)?;
        report.field(if name.starts_with("docProps/") {
            "thumbnail"
        } else {
            "printer_settings"
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_setup_keeps_layout_bytes_when_printer_is_removed() {
        let sheet = "xl/worksheets/sheet1.xml";
        let mut files = Files::new();
        files.insert("[Content_Types].xml".into(), b"<Types/>".to_vec());
        files.insert("xl/printerSettings/printerSettings1.bin".into(), vec![0]);
        files.insert(
            "xl/worksheets/_rels/sheet1.xml.rels".into(),
            br#"<Relationships><Relationship Id="print" Target="../printerSettings/printerSettings1.bin"/></Relationships>"#.to_vec(),
        );
        let original = format!(
            r#"<worksheet xmlns="{SHEET}" xmlns:r="{REL}"><pageSetup paperSize="9" r:id="print" orientation="landscape" scale="50"/></worksheet>"#
        );
        files.insert(sheet.into(), original.as_bytes().to_vec());
        apply(&mut files, &mut Report::new("xlsx")).unwrap();
        assert_eq!(
            files[sheet],
            original.replace(r#"r:id="print""#, "").as_bytes()
        );
    }

    #[test]
    fn only_the_matching_printer_reference_can_be_removed() {
        let sheet = "xl/worksheets/sheet1.xml";
        let mut files = Files::new();
        files.insert("[Content_Types].xml".into(), b"<Types/>".to_vec());
        files.insert("xl/printerSettings/printerSettings1.bin".into(), vec![0]);
        files.insert(
            "xl/worksheets/_rels/sheet1.xml.rels".into(),
            br#"<Relationships><Relationship Id="print" Target="../printerSettings/printerSettings1.bin"/></Relationships>"#.to_vec(),
        );
        let document = |body: &str| {
            format!(r#"<worksheet xmlns="{SHEET}" xmlns:r="{REL}">{body}</worksheet>"#).into_bytes()
        };
        for bad in [
            r#"<pageSetup r:id="other"/>"#,
            r#"<drawing r:id="print"/>"#,
            r#"<pageSetup r:id="print"><child/></pageSetup>"#,
            r#"<pageSetup r:id="print" scale="50"><child/></pageSetup>"#,
        ] {
            let mut copy = files.clone();
            copy.insert(sheet.into(), document(bad));
            assert_eq!(
                apply(&mut copy, &mut Report::new("xlsx")),
                Err(Error::Invalid)
            );
        }
        let keep = r#"<pageSetup orientation="portrait"/>"#;
        files.insert(
            sheet.into(),
            document(&format!(r#"{keep}<pageSetup r:id="print"/>"#)),
        );
        apply(&mut files, &mut Report::new("xlsx")).unwrap();
        assert_eq!(files[sheet], document(keep));
    }
}
