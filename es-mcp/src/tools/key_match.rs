//! Turns correlation-key values into query conditions.
//!
//! Conditions follow the field's mapped type and use `MV_CONTAINS`, because
//! `==` never matches a multi-valued field in ES|QL. Values always travel as
//! ES|QL parameters or as JSON in the DSL filter, never as query text.

use std::net::IpAddr;

use serde_json::{Value, json};

use super::{ToolError, cell_text};
use crate::{
    config::{KeyDef, KeyType, Normalize, VARIANT_VALUE},
    field_types::{TypeMap, is_decimal, is_integer, is_number},
    formatter::escape_cell,
};

/// Values above this cannot be represented exactly by JavaScript clients.
const JS_SAFE_INTEGER: u64 = (1 << 53) - 1;
const MAX_KEYWORD_CHARS: usize = 1024;

#[derive(Debug, Clone, PartialEq)]
pub enum KeyValue {
    Ip(IpAddr),
    Cidr(IpAddr, u8),
    Integer(i64),
    Decimal(f64),
    /// The value and its `variants`.
    Text(Vec<String>),
}

impl KeyValue {
    pub fn shown(&self) -> String {
        match self {
            Self::Ip(ip) => ip.to_string(),
            Self::Cidr(ip, prefix) => format!("{ip}/{prefix}"),
            Self::Integer(n) => n.to_string(),
            Self::Decimal(n) => n.to_string(),
            Self::Text(forms) => forms[0].clone(),
        }
    }

    /// Whether one value returned by Elasticsearch is this key value.
    pub fn matches(&self, value: &Value) -> bool {
        let text = cell_text(value);
        match self {
            Self::Ip(ip) => text.parse() == Ok(*ip),
            Self::Cidr(net, prefix) => text
                .parse()
                .is_ok_and(|ip: IpAddr| same_network(ip, *net, *prefix)),
            Self::Integer(n) => text.parse() == Ok(*n) || text.parse::<f64>() == Ok(*n as f64),
            Self::Decimal(n) => text.parse() == Ok(*n),
            Self::Text(forms) => forms.contains(&text),
        }
    }
}

fn same_network(ip: IpAddr, net: IpAddr, prefix: u8) -> bool {
    let masked = |bits: u128, width: u32| {
        bits.checked_shr(width - u32::from(prefix))
            .unwrap_or_default()
    };
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            masked(u32::from(a).into(), 32) == masked(u32::from(b).into(), 32)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => masked(a.into(), 128) == masked(b.into(), 128),
        _ => false,
    }
}

/// First and last address of a network.
fn network_range(net: IpAddr, prefix: u8) -> (IpAddr, IpAddr) {
    let host = |width: u32| {
        u128::MAX
            .checked_shr(128 - width + u32::from(prefix))
            .unwrap_or_default()
    };
    match net {
        IpAddr::V4(a) => {
            let host = u32::try_from(host(32)).unwrap_or(u32::MAX);
            let bits = u32::from(a);
            (
                IpAddr::V4((bits & !host).into()),
                IpAddr::V4((bits | host).into()),
            )
        }
        IpAddr::V6(a) => {
            let bits = u128::from(a);
            (
                IpAddr::V6((bits & !host(128)).into()),
                IpAddr::V6((bits | host(128)).into()),
            )
        }
    }
}

