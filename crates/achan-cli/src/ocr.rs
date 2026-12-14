use achan_ocr::{Error, Options, extract};
use serde_json::{Value, json};
use staix_cli_output::Report;
use std::path::{Path, PathBuf};

#[derive(clap::Args)]
pub struct Ocr {
    file: Option<PathBuf>,
    #[arg(long, conflicts_with = "clip")]
    pages: Option<String>,
    #[arg(long, default_value = "ko-KR,en-US")]
    lang: String,
    #[arg(long)]
    clip: Option<String>,
    #[arg(long, default_value_t = 0.3)]
    flag: f64,
}

pub fn run(root: &Path, args: &Ocr, report: &mut Report) -> Result<Value, &'static str> {
    let file = args
        .file
        .as_deref()
        .ok_or("missing OCR file, run achan ocr <file> with a workspace-relative path")?;
    let options = Options {
        pages: args.pages.clone(),
        lang: args.lang.clone(),
        clip: args.clip.clone(),
        flag: args.flag,
    };
    let result = extract(root, file, &options).map_err(reason)?;
    report.kv(
        &[
            ("Directory", result.directory.display().to_string()),
            ("Pages", result.pages.to_string()),
            ("Lines", result.lines.to_string()),
            ("Crops", result.crops.to_string()),
            ("Vision calls", result.vision_calls.to_string()),
        ],
        2,
        &Default::default(),
    );
    Ok(
        json!({"directory":result.directory, "pages":result.pages, "lines":result.lines,
              "crops":result.crops, "vision_calls":result.vision_calls}),
    )
}

fn reason(error: Error) -> &'static str {
    match error {
        Error::Unsupported => "OCR requires Apple Vision, run this command on macOS",
        Error::Workspace => "OCR workspace unavailable, check --workspace and directory access",
        Error::Input => {
            "unreadable OCR source, use an unlocked PDF, PNG or JPEG inside the workspace without symlinks"
        }
        Error::Selection => {
            "invalid OCR selection, check page numbers, clip bounds and confidence in achan help ocr"
        }
        Error::Language => "invalid language hint, use a supported list such as ko-KR,en-US",
        Error::Recognition => {
            "Vision failed, check language support and retry with a readable scan"
        }
        Error::Output => "cannot write OCR files, check workspace permissions and free space",
    }
}
