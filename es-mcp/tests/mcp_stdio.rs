//! The real binary in stdio mode: MCP handshake, tool listing and one tool call
//! against a mocked Elasticsearch. stdout must hold JSON-RPC only.

use std::{
    io::{BufRead, BufReader, Read, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const CLIENT: &str = "opencode-test";

struct Server {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    stdout_lines: Vec<String>,
}

impl Server {
    fn start(es_url: &str, audit_dir: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_es-mcp"))
            .env_clear()
            .env("ES_MCP_AUDIT_DIR", audit_dir)
            .env("ES_MCP_TRANSPORT", "stdio")
            .env("ES_MCP_CLIENT_NAME", CLIENT)
            .env("ES_URL", es_url)
            .env("ES_API_KEY", "dGVzdDprZXk=")
            .env("ES_MCP_ALLOW_INSECURE_HTTP", "true")
            .env(
                "ES_MCP_CONFIG_DIR",
                concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/suricata"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            stdin: child.stdin.take(),
            child,
            lines,
            stdout_lines: Vec::new(),
        }
    }

    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let line = self
                .lines
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|_| panic!("no reply to {method}"));
            self.stdout_lines.push(line.clone());
            let reply: Value = serde_json::from_str(&line).unwrap();
            if reply["id"] == id {
                return reply;
            }
        }
    }

    /// Closes stdin, waits for exit and returns (stdout lines, stderr).
    fn finish(mut self) -> (Vec<String>, String) {
        drop(self.stdin.take());
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        self.child.wait().unwrap();
        self.stdout_lines.extend(self.lines.try_iter());
        (self.stdout_lines, stderr)
    }
}

#[test]
fn stdio_serves_tools_with_json_rpc_only_on_stdout() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let es = rt.block_on(async {
        let es = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/alert-rollover-*/_field_caps"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "indices": ["alert-rollover-000001"],
                "fields": {
                    "src_ip": { "ip": { "type": "ip", "metadata_field": false, "searchable": true, "aggregatable": true } }
                }
            })))
            .mount(&es)
            .await;
        es
    });

    let audit_dir = std::env::temp_dir().join(format!("es-mcp-stdio-audit-{}", std::process::id()));
    std::fs::create_dir_all(&audit_dir).unwrap();
    let mut server = Server::start(&es.uri(), &audit_dir);
    let init = server.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": { "name": "test", "version": "1.0" }
        }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "es-mcp", "{init}");
    server.send(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));

    let list = server.request(2, "tools/list", json!({}));
    let mut names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "correlate_by_key",
            "get_field_catalog",
            "inspect_field_values",
            "list_datasets",
            "run_guarded_esql",
            "summarize_by_key"
        ]
    );

    let call = server.request(
        3,
        "tools/call",
        json!({ "name": "get_field_catalog", "arguments": { "dataset": "alert" } }),
    );
    let result = &call["result"];
    assert_ne!(result["isError"], true, "{call}");
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("| src_ip | ip |"), "{text}");

    let (stdout, stderr) = server.finish();
    for line in &stdout {
        let message: Value = serde_json::from_str(line)
            .unwrap_or_else(|e| panic!("stdout line is not JSON ({e}): {line}"));
        assert_eq!(message["jsonrpc"], "2.0", "{line}");
    }
    let audit = stderr
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|l| l["target"] == "audit")
        .unwrap_or_else(|| panic!("no audit record on stderr:\n{stderr}"));
    assert_eq!(audit["fields"]["client"], CLIENT, "{audit}");
    assert_eq!(audit["fields"]["tool"], "get_field_catalog", "{audit}");

    let files: Vec<_> = std::fs::read_dir(&audit_dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let text = std::fs::read_to_string(&files[0]).unwrap();
    let record: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
    assert_eq!(record["client"], CLIENT, "{record}");
    assert_eq!(record["tool"], "get_field_catalog", "{record}");
    assert_eq!(record["args"]["dataset"], "alert", "{record}");
    assert_eq!(record["outcome"], "ok", "{record}");
    std::fs::remove_dir_all(&audit_dir).unwrap();
}

#[test]
fn stdio_rejects_bad_client_name() {
    let output = Command::new(env!("CARGO_BIN_EXE_es-mcp"))
        .env_clear()
        .env("ES_MCP_TRANSPORT", "stdio")
        .env("ES_MCP_CLIENT_NAME", "bad name")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("ES_MCP_CLIENT_NAME"));
}

#[test]
fn startup_fails_without_datasets_yaml() {
    let output = Command::new(env!("CARGO_BIN_EXE_es-mcp"))
        .env_clear()
        .env("ES_MCP_TRANSPORT", "stdio")
        .env("ES_MCP_CONFIG_DIR", "/nonexistent")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("請掛載 datasets.yaml"), "{stderr}");
}

