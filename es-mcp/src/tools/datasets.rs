//! `list_datasets`: what can be queried, straight from the configuration.

use rmcp::schemars::{self, JsonSchema};
use serde::{Deserialize, Serialize};

use super::ToolOutput;
use crate::{config::Catalog, formatter::Table};

pub const NAME: &str = "list_datasets";
pub const DESCRIPTION: &str = "列出可查詢的資料集：名稱、說明、索引、時間欄位，以及跨資料集的關聯鍵。\
開始任何分析前先呼叫這個工具，再決定要查哪些資料集。不需要參數。";

#[derive(Debug, Deserialize, Serialize, JsonSchema)]
pub struct ListDatasetsParams {}

pub fn run(catalog: &Catalog) -> ToolOutput {
    let mut table = Table::new(&["資料集", "說明", "索引", "時間欄位", "關聯鍵"], 400);
    for (name, def) in &catalog.datasets {
        let keys: Vec<&str> = catalog
            .keys
            .iter()
            .filter(|(_, k)| k.fields.contains_key(name))
            .map(|(k, _)| k.as_str())
            .collect();
        table.push([
            name.as_str(),
            or(&def.description, "未說明"),
            &def.index,
            def.time_field.as_deref().unwrap_or("無"),
            or(&keys.join("、"), "無"),
        ]);
    }
    let mut text = format!("## 資料集\n\n{}", table.to_markdown());
    if catalog.keys.is_empty() {
        text.push_str(
            "\n沒有設定關聯鍵（datasets.yaml 的 keys），因此不提供 correlate_by_key 與 summarize_by_key。\n",
        );
    } else {
        let mut table = Table::new(&["關聯鍵", "型別", "說明", "對應欄位"], 600);
        for (name, key) in &catalog.keys {
            let fields: Vec<String> = key
                .fields
                .iter()
                .map(|(dataset, fields)| format!("{dataset}（{}）", fields.join("、")))
                .collect();
            table.push([
                name.as_str(),
                key.kind.as_str(),
                or(&key.description, "未說明"),
                &fields.join("；"),
            ]);
        }
        text.push_str(&format!(
            "\n## 關聯鍵（correlate_by_key、summarize_by_key 的 key）\n\n{}",
            table.to_markdown()
        ));
    }
    ToolOutput {
        text,
        rows: catalog.datasets.len(),
    }
}

fn or<'a>(text: &'a str, default: &'a str) -> &'a str {
    if text.trim().is_empty() {
        default
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_time_fields_and_keys() {
        let catalog =
            Catalog::from_yaml(include_str!("../../../examples/orders/datasets.yaml")).unwrap();
        let text = run(&catalog).text;
        assert!(
            text.contains("| products | 商品主檔，每個商品一筆 | products | 無 | sku |"),
            "{text}"
        );
        assert!(
            text.contains(
                "| orders | 訂單，每筆一張 | orders-* | ordered_at | client_ip、order_id、sku |"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "| order_id | number | 訂單編號 | orders（order_id）；shipments（order_id） |"
            ),
            "{text}"
        );
        let bare = Catalog::from_yaml("datasets: { a: { index: aa } }").unwrap();
        let text = run(&bare).text;
        assert!(text.contains("| a | 未說明 | aa | 無 | 無 |"), "{text}");
        assert!(text.contains("沒有設定關聯鍵"), "{text}");
    }
}
