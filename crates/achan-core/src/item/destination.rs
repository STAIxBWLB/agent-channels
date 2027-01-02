//! Reserve names for the complete bundle before offering any alternatives.
//! A retry recomputes the same preview, excluding only verified publications.
use super::*;

/// Names that macOS may open as one entry share a key. Lower case alone keeps
/// the long s apart from s, and the final sigma from sigma.
pub(super) fn folded(name: &str) -> String {
    let name = name.nfd().collect::<String>().to_lowercase();
    name.to_uppercase().to_lowercase().nfc().collect()
}

/// A flat item keeps the comparison of release 0.1.6, because an approved
/// plan must come out the same after an upgrade.
fn key(name: &str, nested: bool) -> String {
    if nested {
        folded(name)
    } else {
        name.to_lowercase().nfc().collect()
    }
}

pub(super) fn nested(files: &[Copy]) -> bool {
    files.iter().any(|file| file.to.contains('/'))
}

/// The names of one directory level: those the item asks for and those taken.
struct Level<'a> {
    nested: bool,
    /// Asks the disk. An entry may also open under a name that the listing
    /// does not show, such as a short name on Windows.
    taken: &'a dyn Fn(&str) -> bool,
    reserved: BTreeSet<String>,
    occupied: BTreeSet<String>,
    // A file and a folder of one name place the suffix differently.
    next: BTreeMap<(String, bool), usize>,
}

impl<'a> Level<'a> {
    fn new<'n>(
        names: impl Iterator<Item = &'n str>,
        occupied: &BTreeSet<String>,
        nested: bool,
        taken: &'a dyn Fn(&str) -> bool,
    ) -> Self {
        Self {
            nested,
            taken,
            reserved: names.map(|name| key(name, nested)).collect(),
            occupied: occupied.iter().map(|name| key(name, nested)).collect(),
            next: BTreeMap::new(),
        }
    }

    /// The name itself, or the first free alternative.
    fn take(&mut self, name: &str, folder: bool) -> Result<String> {
        let requested = key(name, self.nested);
        if self.occupied.insert(requested.clone()) && !(self.taken)(name) {
            return Ok(name.to_owned());
        }
        let index = self.next.entry((requested, folder)).or_insert(1);
        let dot = if folder { None } else { name.rfind('.') };
        let (stem, ext) = dot.map_or((name, ""), |i| name.split_at(i));
        loop {
            if *index > 9999 {
                return Err(Error::Conflict);
            }
            let proposed = if *index == 1 {
                format!("{stem}-copy{ext}")
            } else {
                format!("{stem}-copy-{index}{ext}")
            };
            *index += 1;
            let candidate = key(&proposed, self.nested);
            if !self.reserved.contains(&candidate)
                && self.occupied.insert(candidate)
                && !(self.taken)(&proposed)
            {
                return Ok(proposed);
            }
        }
    }
}

/// A folder is one name next to the top-level files. It is always new at the
/// destination, so only the item itself can take a name inside it.
fn propose(
    files: &mut [Copy],
    occupied: &BTreeSet<String>,
    taken: &dyn Fn(&str) -> bool,
) -> Result<Vec<String>> {
    let nested = nested(files);
    let tops = files
        .iter()
        .map(|f| f.to.split('/').next().unwrap_or(&f.to));
    let mut top = Level::new(tops, occupied, nested, taken);
    let mut folders = BTreeMap::new();
    let mut conflicts = Vec::new();
    for i in 0..files.len() {
        let to = files[i].to.clone();
        let (Some((source, _)), Some((folder, name))) =
            (files[i].from.split_once('/'), to.split_once('/'))
        else {
            files[i].to = top.take(&to, false)?;
            if files[i].to != to {
                conflicts.push(to);
            }
            continue;
        };
        let source = source.to_owned();
        if !folders.contains_key(&source) {
            let free = top.take(folder, true)?;
            if free != folder {
                conflicts.push(folder.to_owned());
            }
            let names = files.iter().filter_map(|f| {
                let (from, _) = f.from.split_once('/')?;
                (from == source).then_some(f.to.split_once('/')?.1)
            });
            let level = Level::new(names, &BTreeSet::new(), nested, &|_| false);
            folders.insert(source.clone(), (free, level));
        }
        let (target, level) = folders.get_mut(&source).ok_or(Error::Conflict)?;
        let free = level.take(name, false)?;
        if free != name {
            conflicts.push(format!("{target}/{name}"));
        }
        files[i].to = format!("{target}/{free}");
    }
    Ok(conflicts)
}

/// Asks the file system whether it can hold every name. Limits differ: some
/// count bytes, others UTF-16 units. A missing parent would hide the answer.
fn fits(dir: &Path, files: &[Copy]) -> Result<()> {
    for name in files.iter().flat_map(|file| file.to.split('/')) {
        match dir.join(name).symlink_metadata() {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => (),
        }
    }
    Ok(())
}

