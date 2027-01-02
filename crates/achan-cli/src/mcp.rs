//! Read-only MCP over stdio. Never print diagnostics or CLI reports to stdout.
use super::read_workspace;
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, Read, Write},
    path::Path,
};

const STATUS: &str = "achan_status";
const PENDING: &str = "achan_pending";
const INSPECT: &str = "achan_inspect";
const DOCTOR: &str = "achan_doctor";
const CHECK: &str = "achan_item_check";
const PLAN: &str = "achan_item_plan";
const TOOLS: [(&str, &str); 6] = [
    (STATUS, "Count pending items, receipts and cursors."),
    (PENDING, "List pending item identifiers in sorted order."),
    (
        INSPECT,
        "Inspect metadata in a workspace-relative file without changing it.",
    ),
    (
        DOCTOR,
        "Check inbox evidence and terminal manifests without writing.",
    ),
    (
        CHECK,
        "Check a pending item and its proposal. Returns issue codes only.",
    ),
    (
        PLAN,
        "Preview filing readiness and counts. No paths or authority.",
    ),
];

pub(super) fn manifest() -> Value {
    let tools: Vec<_> = TOOLS
        .iter()
        .map(|(name, _)| json!({"name":name, "readOnly":true}))
        .collect();
    json!({"server":"achan", "tools":tools})
}

fn list() -> Value {
    let tools: Vec<_> = TOOLS
        .iter()
        .map(|&(name, description)| {
            let mut schema = json!({"type":"object","properties":{},"additionalProperties":false});
            if matches!(name, CHECK | PLAN) {
                schema["properties"]["id"] = json!({"type":"string","minLength":1});
                schema["required"] = json!(["id"]);
            }
            if name == INSPECT {
                schema["properties"]["path"] = json!({"type":"string","minLength":1});
                schema["required"] = json!(["path"]);
            }
            json!({
                "name":name, "description":description, "inputSchema":schema,
                "annotations":{"readOnlyHint":true, "destructiveHint":false, "openWorldHint":false}
            })
        })
        .collect();
    json!({"tools":tools})
}

#[derive(Clone, Copy)]
struct RpcError(i32, &'static str);

const INVALID_PARAMS: RpcError = RpcError(
    -32602,
    "Invalid parameters. Check the method and tool input schema.",
);
const INVALID_REQUEST: RpcError = RpcError(
    -32600,
    "Invalid request. Check JSON-RPC 2.0 and session initialization.",
);
const PARSE_ERROR: RpcError = RpcError(
    -32700,
    "Invalid JSON frame. Send one JSON object per line up to 1 MiB.",
);
const UNKNOWN_METHOD: RpcError = RpcError(
    -32601,
    "Method not found. Check the advertised capabilities.",
);

impl RpcError {
    fn response(self, id: &Value) -> Value {
        json!({"jsonrpc":"2.0","id":id,"error":{"code":self.0,"message":self.1}})
    }
}

fn call(root: &Path, params: &Value) -> Result<Value, RpcError> {
    if params
        .as_object()
        .ok_or(INVALID_PARAMS)?
        .keys()
        .any(|key| !matches!(key.as_str(), "name" | "arguments" | "_meta"))
    {
        return Err(INVALID_PARAMS);
    }
    let name = params["name"].as_str().ok_or(INVALID_PARAMS)?;
    let empty = json!({});
    let args = params
        .get("arguments")
        .unwrap_or(&empty)
        .as_object()
        .ok_or(INVALID_PARAMS)?;
    let result = match name {
        // Do not follow the launch directory if it has since become a link.
        _ if !root.canonicalize().is_ok_and(|current| current == root) =>
            Err("Workspace moved or unavailable. Check the root and restart the server."),
        DOCTOR if args.is_empty() => read_workspace(root)
            .and_then(|ws| {
                ws.check_terminal()?;
                ws.inspect()
            })
            .map(|counts| json!({
                "ok":true, "reason":"ok", "message":"Verified inbox records.",
                "next":"achan item list --json", "counts":counts
            }))
            .map_err(|_| "Cannot verify inbox records. Run achan doctor --json locally."),
        CHECK | PLAN if args.len() == 1 => {
            let id = args.get("id")
                .and_then(Value::as_str)
                .filter(|id| {
                    !id.is_empty() && !matches!(*id, "." | "..")
                        && !id.contains(['/', '\\', ':']) && !id.chars().any(char::is_control)
                })
                .ok_or(INVALID_PARAMS)?;
            read_workspace(root)
                .and_then(|ws| if name == CHECK { ws.item_check(id) } else { ws.item_plan(id) })
                .map(|v| {
                    let mut result = json!({
                        "ok":v["ok"], "reason":v["reason"], "message":v["message"], "next":v["next"]
                    });
                    for key in ["problems", "summary_problems"] {
                        if let Some(codes) = v[key].as_array() {
                            result[key] = json!(codes);
                        }
                    }
                    for key in ["renames", "conflicts"] {
                        if let Some(rows) = v[key].as_array() {
                            result[key] = json!(rows.len());
                        }
                    }
                    result
                })
                .map_err(|_| "Cannot verify this item. Check the pending ID with achan item list.")
        }
        STATUS if args.is_empty() => read_workspace(root)
            .and_then(|ws| ws.inspect())
            .map(|report| json!(report))
            .map_err(|_| "Cannot verify inbox counts. Check configuration and receipts with achan doctor."),
        PENDING if args.is_empty() => read_workspace(root)
            .and_then(|ws| ws.pending_ids())
            .map(|ids| json!({"count":ids.len(), "ids":ids}))
            .map_err(|_| "Cannot list pending IDs. Check inbox records and receipts with achan doctor."),
        INSPECT if args.len() == 1 => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .filter(|p| !p.is_empty())
                .ok_or(INVALID_PARAMS)?;
            achan_sanitize::inspect(root, Path::new(path))
                .map(|report| json!(report))
                .map_err(|error| match error {
                    achan_sanitize::Error::Input => "Invalid path. Use a workspace-relative file without symlinks.",
                    _ => "Metadata inspection failed. Check the file and supported formats with achan help sanitize.",
                })
        }
        _ => return Err(INVALID_PARAMS),
    };
    Ok(match result {
        Ok(data) => json!({
            "content":[{"type":"text","text":data.to_string()}],
            "structuredContent":data, "isError":false
        }),
        Err(message) => json!({
            "content":[{"type":"text","text":message}],
            "isError":true
        }),
    })
}

