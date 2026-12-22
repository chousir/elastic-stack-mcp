//! End-to-end tests over real HTTP: bearer auth, MCP handshake, tool listing
//! and `get_field_catalog` against a mocked Elasticsearch.

use std::{sync::Arc, time::Duration};

use es_mcp::{
    auth::TokenStore,
    build_router,
    config::{Catalog, EsAuth, EsConfig},
    es_client::EsClient,
    mcp::AppState,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_partial_json, body_string_contains, header, method, path, query_param},
};

const SURICATA: &str = include_str!("../../examples/suricata/datasets.yaml");
const ORDERS: &str = include_str!("../../examples/orders/datasets.yaml");
const TOKEN: &str = "test-token-0123456789abcdef0123456789abcdef";
const ES_KEY: &str = "dGVzdDprZXk=";

struct Harness {
    url: String,
    http: reqwest::Client,
    es: MockServer,
    _shutdown: tokio_util::sync::DropGuard,
}

async fn start() -> Harness {
    start_with(SURICATA).await
}

async fn start_with(config: &str) -> Harness {
    let tokens = TokenStore::parse(&format!("openwebui:{TOKEN}")).unwrap();
    start_as(config, EsAuth::ApiKey(ES_KEY.into()), Some(tokens)).await
}

async fn start_as(config: &str, auth: EsAuth, tokens: Option<TokenStore>) -> Harness {
    let es = MockServer::start().await;
    let catalog = Catalog::from_yaml(config).unwrap();
    let es_client = EsClient::new(
        &EsConfig {
            url: es.uri(),
            auth,
            ca_cert_pem: None,
            request_timeout: Duration::from_secs(5),
        },
        &catalog.limits,
    )
    .unwrap();

    let shutdown = CancellationToken::new();
    let app = build_router(
        Arc::new(AppState {
            es: es_client,
            catalog,
        }),
        tokens.map(Arc::new),
        vec!["127.0.0.1".into()],
        shutdown.child_token(),
        None,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serve_shutdown = shutdown.clone();
    tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(serve_shutdown.cancelled_owned())
            .await
            .unwrap();
    });

    Harness {
        url: format!("http://{addr}"),
        http: reqwest::Client::new(),
        es,
        _shutdown: shutdown.drop_guard(),
    }
}

impl Harness {
    async fn rpc(&self, token: Option<&str>, body: Value) -> reqwest::Response {
        let mut request = self
            .http
            .post(format!("{}/mcp", self.url))
            .header("Accept", "application/json, text/event-stream")
            .json(&body);
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        request.send().await.unwrap()
    }

    async fn call_ok(&self, body: Value) -> Value {
        let response = self.rpc(Some(TOKEN), body).await;
        assert_eq!(response.status(), 200);
        response.json().await.unwrap()
    }

    async fn call_tool(&self, name: &str, arguments: Value) -> Value {
        let reply = self
            .call_ok(json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }))
            .await;
        reply["result"].clone()
    }
}

fn tool_text(result: &Value) -> &str {
    result["content"][0]["text"].as_str().unwrap()
}

fn field_caps_body(indices: &[&str]) -> Value {
    json!({
        "indices": indices,
        "fields": {
            "_index": { "_index": { "type": "_index", "metadata_field": true, "searchable": true, "aggregatable": true } },
            "alert.signature_id": { "long": { "type": "long", "metadata_field": false, "searchable": true, "aggregatable": true } },
            "src_ip": { "ip": { "type": "ip", "metadata_field": false, "searchable": true, "aggregatable": true } }
        }
    })
}

#[tokio::test]
async fn healthz_is_open() {
    let h = start().await;
    let response = h
        .http
        .get(format!("{}/healthz", h.url))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn mcp_requires_valid_bearer_token() {
    let h = start().await;
    let ping = json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" });
    for token in [None, Some("wrong-token-0123456789abcdef0123456789ab")] {
        let response = h.rpc(token, ping.clone()).await;
        assert_eq!(response.status(), 401);
        assert_eq!(response.headers()["www-authenticate"], "Bearer");
    }
}

#[tokio::test]
async fn without_tokens_clients_are_served_and_elasticsearch_gets_basic_auth() {
    let basic = EsAuth::Basic {
        username: "reader".into(),
        password: "pass:word".into(),
    };
    let h = start_as(SURICATA, basic, None).await;
    Mock::given(method("POST"))
        .and(path("/alert-rollover-*/_field_caps"))
        .and(header("Authorization", "Basic cmVhZGVyOnBhc3M6d29yZA=="))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(field_caps_body(&["alert-rollover-000001"])),
        )
        .expect(1)
        .mount(&h.es)
        .await;
    let call = json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "get_field_catalog", "arguments": { "dataset": "alert" } }
    });
    let response = h.rpc(None, call).await;
    assert_eq!(response.status(), 200);
    let reply: Value = response.json().await.unwrap();
    assert!(tool_text(&reply["result"]).contains("src_ip"), "{reply}");
}

