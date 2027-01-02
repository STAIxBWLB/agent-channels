mod classify;
mod compare;
mod inbox;
mod mcp;
mod meeting;
mod ocr;
#[path = "io.rs"]
mod provider_io;
#[cfg(all(feature = "relay", target_os = "macos"))]
mod relay;
mod sanitize;
mod skills;
mod tools;

mod delivery;
use achan_core::{Drop, Error, Outcome, RequestError, RequestStatus, Workspace};
use clap::{Parser, Subcommand};
use provider_io::Query;
use serde_json::json;
use staix_cli_output::{
    Counts, ErrorOptions, MarkerName, Report, ascii_markers, error_spans, paint, resolve_color,
    stream_env, stream_width,
};
use std::{
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Parser)]
#[command(
    name = "achan",
    disable_help_subcommand = true,
    disable_help_flag = true
)]
struct Args {
    #[arg(long, global = true, default_value = ".")]
    workspace: PathBuf,
    #[arg(long, global = true)]
    json: bool,
    #[arg(long, global = true)]
    ascii: bool,
    #[arg(long, global = true, default_value = "auto", value_parser = ["auto", "always", "never"])]
    color: String,
    #[arg(short, long, global = true)]
    help: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    Classify {
        #[command(subcommand)]
        action: Option<classify::Classify>,
    },
    Compare {
        #[arg(long)]
        page: Option<String>,
        #[arg(long)]
        reference: Option<String>,
        #[arg(long, conflicts_with_all = ["page", "reference"])]
        source: Option<String>,
        #[arg(long, requires = "source")]
        bound: bool,
    },
    Collect {
        channel: Option<String>,
        #[arg(long)]
        bound: bool,
    },
    Stage {
        handle: Option<String>,
    },
    Manifest,
    Skills {
        #[command(subcommand)]
        action: Option<SkillAction>,
    },
    Item {
        #[command(subcommand)]
        action: Option<inbox::Item>,
    },
    Mcp,
    Io {
        #[command(subcommand)]
        action: Option<IoAction>,
    },
    #[cfg(all(feature = "relay", target_os = "macos"))]
    Relay {
        #[command(subcommand)]
        role: Option<relay::Role>,
    },
    Request {
        #[command(subcommand)]
        action: Option<RequestAction>,
    },
    Sanitize {
        #[command(subcommand)]
        action: Option<sanitize::Sanitize>,
    },
    Ocr(ocr::Ocr),
    Meeting {
        #[command(subcommand)]
        action: Option<meeting::Meeting>,
    },
    Status {
        #[arg(long)]
        channels: bool,
    },
    Doctor {
        #[arg(long)]
        receipts: bool,
        #[arg(long, conflicts_with = "receipts")]
        provider: Option<String>,
    },
    Tools {
        #[command(subcommand)]
        action: Option<tools::Tools>,
    },
    Outbox {
        #[command(subcommand)]
        action: Option<delivery::Outbox>,
    },
    Prepare {
        file: Option<String>,
    },
    Send {
        file: Option<String>,
        #[arg(long)]
        bound: bool,
        #[arg(long, requires = "fingerprint", conflicts_with = "bound")]
        external: bool,
        #[arg(long, requires = "external")]
        fingerprint: Option<String>,
    },
    Settlement {
        file: Option<String>,
    },
    Drop {
        #[command(subcommand)]
        action: Option<Action>,
    },
    Help {
        topic: Vec<String>,
    },
}

#[derive(Subcommand)]
enum IoAction {
    List,
    Read {
        provider: Option<String>,
        operation: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        bound: bool,
    },
    Describe {
        provider: Option<String>,
        #[arg(long)]
        operation: Option<String>,
    },
    Kakao {
        #[command(subcommand)]
        action: KakaoAction,
    },
}

#[derive(Subcommand)]
enum KakaoAction {
    Compare,
    Collect,
    Exports,
    Stage { selection: String },
}

#[derive(Subcommand)]
enum RequestAction {
    Intake { file: Option<String> },
    Status { file: Option<String> },
}

#[derive(Subcommand)]
enum SkillAction {
    List,
    Export { dir: PathBuf },
}

#[derive(Subcommand)]
enum Action {
    Scan {
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        list: bool,
    },
    Import {
        file: Option<PathBuf>,
        #[arg(long)]
        channel: Option<String>,
        #[arg(long)]
        provider_id: Option<String>,
        #[arg(long = "file", value_parser = inbox::extra)]
        extra: Vec<(String, PathBuf)>,
    },
}

fn variable(name: &str) -> Option<String> {
    env::var(name).ok()
}

fn columns(tty: bool) -> Option<usize> {
    stream_width(
        tty,
        terminal_size::terminal_size().map(|(w, _)| w.0 as usize),
        variable,
    )
}

fn color(args: &Args, tty: bool) -> bool {
    !args.json
        && resolve_color(Some(&args.color), &stream_env(tty, variable), "achan").unwrap_or(false)
}

fn diagnostic(args: Option<&Args>, why: &str) {
    let tty = io::stderr().is_terminal();
    let options = ErrorOptions {
        tty,
        ascii: ascii_markers(variable, args.is_some_and(|a| a.ascii)),
        next: None,
    };
    let colored = args.is_some_and(|a| color(a, tty));
    if let Ok(lines) = error_spans("achan", "command failed", why, &options, columns(tty)) {
        for line in lines {
            if let Ok(text) = paint(&line, colored, &Default::default()) {
                eprintln!("{text}");
            }
        }
    }
}