/// Asks the file system whether a path can exist. Below a missing directory it
/// says only that nothing is there, so each missing name is asked about in the
/// nearest directory that exists.
fn can_hold(path: &Path) -> bool {
    let possible = |path: &Path| match path.symlink_metadata() {
        Err(error) => error.kind() == io::ErrorKind::NotFound,
        Ok(_) => true,
    };
    let near = path.ancestors().find(|path| path.exists());
    possible(path)
        && near.is_some_and(|near| {
            path.strip_prefix(near)
                .is_ok_and(|rest| rest.iter().all(|name| possible(&near.join(name))))
        })
}

/// Where apply builds a folder: a directory in the state directory, whose name
/// has the length that `tempfile` gives one, then this one. An approved plan
/// depends on that length, see `filing_scratch`.
pub(super) const STAGING: (&str, &str) = (".tmpXXXXXX", "files");

/// Every later path of an item with a folder must fit as well. A filing that
/// starts and then meets a path that is too long could never finish. `later`
/// holds the paths that the item and its receipt need after the copies.
pub(super) fn later_paths_fit(state: &Path, later: Vec<PathBuf>, files: &[Copy]) -> bool {
    if !nested(files) {
        return true;
    }
    let build = state.join(STAGING.0).join(STAGING.1);
    files
        .iter()
        .filter_map(|file| Some(build.join(file.to.split_once('/')?.1)))
        .chain(later)
        .all(|path| can_hold(&path))
}

pub(super) fn preview(
    dir: &Path,
    files: &mut [Copy],
    pin: Option<&Value>,
) -> Result<(Value, Vec<String>)> {
    let parent = directory(dir.parent().ok_or(Error::Input)?)?;
    check_path(dir)?;
    let mut other = BTreeSet::new();
    let mut occupied = BTreeSet::new();
    let mut published = BTreeSet::new();
    let mut stamp = Value::Null;
    let mut nearest = dir.parent().ok_or(Error::Input)?;
    if dir.try_exists()? {
        stamp = directory(dir)?;
        nearest = dir;
        // Journal strings are lookup keys only, never paths for a read.
        // Retain case here: only the exact approved publication can be ours.
        let mut expected = BTreeMap::<String, Vec<(&str, &str)>>::new();
        if let Some(pin) = pin {
            for (row, file) in pin["files"]
                .as_array()
                .ok_or(Error::Conflict)?
                .iter()
                .zip(files.iter())
            {
                let to = row["to"].as_str().ok_or(Error::Conflict)?;
                let (top, name) = to.split_once('/').unwrap_or((to, ""));
                expected
                    .entry(top.nfc().collect())
                    .or_default()
                    .push((name, &file.sha256));
            }
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| Error::Input)?;
            let composed = name.nfc().collect::<String>();
            match expected.remove(&composed).as_deref() {
                Some([("", hash)]) => {
                    if file_hash(&entry.path())? != *hash {
                        return Err(Error::Conflict);
                    }
                    published.insert(composed);
                    continue;
                }
                Some(folder) => {
                    exact(&entry.path(), folder).map_err(|_| Error::Conflict)?;
                    published.insert(composed);
                    continue;
                }
                None => (),
            }
            if other.len() >= 8192 {
                return Err(Error::Input);
            }
            let meta = entry.path().symlink_metadata()?;
            let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH).ok();
            other.insert(json!([name, identity(&meta), meta.len(), modified]).to_string());
            occupied.insert(name);
        }
        if pin.is_some_and(|value| value["directory"]["leaf"].is_null()) {
            stamp = Value::Null;
        }
    }
    fits(nearest, files)?;
    let disk = nested(files);
    let conflicts = propose(files, &occupied, &|name| {
        disk && dir.join(name).symlink_metadata().is_ok()
            && !published.contains(&name.nfc().collect::<String>())
    })?;
    // An approved plan that no longer fits has changed.
    fits(nearest, files).map_err(|error| match pin {
        Some(_) => Error::Conflict,
        None => error,
    })?;
    for file in files {
        check_path(&dir.join(&file.to))?;
        let top = file.to.split('/').next().unwrap_or(&file.to);
        // A copy that now has the other Unicode form is not at the approved
        // path. Writing that path would publish it a second time.
        if published.contains(&top.nfc().collect::<String>()) && !dir.join(top).try_exists()? {
            return Err(Error::Conflict);
        }
    }
    Ok((
        json!({"parent":parent,"leaf":stamp,"entries":digest(json!(other).to_string())}),
        conflicts,
    ))
}