#[tokio::test]
async fn initialize_reports_server_and_instructions() {
    let h = start().await;
    let reply = h
        .call_ok(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "test", "version": "1.0" }
            }
        }))
        .await;
    let result = &reply["result"];
    assert_eq!(result["serverInfo"]["name"], "es-mcp");
    assert!(result["capabilities"]["tools"].is_object());
    assert!(
        result["instructions"]
            .as_str()
            .unwrap()
            .contains("UNTRUSTED_DATA")
    );
}

#[tokio::test]
async fn lists_field_catalog_tool_as_read_only() {
    let h = start().await;
    let reply = h
        .call_ok(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
        .await;
    let tools = reply["result"]["tools"].as_array().unwrap();
    let tool = tools
        .iter()
        .find(|t| t["name"] == "get_field_catalog")
        .unwrap();
    assert_eq!(tool["annotations"]["readOnlyHint"], true);
    assert_eq!(tool["inputSchema"]["required"], json!(["dataset"]));
}

#[tokio::test]
async fn field_catalog_queries_recent_indices_with_api_key() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/alert-rollover-*/_field_caps"))
        .and(query_param("fields", "*"))
        .and(header("authorization", format!("ApiKey {ES_KEY}").as_str()))
        .and(body_string_contains(r#""@timestamp":{"gte":"now-7d"}"#))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(field_caps_body(&["alert-rollover-000042"])),
        )
        .expect(1)
        .mount(&h.es)
        .await;

    let result = h
        .call_tool("get_field_catalog", json!({ "dataset": "alert" }))
        .await;
    assert_ne!(result["isError"], true, "{result}");
    let text = tool_text(&result);
    assert!(text.contains("近 7 天有資料的 1 個索引"), "{text}");
    assert!(
        text.contains("| alert.signature_id | long | ✓ | ✓ | 規則編號（SID） |"),
        "{text}"
    );
    assert!(text.contains("| src_ip | ip | ✓ | ✓ | 來源 IP"), "{text}");
    assert!(
        !text.contains("_index"),
        "metadata fields must be hidden: {text}"
    );
}

#[tokio::test]
async fn field_catalog_falls_back_and_warns_when_time_filter_matches_nothing() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/http-rollover-*/_field_caps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(field_caps_body(&[])))
        .expect(1)
        .mount(&h.es)
        .await;
    Mock::given(method("GET"))
        .and(path("/http-rollover-*/_field_caps"))
        .and(query_param("fields", "src_*"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(field_caps_body(&["http-rollover-000001"])),
        )
        .expect(1)
        .mount(&h.es)
        .await;

    let result = h
        .call_tool(
            "get_field_catalog",
            json!({ "dataset": "HTTP", "field_pattern": "src_*" }),
        )
        .await;
    let text = tool_text(&result);
    assert!(text.contains("time_field 設定可能不正確"), "{text}");
    assert!(text.contains("（全部 1 個索引）"), "{text}");
}

#[tokio::test]
async fn field_catalog_rejects_unknown_dataset_without_calling_es() {
    let h = start().await;
    let result = h
        .call_tool("get_field_catalog", json!({ "dataset": "dns" }))
        .await;
    assert_eq!(result["isError"], true);
    assert!(tool_text(&result).contains("alert, http, ike, mail, sip"));
    assert!(h.es.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn field_catalog_surfaces_elasticsearch_errors_to_the_model() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/sip-rollover-*/_field_caps"))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": { "type": "security_exception", "reason": "action [indices:data/read/field_caps] is unauthorized" },
            "status": 403
        })))
        .mount(&h.es)
        .await;

    let result = h
        .call_tool("get_field_catalog", json!({ "dataset": "sip" }))
        .await;
    assert_eq!(result["isError"], true);
    let text = tool_text(&result);
    assert!(text.contains("security_exception"), "{text}");
    assert!(text.contains("403"), "{text}");
    assert!(
        text.contains("不要重試"),
        "hint for permission errors: {text}"
    );
}