fn usage() -> ExitCode {
    diagnostic(None, "invalid arguments");
    eprintln!("Usage: achan <command> [options]\nRun 'achan help' for details.");
    ExitCode::from(2)
}

fn print_report(args: &Args, report: Report) -> ExitCode {
    match report.render(color(args, io::stdout().is_terminal())) {
        Ok(lines) => {
            println!("{}", lines.join("\n"));
            ExitCode::SUCCESS
        }
        Err(_) => {
            diagnostic(Some(args), "cannot format report, retry with --json");
            ExitCode::FAILURE
        }
    }
}

fn help(args: &Args, mut report: Report, topic: &str) -> ExitCode {
    let commands = [
        (
            "classify report",
            "Compare shadow labels with recorded routing.",
        ),
        (
            "compare",
            "Compare a recording with its independent reference.",
        ),
        ("collect", "Replay managed sources in an isolated copy."),
        ("stage", "Import a selected local artifact by handle."),
        ("manifest", "Show the tool manifest for Agent Suite."),
        ("mcp", "Serve read-only workspace tools over stdio."),
        (
            "io",
            "List providers, describe operations or read a recording.",
        ),
        #[cfg(all(feature = "relay", target_os = "macos"))]
        (
            "relay kakao",
            if cfg!(feature = "live") {
                "Control a Kakao relay, synthetic or live, in its own directory."
            } else {
                "Control a synthetic Kakao relay in an isolated copy."
            },
        ),
        (
            "request",
            "Record a signed request or query inbox counts once.",
        ),
        (
            "outbox",
            "Stage a verified copy or save a private local request.",
        ),
        ("prepare", "Fingerprint a request for separate approval."),
        ("send", "Run a separately approved delivery plan."),
        ("settlement", "Read stored delivery evidence. No attempt."),
        ("tools", "Check local tools or export inert operator files."),
        ("skills", "List or export the bundled channel skills."),
        (
            "drop scan",
            "Count files still waiting for intake by channel.",
        ),
        (
            "drop import",
            "Copy a local file or bundle into the pending inbox.",
        ),
        ("item", "Review pending items and rehearse approved filing."),
        ("meeting", "Import and inspect meeting source reviews."),
        ("ocr", "Extract local PDF or image lines on macOS."),
        ("sanitize", "Inspect metadata or verify a cleaned copy."),
        ("status", "Count pending items, receipts and cursors."),
        (
            "doctor",
            "Check inbox records or provider configuration offline.",
        ),
    ];
    report.header("achan", "Help", None);
    let mut lines = Vec::new();
    if topic.is_empty() {
        lines.push("Commands".to_owned());
        report.section("Commands", None);
        for (cmd, text) in commands {
            lines.push(format!("  {cmd:<13}{text}"));
            let _ = report.line(lines.last().unwrap());
        }
    } else {
        let topic = if topic.starts_with("sanitize ") {
            "sanitize"
        } else if topic.starts_with("meeting ") {
            "meeting"
        } else {
            topic
        };
        let topic = match topic {
            "classify" => "classify report",
            "drop" => "drop import",
            "tools check" | "tools export" => "tools",
            "outbox stage" | "outbox compose" => "outbox",
            "skills list" | "skills export" => "skills",
            "item list" | "item check" | "item plan" | "item apply" | "item cleanup" => "item",
            #[cfg(all(feature = "relay", target_os = "macos"))]
            "relay" => "relay kakao",
            "io list" | "io describe" | "io kakao" | "io read" => "io",
            "request intake" | "request status" => "request",
            _ => topic,
        };
        let Some((cmd, text)) = commands.iter().find(|(cmd, _)| *cmd == topic) else {
            return usage();
        };
        let (form, example) = if topic == "classify report" {
            (
                " --since <time> --until <time>",
                " --since 2027-01-04T00:00:00Z --until 2027-01-11T00:00:00Z",
            )
        } else if topic == "compare" {
            (
                " (--page <file> --reference <file> | --source <key>)",
                " --page first.page.json --reference first.reference.json --json",
            )
        } else if topic == "collect" {
            (" <channel|all>", " all --json")
        } else if topic == "stage" {
            (" <handle>", " <handle> --json")
        } else if topic == "relay kakao" {
            (
                " <doctor|status|once|run|pause|resume|panel|preview|export|takeover|collect|rollback>",
                " status --json",
            )
        } else if topic == "manifest" {
            ("", " --json")
        } else if topic == "status" {
            ("", " --channels --json")
        } else if topic == "doctor" {
            ("", " --provider kakao --json")
        } else if topic == "io" {
            (
                " <list|describe|read|kakao> [arguments]",
                " describe kakao --json",
            )
        } else if topic == "request" {
            (" <intake|status> <file.json>", " status sample.json --json")
        } else if matches!(topic, "prepare" | "send" | "settlement") {
            (" <file.json>", " sample.json --json")
        } else if topic == "tools" {
            (
                " <check [--provider NAME]|export DIR>",
                " check --provider mso --json",
            )
        } else if topic == "outbox" {
            (" <stage|compose> [arguments]", " stage clean.pdf --json")
        } else if topic == "skills" {
            (" <list|export DIR>", " list --json")
        } else if topic == "item" {
            (
                " <list|check|plan|apply|cleanup> [arguments]",
                " list --json",
            )
        } else if topic == "drop scan" {
            (" [--channel <name>] [--list]", " --json")
        } else if topic == "drop import" {
            (
                " <file> --channel <name> [--provider-id <id>]",
                " note.txt --channel incoming",
            )
        } else if topic == "sanitize" {
            (" <inspect|strip> <file>", " strip sample.docx -o copy.docx")
        } else if topic == "ocr" {
            (" <file>", " scan.pdf --pages 1-3 --lang en-US")
        } else if topic == "meeting" {
            (" <action> [arguments]", " import note.md")
        } else {
            ("", "")
        };
        let mut flags = vec![
            "  --workspace <dir>           Workspace root (default current directory)",
            "  --json                      Write one uncolored JSON document",
            "  --ascii                     Use ASCII markers",
            "  --color=auto|always|never   Select color output",
            "  -h, --help                  Show help",
        ];
        if topic == "io" {
            flags.extend([
                "  read <provider> <operation> --source <key>",
                "  Replay one recorded source without moving a collection cursor.",
                "  Use gws, mso or telegram in an isolated .achan-read copy.",
                "  kakao compare               Check a marked synthetic bus against its reference",
                "  kakao collect               Write the index and collection checkpoint",
                "  kakao exports               List manual export handles",
                "  kakao stage <handle>        Stage a selected message or export once",
            ]);
        }
        if topic == "classify report" {
            flags.extend([
                "  --since <time>              First RFC 3339 time in the period",
                "  --until <time>              End of the period, not included",
                "  Reads shadow-labels.jsonl in the inbox state directory. Counts only.",
                "  Routing, delivery and inbox state never change.",
                "  Live stays off until a signed owner request names the report ID.",
            ]);
        }
        if topic == "compare" {
            flags.extend([
                "  --page <file>               Recorded synthetic input in the copy",
                "  --reference <file>          Independent index and cursor JSON",
                "  For a page pair, use a copy with the .achan-compare marker.",
                "  A match commits .achan-compare-state.json inside that directory.",
                "  --source <key>              Compare one recorded source in a .achan-read copy",
                "  Supply either --source or both --page and --reference.",
            ]);
        }
        if topic == "collect" {
            flags.push("  Replay one managed channel or all channels in a .achan-read copy.");
            flags.push("  A failed source does not advance its collection cursor.");
        }
        if matches!(topic, "io" | "collect" | "compare") {
            flags.extend([
                "  --bound                     Run the program bound in operator/transports.json",
                "  A provider-command binding can contact a live account. Get approval first.",
                "  Off by default. Requires a recorded source in a .achan-read copy.",
            ]);
        }
        if topic == "stage" {
            flags.push("  Use a handle from io read or collect in the same .achan-read copy.");
        }
        #[cfg(all(feature = "relay", target_os = "macos"))]
        if topic == "relay kakao" {
            flags.extend([
                "  Set --workspace to the canonical path of a marked relay directory.",
                "  doctor, status              Inspect local relay health",
                "  once, run                   Collect once or replay the recorded schedule",
                "  pause, resume               Change collection state",
                "  panel <port>                Serve the local fixture panel on 127.0.0.1",
                "  preview                     Check a marked takeover rehearsal, read-only",
                "  export                      Turn a private copy of the old relay into a checkpoint",
                "    --copy <dir>              Copy with state, bus and config.yaml, mode 0700",
                "    --rooms <file>            Runtime file with the rooms and schedule of achan",
                "    --out <file>              New checkpoint file outside the copy",
                "  takeover                    Stop both relays, then start achan paused",
                "  collect                     Collect once with sending off, after a takeover",
                "  rollback                    Stop both relays, then start the old one",
                "    --binding <file>          Both services with the SHA-256 of their files",
                "    --tool <file>             Service tool. It has no default",
                "    --apply                   Make the change. Without it only the plan is shown",
            ]);
            #[cfg(not(feature = "live"))]
            flags.push("  The fixture driver cannot send messages or control a device.");
            #[cfg(feature = "live")]
            flags.extend([
                "  In a live directory, once and run open rooms of the real app, and doctor asks",
                "  its helper. Get approval first. run repeats until TERM, INT or QUIT, and closes",
                "  the open room first. Meanwhile status works, and pause and resume leave a",
                "  request that run applies. There is no panel, and nothing is sent.",
            ]);
        }
        if topic == "item" {
            flags.extend([
                "  list [--channel NAME] [--limit 1..200] [--offset N]  Default 50",
                "  check ID                    Validate the item and proposal",
                "  plan ID                     Preview filing and get its fingerprint",
                "  apply ID --fingerprint HEX  File a human-approved plan",
                "  cleanup [--fingerprint HEX] Preview or confirm a separate trash move",
                "  apply needs a marked synthetic workspace or inbox.filing: live in the settings.",
                "  cleanup needs the marked one. Never apply unattended.",
            ]);
        }
        if topic == "skills" {
            flags.push(
                "  export DIR                  Copy skill directories without replacing edits",
            );
        }
        if topic == "drop scan" {
            flags.push("  --channel <name>            Scan one configured inbox channel");
            flags.push(
                "  --list                      Show up to 200 waiting or blocked paths per channel",
            );
        }
        if topic == "drop import" {
            flags.push("  --file ROLE=PATH            Add a supporting file (repeatable)");
            flags.push("  --channel <name>            Configured inbox channel");
            flags.push("  --provider-id <id>          Native ID for deduplication");
        }
        if matches!(topic, "prepare" | "send") {
            flags.extend([
                "  <file.json>                 Basename in delivery/requests",
                "  Default delivery is simulated. No approval command.",
                "  A separate human surface signs the prepared fingerprint.",
            ]);
        }
        if topic == "tools" {
            flags.push("  check                       Check executable files only. No login or program launch.");
            flags.push(
                "  export DIR                  Write inert tools for separate operator review",
            );
        }
        if topic == "outbox" {
            flags.extend([
                "  stage SOURCE [--as NAME]    Inspect and copy a clean workspace file",
                "  compose FILE.json           Read a private v2 request from stdin, up to 1 MiB",
            ]);
        }
        if topic == "send" {
            flags.push("  --external --fingerprint FP  Submit a signed v2 request once through provider-send");
            flags.push(
                "  --bound                     Run a fixture in a marked .achan-delivery workspace",
            );
        }
        if topic == "settlement" {
            flags.extend([
                "  <file.json>                 Basename in delivery/requests",
                "  Reads stored records only. Never sends, retries or writes.",
                "  Exit 0 means the query completed, not that delivery succeeded.",
            ]);
        }
        if topic == "sanitize" {
            flags.extend([
                "  inspect <file>              Show metadata field names and counts",
                "  strip <file> -o <output>    Verify a new copy of the same format",
                "  Use workspace paths for PDF, DOCX, PPTX, XLSX, JPEG, PNG, HWP or HWPX.",
                "  PDF strip rewrites one revision without Info, ID or XMP.",
                "  PDF forms, layers, non-link annotations, PieceInfo and hybrid references are refused.",
                "  Review page content separately. Only metadata is checked.",
                "  ZIP supports inspection only. HWP and HWPX require ahwp.",
                "  container_data counts data discarded when rebuilding the copy.",
                "  For desktop Office, strip previews, printer settings and saved paths (#17).",
                "  Use a workspace you control. Keep directories and links stable during publication.",
            ]);
        }
        if topic == "ocr" {
            flags.extend([
                "  <file>             Workspace-relative PDF, PNG or JPEG",
                "  --pages 1,3-5      Select pages (default all)",
                "  --lang ko-KR,en-US Language hints in priority order (default shown)",
                "  --flag 0.3         Crop scan lines at or below this confidence (0-1)",
                "  --clip 2:0.2-0.5   Save only a page band, measured from the top",
                "  Output goes in a new ocr-* directory under --workspace.",
            ]);
        }
        if topic == "meeting" {
            flags.push("  --kind note|transcript      Select the source kind for import");
        }
        if topic == "mcp" {
            flags.push("  Stdio uses newline-delimited JSON-RPC. Set --workspace at launch.");
        }
        if topic == "status" {
            flags.push("  --channels --json           Counts and last cursor time per channel");
        }
        if topic == "doctor" {
            flags.push(
                "  --receipts --json           Count events, historical rows and holds by reason",
            );
            flags.push("  --provider <provider>       Check one provider instead of the inbox");
            flags.push("  Use either --receipts or --provider. No provider is contacted.");
        }
        if topic == "io" {
            flags.push("  list                       Show all four providers");
            flags.push("  describe <provider>        Show each operation and its readiness");
            flags.push("    --operation NAME         Return just one operation and its next step");
            flags.push("  Choose gws, mso, telegram or kakao. No provider is contacted.");
        }
        if topic == "request" {
            flags.push("  request intake <file.json>  Record a signed non-query request once");
            flags.push("  request status <file.json>  Return only the queue state and counts");
            flags.push("  Use a filename in inbox requests/ with a detached .sig file.");
            flags.push("  Only status accepts signed content exactly equal to 'status'.");
            flags.push("  Both commands consume the same signed ID at most once.");
        }
        for (title, content) in [
            ("Usage", vec![format!("  achan {cmd}{form} [options]")]),
            ("Description", vec![format!("  {text}")]),
            ("Flags", flags.into_iter().map(str::to_owned).collect()),
            ("Examples", vec![format!("  achan {cmd}{example}")]),
        ] {
            report.section(title, None);
            lines.push(title.to_owned());
            for row in content {
                let _ = report.line(&row);
                lines.push(row);
            }
        }
    }
    if topic == "meeting" || topic.starts_with("meeting ") {
        report.section("Actions", None);
        for line in [
            "  import [file|-]        Read a workspace file or stdin (2 MiB maximum)",
            "  list                   List session metadata",
            "  show <id>              Show source IDs and current text hashes",
            "  path <id>              Print the relative state file path",
            "  version <id> <version> Verify a checkpoint and show its content hash",
            "  examples               Count enabled corrections",
            "  suggest <id>           Read one pending suggestion as JSON from stdin",
            "  Decisions and confirmation require the human review surface.",
            "  Writes take the workspace inbox lock. The desktop app does not,",
            "  so close it before import or suggest. On a conflict, reload.",
        ] {
            let _ = report.line(line);
            lines.push(line.to_string());
        }
    }
    if args.json {
        println!("{}", json!({"help":lines}));
        ExitCode::SUCCESS
    } else {
        print_report(args, report)
    }
}

