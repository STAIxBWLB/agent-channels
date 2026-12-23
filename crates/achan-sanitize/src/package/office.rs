use super::{Error, Files, Report, Result};
use crate::{external, raster};
use roxmltree::{Document, Node};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/";
const REL_TYPE: &str = "application/vnd.openxmlformats-package.relationships+xml";
const TYPES: &str = "[Content_Types].xml";
const BIB: &str = "http://schemas.openxmlformats.org/officeDocument/2006/bibliography";

struct Part {
    format: &'static str,
    pattern: &'static str,
    relation: String,
    mime: String,
    root: &'static str,
}

static PARTS: LazyLock<Vec<Part>> = LazyLock::new(|| {
    include_str!("parts.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let [format, pattern, rel, mime, root] = line
                .split_whitespace()
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            Part {
                format,
                pattern,
                root,
                relation: if rel.contains('/') {
                    rel.into()
                } else {
                    format!("{REL}{rel}")
                },
                mime: if mime.contains('/') {
                    mime.into()
                } else {
                    format!("application/vnd.openxmlformats-officedocument.{mime}+xml")
                },
            }
        })
        .collect()
});

fn part(format: &str, name: &str) -> Option<&'static Part> {
    let directory = match format {
        "docx" => "word/",
        "xlsx" => "xl/",
        "pptx" => "ppt/",
        _ => return None,
    };
    PARTS.iter().find(|rule| {
        if rule.format != "all" && rule.format != format {
            return false;
        }
        let (pattern, path) = if let Some(pattern) = rule.pattern.strip_prefix("@/") {
            let Some(path) = name.strip_prefix(directory) else {
                return false;
            };
            (pattern, path)
        } else {
            (rule.pattern, name)
        };
        let Some((start, end)) = pattern.split_once(['#', '*']) else {
            return pattern == path;
        };
        path.strip_prefix(start)
            .and_then(|v| v.strip_suffix(end))
            .is_some_and(|v| {
                !v.is_empty()
                    && if pattern.contains('#') {
                        v.bytes().all(|b| b.is_ascii_digit())
                    } else {
                        !v.contains('/')
                    }
            })
    })
}

pub(super) fn root(format: &str, name: &str) -> Option<&'static str> {
    part(format, name).map(|p| p.root)
}

static NAMESPACES: LazyLock<BTreeMap<&str, &str>> = LazyLock::new(|| {
    include_str!("namespaces.txt")
        .lines()
        .map(|line| {
            let (prefix, uri) = line.split_once(' ').unwrap();
            (uri, prefix)
        })
        .collect()
});

// Tables use stable aliases. Source prefixes are never trusted.
fn qualified(ns: Option<&str>, name: &str) -> String {
    match ns {
        None => name.into(),
        Some(uri) => format!("{}:{name}", NAMESPACES.get(uri).unwrap_or(&"?")),
    }
}

type Vocabulary = BTreeMap<(&'static str, &'static str), BTreeSet<&'static str>>;
static VOCABULARY: LazyLock<Vocabulary> = LazyLock::new(|| {
    let mut root = "";
    let mut rules = Vocabulary::new();
    for line in include_str!("vocabulary.txt").lines() {
        if line.starts_with('[') {
            root = line.trim_matches(['[', ']']);
            continue;
        }
        let mut words = line.split_whitespace();
        if let Some(element) = words.next() {
            rules.insert((root, element), words.collect());
        }
    }
    rules
});

// Registered extension URIs can be declared without granting permission to
// use any element or attribute in those namespaces.
static DECLARATIONS: LazyLock<BTreeSet<&str>> = LazyLock::new(|| {
    include_str!("declarations.txt")
        .lines()
        .chain(NAMESPACES.keys().copied())
        .collect()
});