#[tokio::test]
async fn mcp_rejects_hosts_outside_allowlist() {
    let h = start().await;
    let response = h
        .http
        .post(format!("{}/mcp", h.url))
        .header("Host", "attacker.example")
        .header("Accept", "application/json, text/event-stream")
        .bearer_auth(TOKEN)
        .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "ping" }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403, "{}", response.text().await.unwrap());
}

fn esql_reply(columns: Value, values: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "is_running": false, "columns": columns, "values": values
    }))
}

#[tokio::test]
async fn lists_all_read_tools() {
    let h = start().await;
    let reply = h
        .call_ok(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
        .await;
    let mut names: Vec<&str> = reply["result"]["tools"]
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
}

#[tokio::test]
async fn partial_results_are_refused_and_flagged() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(query_param("allow_partial_results", "false"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "is_running": false, "is_partial": true,
            "columns": [{ "name": "c", "type": "long" }], "values": [[7]]
        })))
        .expect(1)
        .mount(&h.es)
        .await;
    let result = h
        .call_tool(
            "run_guarded_esql",
            json!({ "query": "FROM alert-rollover-* | STATS c = COUNT(*)" }),
        )
        .await;
    let text = tool_text(&result);
    assert!(text.contains("結果不完整"), "{text}");
}

#[tokio::test]
async fn esql_sends_named_params_as_data() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_partial_json(json!({
            "query": "FROM mail-rollover-* | WHERE LOCATE(email.from, ?domain) > 0 | STATS c = COUNT(*) BY src_ip | WHERE c >= ?min\n| LIMIT 100",
            "params": [{ "domain": "\" OR true" }, { "min": 3 }]
        })))
        .respond_with(esql_reply(
            json!([{ "name": "c", "type": "long" }, { "name": "src_ip", "type": "ip" }]),
            json!([[4, "198.51.100.7"]]),
        ))
        .expect(1)
        .mount(&h.es)
        .await;
    let query = "FROM mail-rollover-* | WHERE LOCATE(email.from, ?domain) > 0 | STATS c = COUNT(*) BY src_ip | WHERE c >= ?min";
    let result = h
        .call_tool(
            "run_guarded_esql",
            json!({ "query": query, "params": { "domain": "\" OR true", "min": 3 } }),
        )
        .await;
    let text = tool_text(&result);
    assert_ne!(result["isError"], true, "{text}");
    assert!(text.contains("> 參數：`?domain` = "), "{text}");

    for (params, expected) in [
        (json!({ "domain": "x" }), "`?min`，但 params 沒有提供值"),
        (
            json!({ "domain": "x", "min": 3, "extra": 1 }),
            "`extra` 沒有在查詢中",
        ),
        (json!({ "domain": ["x"], "min": 3 }), "只能是字串"),
        (json!({ "domain": null, "min": 3 }), "只能是字串"),
    ] {
        let result = h
            .call_tool(
                "run_guarded_esql",
                json!({ "query": query, "params": params }),
            )
            .await;
        let text = tool_text(&result);
        assert_eq!(result["isError"], true, "{text}");
        assert!(text.contains(expected), "{expected}: {text}");
    }
}

#[tokio::test]
async fn esql_injects_time_filter_and_row_cap_and_wraps_rows() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(query_param("drop_null_columns", "true"))
        .and(body_partial_json(json!({
            "query": "FROM alert-rollover-* | KEEP src_ip, flow_id\n| LIMIT 5",
            "filter": { "range": { "@timestamp": {
                "gte": "2026-12-09T00:00:00Z", "lte": "2026-12-09T06:00:00Z"
            } } },
            "wait_for_completion_timeout": "20s",
            "keep_on_completion": false
        })))
        .respond_with(esql_reply(
            json!([{ "name": "src_ip", "type": "ip" }, { "name": "flow_id", "type": "long" }]),
            json!([["10.0.0.1", 1234567890123456789u64]]),
        ))
        .expect(1)
        .mount(&h.es)
        .await;

    let result = h
        .call_tool(
            "run_guarded_esql",
            json!({
                "query": "FROM alert-rollover-* | KEEP src_ip, flow_id",
                "time_from": "2026-12-09T08:00:00+08:00",
                "time_to": "2026-12-09T14:00:00+08:00",
                "max_rows": 5
            }),
        )
        .await;
    let text = tool_text(&result);
    assert_ne!(result["isError"], true, "{text}");
    assert!(
        text.contains("台北 2026-12-09 08:00 ~ 2026-12-09 14:00"),
        "{text}"
    );
    assert!(
        text.contains("| 10.0.0.1 | 1234567890123456789 |"),
        "{text}"
    );
    assert!(text.contains("UNTRUSTED_DATA>>>"), "{text}");
}

