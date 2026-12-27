//! Reserve names for the complete bundle before offering any alternatives.
//! A retry recomputes the same preview, excluding only verified publications.
use super::*;
use std::collections::BTreeMap;

fn key(name: &str) -> String {
    name.to_lowercase().nfc().collect()
}

fn propose(files: &mut [Copy], mut occupied: BTreeSet<String>) -> Result<Vec<String>> {
    let reserved: BTreeSet<_> = files.iter().map(|file| key(&file.to)).collect();
    let mut conflicts = Vec::new();
    let mut next = BTreeMap::new();
    for file in files {
        let requested = key(&file.to);
        if occupied.insert(requested.clone()) {
            continue;
        }
        let index = next.entry(requested).or_insert(1);
        let name = &file.to;
        let (stem, ext) = name
            .rfind('.')
            .map_or((name.as_str(), ""), |i| name.split_at(i));
        let free = loop {
            if *index > 9999 {
                return Err(Error::Conflict);
            }
            let proposed = if *index == 1 {
                format!("{stem}-copy{ext}")
            } else {
                format!("{stem}-copy-{index}{ext}")
            };
            *index += 1;
            if proposed.len() > 255 {
                return Err(Error::Conflict);
            }
            let candidate = key(&proposed);
            if !reserved.contains(&candidate) && occupied.insert(candidate) {
                break proposed;
            }
        };
        conflicts.push(std::mem::replace(&mut file.to, free));
    }
    Ok(conflicts)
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
    let mut stamp = Value::Null;
    if dir.try_exists()? {
        stamp = directory(dir)?;
        // Journal strings are lookup keys only, never paths for a read.
        // Retain case here: only the exact approved publication can be ours.
        let mut expected = BTreeMap::new();
        if let Some(pin) = pin {
            for (row, file) in pin["files"]
                .as_array()
                .ok_or(Error::Conflict)?
                .iter()
                .zip(files.iter())
            {
                let to = row["to"].as_str().ok_or(Error::Conflict)?;
                expected.insert(to.nfc().collect::<String>(), &file.sha256);
            }
        }
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let name = entry.file_name().into_string().map_err(|_| Error::Input)?;
            if let Some(hash) = expected.remove(&name.nfc().collect::<String>()) {
                if &file_hash(&entry.path())? != hash {
                    return Err(Error::Conflict);
                }
                continue;
            }
            if other.len() >= 8192 {
                return Err(Error::Input);
            }
            let meta = entry.path().symlink_metadata()?;
            let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH).ok();
            occupied.insert(key(&name));
            other.insert(json!([name, identity(&meta), meta.len(), modified]).to_string());
        }
        if pin.is_some_and(|value| value["directory"]["leaf"].is_null()) {
            stamp = Value::Null;
        }
    }
    let conflicts = propose(files, occupied)?;
    for file in files {
        check_path(&dir.join(&file.to))?;
    }
    Ok((
        json!({"parent":parent,"leaf":stamp,"entries":digest(json!(other).to_string())}),
        conflicts,
    ))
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
    let taken = key(&"résumé.tar.gz".nfd().collect::<String>());
    let conflicts = propose(&mut files, BTreeSet::from([taken])).unwrap();
    assert_eq!(conflicts, ["Résumé.tar.gz", "notes"]);
    assert_eq!(files[0].to, "Résumé.tar-copy-2.gz");
    assert_eq!(files[1].to, names[1]);
    assert_eq!(files[2].to, names[2]);
    assert_eq!(files[3].to, "notes-copy");
}
