// The release packager consumes the same sorted allowlist. Never glob an
// authoring directory: untracked notes must not enter an installation.
use std::{env, fs, path::Path};

fn main() {
    let base = Path::new("../../skills");
    println!("cargo:rerun-if-changed=../../skills/bundle.txt");
    let mut files = String::from("&[\n");
    let mut last = "";
    for row in include_str!("../../skills/bundle.txt").lines() {
        let (name, source) = row.split_once(' ').unwrap_or((row, row));
        assert!(name > last, "unsorted or duplicate skill file: {name}");
        last = name;
        for path in [name, source] {
            assert!(path.split('/').all(|s| {
                !s.is_empty()
                    && !s.starts_with('.')
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
            }));
        }
        let file = base.join(source);
        assert!(
            file.is_file()
                && !file
                    .ancestors()
                    .take_while(|p| p.starts_with(base))
                    .any(Path::is_symlink),
            "expected a regular skill file: {source}"
        );
        println!("cargo:rerun-if-changed={}", file.display());
        files.push_str(&format!(
            "({name:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../skills/{source}\"))),\n"
        ));
    }
    files.push(']');
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("skills.rs"),
        files,
    )
    .unwrap();
}