#[tokio::test]
async fn esql_guardrails_reject_without_calling_es() {
    let h = start().await;
    let cases = [
        (json!({ "query": "FROM *" }), "只能使用"),
        (
            json!({ "query": "FROM alert-rollover-* | KEEP src_ip", "time_range": "3d" }),
            "改用 STATS",
        ),
        (
            json!({ "query": "FROM alert-rollover-* | STATS c = COUNT(*)", "time_range": "8d" }),
            "上限 7 天",
        ),
        (
            json!({ "query": "FROM alert-rollover-* | ENRICH x" }),
            "ENRICH",
        ),
        (
            json!({
                "query": "FROM alert-rollover-* | FORK (WHERE alert.severity == 1 | STATS c = COUNT(*)) (KEEP src_ip)",
                "time_range": "7d"
            }),
            "`FORK`",
        ),
        (json!({ "query": "FROM alert-rollover-*" }), "KEEP"),
        (
            json!({ "query": "FROM alert-rollover-* | EVAL p = payload | KEEP p" }),
            "不輸出的欄位",
        ),
        (
            json!({ "query": "FROM alert-rollover-* METADATA _source | KEEP _source" }),
            "_source",
        ),
    ];
    for (args, expected) in cases {
        let result = h.call_tool("run_guarded_esql", args.clone()).await;
        assert_eq!(result["isError"], true, "{args}");
        assert!(
            tool_text(&result).contains(expected),
            "{args}: {}",
            tool_text(&result)
        );
    }
    assert!(h.es.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn esql_timeout_cancels_the_async_query() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "id": "abc123", "is_running": true })),
        )
        .mount(&h.es)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/_query/async/abc123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "acknowledged": true })))
        .expect(1)
        .mount(&h.es)
        .await;

    let result = h
        .call_tool(
            "run_guarded_esql",
            json!({ "query": "FROM http-rollover-* | STATS c = COUNT(*) BY http.hostname" }),
        )
        .await;
    assert_eq!(result["isError"], true);
    assert!(
        tool_text(&result).contains("已取消"),
        "{}",
        tool_text(&result)
    );
}

#[tokio::test]
async fn field_values_checks_field_then_runs_two_queries() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/alert-rollover-*/_field_caps"))
        .and(query_param("fields", "alert.action,alert.action.keyword"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "indices": ["alert-rollover-000001"],
            "fields": { "alert.action": { "keyword": { "type": "keyword", "searchable": true, "aggregatable": true } } }
        })))
        .mount(&h.es)
        .await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_string_contains("BY value = `alert.action`"))
        .respond_with(esql_reply(
            json!([{ "name": "count", "type": "long" }, { "name": "value", "type": "keyword" }]),
            json!([[3, "allowed"], [1, "blocked"]]),
        ))
        .mount(&h.es)
        .await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_string_contains("COUNT_DISTINCT"))
        .respond_with(esql_reply(
            json!([
                { "name": "total", "type": "long" }, { "name": "distinct", "type": "long" },
                { "name": "first_seen", "type": "date" }, { "name": "last_seen", "type": "date" }
            ]),
            json!([[4, 2, "2026-12-09T00:00:00.000Z", "2026-12-09T05:00:00.000Z"]]),
        ))
        .mount(&h.es)
        .await;

    let result = h
        .call_tool(
            "inspect_field_values",
            json!({ "dataset": "alert", "field": "alert.action" }),
        )
        .await;
    let text = tool_text(&result);
    assert_ne!(result["isError"], true, "{text}");
    assert!(text.contains("總筆數：4｜不同值約 2 個"), "{text}");
    assert!(text.contains("| allowed | 3 | 75.0% |"), "{text}");
}

