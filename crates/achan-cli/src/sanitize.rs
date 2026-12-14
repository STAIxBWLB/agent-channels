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

pub fn run(root: &Path, action: &Sanitize, report: &mut Report) -> Result<Value, &'static str> {
    let result = match action {
        Sanitize::Inspect { file: Some(file) } => inspect(root, file).map_err(reason)?,
        Sanitize::Strip {
            file: Some(file),
            output: Some(output),
        } => strip(root, file, output).map_err(reason)?,
        Sanitize::Strip {
            file: Some(_),
            output: None,
        } => return Err("missing output file, use -o <output> for a new copy"),
        Sanitize::Strip { file: None, .. } => {
            return Err("missing source file, run achan sanitize strip <file> -o <output>");
        }
        _ => return Err("missing source file, run achan sanitize inspect <file>"),
    };
    let value = json!(result);
    report.header("achan", "Metadata", None);
    for (key, v) in value.as_object().unwrap() {
        report.kv(&[(key, v.to_string())], 2, &Default::default());
    }
    Ok(value)
}

fn reason(e: Error) -> &'static str {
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
            "protected document or unchecked metadata, review the inspection refusals and use an unlocked source without flagged parts"
        }
        Error::Destination => {
            "unsafe or existing destination, choose a new workspace path of the same format"
        }
        Error::Io => "file operation failed, check permissions and free space",
    }
}
