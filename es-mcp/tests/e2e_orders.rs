//! `examples/orders` against a real Elasticsearch 9.4.2: every tool on data
//! with other field names, two time fields, and a dataset without any.

mod common;

use std::process::Command;

use common::{
    Admin, READER, ago, correlate_params, err, esql_params, field_values, ok, read_only_user,
    summarize_params,
};
use es_mcp::{
    config::Catalog,
    tools::{
        catalog::{self, FieldCatalogParams},
        correlation, datasets, esql, values,
    },
};
use jiff::Timestamp;
use reqwest::Method;
use serde_json::{Value, json};

const ORDER: i64 = 9_007_199_254_740_993; // 2^53 + 1

async fn seed(admin: &Admin, now: Timestamp) {
    let keyword = json!({ "type": "keyword" });
    for (index, properties) in [
        (
            "orders-2026",
            json!({
                "ordered_at": { "type": "date" }, "order_id": { "type": "long" },
                "customer": { "properties": { "email": keyword } },
                "client_ips": { "type": "ip" }, "items": { "properties": { "sku": keyword } },
                "status": keyword, "total": { "type": "double" }, "payment_token": keyword
            }),
        ),
        (
            "shipments-2026",
            json!({
                "shipped_at": { "type": "date_nanos" }, "order_id": { "type": "keyword" },
                "sku": keyword, "carrier": keyword
            }),
        ),
        (
            "products",
            json!({ "sku": keyword, "name": { "type": "text" }, "category": keyword,
                    "price": { "type": "scaled_float", "scaling_factor": 100 } }),
        ),
    ] {
        admin.call(Method::DELETE, &format!("/{index}"), None).await;
        let body = json!({ "settings": { "number_of_replicas": 0 }, "mappings": { "properties": properties } });
        admin
            .call(Method::PUT, &format!("/{index}"), Some(body))
            .await;
    }
    let order = |minutes, id: i64, ips: Value, skus: Value, status: &str| {
        json!({ "ordered_at": ago(now, minutes), "order_id": id, "customer": { "email": "amy@shop.example" },
                "client_ips": ips, "items": { "sku": skus }, "status": status, "total": 1280.5,
                "payment_token": "tok-secret" })
    };
    admin
        .bulk(
            "orders-2026",
            &[
                order(
                    120,
                    ORDER,
                    json!(["10.1.0.7", "198.51.100.9"]),
                    json!(["A-1", "B-2"]),
                    "paid",
                ),
                order(60, 42, json!("198.51.100.9"), json!("A-1"), "cancelled"),
                order(30, 43, json!("203.0.113.5"), json!("C-3"), "paid"),
            ],
        )
        .await;
    admin
        .bulk(
            "shipments-2026",
            &[json!({ "shipped_at": ago(now, 90), "order_id": ORDER.to_string(), "sku": "A-1", "carrier": "黑貓" })],
        )
        .await;
    admin
        .bulk(
            "products",
            &[
                json!({ "sku": "A-1", "name": "機械鍵盤", "category": "周邊", "price": 2490.0 }),
                json!({ "sku": "B-2", "name": "滑鼠墊", "category": "周邊", "price": 199.5 }),
            ],
        )
        .await;
}