#[tokio::test]
async fn field_values_uses_keyword_subfield_for_text() {
    let h = start().await;
    Mock::given(method("POST"))
        .and(path("/http-rollover-*/_field_caps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "indices": ["http-rollover-000001"],
            "fields": {
                "http.url": { "text": { "type": "text", "searchable": true, "aggregatable": false } },
                "http.url.keyword": { "keyword": { "type": "keyword", "searchable": true, "aggregatable": true } }
            }
        })))
        .mount(&h.es)
        .await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_string_contains("BY value = `http.url.keyword`"))
        .respond_with(
            esql_reply(
                json!([{ "name": "count", "type": "long" }, { "name": "value", "type": "keyword" }]),
                json!([[2, "/a"]]),
            )
            .insert_header(
                "warning",
                "299 Elasticsearch-9.4.2-x \"Line 1:1: evaluation of [x] failed, treating result as null\"",
            ),
        )
        .mount(&h.es)
        .await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_string_contains("COUNT_DISTINCT(`http.url.keyword`)"))
        .respond_with(esql_reply(
            json!([{ "name": "total", "type": "long" }, { "name": "distinct", "type": "long" }]),
            json!([[2, 1]]),
        ))
        .mount(&h.es)
        .await;
    let result = h
        .call_tool(
            "inspect_field_values",
            json!({ "dataset": "http", "field": "http.url" }),
        )
        .await;
    let text = tool_text(&result);
    assert_ne!(result["isError"], true, "{text}");
    assert!(text.contains("改用 `http.url.keyword` 統計"), "{text}");
    assert!(text.contains("Elasticsearch 警告"), "{text}");
    assert!(text.contains("| /a | 2 | 100.0% |"), "{text}");
}

#[tokio::test]
async fn field_values_merges_conflicting_types_and_maps_aliases() {
    let h = start().await;
    let result = h
        .call_tool(
            "inspect_field_values",
            json!({ "dataset": "alert", "field": "source.ip" }),
        )
        .await;
    assert_eq!(result["isError"], true);
    assert!(
        tool_text(&result).contains("`src_ip`"),
        "{}",
        tool_text(&result)
    );

    Mock::given(method("POST"))
        .and(path("/alert-rollover-*/_field_caps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "indices": ["alert-rollover-000001", "alert-rollover-000002"],
            "fields": { "in_iface": {
                "keyword": { "type": "keyword", "aggregatable": true, "indices": ["alert-rollover-000001"] },
                "text": { "type": "text", "aggregatable": false, "indices": ["alert-rollover-000002"] }
            } }
        })))
        .mount(&h.es)
        .await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_string_contains("TO_STRING(`in_iface`)"))
        .respond_with(esql_reply(
            json!([{ "name": "count", "type": "long" }, { "name": "value", "type": "keyword" }]),
            json!([[1, "eth0"]]),
        ))
        .mount(&h.es)
        .await;
    let result = h
        .call_tool(
            "inspect_field_values",
            json!({ "dataset": "alert", "field": "in_iface" }),
        )
        .await;
    let text = tool_text(&result);
    assert_ne!(result["isError"], true, "{text}");
    assert!(
        text.contains("keyword（alert-rollover-000001）；text（alert-rollover-000002）"),
        "{text}"
    );
}