/// Validates one value for `key`; the second part is a note for the model.
pub fn parse(
    name: &str,
    key: &KeyDef,
    raw: &Value,
) -> Result<(KeyValue, Option<String>), ToolError> {
    let text = match raw {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        other => {
            return Err(ToolError::invalid(format!("`{other}` 不是字串或數字。")));
        }
    };
    let bad = |what: &str| {
        ToolError::invalid(format!(
            "`{}` 不是有效的 {name}（{what}）。",
            escape_cell(&text, 80)
        ))
    };
    let mut note = None;
    let value = match key.kind {
        KeyType::Ip => match text.split_once('/') {
            None => KeyValue::Ip(text.parse().map_err(|_| bad("IP 位址或 CIDR"))?),
            Some((addr, prefix)) => {
                let addr: IpAddr = addr.parse().map_err(|_| bad("IP 位址或 CIDR"))?;
                let max = if addr.is_ipv4() { 32 } else { 128 };
                let prefix = prefix
                    .parse()
                    .ok()
                    .filter(|p| *p <= max)
                    .ok_or_else(|| bad("CIDR"))?;
                KeyValue::Cidr(addr, prefix)
            }
        },
        KeyType::Number => {
            let digits = text.strip_prefix('-').unwrap_or(&text);
            let plain = digits.starts_with(|c: char| c.is_ascii_digit())
                && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            if raw.as_number().is_some_and(|n| {
                n.as_i64()
                    .is_none_or(|n| n.unsigned_abs() > JS_SAFE_INTEGER)
            }) && raw
                .as_f64()
                .is_none_or(|n| n.abs() > JS_SAFE_INTEGER as f64)
            {
                note = Some(format!(
                    "{name} `{text}` 是以數字傳入，超過 2^53 的值可能已被 client 四捨五入；請以字串原樣複製後再查一次。"
                ));
            }
            if !plain {
                return Err(bad("數字"));
            }
            if digits.contains('.') {
                KeyValue::Decimal(text.parse().map_err(|_| bad("數字"))?)
            } else {
                KeyValue::Integer(text.parse().map_err(|_| bad("64 位元整數"))?)
            }
        }
        KeyType::Keyword => {
            let mut value = text.as_str();
            for (before, after) in key
                .variants
                .iter()
                .filter_map(|v| v.split_once(VARIANT_VALUE))
            {
                value = value
                    .strip_prefix(before)
                    .and_then(|v| v.strip_suffix(after))
                    .unwrap_or(value);
            }
            let value = match key.normalize {
                Some(Normalize::Domain) => value.trim_end_matches('.').to_lowercase(),
                None => value.to_owned(),
            };
            if value.is_empty()
                || value.chars().count() > MAX_KEYWORD_CHARS
                || value.chars().any(char::is_control)
            {
                return Err(bad("非空白字串，不含控制字元"));
            }
            let variants = key
                .variants
                .iter()
                .map(|v| v.replace(VARIANT_VALUE, &value));
            let forms = std::iter::once(value.clone()).chain(variants).collect();
            KeyValue::Text(forms)
        }
    };
    Ok((value, note))
}

/// Conditions for `field IN values`, plus the DSL clause selecting the same
/// documents.
struct FieldMatch {
    condition: String,
    params: Vec<Value>,
    /// `None` when the index cannot answer it exactly (text, mixed types).
    prefilter: Option<Value>,
}

