use std::{env, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=src/Extract.swift");
    if env::var("CARGO_CFG_TARGET_OS").unwrap() != "macos" {
        return;
    }
    let out = env::var("OUT_DIR").unwrap();
    let arch = match env::var("CARGO_CFG_TARGET_ARCH").unwrap().as_str() {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        _ => panic!("Use arm64 or x86_64 for macOS OCR"),
    };
    // The default Korean hint needs Vision text recognition revision 3.
    let target = format!("{arch}-apple-macosx13.0");
    let mut compiler = Command::new("xcrun");
    compiler.args(["swiftc", "-target", &target]);
    let info = compiler
        .arg("-print-target-info")
        .output()
        .expect("Install Xcode Command Line Tools");
    let paths: serde_json::Value =
        serde_json::from_slice(&info.stdout).expect("Check swiftc -print-target-info");
    for path in paths["paths"]["runtimeLibraryPaths"].as_array().unwrap() {
        println!("cargo:rustc-link-search=native={}", path.as_str().unwrap());
    }
    let status = Command::new("xcrun")
        .args([
            "swiftc",
            "-target",
            &target,
            "-emit-library",
            "-static",
            "-parse-as-library",
            "src/Extract.swift",
            "-o",
            &format!("{out}/libextract.a"),
        ])
        .status()
        .expect("Install Xcode Command Line Tools");
    assert!(
        status.success(),
        "Check macOS SDK and Swift diagnostics above"
    );
    println!("cargo:rustc-link-search=native={out}");
    println!("cargo:rustc-link-lib=static=extract");
}