fn allowed(node: Node, root: &str) -> bool {
    if node.namespaces().any(|ns| !DECLARATIONS.contains(ns.uri())) {
        return false;
    }
    let tag = node.tag_name();
    if tag
        .namespace()
        .is_none_or(|ns| !NAMESPACES.contains_key(ns))
    {
        return false;
    }
    let root = if root.starts_with('*') { "*" } else { root };
    let element = qualified(tag.namespace(), tag.name());
    // VML shape types reference local definitions. Do not accept a
    // linked shape or a URL in the fallback style.
    if tag.namespace() == Some("urn:schemas-microsoft-com:vml") {
        if tag.name() == "shape"
            && node.attribute("type").is_some_and(|v| {
                !v.strip_prefix('#').is_some_and(|id| {
                    !id.is_empty()
                        && id
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                })
            })
        {
            return false;
        }
        if let Some(style) = node.attribute("style") {
            let lower = style.to_ascii_lowercase();
            if lower.contains("url(")
                || lower.contains("file:")
                || lower.contains("://")
                || lower.contains('\\')
            {
                return false;
            }
        }
    }
    if element == "w:docPart"
        && node.attributes().next().is_some()
        && !node
            .parent_element()
            .is_some_and(|p| p.has_tag_name((tag.namespace().unwrap(), "placeholder")))
    {
        return false;
    }
    // The chart tracking switches are booleans, never free-form identifiers.
    if matches!(
        element.as_str(),
        "w15:chartTrackingRefBased" | "p15:chartTrackingRefBased" | "x15:workbookPr"
    ) && node
        .attributes()
        .any(|a| !matches!(a.value(), "1" | "0" | "true" | "false" | "on" | "off"))
    {
        return false;
    }
    VOCABULARY.get(&(root, &element)).is_some_and(|attrs| {
        node.attributes()
            .all(|a| attrs.contains(qualified(a.namespace(), a.name()).as_str()))
    })
}

fn bibliography(root: Node) -> bool {
    fn content(n: &Node) -> bool {
        !n.is_text() || !n.text().unwrap_or("").trim().is_empty()
    }
    if root.tag_name().name() == "Sources" {
        return !root.has_children();
    }
    const DS: &str = "http://schemas.openxmlformats.org/officeDocument/2006/customXml";
    root.attribute((DS, "itemID"))
        .is_some_and(|id| uuid::Uuid::try_parse(id).is_ok())
        && root.children().filter(content).all(|refs| {
            refs.has_tag_name((DS, "schemaRefs"))
                && refs.children().filter(content).all(|r| {
                    r.has_tag_name((DS, "schemaRef"))
                        && !r.has_children()
                        && r.attribute((DS, "uri")) == Some(BIB)
                })
        })
}

pub(super) fn resolve(source: &str, target: &str) -> Option<String> {
    let (base, relative) = match target.strip_prefix('/') {
        Some(path) => ("", path),
        None => (source.rsplit_once('/').map_or("", |(base, _)| base), target),
    };
    let mut components: Vec<_> = base.split('/').filter(|s| !s.is_empty()).collect();
    for seg in relative.split('/') {
        match seg {
            "" => return None,
            ".." => {
                components.pop()?;
            }
            "." => {}
            _ if seg.contains([':', '#', '?', '%', '\\']) => return None,
            _ => components.push(seg),
        }
    }
    Some(components.join("/"))
}

pub(super) fn source_of(name: &str) -> Option<String> {
    if name == "_rels/.rels" {
        return Some(String::new());
    }
    let (base, leaf) = name.strip_suffix(".rels")?.rsplit_once("/_rels/")?;
    if leaf.contains('/') || leaf.is_empty() {
        return None;
    }
    Some(format!("{base}/{leaf}"))
}

#[derive(Default)]
struct Package {
    defaults: BTreeMap<String, String>,
    overrides: BTreeMap<String, String>,
    links: BTreeMap<String, Vec<String>>,
}