const STATELESS: &str = "2026-07-28";
const LEGACY: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";

#[derive(PartialEq)]
enum Phase {
    New,
    Initializing,
    Ready,
}

fn dispatch(root: &Path, request: Value, phase: &mut Phase) -> Option<Value> {
    let Some(method) = request["method"].as_str() else {
        return Some(INVALID_REQUEST.response(&Value::Null));
    };
    if request["jsonrpc"] != "2.0"
        || request.get("result").is_some()
        || request.get("error").is_some()
    {
        return Some(INVALID_REQUEST.response(&Value::Null));
    }
    let empty = json!({});
    let params = request.get("params").unwrap_or(&empty);
    let Some(id) = request.get("id") else {
        // Notifications never receive replies or invoke tools.
        if method == "notifications/initialized"
            && *phase == Phase::Initializing
            && params.is_object()
        {
            *phase = Phase::Ready;
        }
        return None;
    };
    if !(id.is_string() || id.is_i64() || id.is_u64()) {
        return Some(INVALID_REQUEST.response(&Value::Null));
    }
    if !params.is_object() {
        return Some(INVALID_PARAMS.response(id));
    }
    let stateless = match params["_meta"].get(VERSION_KEY) {
        None => false,
        Some(version) if version == STATELESS => true,
        Some(version) => {
            return Some(json!({"jsonrpc":"2.0","id":id,"error":{
                "code":-32022,
                "message":concat!(
                    "Unsupported protocol version. Retry with a supported version from ",
                    "data.supported or initialize without the version in _meta."
                ),
                "data":{"supported":[STATELESS],"requested":version}
            }}));
        }
    };
    let info = json!({"name":"achan","version":env!("CARGO_PKG_VERSION")});
    let capabilities = json!({"tools":{"listChanged":false}});
    let result = match method {
        "ping" => Ok(json!({})),
        "server/discover" if stateless => Ok(json!({
            "supportedVersions":[STATELESS],"capabilities":capabilities,
            "_meta":{"io.modelcontextprotocol/serverInfo":info}
        })),
        "initialize" if stateless || *phase != Phase::New => Err(INVALID_REQUEST),
        "initialize" => {
            let Some(requested) = params["protocolVersion"].as_str() else {
                return Some(INVALID_PARAMS.response(id));
            };
            let version = if LEGACY.contains(&requested) {
                requested
            } else {
                LEGACY[0]
            };
            *phase = Phase::Initializing;
            Ok(json!({"protocolVersion":version, "capabilities":capabilities, "serverInfo":info}))
        }
        "tools/list" | "tools/call" if !stateless && *phase != Phase::Ready => Err(INVALID_REQUEST),
        "tools/list" => Ok(list()),
        "tools/call" => call(root, params),
        _ => Err(UNKNOWN_METHOD),
    };
    Some(match result {
        Ok(mut value) => {
            if stateless {
                value["resultType"] = json!("complete");
            }
            json!({"jsonrpc":"2.0","id":id,"result":value})
        }
        Err(error) => error.response(id),
    })
}

pub(super) fn run(root: &Path) -> io::Result<()> {
    const MAX_FRAME: u64 = 1024 * 1024;
    let root = root.canonicalize()?;
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut phase = Phase::New;
    let mut frame = Vec::new();
    loop {
        frame.clear();
        // Reserve room for either LF or CRLF outside the payload limit.
        let n = input
            .by_ref()
            .take(MAX_FRAME + 2)
            .read_until(b'\n', &mut frame)?;
        if n == 0 {
            return Ok(());
        }
        let payload = frame
            .strip_suffix(b"\r\n")
            .or_else(|| frame.strip_suffix(b"\n"))
            .unwrap_or(&frame);
        let response = if payload.len() as u64 > MAX_FRAME {
            // Discard the whole line. A suffix cannot start another request.
            if !frame.ends_with(b"\n") {
                input.skip_until(b'\n')?;
            }
            PARSE_ERROR.response(&Value::Null)
        } else {
            match serde_json::from_slice(payload) {
                Ok(request) => match dispatch(&root, request, &mut phase) {
                    Some(response) => response,
                    None => continue,
                },
                Err(_) => PARSE_ERROR.response(&Value::Null),
            }
        };
        writeln!(output, "{response}")?;
        output.flush()?;
    }
}