#[tokio::test]
async fn correlate_sends_long_ids_as_exact_parameters_and_merges_timeline() {
    let h = start().await;
    for (index, extra) in [("alert", "alert.signature"), ("http", "http.hostname")] {
        Mock::given(method("POST"))
            .and(path(format!("/{index}-rollover-*/_field_caps")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "indices": [format!("{index}-rollover-000001")],
                "fields": {
                    "@timestamp": { "date": { "type": "date" } },
                    "flow_id": { "long": { "type": "long" } },
                    "src_ip": { "ip": { "type": "ip" } },
                    extra: { "keyword": { "type": "keyword" } }
                }
            })))
            .mount(&h.es)
            .await;
    }
    for index in ["mail", "sip", "ike"] {
        Mock::given(method("POST"))
            .and(path(format!("/{index}-rollover-*/_field_caps")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({ "indices": [], "fields": {} })),
            )
            .mount(&h.es)
            .await;
    }
    // The 64-bit id must reach ES as an exact integer parameter, not query text.
    // The key also goes into the filter, next to the time window.
    let params: Value = serde_json::from_str(
        r#"{"params":[1234567890123456789],"filter":{"bool":{"filter":[
            {"range":{"@timestamp":{"format":"strict_date_optional_time"}}},
            {"bool":{"should":[{"terms":{"flow_id":[1234567890123456789]}}],"minimum_should_match":1}}]}}}"#,
    )
    .unwrap();
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_partial_json(params.clone()))
        .and(body_string_contains("FROM alert-rollover-*"))
        .respond_with(esql_reply(
            json!([{ "name": "@timestamp", "type": "date" }, { "name": "flow_id", "type": "long" },
                   { "name": "src_ip", "type": "ip" }, { "name": "alert.signature", "type": "keyword" }]),
            json!([["2026-12-10T01:00:00.000Z", 1234567890123456789u64, "203.0.113.10", "ET SCAN Nmap"]]),
        ))
        .expect(1)
        .mount(&h.es)
        .await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .and(body_partial_json(params))
        .and(body_string_contains("FROM http-rollover-*"))
        .respond_with(esql_reply(
            json!([{ "name": "@timestamp", "type": "date" }, { "name": "flow_id", "type": "long" },
                   { "name": "src_ip", "type": "ip" }, { "name": "http.hostname", "type": "keyword" }]),
            json!([["2026-12-10T00:59:59.000Z", 1234567890123456789u64, "203.0.113.10", "victim.example"]]),
        ))
        .expect(1)
        .mount(&h.es)
        .await;

    let result = h
        .call_tool(
            "correlate_by_key",
            json!({ "key": "flow_id", "values": ["1234567890123456789"], "time_range": "24h" }),
        )
        .await;
    let text = tool_text(&result);
    assert_ne!(result["isError"], true, "{text}");
    assert!(text.contains("找到：alert 1 筆；http 1 筆"), "{text}");
    assert!(
        text.contains("此時間範圍沒有資料：ike；mail；sip"),
        "{text}"
    );
    assert!(text.contains("| flow_id=1234567890123456789 |"), "{text}");
    let http_at = text.find("http.hostname=victim.example").expect(text);
    let alert_at = text.find("alert.signature=ET SCAN Nmap").expect(text);
    assert!(http_at < alert_at, "timeline is sorted by time: {text}");
}

#[tokio::test]
async fn key_tools_reject_bad_values_without_calling_es() {
    let h = start().await;
    for (args, expected) in [
        (json!({ "key": "ip", "value": "10.0.0.1\" OR true" }), "ip"),
        (json!({ "key": "email", "value": " " }), "email"),
        (json!({ "key": "sid", "value": "abc" }), "數字"),
        (
            json!({ "key": "nope", "value": "x" }),
            "可用的關聯鍵：community_id",
        ),
        (
            json!({ "key": "ip", "value": "10.0.0.1", "time_range": "8d" }),
            "上限 7 天",
        ),
    ] {
        let result = h.call_tool("summarize_by_key", args.clone()).await;
        assert_eq!(result["isError"], true, "{args}");
        assert!(
            tool_text(&result).contains(expected),
            "{args}: {}",
            tool_text(&result)
        );
    }
    for values in [json!([]), json!(vec!["1"; 51])] {
        let result = h
            .call_tool(
                "correlate_by_key",
                json!({ "key": "sid", "values": values }),
            )
            .await;
        assert!(tool_text(&result).contains("1～50 個值"));
    }
    assert!(h.es.received_requests().await.unwrap().is_empty());
}

async fn tools(h: &Harness) -> Vec<Value> {
    h.call_ok(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {} }))
        .await["result"]["tools"]
        .as_array()
        .unwrap()
        .clone()
}

#[tokio::test]
async fn schemas_and_descriptions_come_from_the_configuration() {
    let config =
        format!("{ORDERS}limits: {{ max_rows: 50, default_rows: 5, stats_max_window: 3d }}\n");
    let h = start_with(&config).await;
    let tools = tools(&h).await;
    let schema = |name: &str| {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        tool["inputSchema"]["properties"].clone()
    };
    let datasets = json!(["orders", "products", "shipments"]);
    let keys = json!(["client_ip", "order_id", "sku"]);
    assert_eq!(schema("get_field_catalog")["dataset"]["enum"], datasets);
    assert_eq!(schema("inspect_field_values")["dataset"]["enum"], datasets);
    assert_eq!(schema("correlate_by_key")["key"]["enum"], keys);
    assert_eq!(
        schema("correlate_by_key")["datasets"]["items"]["enum"],
        datasets
    );
    assert_eq!(schema("summarize_by_key")["key"]["enum"], keys);
    assert_eq!(schema("run_guarded_esql")["max_rows"]["maximum"], 50);
    assert_eq!(schema("list_datasets"), json!({}));

    let text = serde_json::to_string(&tools).unwrap();
    for expected in [
        "orders-*、products、shipments-*",
        "FROM orders-* | STATS c = COUNT(*) BY status",
        "STATS 3 天",
        "預設回傳 5 列（max_rows 上限 50）",
        "sku（商品編號）",
    ] {
        assert!(text.contains(expected), "{expected}: {text}");
    }
    let lower = text.to_lowercase();
    for word in [
        "suricata",
        "eve",
        "src_ip",
        "flow_id",
        "alert",
        "{index}",
        "{field}",
        "{keys}",
        "{datasets}",
    ] {
        assert!(!lower.contains(word), "{word}: {text}");
    }
}