impl Package {
    fn content_type(&mut self, n: Node, files: &Files, report: &mut Report) {
        let mime = n.attribute("ContentType").unwrap_or("");
        let valid = match n.tag_name().name() {
            "Default" => n.attribute("Extension").is_some_and(|ext| {
                let ext = ext.to_ascii_lowercase();
                matches!(
                    (ext.as_str(), mime),
                    ("rels", REL_TYPE)
                        | ("xml", "application/xml")
                        | ("jpeg" | "jpg", "image/jpeg")
                        | ("png", "image/png")
                        | ("wmf", "image/x-wmf")
                        | ("emf", "image/x-emf")
                        | ("bin", "application/vnd.openxmlformats-officedocument.spreadsheetml.printerSettings"
                            | "application/vnd.openxmlformats-officedocument.presentationml.printerSettings"
                            | "application/vnd.openxmlformats-officedocument.wordprocessingml.printerSettings")
                ) && self.defaults.insert(ext, mime.into()).is_none()
            }),
            "Override" => n
                .attribute("PartName")
                .and_then(|p| p.strip_prefix('/'))
                .is_some_and(|path| {
                    path != TYPES
                        && files.contains_key(path)
                        && self.overrides.insert(path.into(), mime.into()).is_none()
                }),
            _ => false,
        };
        if !valid {
            report.refuse("unchecked");
        }
        explain_type(mime, report);
    }

    fn relationship(&mut self, source: &str, n: Node, files: &Files, report: &mut Report) {
        let target = n.attribute("Target").unwrap_or("");
        let ty = n.attribute("Type").unwrap_or("");
        explain_type(ty, report);
        if n.attribute("TargetMode") == Some("External") {
            external(target, report);
            if ty.strip_prefix(REL) != Some("hyperlink") {
                report.refuse("unchecked");
            }
            return;
        }
        let Some(path) = resolve(source, target) else {
            report.refuse("unchecked");
            report.refuse("local_path");
            return;
        };
        if ty.ends_with("-properties") && !path.starts_with("docProps/") {
            report.refuse("unknown_properties");
        }
        let valid = part(report.format, &path).is_some_and(|p| {
            p.relation == ty
                && (path != "word/glossary/document.xml" || source == "word/document.xml")
                && (!path.starts_with("word/glossary/")
                    || path == "word/glossary/document.xml"
                    || source == "word/glossary/document.xml")
                && (source.is_empty()
                    == (path.starts_with("docProps/")
                        || ty.strip_prefix(REL) == Some("officeDocument")))
                && (p.root != "ds:datastoreItem" || source == path.replace("itemProps", "item"))
                && (p.root != "b:Sources" || source == "word/document.xml")
        });
        if !valid
            || !files.contains_key(&path)
            || n.attribute("TargetMode").unwrap_or("Internal") != "Internal"
        {
            report.refuse("unchecked");
            return;
        }
        self.links.entry(source.into()).or_default().push(path);
    }

    fn check(&self, files: &Files, report: &mut Report) {
        let mut reached = BTreeSet::new();
        let mut queue = vec![""];
        while let Some(name) = queue.pop() {
            if reached.insert(name)
                && let Some(links) = self.links.get(name)
            {
                queue.extend(links.iter().map(String::as_str));
            }
        }
        if !reached.iter().any(|name| {
            part(report.format, name)
                .is_some_and(|p| p.relation.strip_prefix(REL) == Some("officeDocument"))
        }) {
            report.refuse("unchecked");
        }
        for name in files.keys().filter(|n| *n != TYPES) {
            let mime = self.overrides.get(name).or_else(|| {
                self.defaults
                    .get(&name.rsplit('.').next()?.to_ascii_lowercase())
            });
            let ok = if let Some(source) = source_of(name) {
                reached.contains(source.as_str()) && mime.is_some_and(|m| m == REL_TYPE)
            } else {
                reached.contains(name.as_str())
                    && part(report.format, name).is_some_and(|p| Some(&p.mime) == mime)
            };
            if !ok {
                report.refuse("unchecked");
            }
        }
    }
}