// Local diagnostics point to a configuration entry without echoing a filesystem path.
fn drop_field(channel: &str, index: usize) -> String {
    let simple = !channel.is_empty()
        && channel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b));
    let key = if simple {
        format!(".{channel}")
    } else {
        format!("[{channel:?}]")
    };
    format!("inbox.channels{key}.drop_paths[{index}]")
}

fn reason(error: Error) -> String {
    match error {
        Error::MissingWorkspaceConfig => "workspace.config.yaml not found, run from the workspace root or pass --workspace",
        Error::Config => "invalid workspace configuration, check workspace.config.yaml",
        Error::NonAsciiPath(field) => {
            return format!(
                "Invalid inbox.{field}. With owner_requests enabled, use only ASCII characters."
            );
        }
        Error::DropPath { channel, index, rule } => {
            let field = drop_field(&channel, index);
            return format!("Invalid {field}. With owner_requests enabled, {rule}.");
        }
        Error::DropPathIo { channel, index } => {
            let field = drop_field(&channel, index);
            return format!("Cannot inspect {field}. Check access to every drop path component.");
        }
        Error::Receipt => "invalid receipt log, check each JSONL row",
        Error::Cursor => "invalid cursor log, check each JSONL row",
        Error::Manifest => "invalid item manifest, check its schema and item ID",
        Error::Terminal { path, rule } => {
            return format!("Cannot read the settled item {path:?}. New imports stay refused. To continue, {rule}.");
        }
        Error::Input => "invalid drop, check the input file and provider ID",
        Error::Channel => "unknown channel, check inbox.channels",
        Error::MissingManifest => "pending item has no manifest, check its directory",
        Error::MissingReceipt => "pending item has no intake receipt, replay its drop",
        Error::AmbiguousIdentity => concat!(
            "nothing was imported. An earlier import without a provider ID has the same bytes. ",
            "Check whether this is the same event. If it is a different event, keep the source file. ",
            "This version cannot import it."
        ),
        Error::SourceChanged => {
            "nothing was imported. The source changed during copying. Wait until the file is stable, then retry."
        }
        Error::Conflict => concat!(
            "import conflict. Another writer may have changed the receipt history. ",
            "Stop it and repeat the same import. Check receipt history if the conflict returns. ",
            "If there is a pending item, compare its manifest and files."
        ),
        Error::Io => "file operation failed, check file access and free space",
    }
    .to_owned()
}

