use crate::model::{Correction, Session, Version};
use crate::{
    Error, MAX_BYTES, Metadata, Result, SESSIONS, Store, Suggestion, encode, hash, now, safe_id,
    write_json,
};
use std::fs;

/// Host boundary, never deserialized from a request. A trusted human surface
/// must attest the exact session, revision and action. The CLI has no verifier.
pub enum Context<'a> {
    Agent,
    Human(&'a dyn Fn(&str, &str, &Review) -> bool),
}

pub enum Review {
    Decide {
        suggestion_id: String,
        decision: Decision,
    },
    Confirm {
        participants_reviewed: bool,
        note_reviewed: bool,
    },
}

pub enum Decision {
    Accept,
    Reject,
    Uncertain,
    Edit(String),
}

fn unique(text: &str, passage: &str) -> bool {
    !passage.is_empty()
        && text
            .find(passage)
            .is_some_and(|at| text.rfind(passage) == Some(at))
}

fn check(session: &Session, s: &Suggestion) -> Result<()> {
    // Errors here describe the request, never the stored session.
    let source = session
        .draft
        .source(&s.source_id)
        .map_err(|_| Error::Request)?;
    if session.revision != s.base_revision || hash(source.text.as_bytes()) != s.base_text_hash {
        return Err(Error::Conflict);
    }
    safe_id(&s.id).map_err(|_| Error::Request)?;
    if s.reason.trim().is_empty()
        || s.category.trim().is_empty()
        || !unique(&source.text, &s.before)
        || session.draft.suggestions.iter().any(|old| old.id == s.id)
    {
        return Err(Error::Request);
    }
    Ok(())
}

impl Store {
    pub fn suggest(&self, id: &str, suggestion: Suggestion) -> Result<Metadata> {
        // A rejected legacy request should not even initialize the lock file.
        check(&self.load(id)?, &suggestion)?;
        let _lock = self.lock()?;
        let mut session = self.load(id)?;
        check(&session, &suggestion)?;
        let expected = session.revision.clone();
        let context_hash = Some(session.draft.context_hash()?);
        session.draft.suggestions.push(Correction {
            id: suggestion.id,
            source_id: suggestion.source_id,
            before: suggestion.before,
            after: suggestion.after,
            reason: suggestion.reason,
            category: suggestion.category,
            evidence: suggestion.evidence,
            status: "pending".into(),
            required: suggestion.required,
            base_revision: suggestion.base_revision,
            run_id: suggestion.run_id,
            base_text_hash: Some(suggestion.base_text_hash),
            evidence_source_id: suggestion.evidence_source_id,
            evidence_quote: suggestion.evidence_quote,
            context_hash,
            extra: Default::default(),
        });
        session.confirmed_version_id = None;
        session.draft.note_reviewed = false;
        self.save(session, &expected)
    }

    pub fn review(
        &self,
        id: &str,
        revision: &str,
        review: Review,
        context: Context<'_>,
    ) -> Result<Metadata> {
        let Context::Human(authorize) = context else {
            return Err(Error::HumanOnly);
        };
        if !authorize(id, revision, &review) {
            return Err(Error::HumanOnly);
        }
        if self.load(id)?.revision != revision {
            return Err(Error::Conflict);
        }
        let _lock = self.lock()?;
        let mut session = self.load(id)?;
        if session.revision != revision {
            return Err(Error::Conflict);
        }
        match review {
            Review::Decide {
                suggestion_id,
                decision,
            } => {
                decide(&mut session, &suggestion_id, decision)?;
            }
            Review::Confirm {
                participants_reviewed,
                note_reviewed,
            } => {
                let draft = &mut session.draft;
                if !participants_reviewed
                    || !note_reviewed
                    || draft.sources.iter().all(|s| s.text.trim().is_empty())
                    || draft.participants.iter().any(|p| p.name.trim().is_empty())
                    || draft
                        .suggestions
                        .iter()
                        .any(|s| s.required && s.status == "pending")
                {
                    return Err(Error::Unreviewed);
                }
                if session.confirmed_version_id.is_some() {
                    return Ok(session.metadata());
                }
                draft.participants_reviewed = true;
                draft.note_reviewed = true;
                let version = self.checkpoint(&session)?;
                session.confirmed_version_id = Some(version.id.clone());
                session.versions.push(version);
            }
        }
        self.save(session, revision)
    }

    // As in the desktop store, a retry after publishing just the checkpoint
    // finds the same immutable file and must verify it before linking it.
    fn checkpoint(&self, session: &Session) -> Result<Version> {
        let reason = "Review confirmed";
        let content_hash = hash(&encode(&session.draft)?);
        let id = hash(format!("{}\n{content_hash}\n{reason}", session.revision).as_bytes());
        let path = self.checked(format!("{SESSIONS}/{}/revisions/{id}.json", session.id))?;
        if path.try_exists()? {
            let saved: Version = crate::read_json(&path)?;
            if saved.id != id
                || saved.revision != session.revision
                || saved.reason != reason
                || saved.draft != session.draft
                || saved.content_hash != content_hash
            {
                return Err(Error::Conflict);
            }
            return Ok(saved);
        }
        let version = Version {
            id,
            revision: session.revision.clone(),
            reason: reason.into(),
            created_at: now(),
            actor: "user".into(),
            draft: session.draft.clone(),
            content_hash,
            extra: Default::default(),
        };
        fs::create_dir_all(path.parent().ok_or(Error::Invalid)?)?;
        write_json(&path, &version, true)?;
        Ok(version)
    }
}

fn decide(session: &mut Session, id: &str, decision: Decision) -> Result<()> {
    let draft = &mut session.draft;
    let idx = draft
        .suggestions
        .iter()
        .position(|s| s.id == id && s.status == "pending")
        .ok_or(Error::Conflict)?;
    let suggestion = &draft.suggestions[idx];
    let (status, replacement) = match decision {
        Decision::Reject => ("rejected", None),
        Decision::Uncertain => ("uncertain", None),
        Decision::Accept => ("accepted", Some(suggestion.after.clone())),
        Decision::Edit(text) => ("edited", Some(text)),
    };
    if let Some(after) = replacement {
        let previous = draft.context_hash()?;
        if suggestion.context_hash.as_ref() != Some(&previous) {
            return Err(Error::Conflict);
        }
        let source = draft
            .sources
            .iter_mut()
            .find(|s| s.id == suggestion.source_id)
            .ok_or(Error::Invalid)?;
        if !unique(&source.text, &suggestion.before) {
            return Err(Error::Conflict);
        }
        let text = source.text.replacen(&suggestion.before, &after, 1);
        if text.len() > MAX_BYTES {
            return Err(Error::Limit);
        }
        source.text = text;
        draft.suggestions[idx].after = after;
        let next = draft.context_hash()?;
        for item in &mut draft.suggestions {
            if item.id != id
                && item.status == "pending"
                && item.context_hash.as_ref() == Some(&previous)
            {
                item.context_hash = Some(next.clone());
            }
        }
    }
    draft.suggestions[idx].status = status.into();
    draft.note_reviewed = false;
    session.confirmed_version_id = None;
    Ok(())
}
