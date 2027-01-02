use super::*;
use serde_json::json;
use std::{io::Write, process::Stdio};

const PDF: &[u8] = include_bytes!("../fixtures/sanitize/classic.pdf");

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    request(id, "tools/call", json!({"name":name,"arguments":arguments}))
}

fn exchange(root: &Path, wire: &str) -> Vec<Value> {
    let mut child = achan(root)
        .args(["mcp", "--color=always"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // Write while the answers are read. A full pipe would block both sides.
    let mut stdin = child.stdin.take().unwrap();
    let output = std::thread::scope(|scope| {
        scope.spawn(move || stdin.write_all(wire.as_bytes()).unwrap());
        child.wait_with_output().unwrap()
    });
    let text = check(output, 0);
    for secret in [
        "PRIVATE_MARKER",
        "legacy-key",
        "자료.txt",
        "workspace.config.yaml",
    ] {
        assert!(!text.contains(secret), "disclosed private data");
    }
    text.lines()
        .map(|line| {
            let response: Value = serde_json::from_str(line).unwrap();
            assert_eq!(response["jsonrpc"], "2.0");
            assert_ne!(
                response.get("result").is_some(),
                response.get("error").is_some()
            );
            response
        })
        .collect()
}

fn session(root: &Path, requests: &[Value]) -> Vec<Value> {
    let init = request(
        0,
        "initialize",
        json!({
            "protocolVersion":"2025-11-25", "clientInfo":{"name":"test","version":"1"},
            "capabilities":{}
        }),
    );
    let mut wire = format!("{init}\n");
    wire.push_str("{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n");
    for message in requests {
        wire.push_str(&format!("{message}\n"));
    }
    let mut responses = exchange(root, &wire);
    assert_eq!(responses.len(), requests.len() + 1);
    let hello = responses.remove(0);
    assert_eq!(hello["id"], 0);
    assert_eq!(hello["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(hello["result"]["serverInfo"]["name"], "achan");
    assert!(hello["result"]["capabilities"]["tools"].is_object());
    for (resp, req) in responses.iter().zip(requests) {
        assert_eq!(resp["id"], req["id"]);
    }
    responses
}

#[test]
fn tool_list_matches_read_only_manifest_without_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let out = check(
        achan(root).args(["manifest", "--json"]).output().unwrap(),
        0,
    );
    let manifest: Value = serde_json::from_str(&out).unwrap();
    let listed = session(root, &[request(1, "tools/list", json!({}))]);
    let tools = listed[0]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    let advertised = manifest["mcp"]["tools"].as_array().unwrap();
    assert_eq!(advertised.len(), tools.len());
    for (tool, entry) in tools.iter().zip(advertised) {
        assert_eq!(entry["name"], tool["name"]);
        assert_eq!(entry["readOnly"], true);
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    // Suite also probes stateless discovery in a fresh process.
    let meta = json!({"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{}}});
    let discover = request(1, "server/discover", meta.clone());
    let list = request(2, "tools/list", meta);
    let stateless = exchange(root, &format!("{discover}\n{list}\n"));
    assert_eq!(stateless[0]["result"]["resultType"], "complete");
    assert_eq!(stateless[1]["result"]["tools"], Value::Array(tools.clone()));
    assert!(snapshot(root).is_empty());
}

#[test]
fn invalid_initialize_reports_session_error_without_changing_phase() {
    let tmp = tempfile::tempdir().unwrap();
    let params = json!({"protocolVersion":"2025-11-25","capabilities":{},
        "clientInfo":{"name":"test","version":"1"}});
    let mut stateless = params.clone();
    stateless["_meta"] = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28"});
    let mut wire = String::new();
    for message in [
        request(1, "initialize", stateless),
        request(2, "initialize", params.clone()),
        request(3, "initialize", params.clone()),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        request(4, "initialize", params),
        request(5, "tools/list", json!({})),
        request(6, "unknown", json!({})),
    ] {
        wire.push_str(&format!("{message}\n"));
    }
    let replies = exchange(tmp.path(), &wire);
    assert_eq!(replies.len(), 6);
    for id in [1, 3, 4] {
        let reply = &replies[id - 1];
        assert_eq!(reply["id"], id);
        assert_eq!(reply["error"]["code"], -32600);
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("session initialization")
        );
    }
    assert_eq!(replies[1]["result"]["protocolVersion"], "2025-11-25");
    assert!(replies[4]["result"]["tools"].is_array());
    assert_eq!(replies[5]["error"]["code"], -32601);
}

#[test]
fn unsupported_version_preserves_the_request_and_explains_recovery() {
    let tmp = tempfile::tempdir().unwrap();
    for version in [json!(42), json!("unknown"), json!({"other":true})] {
        let discover = |id, value| {
            request(
                id,
                "server/discover",
                json!({"_meta":{"io.modelcontextprotocol/protocolVersion":value}}),
            )
        };
        let invalid = discover(1, version.clone());
        let retry = discover(2, json!("2026-07-28"));
        let replies = exchange(tmp.path(), &format!("{invalid}\n{retry}\n"));
        assert_eq!(replies.len(), 2);
        let error = &replies[0]["error"];
        assert_eq!(replies[0]["id"], 1);
        assert_eq!(error["code"], -32022);
        assert_eq!(error["data"]["requested"], version);
        assert_eq!(error["data"]["supported"], json!(["2026-07-28"]));
        let message = error["message"].as_str().unwrap();
        assert!(message.contains("Retry") && message.contains("supported version"));
        assert_eq!(replies[1]["result"]["resultType"], "complete");
    }
}

#[test]
fn status_pending_and_inspection_do_not_disclose_item_text_or_write() {
    let tmp = fixture();
    let root = tmp.path();
    fs::write(
        root.join("workspace.config.yaml"),
        CONFIG
            .replace("items/pending", "queue")
            .replace("manifest.yaml", "item.yml"),
    )
    .unwrap();
    let state = root.join("inbox/_state");
    fs::create_dir_all(&state).unwrap();
    let receipts = state.join("index.jsonl");
    let history = include_str!("../fixtures/receipts.jsonl");
    fs::write(&receipts, history).unwrap();
    for id in ["legacy-001", "0002"] {
        let item = root.join("inbox/queue").join(id);
        fs::create_dir_all(&item).unwrap();
        let manifest =
            include_str!("../fixtures/manifest.yaml").replace("legacy-001", &format!("'{id}'"));
        fs::write(item.join("item.yml"), manifest).unwrap();
        fs::write(item.join("note.txt"), BODY).unwrap();
    }
    fs::write(root.join("sample.pdf"), PDF).unwrap();
    // A custom event for 0002 is not intake evidence for either tool.
    let incomplete = snapshot(root);
    let errors = session(
        root,
        &[
            call(1, "achan_status", json!({})),
            call(2, "achan_pending", json!({})),
        ],
    );
    for reply in errors {
        assert_eq!(reply["result"]["isError"], true);
        assert!(reply["result"].get("structuredContent").is_none());
        assert!(!reply.to_string().contains("0002"));
        assert!(!reply.to_string().contains("legacy-001"));
    }
    assert_eq!(snapshot(root), incomplete);
    let intake = json!({"event":"intake","item_id":"0002"});
    fs::write(&receipts, format!("{history}\n{intake}\n")).unwrap();
    let before = snapshot(root);
    let responses = session(
        root,
        &[
            call(1, "achan_status", json!({})),
            call(2, "achan_pending", json!({})),
            call(3, "achan_inspect", json!({"path":"sample.pdf"})),
        ],
    );
    let data: Vec<Value> = responses
        .iter()
        .map(|r| {
            let result = &r["result"];
            assert_eq!(result["isError"], false);
            let text = result["content"][0]["text"].as_str().unwrap();
            let data: Value = serde_json::from_str(text).unwrap();
            assert_eq!(data, result["structuredContent"]);
            data
        })
        .collect();
    assert_eq!(data[0], json!({"pending":2,"receipts":5,"cursors":0}));
    assert_eq!(data[1], json!({"count":2,"ids":["0002","legacy-001"]}));
    assert_eq!(data[2]["contract"], "doc-sanitize-report-v1");
    assert_eq!(data[2]["fields"]["author"], 1);
    assert_eq!(snapshot(root), before);
}

#[test]
fn refuses_writes_extra_arguments_and_paths_outside_root() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("work");
    fs::create_dir(&root).unwrap();
    let outside = tmp.path().join("SYNTHETIC_SECRET.pdf");
    fs::write(&outside, PDF).unwrap();
    fs::write(root.join("inside.pdf"), PDF).unwrap();
    let before = snapshot(tmp.path());
    let rejected = session(
        &root,
        &[
            call(1, "achan_approve", json!({})),
            call(2, "achan_send", json!({})),
            call(3, "achan_prepare_delivery_copy", json!({})),
            call(
                4,
                "achan_inspect",
                json!({"path":"../SYNTHETIC_SECRET.pdf"}),
            ),
            call(5, "achan_inspect", json!({"path":outside})),
            call(
                6,
                "achan_inspect",
                json!({"path":"inside.pdf","output":"copy.pdf"}),
            ),
            call(7, "achan_pending", json!({"workspace":".."})),
            call(8, "achan_status", json!({"path":".."})),
            call(9, "achan_inspect", json!({})),
            request(
                10,
                "tools/call",
                json!({"name":"achan_inspect","workspace":"..","arguments":{"path":"inside.pdf"}}),
            ),
        ],
    );
    for reply in rejected {
        assert!(reply["error"]["code"].is_number() || reply["result"]["isError"] == true);
    }
    assert_eq!(snapshot(tmp.path()), before);
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        fs::write(tmp.path().join("config"), CONFIG).unwrap();
        symlink(
            tmp.path().join("config"),
            root.join("workspace.config.yaml"),
        )
        .unwrap();
        symlink(outside, root.join("file.pdf")).unwrap();
        symlink(tmp.path(), root.join("link")).unwrap();
        let errors = session(
            &root,
            &[
                call(1, "achan_inspect", json!({"path":"file.pdf"})),
                call(
                    2,
                    "achan_inspect",
                    json!({"path":"link/SYNTHETIC_SECRET.pdf"}),
                ),
                call(3, "achan_status", json!({})),
                call(4, "achan_pending", json!({})),
            ],
        );
        for reply in errors {
            assert_eq!(reply["result"]["isError"], true);
        }
    }
}

#[test]
fn frame_limit_excludes_the_line_terminator() {
    let tmp = tempfile::tempdir().unwrap();
    let ping = request(1, "ping", json!({})).to_string();
    let exact = ping.clone() + &" ".repeat(1024 * 1024 - ping.len());
    assert_eq!(exact.len(), 1024 * 1024);
    for end in ["\n", "\r\n"] {
        let wire = format!("{exact}{end}{exact} {end}{ping}{end}");
        let replies = exchange(tmp.path(), &wire);
        assert_eq!(replies.len(), 3);
        assert_eq!(replies[0]["result"], json!({}));
        assert_eq!(replies[1]["error"]["code"], -32700);
        assert_eq!(replies[2]["result"], json!({}));
    }
}

#[test]
fn malformed_and_oversized_frames_do_not_corrupt_following_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let bad = "x".repeat(1024 * 1024 + 1);
    let replies = exchange(
        tmp.path(),
        &format!(
            "{bad}\n{{SYNTHETIC_SECRET\n{{\"jsonrpc\":\"2.0\",\"method\":\"ping\",\"id\":\"alive\"}}\n"
        ),
    );
    assert_eq!(replies.len(), 3);
    assert_eq!(replies[0]["error"]["code"], -32700);
    assert_eq!(replies[1]["error"]["code"], -32700);
    assert_eq!(replies[2]["id"], "alive");
    assert_eq!(replies[2]["result"], json!({}));
}

#[test]
fn inbox_tools_are_strict_and_cannot_publish_or_apply() {
    let tmp = fixture();
    let root = tmp.path();
    let before = snapshot(root);
    let responses = session(
        root,
        &[
            call(1, "achan_doctor", json!({})),
            call(2, "achan_item_check", json!({"id":"../outside"})),
            call(
                3,
                "achan_item_plan",
                json!({"id":"item","fingerprint":"no"}),
            ),
            call(4, "achan_item_apply", json!({"id":"item"})),
            call(5, "achan_item_cleanup", json!({})),
            call(6, "achan_doctor", json!({"workspace":"other"})),
        ],
    );
    assert_eq!(responses[0]["result"]["structuredContent"]["ok"], true);
    for r in &responses[1..] {
        assert_eq!(r["error"]["code"], -32602);
    }
    assert_eq!(before, snapshot(root));
}

#[test]
fn a_session_larger_than_the_pipes_completes() {
    let tmp = tempfile::tempdir().unwrap();
    let pings = 4000;
    let wire: String = (0..pings)
        .map(|id| format!("{}\n", request(id, "ping", json!({}))))
        .collect();
    assert!(wire.len() > 2 * 64 * 1024);
    let replies = exchange(tmp.path(), &wire);
    assert_eq!(replies.len() as u64, pings);
    for (id, reply) in replies.iter().enumerate() {
        assert_eq!(reply["id"], id);
        assert_eq!(reply["result"], json!({}));
    }
}

#[test]
fn proposal_tools_name_the_failed_summary_rules() {
    let tmp = fixture();
    let root = tmp.path();
    let id = super::item::staged(root);
    let summary = root.join(format!("inbox/items/pending/{id}/summary.md"));
    let text = fs::read_to_string(&summary).unwrap();
    let broken = text.replacen("\ntype: ", "\ntype: PRIVATE-", 1);
    assert_ne!(text, broken);
    fs::write(&summary, broken).unwrap();
    let responses = session(
        root,
        &[
            call(1, "achan_item_check", json!({"id":id})),
            call(2, "achan_item_plan", json!({"id":id})),
        ],
    );
    for response in responses {
        let result = &response["result"]["structuredContent"];
        assert_eq!(result["problems"], json!(["invalid_summary"]));
        assert_eq!(result["summary_problems"], json!(["type"]));
        assert!(!response.to_string().contains("PRIVATE"));
    }
}

#[test]
fn proposal_tools_return_no_private_text_or_action_material() {
    let tmp = fixture();
    let root = tmp.path();
    let id = super::item::staged(root);
    let before = snapshot(root);
    let responses = session(
        root,
        &[
            call(1, "achan_item_check", json!({"id":id})),
            call(2, "achan_item_plan", json!({"id":id})),
        ],
    );
    for response in responses {
        let result = &response["result"]["structuredContent"];
        assert_eq!(result["ok"], true);
        for private in [
            "projects/reports",
            "primary.txt",
            "part.bin",
            "fingerprint",
            "Approve and run",
        ] {
            assert!(!response.to_string().contains(private));
        }
    }
    assert_eq!(before, snapshot(root));
}