fn request_reason(error: RequestError) -> &'static str {
    match error {
        RequestError::Configuration => {
            "Owner requests are not configured safely. Check the owner, signer list and inbox paths."
        }
        RequestError::Location => {
            "Invalid request file. Use a regular JSON file directly in the request directory."
        }
        RequestError::Malformed => {
            "Invalid request record. Check the schema, required fields and time interval."
        }
        RequestError::WrongOperation => {
            "Wrong request operation. Use request status only for signed content exactly equal to 'status' and request intake for other content."
        }
        RequestError::Forwarded => {
            "Forwarded request refused. Obtain the original directly from the owner."
        }
        RequestError::Edited => {
            "Edited request or signature mismatch. Check the original bytes, fingerprint and signing namespace."
        }
        RequestError::LifetimeTooLong => {
            "Request lifetime exceeds 1 hour. Sign a fresh request with a shorter validity period."
        }
        RequestError::Future => "Request creation time is in the future. Check the clocks.",
        RequestError::Expired => "Request expired. Obtain a fresh signed request.",
        RequestError::Unattributed => {
            "Missing or unreadable signature. Supply the original detached signature."
        }
        RequestError::Unauthorized => {
            "Unauthorized owner or key. Check the principal and allowed signers."
        }
        RequestError::VerifierUnavailable => {
            "Signature verifier unavailable. Install OpenSSH with ssh-keygen -Y verify support."
        }
        RequestError::Duplicate => {
            "Request ID already recorded. Check the replay ledger before proceeding."
        }
        RequestError::Ledger => {
            "Invalid replay ledger. Check its integrity and restore trusted history."
        }
        RequestError::Io => {
            "Cannot confirm that the owner request was recorded. Check storage and the replay ledger before retrying."
        }
    }
}

