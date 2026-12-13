# achan

`achan` imports offline drops and reviews meeting sources in an isolated workspace. See the [fixture guide](tests/README.md) before testing with sample data.

## Install

### Standalone from source

Use Rust 1.93 or later from the repository root. Put Cargo's binary directory (normally `$HOME/.cargo/bin`) on `PATH`.

```sh
cargo install --locked --path crates/achan-cli --bin achan
command -v achan
achan --help
```

### Suite availability

The [Agent Suite catalog](https://github.com/STAIxBWLB/agent-suite/blob/main/catalog/v1.toml) does not yet include `achan`. If you have Suite installed, check `asuite list` for the IDs supported by your version. Use the source build until a release and catalog entry are available.