/// Startup of the real binary in HTTP mode, with `ES_URL` and `datasets.yaml` set.
fn http_command(vars: &[(&str, &str)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_es-mcp"));
    command
        .env_clear()
        .env("ES_URL", "https://es.example:9200")
        .env("ES_MCP_LISTEN", "127.0.0.1:0")
        .env(
            "ES_MCP_CONFIG_DIR",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/orders"),
        )
        .envs(vars.iter().copied())
        .stderr(Stdio::piped());
    command
}

#[test]
fn http_startup_fails_with_the_reason() {
    let key = ("ES_API_KEY", "a2V5");
    for (vars, expected) in [
        (&[][..], "沒有設定 Elasticsearch 認證"),
        (
            &[key, ("ES_USERNAME", "reader"), ("ES_PASSWORD", "x")],
            "只能選一種",
        ),
        (
            &[key, ("ES_MCP_CLIENT_TOKENS_FILE", "/no/such/tokens")],
            "/no/such/tokens",
        ),
    ] {
        let output = http_command(vars).output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{vars:?}");
        assert!(stderr.contains(expected), "{vars:?}: {stderr}");
    }
}

#[test]
fn http_startup_logs_when_clients_are_not_authenticated() {
    let path = std::env::temp_dir().join(format!("es-mcp-tokens-{}", std::process::id()));
    std::fs::write(&path, "opencode:0123456789abcdef0123456789abcdef\n").unwrap();
    for (tokens, warned) in [("", true), (path.to_str().unwrap(), false)] {
        let mut child = http_command(&[
            ("ES_USERNAME", "reader"),
            ("ES_PASSWORD", "x"),
            ("ES_MCP_CLIENT_TOKENS_FILE", tokens),
        ])
        .spawn()
        .unwrap();
        thread::sleep(Duration::from_secs(2));
        child.kill().unwrap();
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("\"serving\""), "{stderr}");
        assert_eq!(
            stderr.contains("clients are NOT authenticated"),
            warned,
            "{stderr}"
        );
    }
    std::fs::remove_file(path).unwrap();
}

#[test]
fn check_datasets_offline_needs_no_elasticsearch() {
    let output = Command::new(env!("CARGO_BIN_EXE_es-mcp"))
        .args(["check-datasets", "--offline"])
        .env_clear()
        .env(
            "ES_MCP_CONFIG_DIR",
            concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/orders"),
        )
        .output()
        .unwrap();
    assert!(output.status.success());
    let summary: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(summary["datasets"]["orders"]["time_field"], "ordered_at");
}

#[test]
fn check_datasets_fails_when_two_datasets_resolve_to_one_index() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let es = rt.block_on(async {
        let es = MockServer::start().await;
        let reply = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        Mock::given(method("GET"))
            .and(path("/_security/_authenticate"))
            .respond_with(reply(
                json!({ "username": "reader", "authentication_type": "realm" }),
            ))
            .mount(&es)
            .await;
        let read = json!({ "read": true, "view_index_metadata": true });
        Mock::given(method("POST"))
            .and(path("/_security/user/_has_privileges"))
            .respond_with(reply(json!({
                "cluster": {}, "index": { "fw-all": read, "fw-a-*": read }
            })))
            .mount(&es)
            .await;
        for index in ["fw-all", "fw-a-*"] {
            Mock::given(method("GET"))
                .and(path(format!("/{index}/_field_caps")))
                .respond_with(reply(json!({ "indices": ["fw-a-000001"], "fields": {} })))
                .mount(&es)
                .await;
        }
        Mock::given(method("POST"))
            .and(path("/_query/async"))
            .respond_with(reply(json!({
                "is_running": false,
                "columns": [{ "name": "n", "type": "long" }],
                "values": [[3]]
            })))
            .mount(&es)
            .await;
        es
    });
    let dir = std::env::temp_dir().join(format!("es-mcp-alias-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("datasets.yaml"),
        "datasets:\n  all:\n    index: fw-all\n  fw_a:\n    index: \"fw-a-*\"\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_es-mcp"))
        .arg("check-datasets")
        .env_clear()
        .env("ES_URL", es.uri())
        .env("ES_API_KEY", "dGVzdDprZXk=")
        .env("ES_MCP_ALLOW_INSECURE_HTTP", "true")
        .env("ES_MCP_CONFIG_DIR", &dir)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{stdout}");
    assert!(
        stdout.contains("失敗: fw_a：索引 fw-a-000001 也屬於資料集 all"),
        "{stdout}"
    );
}