// The core loader checks paths inside the config. Also check the config itself.
fn read_workspace(root: &Path) -> achan_core::Result<Workspace> {
    Workspace::load_unlinked(root)
}

// Counts by cause for a failure that pending items explain. No ID or path.
fn held_pending(ws: &Workspace, error: &Error) -> Option<serde_json::Value> {
    if !matches!(
        error,
        Error::Manifest | Error::MissingManifest | Error::MissingReceipt
    ) {
        return None;
    }
    let counts = ws.pending_diagnostics().ok()?;
    (counts.held > 0).then(|| json!(counts))
}

// What stops the settled items from being read, and so every new import. The
// path is relative to the inbox. A plain file error has none.
fn terminal_report(error: &Error) -> serde_json::Value {
    let mut value = json!({"error":reason(error.clone())});
    if let Error::Terminal { path, .. } = error {
        value["path"] = json!(path);
    }
    value
}

// The receipt report names no channel, item or path. The plain doctor does.
fn redacted(error: Error) -> String {
    match error {
        Error::DropPath { .. } | Error::NonAsciiPath(_) => {
            "invalid workspace configuration, check inbox settings".to_owned()
        }
        Error::DropPathIo { .. } => reason(Error::Io),
        Error::Terminal { .. } => {
            "cannot read a settled item, run achan doctor to see which one".to_owned()
        }
        e => reason(e),
    }
}

