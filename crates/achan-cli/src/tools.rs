//! Presence checks only. Never execute or print a candidate from PATH.
use crate::skills::{Payload, export_payload};
use achan_core::io::Provider;
use clap::Subcommand;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

const FILES: Payload = &[
    (
        "adapters/README.md",
        include_bytes!("../../../adapters/README.md"),
    ),
    (
        "adapters/provider-send.sh",
        include_bytes!("../../../adapters/provider-send.sh"),
    ),
    (
        "scripts/check-provider-tools.py",
        include_bytes!("../../../scripts/check-provider-tools.py"),
    ),
];

#[derive(Subcommand)]
pub(super) enum Tools {
    Check {
        #[arg(long)]
        provider: Option<String>,
    },
    Export {
        dir: PathBuf,
    },
}

fn executable(file: &Path) -> Option<bool> {
    let meta = fs::metadata(file).ok()?;
    #[cfg(unix)]
    {
        use rustix::fs::{Access, access};
        Some(meta.is_file() && access(file, Access::EXEC_OK).is_ok())
    }
    #[cfg(not(unix))]
    Some(meta.is_file())
}

fn locate(command: &str) -> Result<PathBuf, &'static str> {
    let paths = env::var_os("PATH").unwrap_or_default();
    let mut candidates = Vec::new();
    if Path::new(command).is_absolute() {
        candidates.push(PathBuf::from(command));
    } else {
        if command == "python3" {
            // Match the explicit and shared runtimes in the Telegram launcher.
            candidates.extend(env::var_os("SKILL_PYTHON").map(PathBuf::from));
            let shared = env::var_os("AGENTHUB_HOME")
                .filter(|p| !p.is_empty())
                .map(PathBuf::from)
                .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".agenthub")));
            candidates.extend(shared.map(|p| p.join("skills/env/current/.venv/bin/python3")));
        }
        candidates.extend(
            env::split_paths(&paths)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(command)),
        );
    }
    let mut status = "missing";
    for candidate in candidates.into_iter().filter(|p| p.is_absolute()) {
        match executable(&candidate) {
            Some(true) => return Ok(candidate),
            Some(false) => status = "not_executable",
            None => (),
        }
    }
    Err(status)
}

fn check(scope: Option<&str>) -> Value {
    if scope.is_some_and(|name| Provider::parse(name).is_none()) {
        return json!({"ok":false,"reason":"unknown_provider","message":"Unknown provider.",
            "next":"Use gws, mso, telegram or kakao."});
    }
    let mut tools = Vec::new();
    let mut requirements = Vec::new();
    let mut ok = true;
    let mut add = |provider: &str, program: &str, role: &str, next: &str| {
        let mut npm_launcher = false;
        let status = match locate(program) {
            Err(reason) => reason,
            Ok(file) => {
                // The npm launcher attempts a download if its native program is absent.
                if program == "gws"
                    && let Ok(real) = file.canonicalize()
                    && real.ends_with("run.js")
                {
                    npm_launcher = true;
                    if executable(&real.with_file_name("bin").join("gws")) == Some(true) {
                        "present"
                    } else {
                        "missing_binary"
                    }
                } else {
                    "present"
                }
            }
        };
        ok &= status == "present";
        tools.push(
            json!({"provider":provider,"command":program,"purpose":role,"status":status,
            "next":if status=="present" {"Verify the trusted version separately."} else {next}}),
        );
        npm_launcher
    };
    let selected = |p: Provider| scope.is_none_or(|name| name == p.as_str());
    let mut needs_node = selected(Provider::Mso);
    if selected(Provider::Gws) {
        needs_node |= add(
            "gws",
            "gws",
            "Google Workspace CLI",
            "Install @googleworkspace/cli with its native binary.",
        );
    }
    if selected(Provider::Mso) {
        add(
            "mso",
            "m365",
            "Microsoft 365 CLI",
            "Install @pnp/cli-microsoft365.",
        );
    }
    if needs_node {
        add(
            "shared",
            "node",
            "Node-based CLI launchers",
            "Provide the Node.js runtime used by the CLI installation.",
        );
    }
    if selected(Provider::Telegram) {
        add(
            "telegram",
            "bash",
            "Session helper launcher",
            "Provide Bash for the shared skill runtime.",
        );
        add(
            "telegram",
            "python3",
            "Shared or fallback session interpreter",
            "Supply the shared Python environment.",
        );
        requirements.push(
            json!({"provider":"telegram","packages":["Telethon","PyYAML"],"status":"unchecked",
            "next":"Verify the shared interpreter with check-provider-tools.py --python."}),
        );
    }
    if selected(Provider::Kakao) {
        requirements.push(
            json!({"provider":"kakao","tool":"achan io kakao","status":"built_in",
            "next":"Use a marked offline copy. Relay service and queue activation are separate."}),
        );
    }
    add(
        "shared",
        "/usr/bin/ssh-keygen",
        "Signed approvals",
        "Provide the system OpenSSH verifier with -Y verify.",
    );
    if scope != Some("kakao") {
        add(
            "shared",
            "/bin/sh",
            "Pinned outbound adapter launcher",
            "Provide the system shell.",
        );
        add(
            "shared",
            "/usr/bin/python3",
            "Outbound adapter",
            "Provide system Python 3.9 or newer.",
        );
    }
    json!({"ok":ok,"reason":if ok {"present"} else {"missing_prerequisites"},
        "message":if ok {"Executable files found. Package versions and authorization are unchecked."}
            else {"One or more executable files are missing or unusable."},
        "next":"Use achan tools export for the offline probe. Its optional --latest check contacts public registries.",
        "tools":tools,"requirements":requirements,"truncated":false,"authorized":false,"runnable":false})
}

pub(super) fn run(action: &Tools) -> Value {
    match action {
        Tools::Check { provider } => check(provider.as_deref()),
        Tools::Export { dir } => export_payload(dir, FILES, || {
            let files:Vec<_>=FILES.iter().map(|(name,bytes)|json!({"name":name,"sha256":format!("{:x}",Sha256::digest(bytes))})).collect();
            json!({"ok":true,"reason":"exported","message":"Exported inert tools. No binding or credential was created.",
                "next":"Review the exported files and verify only explicitly trusted tool paths.",
                "files":files,"truncated":false})
        }),
    }
}
