//! Parse the proposal files only. Raw messages and summary prose cannot
//! contribute a destination, change a filename or authorize an action.
use super::*;
use serde_norway::Value as Yaml;
use std::collections::BTreeMap;
use unicode_normalization::UnicodeNormalization;

/// The names of the failed rules, sorted. Names only: a report must never
/// repeat text from the summary.
pub(super) fn summary_problems(bytes: &[u8]) -> Vec<&'static str> {
    // A byte that is not UTF-8 spoils only the part that holds it.
    let (text, whole) = match std::str::from_utf8(bytes) {
        Ok(text) => (text, true),
        Err(e) => {
            let start = std::str::from_utf8(&bytes[..e.valid_up_to()]);
            (start.unwrap_or_default(), false)
        }
    };
    let text = text.replace("\r\n", "\n");
    let parts = text
        .strip_prefix("---\n")
        .and_then(|rest| {
            // A file can end right after the closing fence. Its body is empty.
            // A fence right after the first one closes an empty block instead.
            let closed = whole && !rest.starts_with("---\n");
            let end = || Some((rest.strip_suffix("\n---").filter(|_| closed)?, ""));
            rest.split_once("\n---\n").or_else(end)
        })
        .and_then(|(fields, body)| Some((serde_norway::from_str::<Yaml>(fields).ok()?, body)))
        .filter(|(doc, _)| doc.is_mapping());
    let Some((doc, body)) = parts else {
        return vec!["frontmatter"];
    };
    let value = |k: &str| doc[k].as_str().unwrap_or("").trim();
    let description = value("description");
    let received = value("received");
    [
        (
            "description",
            (10..=200).contains(&description.chars().count()) && description != value("title"),
        ),
        (
            "domain",
            matches!(
                value("domain"),
                "research" | "projects" | "teaching" | "operations" | "people" | "ai-practice"
            ),
        ),
        ("entities", doc["entities"].is_sequence()),
        ("keywords", doc["keywords"].is_sequence()),
        ("project", !value("project").is_empty()),
        (
            "received",
            chrono::NaiveDate::parse_from_str(received, "%Y-%m-%d")
                .is_ok_and(|d| d.to_string() == received),
        ),
        ("sections", whole && valid_sections(body)),
        ("source", !value("source").is_empty()),
        ("title", !value("title").is_empty()),
        (
            "topics",
            doc["topics"].as_sequence().is_some_and(|list| {
                !list.is_empty()
                    && list.iter().all(|v| {
                        v.as_str()
                            .and_then(|s| s.strip_prefix("[[")?.strip_suffix("]]"))
                            .is_some_and(|s| !s.trim().is_empty())
                    })
            }),
        ),
        (
            "type",
            matches!(
                value("type"),
                "regulation"
                    | "report"
                    | "plan"
                    | "proposal"
                    | "memo"
                    | "guide"
                    | "form"
                    | "presentation"
                    | "letter"
                    | "data"
                    | "transcript"
                    | "message"
            ),
        ),
    ]
    .into_iter()
    .filter_map(|(name, ok)| (!ok).then_some(name))
    .collect()
}

fn valid_sections(body: &str) -> bool {
    let mut section = 0;
    let mut nonempty = false;
    for line in body.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line.starts_with('#') {
            if ["## 요약", "## 핵심", "## 실행"].get(section) != Some(&line)
                || (section > 0 && !nonempty)
            {
                return false;
            }
            section += 1;
            nonempty = false;
        } else if section == 0 {
            return false;
        } else {
            nonempty = true;
        }
    }
    section == 3
}

fn bare(text: &str) -> &str {
    let text = text.trim();
    text.strip_prefix('`')
        .and_then(|t| t.strip_suffix('`'))
        .unwrap_or(text)
        .trim()
}

pub(super) struct Route {
    pub destination: String,
    pub classification: String,
    pub confidence: String,
    pub project: String,
    names: BTreeMap<String, String>,
}

/// Directories that other tools own. Filing never creates or enters one.
fn protected(name: &str) -> bool {
    matches!(
        super::destination::folded(name).as_str(),
        "_meta" | "vault" | "node_modules"
    )
}