#[tokio::test]
async fn every_tool_works_on_orders() {
    let Some(admin) = Admin::connect().await else {
        return;
    };
    let now = Timestamp::now();
    seed(&admin, now).await;
    let catalog = Catalog::from_yaml(include_str!("../../examples/orders/datasets.yaml")).unwrap();
    let reader = read_only_user(&admin, &catalog).await;
    let es = admin.client(reader, &catalog);

    let text = datasets::run(&catalog).text;
    assert!(
        text.contains("| products | products | 無 | sku |")
            || text.contains("| products | 無 | sku |"),
        "{text}"
    );

    let fields = |dataset: &str| FieldCatalogParams {
        dataset: dataset.into(),
        field_pattern: None,
    };
    let text = ok(catalog::run(&es, &catalog, &fields("products")).await);
    assert!(text.contains("（全部 1 個索引）"), "{text}");
    assert!(
        text.contains("| price | scaled_float | ✓ | ✓ | 定價（新台幣） |"),
        "{text}"
    );
    let text = ok(catalog::run(&es, &catalog, &fields("orders")).await);
    assert!(
        text.contains("付款代碼，不回傳（只能在 WHERE 中使用，不回傳）"),
        "{text}"
    );
    println!("✓ get_field_catalog\n{text}");

    let text = ok(values::run(&es, &catalog, &field_values("products", "category"), now).await);
    assert!(text.contains("沒有時間欄位，未套用時間範圍"), "{text}");
    assert!(text.contains("總筆數：2｜不同值約 1 個\n"), "{text}");
    let text = ok(values::run(&es, &catalog, &field_values("shipments", "carrier"), now).await);
    assert!(text.contains("| 黑貓 | 1 | 100.0% |"), "{text}");
    println!("✓ inspect_field_values\n{text}");

    for (query, expected) in [
        (
            "FROM products | KEEP sku, price | SORT sku",
            "| A-1 | 2490.0 |",
        ),
        ("FROM products | WHERE price > 1000 | KEEP sku", "回傳 1 列"),
        (
            "FROM orders-* | STATS c = COUNT(*) BY status | SORT c DESC",
            "| 2 | paid |",
        ),
        (
            "FROM orders-* | WHERE payment_token == \"tok-secret\" | STATS c = COUNT(*)",
            "| 3 |",
        ),
        ("FROM shipments-* | KEEP shipped_at, sku", "回傳 1 列"),
    ] {
        let text = ok(esql::run(&es, &catalog, &esql_params(query, Some("24h")), now).await);
        assert!(text.contains(expected), "{query}: {text}");
    }
    for (query, expected) in [
        (
            "FROM products | WHERE price == \"1\" | KEEP sku",
            "`price` 是數字欄位（scaled_float）",
        ),
        ("FROM products | KEEP product_id", "`product_id` → `sku`"),
        (
            "FROM products | WHERE sku == 5 | KEEP sku",
            "get_field_catalog",
        ),
        (
            "FROM orders-*, shipments-* | STATS c = COUNT(*)",
            "相同的時間欄位",
        ),
        ("FROM orders-* | KEEP payment_token", "不輸出的欄位"),
    ] {
        let message = err(esql::run(&es, &catalog, &esql_params(query, None), now).await);
        assert!(message.contains(expected), "{query}: {message}");
    }
    println!("✓ run_guarded_esql");

    // One key, three field names, one multi-valued; products has no time.
    let text = ok(correlation::correlate(
        &es,
        &catalog,
        &correlate_params("sku", vec![json!("A-1")], "24h"),
        now,
    )
    .await);
    assert!(
        text.contains("找到：orders 2 筆；products 1 筆；shipments 1 筆"),
        "{text}"
    );
    assert!(
        text.contains("沒有時間欄位，已忽略時間參數：products"),
        "{text}"
    );
    assert!(
        text.contains("| products | sku=A-1 | name=機械鍵盤; category=周邊; price=2490.0 |"),
        "{text}"
    );
    let at = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle}: {text}"))
    };
    let shipped = at("| shipments | sku=A-1");
    assert!(
        at("status=paid") < shipped && shipped < at("status=cancelled"),
        "{text}"
    );
    assert!(!text.contains("tok-secret"), "{text}");
    println!("✓ correlate_by_key sku\n{text}");

    // A 64-bit id stored as long in one dataset and as keyword in the other.
    let text = ok(correlation::correlate(
        &es,
        &catalog,
        &correlate_params(
            "order_id",
            vec![json!(ORDER.to_string()), json!("42"), json!("1.5")],
            "24h",
        ),
        now,
    )
    .await);
    assert!(text.contains("找到：orders 2 筆；shipments 1 筆"), "{text}");
    assert!(
        text.contains("沒有設定 order_id（未查）：products"),
        "{text}"
    );

    // CIDR and exact match on a multi-valued ip field.
    for (value, expected) in [
        ("198.51.100.9", "| orders | 2 |"),
        ("198.51.100.0/24", "| orders | 2 |"),
        ("10.0.0.0/8", "| orders | 1 |"),
        ("0.0.0.0/0", "| orders | 3 |"),
    ] {
        let text = ok(correlation::summarize(
            &es,
            &catalog,
            &summarize_params("client_ip", value, "24h"),
            now,
        )
        .await);
        assert!(text.contains(expected), "{value}: {text}");
        assert!(!text.contains("Elasticsearch 警告"), "{value}: {text}");
    }
    let text =
        ok(
            correlation::summarize(&es, &catalog, &summarize_params("sku", "A-1", "24h"), now)
                .await,
        );
    assert!(text.contains("| products | 1 |  |  |"), "{text}");
    assert!(
        text.contains("paid (1)") && text.contains("cancelled (1)"),
        "{text}"
    );
    println!("✓ summarize_by_key sku\n{text}");

    subcommands(&admin).await;
}