pub(super) fn inspect(files: &Files, report: &mut Report) -> Result<()> {
    if !files.contains_key(TYPES) || !files.contains_key("_rels/.rels") {
        return Err(Error::Invalid);
    }
    let mut package = Package::default();
    let mut relationships = BTreeSet::new();
    let mut references = BTreeSet::new();
    for (name, data) in files {
        let source = source_of(name);
        let root = if name == TYPES {
            "ct:Types"
        } else if source.is_some() {
            "rel:Relationships"
        } else if let Some(rule) = part(report.format, name) {
            rule.root
        } else {
            report.refuse("unchecked");
            explain_part(name, report);
            if !name.ends_with(".xml") {
                continue;
            }
            ""
        };
        if matches!(root, "thumbnail" | "printer") {
            continue;
        }
        if matches!(root, "jpeg" | "png") {
            raster::embedded(data, root, report);
            continue;
        }
        let Some(doc) = std::str::from_utf8(data)
            .ok()
            .and_then(|text| Document::parse(text).ok())
        else {
            report.refuse("unchecked");
            continue;
        };
        let top = doc.root_element();
        if qualified(top.tag_name().namespace(), top.tag_name().name())
            != root.trim_start_matches('*')
            || matches!(root, "b:Sources" | "ds:datastoreItem") && !bibliography(top)
        {
            report.refuse("unchecked");
        }
        let props = matches!(
            root,
            "cp:coreProperties" | "app:Properties" | "custom:Properties"
        );
        let mut ids = BTreeSet::new();
        for n in doc.descendants() {
            let text_allowed = root.starts_with('*') || (props && n.parent() != Some(top));
            if n.is_comment()
                || n.is_pi()
                || (n.is_text() && !text_allowed && !n.text().unwrap_or("").trim().is_empty())
            {
                report.refuse("unchecked");
            }
            if !n.is_element() {
                continue;
            }
            if !allowed(n, root) {
                report.refuse("unchecked");
            }
            super::identifiers::inspect(n, root, report);
            let tag = n.tag_name().name();
            if n != top
                && (source.is_some() || name == TYPES)
                && (n.parent() != Some(top) || n.has_children())
            {
                report.refuse("unchecked");
            }
            if let Some(source) = &source {
                if n != top {
                    if tag != "Relationship"
                        || !n
                            .attribute("Id")
                            .is_some_and(|id| !id.is_empty() && ids.insert(id))
                    {
                        report.refuse("unchecked");
                    }
                    if let Some(id) = n.attribute("Id") {
                        relationships.insert((source.clone(), id.to_owned()));
                    }
                    package.relationship(source, n, files, report);
                }
            } else if name == TYPES {
                if n != top {
                    package.content_type(n, files, report);
                }
            } else if props {
                if n.parent() == Some(top) {
                    report.field(property(tag));
                }
            } else {
                for attr in n.attributes() {
                    if attr.namespace() == Some(REL.trim_end_matches('/')) {
                        references.insert((name.clone(), attr.value().to_owned()));
                    }
                }
                explain_element(n, report);
            }
        }
    }
    if !references.is_subset(&relationships) {
        report.refuse("unchecked");
    }
    package.check(files, report);
    Ok(())
}

fn explain_type(value: &str, report: &mut Report) {
    let lower = value.to_ascii_lowercase();
    for (needle, reason) in [
        ("signature", "signed"),
        ("comment", "comments"),
        ("revision", "tracked_changes"),
        ("people", "people"),
    ] {
        if lower.contains(needle) {
            report.refuse(reason);
        }
    }
}

fn explain_part(name: &str, report: &mut Report) {
    let name = name.to_ascii_lowercase();
    explain_type(&name, report);
    if name == "ppt/authors.xml" {
        report.refuse("people");
    }
    if name.contains("/persons/") {
        report.refuse("comments");
    }
    if name.contains("trackedchange") {
        report.refuse("tracked_changes");
    }
    if name.contains("encrypt") {
        report.refuse("encrypted");
    }
    if name.starts_with("docprops/") {
        report.refuse("unknown_properties");
    }
}

