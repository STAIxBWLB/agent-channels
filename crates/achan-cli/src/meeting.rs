use achan_meeting::{Error, Kind, MAX_BYTES, Metadata, Result, Store};
use clap::Subcommand;
use serde_json::{Value, json};
use staix_cli_output::Report;
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

#[derive(Subcommand)]
pub enum Meeting {
    Import {
        #[arg(default_value = "-")]
        file: PathBuf,
        #[arg(long, default_value="note", value_parser=["note","transcript"])]
        kind: String,
    },
    List,
    Show {
        id: String,
    },
    Path {
        id: String,
    },
    Version {
        id: String,
        version: String,
    },
    Examples,
    Suggest {
        id: String,
    },
    Decide {
        id: String,
    },
    Confirm {
        id: String,
    },
}

pub fn reason(e: Error) -> &'static str {
    match e {
        Error::Workspace => "workspace unavailable, check --workspace and workspace.config.yaml",
        Error::Invalid => {
            "invalid or damaged session state, check the session ID or restore state.json from backup"
        }
        Error::Request => {
            "invalid suggestion request, the session is unchanged; check the JSON fields, suggestion ID, source ID and a passage that occurs exactly once"
        }
        Error::Input => "invalid input, use UTF-8 text or a workspace TXT or Markdown file",
        Error::Limit => "source exceeds 2 MiB, import a smaller file",
        Error::Original => "original changed, restore its preserved bytes",
        Error::Conflict => {
            "review changed by another writer, reload the revision and source hash and retry"
        }
        Error::HumanOnly => "human review required, use the meeting review surface",
        Error::Unreviewed => "incomplete review, resolve required suggestions first",
        Error::Lock => {
            "writer lock unavailable, close the desktop app or other writer and check state directory access"
        }
        Error::Publish => {
            "update not published and nothing changed, fix free space or permissions, then retry"
        }
        Error::Durability => {
            "update may be visible but not durably saved, an import may already have created its session, reload with list or show before any retry"
        }
        Error::Io => "session files unreadable, check file permissions",
    }
}

fn describe(report: &mut Report, m: &Metadata) {
    report.section("Session", None).kv(
        &[
            ("ID", m.id.clone()),
            ("Revision", m.revision.clone()),
            ("Pending", m.pending.to_string()),
            ("Versions", m.versions.to_string()),
            ("Confirmed", m.confirmed.to_string()),
        ],
        2,
        &Default::default(),
    );
    for source in &m.sources {
        report.kv(
            &[("Source", &source.id), ("Text SHA-256", &source.text_hash)],
            2,
            &Default::default(),
        );
    }
}

pub fn run(root: &Path, command: &Meeting, report: &mut Report) -> Result<Value> {
    let store = Store::open(root)?;
    report.header("achan", "Meeting", None);
    let metadata = match command {
        Meeting::Import { file, kind } => {
            let kind = if kind == "note" {
                Kind::Note
            } else {
                Kind::Transcript
            };
            if file == Path::new("-") {
                store.import(io::stdin().lock(), kind)?
            } else {
                store.import_file(file, kind)?
            }
        }
        Meeting::Show { id } => store.show(id)?,
        Meeting::List => {
            let list = store.list()?;
            for item in &list.sessions {
                describe(report, item);
            }
            if list.unreadable > 0 {
                report.section("Partial scan", None).kv(
                    &[("Unreadable sessions", list.unreadable.to_string())],
                    2,
                    &Default::default(),
                );
            }
            return Ok(json!({
                "sessions": list.sessions,
                "partial": list.unreadable > 0,
                "unreadable": list.unreadable,
            }));
        }
        Meeting::Path { id } => {
            let path = store.path(id)?;
            report
                .section("Session", None)
                .kv(&[("Path", &path)], 2, &Default::default());
            return Ok(json!({"path":path}));
        }
        Meeting::Version { id, version } => {
            let hash = store.version(id, version)?;
            report.section("Version", None).kv(
                &[("Content SHA-256", &hash)],
                2,
                &Default::default(),
            );
            return Ok(json!({"contentHash":hash}));
        }
        Meeting::Examples => {
            let count = store.examples()?;
            report.section("Examples", None).kv(
                &[("Enabled", count.to_string())],
                2,
                &Default::default(),
            );
            return Ok(json!({"enabled":count}));
        }
        Meeting::Suggest { id } => {
            // Keep passages out of argv, shell history and parser errors.
            let mut bytes = Vec::new();
            io::stdin()
                .lock()
                .take((4 * MAX_BYTES + 1) as u64)
                .read_to_end(&mut bytes)?;
            if bytes.len() > 4 * MAX_BYTES {
                return Err(Error::Request);
            }
            let request = serde_json::from_slice(&bytes).map_err(|_| Error::Request)?;
            store.suggest(id, request)?
        }
        Meeting::Decide { .. } | Meeting::Confirm { .. } => return Err(Error::HumanOnly),
    };
    describe(report, &metadata);
    Ok(json!(metadata))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_failure_has_distinct_guidance() {
        let all = [
            Error::Workspace,
            Error::Invalid,
            Error::Request,
            Error::Input,
            Error::Limit,
            Error::Original,
            Error::Conflict,
            Error::HumanOnly,
            Error::Unreviewed,
            Error::Lock,
            Error::Publish,
            Error::Durability,
            Error::Io,
        ];
        let texts: std::collections::HashSet<_> = all.into_iter().map(reason).collect();
        assert_eq!(texts.len(), 13);
        assert!(reason(Error::Durability).contains("reload"));
        assert!(reason(Error::Durability).contains("already"));
        assert!(reason(Error::Publish).contains("nothing changed"));
        assert!(!reason(Error::Publish).contains("show"));
        assert!(reason(Error::Request).contains("suggestion ID"));
    }
}
