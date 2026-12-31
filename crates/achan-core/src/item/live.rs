//! The switch for filing in a real inbox, the claims of other tools and the
//! report on both. The switch is a scope guard. It never proves approval.
use super::*;
use crate::workspace::relative;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Switch {
    Off,
    Live,
    Unknown,
}

impl Switch {
    pub(crate) fn parse(value: Option<&serde_norway::Value>) -> Self {
        use serde_norway::Value as Yaml;
        match value {
            None | Some(Yaml::Null | Yaml::Bool(false)) => Self::Off,
            Some(Yaml::String(text)) if matches!(text.as_str(), "" | "off") => Self::Off,
            Some(Yaml::String(text)) if text == "live" => Self::Live,
            _ => Self::Unknown,
        }
    }
}

/// Counts only. No item ID, name or path. `None` means it cannot be read.
#[derive(Serialize)]
pub struct FilingReport {
    pub switch: &'static str,
    pub unfinished: Option<usize>,
    pub foreign_routes: Option<ForeignRoutes>,
}

/// `route` rows that achan did not write.
#[derive(Serialize)]
pub struct ForeignRoutes {
    pub total: usize,
    pub after_first_achan: usize,
}

fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn found(path: &Path) -> bool {
    !matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound)
}

impl Workspace {
    fn switch_conflict(&self) -> bool {
        self.filing == Switch::Live && found(&self.base.join(".achan-filing"))
    }

    /// Why this workspace refuses to file now, or `None` when it may.
    pub(super) fn filing_refusal(&self) -> Option<Value> {
        if self.switch_conflict() {
            return Some(report(
                false,
                "switch_conflict",
                "Live filing is on in a workspace that is marked as synthetic.",
                "Turn off inbox.filing in the rehearsal copy, or file in the real workspace.",
            ));
        }
        if self.filing == Switch::Live {
            return (!self.settings_unchanged()).then(|| {
                report(
                    false,
                    "settings_changed",
                    "The workspace settings changed, so filing stopped.",
                    "Keep published copies. Resume with the approved fingerprint after restoring the settings, or review a new plan.",
                )
            });
        }
        self.require_synthetic().is_err().then(|| {
            report(
                false,
                "synthetic_required",
                "Filing is disabled outside marked synthetic workspaces or settings changed.",
                "Use a separate marked rehearsal copy and review a new plan.",
            )
        })
    }

    pub(super) fn require_filing(&self) -> Result<()> {
        match self.filing_refusal() {
            None => Ok(()),
            Some(_) => Err(Error::Config),
        }
    }

    /// The problem code when another tool may be working on this item.
    pub(super) fn claim_problem(&self, id: &str) -> Option<&'static str> {
        match self.claimed(id) {
            Ok(false) => None,
            Ok(true) => Some("claimed"),
            Err(_) => Some("claims_unreadable"),
        }
    }

    fn claimed(&self, id: &str) -> Result<bool> {
        if !relative(&self.claims) {
            return Err(Error::Config);
        }
        let dir = self.root.join(&self.claims);
        check_path(&dir)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        let mut claimed = false;
        for entry in entries {
            let path = entry?.path();
            if path.extension().is_none_or(|kind| kind != "json") {
                continue;
            }
            let bytes = match read(&path) {
                Ok(bytes) => bytes,
                // The other tool released its claim after the listing.
                Err(_) if !found(&path) => continue,
                Err(e) => return Err(e),
            };
            let claim: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Input)?;
            let item = claim["item_id"].as_str().ok_or(Error::Input)?;
            claimed |= item.nfc().eq(id.nfc());
        }
        Ok(claimed)
    }

    pub fn filing_report(&self) -> FilingReport {
        FilingReport {
            switch: match self.filing {
                _ if self.switch_conflict() => "conflict",
                Switch::Off => "off",
                Switch::Live => "live",
                Switch::Unknown => "unknown",
            },
            unfinished: self.unfinished_filings().ok(),
            foreign_routes: self
                .filing_receipts()
                .ok()
                .map(|receipts| foreign_routes(receipts.rows())),
        }
    }

    fn unfinished_filings(&self) -> Result<usize> {
        check_path(&self.state)?;
        let entries = match fs::read_dir(&self.state) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(e) => return Err(e.into()),
        };
        let mut count = 0;
        for entry in entries {
            count += usize::from(entry?.file_name().to_str().is_some_and(|name| {
                name.strip_prefix("filing-")
                    .and_then(|rest| rest.strip_suffix(".json"))
                    .is_some_and(is_digest)
            }));
        }
        Ok(count)
    }
}

fn foreign_routes(rows: &[Value]) -> ForeignRoutes {
    let mut counts = ForeignRoutes {
        total: 0,
        after_first_achan: 0,
    };
    let mut ours = false;
    // Rows of older tools name the event in `action`.
    for row in rows
        .iter()
        .filter(|row| row["event"] == "route" || row["action"] == "route")
    {
        if row["run_id"]
            .as_str()
            .and_then(|run| run.strip_prefix("route:"))
            .is_some_and(is_digest)
        {
            ours = true;
        } else {
            counts.total += 1;
            counts.after_first_achan += usize::from(ours);
        }
    }
    counts
}