// Word files can bind the same namespace to different prefixes.
fn word_attribute(node: roxmltree::Node<'_, '_>, name: &str) -> bool {
    [
        "http://schemas.openxmlformats.org/wordprocessingml/2006/main",
        "http://purl.oclc.org/ooxml/wordprocessingml/main",
    ]
    .iter()
    .any(|&ns| node.has_attribute((ns, name)))
}

fn explain_element(node: Node, report: &mut Report) {
    let name = node.tag_name();
    let tag = name.name();
    let namespace = name.namespace().unwrap_or_default();
    let word = matches!(
        namespace,
        "http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            | "http://purl.oclc.org/ooxml/wordprocessingml/main"
            | "http://schemas.microsoft.com/office/word/2010/wordml"
    );
    let sheet = namespace == "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    let slides = namespace == "http://schemas.openxmlformats.org/presentationml/2006/main";

    if matches!(
        (namespace, tag),
        (
            "http://schemas.microsoft.com/office/word/2012/wordml",
            "person" | "presenceInfo"
        ) | (
            "http://schemas.microsoft.com/office/powerpoint/2018/8/main",
            "authorLst" | "author"
        ) | (
            "http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments",
            "person"
        )
    ) || (word && tag == "permStart" && (word_attribute(node, "ed") || node.has_attribute("ed")))
        || (sheet
            && match tag {
                "pivotCacheDefinition" => node.has_attribute("refreshedBy"),
                "fileSharing" => node.has_attribute("userName"),
                "customWorkbookView" => node.has_attribute("name"),
                _ => false,
            })
    {
        report.refuse("people");
    }

    if word && matches!(tag, "mailMerge" | "docVars") {
        report.refuse("unchecked");
    }
    if ((word || sheet || slides) && tag.starts_with("comment"))
        || (slides && matches!(tag, "cm" | "cmLst" | "cmAuthor" | "cmAuthorLst"))
        || (sheet && matches!(tag, "author" | "authors"))
        || node.has_tag_name((
            "http://schemas.microsoft.com/office/spreadsheetml/2018/threadedcomments",
            "threadedComment",
        ))
    {
        report.refuse("comments");
    }

    let revision = matches!(
        tag,
        "ins"
            | "del"
            | "delText"
            | "delInstrText"
            | "conflictIns"
            | "conflictDel"
            | "moveFrom"
            | "moveTo"
            | "trackRevisions"
            | "revision"
            | "cellIns"
            | "cellDel"
            | "cellMerge"
    ) || tag.ends_with("Change")
        || (tag.starts_with("customXml")
            && (tag.ends_with("RangeStart") || tag.ends_with("RangeEnd")))
        || tag.starts_with("moveFromRange")
        || tag.starts_with("moveToRange");
    if ((word || sheet) && revision) || (report.format == "docx" && word_attribute(node, "author"))
    {
        report.refuse("tracked_changes");
    }
    if node.has_tag_name(("http://www.w3.org/2000/09/xmldsig#", "Signature")) {
        report.refuse("signed");
    }
    let locked = sheet
        && tag == "workbookProtection"
        && node.attributes().any(|attr| {
            !matches!(
                attr.name(),
                "lockStructure" | "lockRevision" | "lockWindows"
            ) || !matches!(attr.value(), "0" | "false")
        });
    if locked
        || (slides && tag == "modifyVerifier")
        || (word && matches!(tag, "writeProtection" | "documentProtection"))
        || node.has_tag_name((
            "http://schemas.microsoft.com/office/2006/encryption",
            "encryptedData",
        ))
    {
        report.refuse("protected");
    }
}

fn property(tag: &str) -> &'static str {
    match tag {
        "creator" => "author",
        "lastModifiedBy" => "last_modified_by",
        "title" => "title",
        "subject" => "subject",
        "keywords" => "keywords",
        "description" => "description",
        "created" => "created",
        "modified" => "modified",
        "Company" => "company",
        "Manager" => "manager",
        "Application" => "application",
        "property" => "custom_property",
        _ => "other_property",
    }
}
