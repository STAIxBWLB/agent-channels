//! Field order matters. The desktop hashes pretty-printed draft bytes.
use crate::{Error, Result, encode, hash};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

type Extensions = BTreeMap<String, Value>;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Session {
    pub id: String,
    pub revision: String,
    pub created_at: String,
    pub updated_at: String,
    pub draft: Draft,
    pub versions: Vec<Version>,
    pub confirmed_version_id: Option<String>,
    pub output_links: Vec<String>,
    #[serde(flatten)]
    pub extra: Extensions,
}

#[derive(Deserialize, Serialize, Default, Clone, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Draft {
    pub title: Option<String>,
    pub date: Option<String>,
    pub provider: Option<String>,
    pub context: Option<String>,
    pub sources: Vec<Source>,
    pub participants: Vec<Participant>,
    pub findings: Vec<Value>,
    pub suggestions: Vec<Correction>,
    pub participants_reviewed: bool,
    pub note_reviewed: bool,
    #[serde(flatten)]
    pub extra: Extensions,
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Participant {
    pub id: String,
    pub name: String,
    affiliation: Option<String>,
    title: Option<String>,
    role: Option<String>,
    #[serde(default)]
    speaker_labels: Vec<String>,
    pub attendance: String,
    pub status: String,
    reference: Option<String>,
    #[serde(flatten)]
    extra: Extensions,
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Source {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub original_text: String,
    pub text: String,
    pub original_hash: String,
    pub imported_at: Option<String>,
    pub original_path: Option<String>,
    #[serde(flatten)]
    pub extra: Extensions,
}

#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Correction {
    pub id: String,
    pub source_id: String,
    pub before: String,
    pub after: String,
    pub reason: String,
    pub category: String,
    pub evidence: String,
    pub status: String,
    pub required: bool,
    pub base_revision: String,
    pub run_id: Option<String>,
    pub base_text_hash: Option<String>,
    pub evidence_source_id: Option<String>,
    pub evidence_quote: Option<String>,
    pub context_hash: Option<String>,
    #[serde(flatten)]
    pub extra: Extensions,
}

// The untrusted wire format cannot supply status, contextHash or review flags.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Suggestion {
    pub id: String,
    #[serde(alias = "source_id")]
    pub source_id: String,
    pub before: String,
    pub after: String,
    pub reason: String,
    pub category: String,
    pub evidence: String,
    pub required: bool,
    #[serde(alias = "base_revision")]
    pub base_revision: String,
    #[serde(alias = "base_text_hash")]
    pub base_text_hash: String,
    pub run_id: Option<String>,
    pub evidence_source_id: Option<String>,
    pub evidence_quote: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Version {
    pub id: String,
    pub revision: String,
    pub reason: String,
    pub created_at: String,
    pub actor: String,
    pub draft: Draft,
    pub content_hash: String,
    #[serde(flatten)]
    pub extra: Extensions,
}

#[derive(Deserialize)]
pub(crate) struct Example {
    pub enabled: bool,
    pub before: String,
    pub after: String,
    pub reason: String,
    pub scope: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    pub id: String,
    pub revision: String,
    pub sources: Vec<SourceInfo>,
    pub pending: usize,
    pub versions: usize,
    pub confirmed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: String,
    pub text_hash: String,
}

impl Session {
    pub fn metadata(&self) -> Metadata {
        Metadata {
            id: self.id.clone(),
            revision: self.revision.clone(),
            sources: self
                .draft
                .sources
                .iter()
                .map(|s| SourceInfo {
                    id: s.id.clone(),
                    text_hash: hash(s.text.as_bytes()),
                })
                .collect(),
            pending: self
                .draft
                .suggestions
                .iter()
                .filter(|s| s.status == "pending")
                .count(),
            versions: self.versions.len(),
            confirmed: self.confirmed_version_id.is_some(),
        }
    }
}

impl Draft {
    pub fn context_hash(&self) -> Result<String> {
        Ok(hash(&encode(&serde_json::json!({
            "title": self.title, "date": self.date, "provider": self.provider,
            "context": self.context, "participants": self.participants,
            "sources": self.sources.iter().map(|s| (&s.id, &s.text)).collect::<Vec<_>>(),
        }))?))
    }

    pub fn source(&self, id: &str) -> Result<&Source> {
        self.sources
            .iter()
            .find(|s| s.id == id)
            .ok_or(Error::Invalid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_encoding_preserves_session_and_checkpoint_bytes() {
        let bytes = include_bytes!("../../../tests/fixtures/meeting/state.json");
        let session: Session = serde_json::from_slice(bytes).unwrap();
        assert!(encode(&session).unwrap() == bytes);
        let version = include_bytes!("../../../tests/fixtures/meeting/version.json");
        assert!(encode(&session.versions[0]).unwrap() == version);
    }
}