fn receipt_report(root: &Path) -> (serde_json::Value, bool) {
    let scan = read_workspace(root).map(|ws| {
        let (mut result, error) = match ws.receipt_diagnostics() {
            // A complete scan is not a health check. A clean receipt log still
            // needs the normal cursor, manifest and pending receipt checks.
            Ok(counts) => {
                let error = if counts.held > 0 {
                    Some(Error::Receipt)
                } else {
                    ws.inspect().err()
                };
                (json!({"receipts":counts}), error)
            }
            // A log that cannot be read has no counts to report.
            Err(e) => (json!({}), Some(e)),
        };
        // The first problem must not hide an item that blocks its repair.
        let terminal = ws.check_terminal().err();
        if let Some(error) = &terminal {
            result["terminal"] = json!({"error":redacted(error.clone())});
        }
        if let Some(pending) = error.as_ref().and_then(|e| held_pending(&ws, e)) {
            result["pending"] = pending;
        }
        (result, error.or(terminal))
    });
    let (mut result, error) = scan.unwrap_or_else(|e| (json!({}), Some(e)));
    let failed = error.is_some();
    result["ok"] = (!failed).into();
    if let Some(error) = error {
        result["error"] = redacted(error).into();
    }
    (result, failed)
}

fn request_status_report(report: &mut Report, status: RequestStatus) -> serde_json::Value {
    let RequestStatus::Available {
        pending,
        receipts,
        cursors,
    } = status
    else {
        report.kv(
            &[("State", "unavailable".to_owned())],
            2,
            &Default::default(),
        );
        return json!({"state":"unavailable"});
    };
    let state = if pending == 0 { "empty" } else { "pending" };
    report.kv(
        &[
            ("State", state.to_owned()),
            ("Pending", pending.to_string()),
            ("Receipts", receipts.to_string()),
            ("Cursors", cursors.to_string()),
        ],
        2,
        &Default::default(),
    );
    json!({"state":state,"counts":{"pending":pending,"receipts":receipts,"cursors":cursors}})
}