impl Route {
    pub fn parse(bytes: &[u8], problems: &mut Vec<&'static str>) -> Self {
        let text = std::str::from_utf8(bytes).unwrap_or_default();
        let mut fields = BTreeMap::new();
        let mut names = BTreeMap::new();
        let mut block = false;
        let mut seen = false;
        for line in text.lines() {
            if line.starts_with("## ") {
                block = !seen && line.to_ascii_lowercase().starts_with("## destination");
                seen |= block;
                continue;
            }
            let Some((key, raw)) = line
                .trim()
                .strip_prefix(['-', '*'])
                .and_then(|l| l.split_once(':'))
            else {
                continue;
            };
            let key = key.trim().to_ascii_lowercase();
            // A legacy hold can be written outside the block. It may stop
            // filing, but cannot supply a destination or approve a change.
            if !block {
                let value = bare(raw).to_ascii_lowercase();
                match key.as_str() {
                    "classification" if matches!(value.as_str(), "noise" | "ideation") => {
                        problems.push("handoff")
                    }
                    "disposition" if !matches!(value.as_str(), "" | "route") => {
                        problems.push("handoff")
                    }
                    "requires_confirmation" if !matches!(value.as_str(), "false" | "no" | "0") => {
                        problems.push("confirmation_required")
                    }
                    "recommendedaction" | "recommended_action" | "action" if value == "handoff" => {
                        problems.push("handoff")
                    }
                    _ => (),
                }
                continue;
            }
            if key == "filed_as" {
                let Some((from, to)) = raw.split_once("->").or_else(|| raw.split_once('→'))
                else {
                    problems.push("invalid_rename");
                    continue;
                };
                let from = bare(from).nfc().collect::<String>();
                let to = bare(to);
                let mut parts = from.split('/');
                if !parts.by_ref().take(2).all(safe_leaf)
                    || parts.next().is_some()
                    || !safe_leaf(to)
                    || !to.is_ascii()
                    || to.contains(' ')
                    || names.insert(from, to.to_owned()).is_some()
                {
                    problems.push("invalid_rename");
                }
            } else {
                fields.entry(key).or_insert_with(|| bare(raw));
            }
        }
        let get = |k: &str| fields.get(k).copied().unwrap_or("");
        let destination = get("destination").trim_end_matches('/');
        if !seen || get("project").is_empty() || get("rationale").is_empty() {
            problems.push("invalid_route");
        }
        if destination.is_empty() || destination == "null" {
            problems.push("no_destination");
        } else if destination.contains("  ")
            || destination.contains(" (")
            || destination.contains('`')
        {
            problems.push("destination_caveat");
        } else if !destination.contains('/')
            || destination.starts_with('~')
            || destination
                .split('/')
                .any(|name| !safe_leaf(name) || protected(name))
        {
            problems.push("unsafe_destination");
        }
        match get("classification") {
            "action" | "schedule" | "info" => (),
            "noise" => problems.push("noise"),
            "ideation" => problems.push("handoff"),
            _ => problems.push("invalid_classification"),
        }
        if !matches!(get("disposition"), "" | "route")
            || ["recommendedaction", "recommended_action", "action"]
                .iter()
                .any(|k| get(k).eq_ignore_ascii_case("handoff"))
        {
            problems.push("handoff");
        }
        if !matches!(get("requires_confirmation"), "" | "false" | "no" | "0") {
            problems.push("confirmation_required");
        }
        match get("confidence") {
            "high" | "medium" => (),
            "low" => problems.push("low_confidence"),
            _ => problems.push("invalid_confidence"),
        }
        Self {
            destination: destination.into(),
            classification: get("classification").into(),
            confidence: get("confidence").into(),
            project: get("project").into(),
            names,
        }
    }

    pub fn copies(
        &mut self,
        item: &Manifest,
        raw: &str,
        problems: &mut Vec<&'static str>,
    ) -> std::result::Result<Vec<Copy>, &'static str> {
        const INVALID: &str = "invalid_files";
        let rows = item.data()["files"].as_sequence().ok_or(INVALID)?;
        if rows.is_empty()
            || rows.len() > 256
            || rows
                .iter()
                .filter(|r| r["role"].as_str() == Some("primary"))
                .count()
                != 1
        {
            return Err(INVALID);
        }
        let earlier = problems.len();
        let mut files = Vec::new();
        // Each folder keeps one spelling and gets one name at the destination.
        let mut folders = BTreeMap::new();
        let mut sources = BTreeSet::new();
        let mut twins = false;
        for row in rows {
            let from = row["path"]
                .as_str()
                .and_then(|s| s.strip_prefix(raw)?.strip_prefix('/'))
                .filter(|s| s.split('/').all(safe_leaf))
                .ok_or(INVALID)?;
            let hash = row["sha256"].as_str().ok_or(INVALID)?;
            if !matches!(
                row["role"].as_str(),
                Some("primary" | "attachment" | "sidecar" | "metadata" | "preview" | "transcript")
            ) {
                return Err(INVALID);
            }
            let (folder, name) = from
                .split_once('/')
                .map_or((None, from), |(folder, name)| (Some(folder), name));
            if name.contains('/') {
                return Err("nested_too_deep");
            }
            let source = from.nfc().collect::<String>();
            let mut to = self
                .names
                .remove(&source)
                .unwrap_or_else(|| name.to_owned());
            twins |= !sources.insert(source);
            let ext = name
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase());
            let tracked = matches!(ext.as_deref(), Some("md" | "txt" | "svg"));
            if to != name && to.rsplit_once('.').map(|(_, ext)| ext.to_ascii_lowercase()) != ext {
                problems.push("invalid_rename");
            }
            if let Some(folder) = folder {
                let source = folder.nfc().collect::<String>();
                let (spelling, target) = folders.entry(source.clone()).or_insert_with(|| {
                    let target = self.names.remove(&source);
                    (folder, target.unwrap_or_else(|| folder.to_owned()))
                });
                if *spelling != folder {
                    problems.truncate(earlier);
                    return Err(INVALID);
                }
                if protected(target) {
                    problems.push("unsafe_destination");
                }
                to = format!("{target}/{to}");
            }
            if tracked && !to.is_ascii() {
                problems.push("missing_rename");
            }
            files.push(Copy {
                from: from.to_owned(),
                to,
                sha256: hash.into(),
            });
        }
        // A rename row could mean either of two names that differ only in
        // Unicode form, so no rename row can solve the problems found above.
        // Flat items keep the behaviour of release 0.1.6.
        if !folders.is_empty() && (twins || folders.keys().any(|name| sources.contains(name))) {
            problems.truncate(earlier);
            return Err(INVALID);
        }
        if !self.names.is_empty() {
            problems.push("unknown_rename_source");
        }
        Ok(files)
    }
}

#[cfg(test)]
#[test]
fn a_protected_name_is_known_in_every_spelling_the_disk_opens() {
    for name in ["_META", "Vault", "node_modules", "node_moduleſ"] {
        assert!(protected(name), "{name}");
    }
    assert!(!protected("modules"));
}