/// `None` when no value can occur in the field (a decimal in an integer field).
///
/// `CIDR_MATCH` gives null for multi-valued fields. With `filtered`, the caller
/// promises that the prefilters of all fields apply; they match multi-valued
/// fields exactly, so here an address-range test that never drops a match is enough.
fn field_match(
    field: &str,
    types: &TypeMap,
    values: &[KeyValue],
    filtered: bool,
) -> Option<FieldMatch> {
    let kind = match types.types(field) {
        [one] => one.as_str(),
        _ => "mixed",
    };
    let mut parts = Vec::new();
    let mut params = Vec::new();
    let mut terms = Vec::new();
    let mut indexed = true;
    for value in values {
        match value {
            KeyValue::Ip(ip) if kind == "ip" => {
                parts.push(format!("MV_CONTAINS(`{field}`, TO_IP(?))"));
                params.push(json!(ip.to_string()));
                terms.push(json!(ip.to_string()));
            }
            KeyValue::Cidr(net, prefix) if kind == "ip" && filtered => {
                let (first, last) = network_range(*net, *prefix);
                parts.push(format!(
                    "(MV_MAX(`{field}`) >= TO_IP(?) AND MV_MIN(`{field}`) <= TO_IP(?))"
                ));
                params.extend([json!(first.to_string()), json!(last.to_string())]);
                terms.push(json!(value.shown()));
            }
            KeyValue::Cidr(..) => {
                let cidr = value.shown();
                parts.push(format!("CIDR_MATCH(TO_IP(`{field}`), ?)"));
                params.push(json!(cidr));
                terms.push(json!(cidr));
                indexed &= kind == "ip";
            }
            KeyValue::Integer(n) if is_integer(kind) => {
                parts.push(format!("MV_CONTAINS(TO_LONG(`{field}`), TO_LONG(?))"));
                params.push(json!(n));
                terms.push(json!(n));
            }
            KeyValue::Integer(n) if kind == "unsigned_long" => {
                if *n >= 0 {
                    parts.push(format!("MV_CONTAINS(`{field}`, TO_UNSIGNED_LONG(?))"));
                    params.push(json!(n));
                    terms.push(json!(n));
                }
            }
            KeyValue::Integer(_) | KeyValue::Decimal(_) if is_decimal(kind) => {
                let n = match value {
                    KeyValue::Decimal(n) => json!(n),
                    _ => json!(value.shown().parse::<f64>().unwrap_or_default()),
                };
                parts.push(format!("MV_CONTAINS(TO_DOUBLE(`{field}`), TO_DOUBLE(?))"));
                params.push(n.clone());
                terms.push(n);
            }
            KeyValue::Decimal(_) if is_number(kind) => {}
            other => {
                // Text comparison: keyword fields, and fields whose type is
                // text, differs between indices or does not fit the key.
                let forms = match other {
                    KeyValue::Text(forms) => forms.clone(),
                    other => vec![other.shown()],
                };
                let expr = if kind == "keyword" {
                    format!("`{field}`")
                } else {
                    indexed = false;
                    format!("TO_STRING(`{field}`)")
                };
                for form in forms {
                    parts.push(format!("MV_CONTAINS({expr}, ?)"));
                    params.push(json!(form));
                    terms.push(json!(form));
                }
            }
        }
    }
    (!parts.is_empty()).then(|| FieldMatch {
        condition: parts.join(" OR "),
        params,
        prefilter: indexed.then(|| json!({ "terms": { field: terms } })),
    })
}

/// The condition over all fields of a key in one dataset.
pub struct KeyCondition {
    pub condition: String,
    pub params: Vec<Value>,
    /// Lets Elasticsearch use its index before ES|QL evaluates the condition.
    pub prefilter: Option<Value>,
}