fn main() -> ExitCode {
    if let Some(code) = provider_io::runner::helper() {
        return code;
    }
    if env::args_os().skip(1).eq(["--version"]) {
        println!("achan {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    // Never render parser errors. They quote untrusted argument values.
    let Ok(args) = Args::try_parse() else {
        return usage();
    };
    let mut report = Report::new(
        columns(io::stdout().is_terminal()),
        ascii_markers(variable, args.ascii),
        Default::default(),
    );
    let cmd = args.command.as_ref();
    if let Some(Command::Help { topic }) = cmd {
        return help(&args, report, &topic.join(" "));
    }
    if args.help {
        return help(
            &args,
            report,
            match cmd {
                Some(Command::Classify { .. }) => "classify report",
                Some(Command::Compare { .. }) => "compare",
                Some(Command::Collect { .. }) => "collect",
                Some(Command::Stage { .. }) => "stage",
                Some(Command::Manifest) => "manifest",
                Some(Command::Skills { .. }) => "skills",
                Some(Command::Item { .. }) => "item",
                Some(Command::Drop {
                    action: Some(Action::Scan { .. }),
                }) => "drop scan",
                Some(Command::Mcp) => "mcp",
                Some(Command::Io { .. }) => "io",
                #[cfg(all(feature = "relay", target_os = "macos"))]
                Some(Command::Relay { .. }) => "relay kakao",
                Some(Command::Request { .. }) => "request",
                Some(Command::Meeting { .. }) => "meeting",
                Some(Command::Ocr(_)) => "ocr",
                Some(Command::Sanitize { .. }) => "sanitize",
                Some(Command::Status { .. }) => "status",
                Some(Command::Doctor { .. }) => "doctor",
                Some(Command::Tools { .. }) => "tools",
                Some(Command::Outbox { .. }) => "outbox",
                Some(Command::Prepare { .. }) => "prepare",
                Some(Command::Send { .. }) => "send",
                Some(Command::Settlement { .. }) => "settlement",
                Some(Command::Drop { .. }) => "drop import",
                _ => "",
            },
        );
    }
    let workspace = || read_workspace(&args.workspace);
    let (result, failed) = match cmd {
        #[cfg(all(feature = "relay", target_os = "macos"))]
        Some(Command::Relay {
            role: Some(relay::Role::Kakao {
                action: Some(action),
            }),
        }) => relay::run(&args.workspace, action, args.json, &mut report),
        Some(Command::Classify {
            action:
                Some(classify::Classify::Report {
                    since: Some(since),
                    until: Some(until),
                }),
        }) => classify::run(&args.workspace, since, until, &mut report),
        Some(Command::Compare {
            page: Some(page),
            reference: Some(reference),
            source: None,
            bound: false,
        }) => compare::run(&args.workspace, page, reference, &mut report),
        Some(Command::Compare {
            source: Some(key),
            page: None,
            reference: None,
            bound,
        }) => provider_io::run(&args.workspace, Query::Compare(key, *bound), &mut report),
        Some(Command::Collect {
            channel: Some(channel),
            bound,
        }) => provider_io::run(
            &args.workspace,
            Query::Collect(channel, *bound),
            &mut report,
        ),
        Some(Command::Stage {
            handle: Some(handle),
        }) => provider_io::run(&args.workspace, Query::Stage(handle), &mut report),
        Some(Command::Tools {
            action: Some(action),
        }) => inbox::render("Tools", tools::run(action), &mut report),
        Some(Command::Skills {
            action: Some(action),
        }) => {
            let result = match action {
                SkillAction::List => skills::list(),
                SkillAction::Export { dir } => skills::export(dir),
            };
            inbox::render("Skills", result, &mut report)
        }
        Some(Command::Item {
            action: Some(action),
        }) => inbox::render("Item", inbox::run(&args.workspace, action), &mut report),
        Some(Command::Drop {
            action: Some(Action::Scan { channel, list }),
        }) => {
            let result = workspace().and_then(|ws| ws.scan_drops(channel.as_deref(), *list));
            inbox::render("Drop scan", inbox::scan(result), &mut report)
        }
        Some(Command::Manifest) => {
            let version = env!("CARGO_PKG_VERSION");
            report.header("achan", "Manifest", None);
            report.kv(
                &[
                    ("Name", "achan".to_owned()),
                    ("Version", version.to_owned()),
                ],
                2,
                &Default::default(),
            );
            (
                json!({
                    "name":"achan", "version":version, "mcp":mcp::manifest(), "skills":skills::manifest(),
                    "consolePlugin":{"path":"console/plugin.ts","api":1}
                }),
                false,
            )
        }
        Some(Command::Mcp) => {
            return match mcp::run(&args.workspace) {
                Ok(()) => ExitCode::SUCCESS,
                Err(_) => {
                    diagnostic(
                        Some(&args),
                        "MCP failed, check the workspace root and stdio connection",
                    );
                    ExitCode::FAILURE
                }
            };
        }
        Some(Command::Sanitize {
            action: Some(command),
        }) => match sanitize::run(&args.workspace, command, &mut report) {
            Ok(value) => (value, false),
            Err(e) => {
                diagnostic(Some(&args), e);
                return ExitCode::FAILURE;
            }
        },
        Some(Command::Ocr(command)) => match ocr::run(&args.workspace, command, &mut report) {
            Ok(value) => (value, false),
            Err(e) => {
                diagnostic(Some(&args), e);
                return ExitCode::FAILURE;
            }
        },
        Some(Command::Meeting {
            action: Some(command),
        }) => match meeting::run(&args.workspace, command, &mut report) {
            Ok(value) => (value, false),
            Err(e) => {
                diagnostic(Some(&args), meeting::reason(e));
                return ExitCode::FAILURE;
            }
        },
        Some(Command::Request {
            action: Some(action),
        }) => {
            let (name, query) = match action {
                RequestAction::Intake { file: Some(name) } => (name, false),
                RequestAction::Status { file: Some(name) } => (name, true),
                _ => return usage(),
            };
            let result = read_workspace(&args.workspace)
                .map_err(|error| {
                    let code = if matches!(error, Error::Io | Error::DropPathIo { .. }) {
                        RequestError::Io
                    } else {
                        RequestError::Configuration
                    };
                    // Only local intake diagnostics may identify a configured channel.
                    let message = match error {
                        Error::DropPathIo { .. } if query => {
                            "Cannot inspect a channel drop path. Check access to every component."
                                .to_owned()
                        }
                        Error::DropPath { rule, .. } if query => {
                            format!(
                                "Invalid channel drop path. With owner_requests enabled, {rule}."
                            )
                        }
                        Error::MissingWorkspaceConfig => reason(Error::Config),
                        other => reason(other),
                    };
                    (code, message)
                })
                .and_then(|ws| {
                    if query {
                        ws.request_status(name).map(Some)
                    } else {
                        ws.intake_request(name).map(|()| None)
                    }
                    .map_err(|error| (error, request_reason(error).to_owned()))
                });
            match result {
                Ok(Some(status)) => (request_status_report(&mut report, status), false),
                Ok(None) => {
                    report.bullet(MarkerName::Ok, "Recorded one signed owner request", false);
                    (json!({"ok":true, "outcome":"recorded"}), false)
                }
                Err((e, message)) => {
                    if !args.json {
                        diagnostic(Some(&args), &message);
                        return ExitCode::FAILURE;
                    }
                    (json!({"ok":false, "reason":e, "error":message}), true)
                }
            }
        }
        Some(Command::Outbox {
            action: Some(action),
        }) => inbox::render(
            "Outbox",
            delivery::outbox(&args.workspace, action),
            &mut report,
        ),
        Some(Command::Prepare { file: Some(file) }) => {
            delivery::run(&args.workspace, file, false, false, None, &mut report)
        }
        Some(Command::Send {
            file: Some(file),
            bound,
            external,
            fingerprint,
        }) if *external == fingerprint.is_some() => delivery::run(
            &args.workspace,
            file,
            true,
            *bound,
            fingerprint.as_deref(),
            &mut report,
        ),
        Some(Command::Settlement { file: Some(file) }) => {
            delivery::settlement(&args.workspace, file, &mut report)
        }
        Some(Command::Drop {
            action:
                Some(Action::Import {
                    file: Some(file),
                    channel: Some(channel),
                    provider_id,
                    extra,
                }),
        }) => {
            let input = Drop {
                file,
                channel,
                provider_id: provider_id.as_deref(),
            };
            if !Drop::supported_name(file)
                || extra.iter().any(|(_, path)| !Drop::supported_name(path))
            {
                inbox::render(
                    "Drop import",
                    json!({
                        "ok":false, "reason":"invalid_input",
                        "message":"A file name is not supported for import.",
                        "next":"Rename the file before importing it.",
                    }),
                    &mut report,
                )
            } else if !extra.is_empty() {
                let result = workspace().and_then(|ws| ws.import_files(input, extra));
                inbox::render("Drop import", inbox::bundle(result), &mut report)
            } else {
                let outcome = match workspace().and_then(|ws| ws.import(input)) {
                    Ok(outcome) => outcome,
                    Err(e) => {
                        let message = reason(e.clone());
                        diagnostic(Some(&args), &message);
                        if args.json && matches!(e, Error::Terminal { .. }) {
                            println!(
                                "{}",
                                json!({"ok":false, "error":message, "terminal":terminal_report(&e)})
                            );
                        }
                        return ExitCode::FAILURE;
                    }
                };
                report.bullet(
                    MarkerName::Ok,
                    match outcome {
                        Outcome::Imported => "Imported one pending item",
                        Outcome::Recovered => "Restored the intake receipt",
                        Outcome::Duplicate => "Already recorded",
                    },
                    false,
                );
                (json!({"outcome": outcome}), false)
            }
        }
        Some(Command::Status { channels: true }) => {
            if !args.json {
                diagnostic(
                    Some(&args),
                    "missing --json, run achan status --channels --json",
                );
                return ExitCode::from(2);
            }
            let value = read_workspace(&args.workspace).and_then(|ws| {
                let channels = ws.channel_status()?;
                Ok(json!({"ok":true, "channels":channels}))
            });
            (
                value.unwrap_or_else(|e| json!({"ok":false, "error":reason(e)})),
                false,
            )
        }
        Some(Command::Io {
            action: Some(action),
        }) => {
            let query = match action {
                IoAction::Kakao { action } => Query::Kakao(action),
                IoAction::List => Query::List,
                IoAction::Read {
                    provider: Some(provider),
                    operation: Some(operation),
                    source: Some(source),
                    bound,
                } => Query::Read(provider, operation, source, *bound),
                IoAction::Read { .. } => return usage(),
                IoAction::Describe {
                    provider: Some(name),
                    operation,
                } => Query::Describe(name, operation.as_deref()),
                IoAction::Describe { provider: None, .. } => return usage(),
            };
            provider_io::run(&args.workspace, query, &mut report)
        }
        Some(Command::Doctor {
            provider: Some(name),
            receipts: false,
        }) => provider_io::run(&args.workspace, Query::Doctor(name), &mut report),
        Some(Command::Doctor {
            receipts: true,
            provider: None,
        }) => {
            if !args.json {
                diagnostic(
                    Some(&args),
                    "missing --json, run achan doctor --receipts --json",
                );
                return ExitCode::from(2);
            }
            receipt_report(&args.workspace)
        }
        Some(
            Command::Status { channels: false }
            | Command::Doctor {
                receipts: false,
                provider: None,
            },
        ) => {
            let doctor = matches!(cmd, Some(Command::Doctor { .. }));
            report.header("achan", if doctor { "Doctor" } else { "Status" }, None);
            let mut held = None;
            let mut blocked = None;
            let mut filing = None;
            let snapshot = workspace().and_then(|ws| {
                filing = doctor.then(|| ws.filing_report());
                let counts = ws
                    .inspect()
                    .inspect_err(|error| held = held_pending(&ws, error));
                if doctor {
                    blocked = ws.check_terminal().err();
                }
                match &blocked {
                    Some(error) if counts.is_ok() => Err(error.clone()),
                    _ => counts,
                }
            });
            let failed = snapshot.is_err();
            let mut failures = i64::from(failed);
            let mut value = match snapshot {
                Ok(counts) => {
                    report.section("Inbox", None).kv(
                        &[
                            ("Pending", counts.pending.to_string()),
                            ("Receipts", counts.receipts.to_string()),
                            ("Cursors", counts.cursors.to_string()),
                        ],
                        2,
                        &Default::default(),
                    );
                    json!({"ok":true, "counts": counts})
                }
                Err(e) => {
                    let section = report.section("Attention", None);
                    // First, because it refuses the replay a held item needs.
                    if let Some(first) = blocked.as_ref().filter(|first| **first != e) {
                        failures += 1;
                        section.bullet(MarkerName::Fail, &reason(first.clone()), false);
                    }
                    let message = reason(e);
                    section.bullet(MarkerName::Fail, &message, false);
                    let mut value = json!({"ok":false, "error": message});
                    if let Some(first) = &blocked {
                        value["terminal"] = terminal_report(first);
                    }
                    if let Some(pending) = held {
                        let rows: Vec<_> = pending["reasons"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(cause, count)| (cause.as_str(), count.to_string()))
                            .collect();
                        section.kv(&rows, 2, &Default::default());
                        value["pending"] = pending;
                    }
                    value
                }
            };
            if let Some(filing) = filing {
                let count = |n: Option<usize>| n.map_or("unknown".into(), |n| n.to_string());
                let foreign = filing.foreign_routes.as_ref();
                report.section("Filing", None).kv(
                    &[
                        ("Switch", filing.switch.into()),
                        ("Unfinished", count(filing.unfinished)),
                        ("Routed by other tools", count(foreign.map(|n| n.total))),
                        (
                            "After the first by achan",
                            count(foreign.map(|n| n.after_first_achan)),
                        ),
                    ],
                    2,
                    &Default::default(),
                );
                value["filing"] = json!(filing);
            }
            if doctor {
                report.summary(&Counts {
                    failed: failures,
                    ok: i64::from(!failed),
                    ..Default::default()
                });
            }
            (value, failed && doctor)
        }
        _ => return usage(),
    };
    if result.is_null() {
        // The command printed its own output.
    } else if args.json {
        println!("{result}");
    } else if print_report(&args, report) != ExitCode::SUCCESS {
        return ExitCode::FAILURE;
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

#[test]
fn changed_source_advises_retry_only_when_stable() {
    let text = reason(Error::SourceChanged);
    assert!(text.contains("nothing was imported"));
    assert!(text.contains("source changed during copying"));
    assert!(text.contains("Wait until the file is stable, then retry"));
    assert!(reason(Error::Conflict).contains("pending item"));
}
