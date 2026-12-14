use achan_sanitize::{Error, inspect, strip};
use serde_json::{Value, json};
use staix_cli_output::Report;
use std::path::{Path, PathBuf};

#[derive(clap::Subcommand)]
pub enum Sanitize {
    Inspect {
        file: Option<PathBuf>,
    },
    Strip {
        file: Option<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

pub fn run(root: &Path, action: &Sanitize, report: &mut Report) -> Result<Value, Error> {
    let result = match action {
        Sanitize::Inspect { file: Some(file) } => inspect(root, file)?,
        Sanitize::Strip {
            file: Some(file),
            output: Some(output),
        } => strip(root, file, output)?,
        Sanitize::Strip {
            file: Some(_),
            output: None,
        } => return Err(Error::Destination),
        _ => return Err(Error::Input),
    };
    let value = json!(result);
    report.header("achan", "Metadata", None);
    for (key, v) in value.as_object().unwrap() {
        report.kv(&[(key, v.to_string())], 2, &Default::default());
    }
    Ok(value)
}

pub fn reason(e: Error) -> &'static str {
    match e {
        Error::Input => "invalid source path, use a workspace-relative file without symlinks",
        Error::Unsupported => {
            "unsupported format, check the supported types in achan help sanitize"
        }
        Error::Invalid => {
            "invalid, encrypted or unsupported file structure, check the format and use an unlocked copy"
        }
        Error::Limit => {
            "document exceeds inspection limits, use a smaller file or fewer archive entries"
        }
        Error::Tool => "cannot run ahwp, install a version with metadata-only verification",
        Error::Verification => {
            "verification failed, check document protection and verification tool support before retrying"
        }
        Error::Refused => {
            "protected file, review features or ZIP container, inspect the original and use an unsigned, unlocked document without review history"
        }
        Error::Destination => {
            "unsafe or existing destination, choose a new workspace path of the same format"
        }
        Error::Io => "file operation failed, check permissions and free space",
    }
}
