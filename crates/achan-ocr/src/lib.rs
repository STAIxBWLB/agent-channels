//! Standalone, file-only OCR. The public result contains no source-derived strings.
use std::path::{Path, PathBuf};

pub struct Options {
    pub pages: Option<String>,
    pub lang: String,
    pub clip: Option<String>,
    pub flag: f64,
}

pub struct Summary {
    pub directory: PathBuf,
    pub pages: u64,
    pub lines: u64,
    pub crops: u64,
    pub vision_calls: u64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Unsupported,
    Workspace,
    Input,
    Selection,
    Language,
    Recognition,
    Output,
}

#[cfg(not(target_os = "macos"))]
pub fn extract(_: &Path, _: &Path, _: &Options) -> Result<Summary, Error> {
    Err(Error::Unsupported)
}

#[cfg(target_os = "macos")]
pub use mac::extract;

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use serde_json::json;
    use std::{
        fs::{File, Permissions},
        os::unix::fs::PermissionsExt,
        path::Component,
    };

    unsafe extern "C" {
        fn achan_extract(request: *const u8, len: usize, counts: *mut u64) -> i32;
    }

    fn page(s: &str) -> Result<u32, Error> {
        s.parse::<u32>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or(Error::Selection)
    }

    fn fraction(s: &str) -> Result<f64, Error> {
        s.parse::<f64>()
            .ok()
            .filter(|n| (0.0..=1.0).contains(n))
            .ok_or(Error::Selection)
    }

    /// Input is relative to the workspace. Each run owns a new private directory.
    /// No inbox configuration, source filename or OCR text is copied to the report.
    pub fn extract(root: &Path, file: &Path, options: &Options) -> Result<Summary, Error> {
        let root = root.canonicalize().map_err(|_| Error::Workspace)?;
        let mut input = root.clone();
        for component in file.components() {
            match component {
                Component::CurDir => continue,
                Component::Normal(name) => input.push(name),
                _ => return Err(Error::Input),
            }
            if input
                .symlink_metadata()
                .map_err(|_| Error::Input)?
                .is_symlink()
            {
                return Err(Error::Input);
            }
        }
        if !input.is_file() || input.to_str().is_none() {
            return Err(Error::Input);
        }
        if !(0.0..=1.0).contains(&options.flag) {
            return Err(Error::Selection);
        }
        let mut ranges = vec![];
        if let Some(pages) = &options.pages {
            for item in pages.split(',') {
                let (a, b) = item.split_once('-').unwrap_or((item, item));
                let (a, b) = (page(a)?, page(b)?);
                if a > b {
                    return Err(Error::Selection);
                }
                ranges.push([a, b]);
            }
        }
        let mut band = None;
        if let Some(clip) = &options.clip {
            let (p, spec) = clip.split_once(':').ok_or(Error::Selection)?;
            let (a, b) = spec.split_once('-').ok_or(Error::Selection)?;
            let (a, b) = (fraction(a)?, fraction(b)?);
            if a >= b || !ranges.is_empty() {
                return Err(Error::Selection);
            }
            let p = page(p)?;
            ranges.push([p, p]);
            band = Some([a, b]);
        }
        let languages: Vec<_> = options.lang.split(',').collect();
        if languages.iter().any(|tag| {
            tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            return Err(Error::Language);
        }

        // Serialize standalone writers without creating or consulting inbox state.
        let lock = File::open(&root).map_err(|_| Error::Workspace)?;
        lock.lock().map_err(|_| Error::Workspace)?;
        let out = tempfile::Builder::new()
            .prefix("ocr-")
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(&root)
            .map_err(|_| Error::Output)?;
        let dir = out.path().to_str().ok_or(Error::Output)?;
        let request = json!({"input":input, "output":dir, "ranges":ranges,
                             "languages":languages, "band":band, "flag":options.flag})
        .to_string();
        let mut counts = [0_u64; 4];
        // SAFETY: Swift synchronously reads only the supplied bytes, retains no
        // pointers and writes four UInt64 counts on success.
        match unsafe { achan_extract(request.as_ptr(), request.len(), counts.as_mut_ptr()) } {
            0 => (),
            1 => return Err(Error::Input),
            2 => return Err(Error::Selection),
            3 => return Err(Error::Language),
            4 => return Err(Error::Recognition),
            _ => return Err(Error::Output),
        }
        let [pages, lines, crops, vision_calls] = counts;
        let directory = out
            .path()
            .strip_prefix(&root)
            .map_err(|_| Error::Output)?
            .to_owned();
        let _ = out.keep();
        Ok(Summary {
            directory,
            pages,
            lines,
            crops,
            vision_calls,
        })
    }
}