/// The real binary: drafts load unchanged, and `check-datasets` reports
/// what does not fit.
async fn subcommands(admin: &Admin) {
    let dir = std::env::temp_dir().join("es-mcp-e2e");
    std::fs::create_dir_all(&dir).unwrap();
    let run_as = |(username, password): (&str, &str), args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_es-mcp"))
            .args(args)
            .env_clear()
            .env("ES_URL", &admin.url)
            .env("ES_USERNAME", username)
            .env("ES_PASSWORD", password)
            .env("ES_MCP_ALLOW_INSECURE_HTTP", "true")
            .env("ES_MCP_CONFIG_DIR", &dir)
            .output()
            .unwrap();
        (
            output.status.success(),
            String::from_utf8(output.stdout).unwrap(),
            String::from_utf8(output.stderr).unwrap(),
        )
    };
    let run = |args: &[&str]| run_as(READER, args);
    let config = dir.join("datasets.yaml");
    for (name, index) in [("orders", "orders-*"), ("products", "products")] {
        let (success, draft, stderr) = run(&["init-dataset", "--name", name, "--index", index]);
        assert!(success, "{stderr}");
        println!("✓ init-dataset {name}\n{draft}");
        std::fs::write(&config, &draft).unwrap();
        let (success, report, stderr) = run(&["check-datasets"]);
        assert!(success, "{report}{stderr}");
        assert!(
            report.contains(&format!("ok: {name}：1 個索引")),
            "{report}"
        );
        assert!(!report.contains("警告"), "{report}");
    }
    let (success, _, stderr) = run(&["init-dataset", "--name", "x", "--index", "nothing-*"]);
    assert!(!success && stderr.contains("找不到符合"), "{stderr}");

    for (yaml, success, expected) in [
        (
            "{ a: { index: \"nothing-*\" } }",
            false,
            "失敗: a：找不到符合 nothing-* 的索引",
        ),
        (
            "{ a: { index: products, time_field: sku } }",
            false,
            "型別是 keyword，必須是 date",
        ),
        (
            "{ a: { index: products, time_field: x } }",
            false,
            "time_field x 不存在",
        ),
        (
            "{ a: { index: products, top_fields: [gone] } }",
            true,
            "警告: a：top_fields 中不存在的欄位：gone",
        ),
    ] {
        std::fs::write(&config, format!("datasets: {yaml}\n")).unwrap();
        let (ok, report, stderr) = run(&["check-datasets"]);
        assert_eq!(ok, success, "{yaml}: {report}{stderr}");
        assert!(report.contains(expected), "{yaml}: {report}{stderr}");
    }
    let (ok, report, _) = run_as(("elastic", &admin.password), &["check-datasets"]);
    assert!(
        !ok && report.contains("多了 cluster:manage_security"),
        "{report}"
    );
    let (ok, _, stderr) = run_as((READER.0, "wrong"), &["check-datasets"]);
    assert!(!ok && stderr.contains("ES 認證失敗"), "{stderr}");
    println!("✓ init-dataset / check-datasets");
}