pub fn condition(fields: &[&str], types: &TypeMap, values: &[KeyValue]) -> Option<KeyCondition> {
    let all = |filtered| -> Vec<FieldMatch> {
        fields
            .iter()
            .filter_map(|f| field_match(f, types, values, filtered))
            .collect()
    };
    let mut matches = all(true);
    if matches.iter().any(|m| m.prefilter.is_none()) {
        matches = all(false);
    }
    if matches.is_empty() {
        return None;
    }
    let clauses: Option<Vec<Value>> = matches.iter().map(|m| m.prefilter.clone()).collect();
    Some(KeyCondition {
        condition: matches
            .iter()
            .map(|m| format!("({})", m.condition))
            .collect::<Vec<_>>()
            .join(" OR "),
        params: matches.into_iter().flat_map(|m| m.params).collect(),
        prefilter: clauses.map(|c| json!({ "bool": { "should": c, "minimum_should_match": 1 } })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Catalog;

    fn catalog() -> Catalog {
        Catalog::from_yaml(include_str!("../../../examples/suricata/datasets.yaml")).unwrap()
    }

    fn value(key: &str, raw: Value) -> Result<KeyValue, String> {
        parse(key, &catalog().keys[key], &raw)
            .map(|(v, _)| v)
            .map_err(|e| e.to_string())
    }

    fn types(fields: &[(&str, &[&str])]) -> TypeMap {
        let fields: serde_json::Map<String, Value> = fields
            .iter()
            .map(|(name, kinds)| {
                let kinds: serde_json::Map<String, Value> =
                    kinds.iter().map(|k| ((*k).to_owned(), json!({}))).collect();
                ((*name).to_owned(), Value::Object(kinds))
            })
            .collect();
        TypeMap::new(&serde_json::from_value(json!({ "fields": fields })).unwrap())
    }

    #[test]
    fn values_are_validated_by_key_type() {
        assert_eq!(
            value("ip", json!(" 203.0.113.10 ")).unwrap(),
            KeyValue::Ip("203.0.113.10".parse().unwrap())
        );
        assert_eq!(
            value("ip", json!("10.0.0.0/24")).unwrap().shown(),
            "10.0.0.0/24"
        );
        for bad in [
            "10.0.0.0/33",
            "::/129",
            "10.0.0.1\" OR true",
            "",
            "10.0.0.0/",
        ] {
            let message = value("ip", json!(bad)).unwrap_err();
            assert!(message.contains("不是有效的 ip"), "{message}");
        }
        assert_eq!(
            value("flow_id", json!("1234567890123456789")).unwrap(),
            KeyValue::Integer(1_234_567_890_123_456_789)
        );
        assert_eq!(value("sid", json!(-5)).unwrap(), KeyValue::Integer(-5));
        assert_eq!(value("sid", json!("1.5")).unwrap(), KeyValue::Decimal(1.5));
        for bad in [
            json!("12a"),
            json!("1.2.3"),
            json!("99999999999999999999"),
            json!("inf"),
            json!("1e5"),
            json!(""),
            json!(true),
            json!([1]),
        ] {
            assert!(value("flow_id", bad.clone()).is_err(), "{bad}");
        }
        assert!(value("community_id", json!("")).is_err());
        assert!(value("community_id", json!("a\nb")).is_err());
        assert!(value("community_id", json!("x".repeat(1025))).is_err());
    }

    #[test]
    fn large_json_numbers_are_flagged() {
        let key = &catalog().keys["flow_id"];
        for (raw, flagged) in [
            (json!(1_234_567_890_123_456_800_u64), true),
            (json!("1234567890123456789"), false),
            (json!(42), false),
        ] {
            let (_, note) = parse("flow_id", key, &raw).unwrap();
            assert_eq!(
                note.is_some_and(|n| n.contains("字串原樣複製")),
                flagged,
                "{raw}"
            );
        }
    }

    #[test]
    fn keywords_are_normalized_and_expanded() {
        assert_eq!(
            value("domain", json!("Victim.Example.")).unwrap(),
            KeyValue::Text(vec!["victim.example".into()])
        );
        let both = KeyValue::Text(vec!["a@x".into(), "<a@x>".into()]);
        assert_eq!(value("email", json!("<a@x>")).unwrap(), both);
        assert_eq!(value("email", json!("a@x")).unwrap(), both);
        assert!(both.matches(&json!("<a@x>")) && !both.matches(&json!("b@x")));
    }

    #[test]
    fn cidr_membership() {
        for (net, ip, expected) in [
            ("10.0.0.0/24", "10.0.0.9", true),
            ("10.0.0.0/24", "10.0.1.9", false),
            ("0.0.0.0/0", "8.8.8.8", true),
            ("10.0.0.1/32", "10.0.0.1", true),
            ("2001:db8::/32", "2001:db8:1::1", true),
            ("::/0", "2001:db8::1", true),
            ("::/0", "10.0.0.1", false),
        ] {
            let net = value("ip", json!(net)).unwrap();
            assert_eq!(net.matches(&json!(ip)), expected, "{net:?} {ip}");
        }
    }

    #[test]
    fn network_ranges() {
        for (net, prefix, first, last) in [
            ("10.1.2.3", 24, "10.1.2.0", "10.1.2.255"),
            ("10.1.2.3", 32, "10.1.2.3", "10.1.2.3"),
            ("10.1.2.3", 0, "0.0.0.0", "255.255.255.255"),
            (
                "2001:db8::1",
                32,
                "2001:db8::",
                "2001:db8:ffff:ffff:ffff:ffff:ffff:ffff",
            ),
            ("2001:db8::1", 128, "2001:db8::1", "2001:db8::1"),
            ("::1", 0, "::", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"),
        ] {
            assert_eq!(
                network_range(net.parse().unwrap(), prefix),
                (first.parse().unwrap(), last.parse().unwrap()),
                "{net}/{prefix}"
            );
        }
    }

    #[test]
    fn conditions_follow_the_mapped_type() {
        let types = types(&[
            ("ip", &["ip"]),
            ("ip_text", &["keyword"]),
            ("long", &["long"]),
            ("double", &["double"]),
            ("big", &["unsigned_long"]),
            ("name", &["keyword"]),
            ("body", &["text"]),
            ("drift", &["keyword", "text"]),
        ]);
        let ip = KeyValue::Ip("10.0.0.1".parse().unwrap());
        let cidr = KeyValue::Cidr("10.0.0.0".parse().unwrap(), 8);
        let text = KeyValue::Text(vec!["a".into(), "<a>".into()]);
        for (field, value, condition, indexed) in [
            ("ip", &ip, "MV_CONTAINS(`ip`, TO_IP(?))", true),
            ("ip_text", &ip, "MV_CONTAINS(`ip_text`, ?)", true),
            ("ip", &cidr, "CIDR_MATCH(TO_IP(`ip`), ?)", true),
            ("ip_text", &cidr, "CIDR_MATCH(TO_IP(`ip_text`), ?)", false),
            (
                "long",
                &KeyValue::Integer(5),
                "MV_CONTAINS(TO_LONG(`long`), TO_LONG(?))",
                true,
            ),
            (
                "double",
                &KeyValue::Integer(5),
                "MV_CONTAINS(TO_DOUBLE(`double`), TO_DOUBLE(?))",
                true,
            ),
            (
                "big",
                &KeyValue::Integer(5),
                "MV_CONTAINS(`big`, TO_UNSIGNED_LONG(?))",
                true,
            ),
            (
                "name",
                &KeyValue::Integer(5),
                "MV_CONTAINS(`name`, ?)",
                true,
            ),
            (
                "name",
                &text,
                "MV_CONTAINS(`name`, ?) OR MV_CONTAINS(`name`, ?)",
                true,
            ),
            (
                "body",
                &text,
                "MV_CONTAINS(TO_STRING(`body`), ?) OR MV_CONTAINS(TO_STRING(`body`), ?)",
                false,
            ),
            ("drift", &ip, "MV_CONTAINS(TO_STRING(`drift`), ?)", false),
        ] {
            let m = field_match(field, &types, std::slice::from_ref(value), false).unwrap();
            assert_eq!(m.condition, condition, "{field}");
            assert_eq!(m.prefilter.is_some(), indexed, "{field}");
            assert_eq!(m.params.len(), condition.matches('?').count(), "{field}");
        }
        // 1.5 cannot occur in an integer field, and must not be rounded to match.
        assert!(field_match("long", &types, &[KeyValue::Decimal(1.5)], true).is_none());
        let all = condition(&["ip", "ip_text"], &types, &[ip.clone(), cidr.clone()]).unwrap();
        assert!(
            all.condition.contains("CIDR_MATCH(TO_IP(`ip`), ?)"),
            "{}",
            all.condition
        );
        assert!(
            all.prefilter.is_none(),
            "one inexact field disables the prefilter"
        );
        let range = condition(&["ip"], &types, &[cidr]).unwrap();
        assert_eq!(range.params, [json!("10.0.0.0"), json!("10.255.255.255")]);
        assert_eq!(
            range.prefilter.unwrap()["bool"]["should"][0],
            json!({ "terms": { "ip": ["10.0.0.0/8"] } })
        );
        let exact = condition(&["ip", "ip_text"], &types, &[ip]).unwrap();
        assert_eq!(exact.params, vec![json!("10.0.0.1"); 2]);
        assert_eq!(
            exact.prefilter.unwrap()["bool"]["should"][1],
            json!({ "terms": { "ip_text": ["10.0.0.1"] } })
        );
    }
}