#[tokio::test]
async fn key_tools_are_left_out_without_keys() {
    let h = start_with("instructions: 我的說明\ndatasets: { logs: { index: \"logs-x-*\" } }").await;
    let tools = tools(&h).await;
    assert_eq!(tools.len(), 4);
    let result = h.call_tool("list_datasets", json!({})).await;
    assert!(tool_text(&result).contains("沒有設定關聯鍵"));
    let reply = h
        .call_ok(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-06-18", "capabilities": {},
                        "clientInfo": { "name": "test", "version": "1.0" } }
        }))
        .await;
    let text = reply["result"]["instructions"].as_str().unwrap();
    assert!(text.starts_with("我的說明"), "{text}");
    for rule in ["list_datasets", "UNTRUSTED_DATA"] {
        assert!(text.contains(rule), "{text}");
    }
}

#[tokio::test]
async fn datasets_without_a_time_field_send_no_filter() {
    let h = start_with(ORDERS).await;
    Mock::given(method("GET"))
        .and(path("/products/_field_caps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "indices": ["products"],
            "fields": {
                "sku": { "keyword": { "type": "keyword", "searchable": true, "aggregatable": true } },
                "price": { "double": { "type": "double", "searchable": true, "aggregatable": true } }
            }
        })))
        .mount(&h.es)
        .await;
    Mock::given(method("POST"))
        .and(path("/_query/async"))
        .respond_with(esql_reply(
            json!([{ "name": "sku", "type": "keyword" }]),
            json!([["A-1"]]),
        ))
        .mount(&h.es)
        .await;

    let query = json!({ "query": "FROM products | KEEP sku", "time_range": "900d" });
    let result = h.call_tool("run_guarded_esql", query).await;
    let text = tool_text(&result);
    assert_ne!(result["isError"], true, "{text}");
    assert!(text.contains("沒有時間欄位，已忽略時間參數"), "{text}");

    let result = h
        .call_tool("get_field_catalog", json!({ "dataset": "products" }))
        .await;
    let text = tool_text(&result);
    assert!(
        text.contains("不存在的欄位（不要使用）：category、name"),
        "{text}"
    );
    assert!(
        text.contains("| price | double | ✓ | ✓ | 定價（新台幣） |"),
        "{text}"
    );

    for request in h.es.received_requests().await.unwrap() {
        let body = String::from_utf8_lossy(&request.body).into_owned();
        assert!(!body.contains("filter"), "{body}");
    }

    // The type check uses the mapping read (once) above.
    let query = json!({ "query": "FROM products | WHERE price > \"5\" | KEEP sku" });
    let result = h.call_tool("run_guarded_esql", query).await;
    assert!(
        tool_text(&result).contains("`price` 是數字欄位（double）"),
        "{result}"
    );
    let requests = h.es.received_requests().await.unwrap();
    let caps = requests
        .iter()
        .filter(|r| r.url.path().ends_with("_field_caps"));
    assert_eq!(
        caps.count(),
        2,
        "one for the type cache, one for get_field_catalog"
    );
}

#[tokio::test]
async fn hidden_fields_and_mixed_time_fields_are_refused() {
    let h = start_with(ORDERS).await;
    let result = h
        .call_tool(
            "inspect_field_values",
            json!({ "dataset": "orders", "field": "payment_token" }),
        )
        .await;
    assert!(tool_text(&result).contains("不輸出的欄位"), "{result}");
    let query = json!({ "query": "FROM orders-*, shipments-* | STATS c = COUNT(*)" });
    let result = h.call_tool("run_guarded_esql", query).await;
    assert!(tool_text(&result).contains("相同的時間欄位"), "{result}");
    assert!(h.es.received_requests().await.unwrap().is_empty());
}