#[cfg(test)]
#[test]
fn a_folder_is_one_name_and_its_files_have_their_own_level() {
    let names = [
        ("v1.2", "v1.2"),
        ("a/x.txt", "v1.2/x.txt"),
        ("b/x.txt", "V1.2/x.txt"),
        ("b/y.txt", "V1.2/X.txt"),
        ("x.txt", "x.txt"),
    ];
    let mut files = names.map(|(from, to)| Copy {
        from: from.into(),
        to: to.into(),
        sha256: String::new(),
    });
    let conflicts = propose(&mut files, &BTreeSet::new(), &|_| false).unwrap();
    assert_eq!(conflicts, ["v1.2", "V1.2", "V1.2-copy-2/X.txt"]);
    assert_eq!(
        files.map(|file| file.to),
        [
            "v1.2",
            "v1.2-copy/x.txt",
            "V1.2-copy-2/x.txt",
            "V1.2-copy-2/X-copy.txt",
            "x.txt"
        ]
    );
}

#[cfg(test)]
#[test]
fn a_suffix_may_be_as_long_as_the_file_system_allows() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("docs");
    // 252 bytes, 84 UTF-16 units: the suffix passes only a limit in bytes.
    let folder = "한".repeat(28).nfd().collect::<String>();
    for (folder, fits) in [
        (folder, !cfg!(target_os = "linux")),
        ("a".repeat(252), false),
    ] {
        fs::create_dir_all(dir.join(&folder)).unwrap();
        let mut files = [Copy {
            from: "a/x.pdf".into(),
            to: format!("{folder}/x.pdf"),
            sha256: String::new(),
        }];
        match preview(&dir, &mut files, None) {
            Ok((_, conflicts)) => {
                assert!(fits);
                assert_eq!(conflicts, std::slice::from_ref(&folder));
                assert_eq!(files[0].to, format!("{folder}-copy/x.pdf"));
            }
            Err(error) => assert!(!fits && !matches!(error, Error::Conflict)),
        }
    }
}

#[cfg(test)]
#[test]
fn a_name_that_opens_an_existing_folder_gets_an_alternative() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("docs");
    for (taken, folder) in [("docs", "docſ"), ("ΣΑΣ", "σας"), ("strasse", "STRAẞE")] {
        fs::create_dir_all(dir.join(taken)).unwrap();
        let mut files = [Copy {
            from: "a/x.pdf".into(),
            to: format!("{folder}/x.pdf"),
            sha256: String::new(),
        }];
        let (_, conflicts) = preview(&dir, &mut files, None).unwrap();
        assert_eq!(conflicts, [folder]);
        assert_eq!(files[0].to, format!("{folder}-copy/x.pdf"));
    }
}

#[cfg(test)]
#[test]
fn a_name_that_only_the_disk_knows_is_taken_too() {
    let mut files = [Copy {
        from: "a/x.pdf".into(),
        to: "ATTACH~1/x.pdf".into(),
        sha256: String::new(),
    }];
    let taken = |name: &str| ["ATTACH~1", "ATTACH~1-copy"].contains(&name);
    propose(&mut files, &BTreeSet::new(), &taken).unwrap();
    assert_eq!(files[0].to, "ATTACH~1-copy-2/x.pdf");
}

#[cfg(test)]
#[test]
fn a_flat_item_keeps_the_names_of_release_0_1_6() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("docs");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("straße.pdf"), "theirs").unwrap();
    let mut files = [Copy {
        from: "x.pdf".into(),
        to: "strasse.pdf".into(),
        sha256: String::new(),
    }];
    let (_, conflicts) = preview(&dir, &mut files, None).unwrap();
    assert!(conflicts.is_empty(), "{conflicts:?}");
    assert_eq!(files[0].to, "strasse.pdf");
}

#[cfg(test)]
#[test]
fn a_file_and_a_folder_of_one_name_each_get_the_first_free_name() {
    let mut files = [("v1.2", "v1.2"), ("a/x.txt", "v1.2/x.txt")].map(|(from, to)| Copy {
        from: from.into(),
        to: to.into(),
        sha256: String::new(),
    });
    propose(&mut files, &BTreeSet::from(["v1.2".into()]), &|_| false).unwrap();
    assert_eq!(files.map(|file| file.to), ["v1-copy.2", "v1.2-copy/x.txt"]);
}

#[cfg(test)]
#[test]
fn proposals_reserve_requested_names_and_match_normalized_aliases() {
    let names = ["Résumé.tar.gz", "résumé.tar-COPY.gz", "Notes", "notes"];
    let mut files = names.map(|name| Copy {
        from: name.into(),
        to: name.into(),
        sha256: String::new(),
    });
    let taken = "résumé.tar.gz".nfd().collect::<String>();
    let conflicts = propose(&mut files, &BTreeSet::from([taken]), &|_| false).unwrap();
    assert_eq!(conflicts, ["Résumé.tar.gz", "notes"]);
    assert_eq!(files[0].to, "Résumé.tar-copy-2.gz");
    assert_eq!(files[1].to, names[1]);
    assert_eq!(files[2].to, names[2]);
    assert_eq!(files[3].to, "notes-copy");
}
