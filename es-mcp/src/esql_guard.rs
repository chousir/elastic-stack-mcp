//! Static checks on model-written ES|QL (guardrails G1, G3, G4).
//!
//! This is not an ES|QL parser. A small lexer splits the query into
//! top-level pipe-separated commands (pipes inside parentheses, strings and
//! quoted identifiers do not split), which is enough to check the source
//! command, the command allowlist, field names and the query shape. Everything
//! else is left to Elasticsearch, and the ES role remains the real permission
//! boundary.

use crate::config::Catalog;

/// Why a query was refused; `rule` labels the metric.
#[derive(Debug, PartialEq, Eq)]
pub struct Rejection {
    pub rule: &'static str,
    pub message: String,
}

impl Rejection {
    fn new(rule: &'static str, message: impl Into<String>) -> Self {
        Self {
            rule,
            message: message.into(),
        }
    }
}

/// What the guard learned about an accepted query.
#[derive(Debug, PartialEq, Eq)]
pub struct Analysis {
    /// Protocols named in `FROM`, in query order.
    pub protocols: Vec<String>,
    /// The query aggregates with `STATS` (allows the longer time window).
    pub has_stats: bool,
}

/// Processing commands allowed after `FROM`; everything else (FORK, COMPLETION,
/// ENRICH, LOOKUP JOIN…) is refused.
const ALLOWED_COMMANDS: &[&str] = &[
    "WHERE",
    "EVAL",
    "STATS",
    "KEEP",
    "DROP",
    "RENAME",
    "SORT",
    "LIMIT",
    "DISSECT",
    "GROK",
    "MV_EXPAND",
];
/// Commands that may mention a `drop_by_default` field: filtering on it is
/// fine, returning or deriving output from it is not.
const FILTER_ONLY: &[&str] = &["WHERE", "DROP"];
const MAX_QUERY_CHARS: usize = 4000;

pub fn analyze(query: &str, catalog: &Catalog) -> Result<Analysis, Rejection> {
    if query.chars().count() > MAX_QUERY_CHARS {
        return Err(Rejection::new(
            "query_too_long",
            format!("查詢超過 {MAX_QUERY_CHARS} 字元，請拆成較小的查詢。"),
        ));
    }
    let commands = lex(query)?;
    let source = commands.first().map_or("", |c| c.text.trim());
    let protocols = check_from(source, catalog)?;

    let mut has_stats = false;
    let mut has_keep = false;
    for command in &commands[1..] {
        let name = command_name(&command.text);
        if name.is_empty() {
            return Err(Rejection::new(
                "syntax",
                "查詢中有空的指令（連續的 `|`），請修正。",
            ));
        }
        if name == "FROM" {
            return Err(Rejection::new("syntax", "FROM 只能出現在查詢開頭。"));
        }
        if !ALLOWED_COMMANDS.contains(&name.as_str()) {
            return Err(Rejection::new(
                "command_not_allowed",
                format!(
                    "不允許使用 `{name}`。FROM 之後只能用：{}。",
                    ALLOWED_COMMANDS.join("、")
                ),
            ));
        }
        has_stats |= name == "STATS";
        has_keep |= name == "KEEP";
    }

    check_ecs_fields(&commands, catalog)?;
    check_dropped_fields(&commands, catalog, &protocols)?;
    check_common_mistakes(&commands, &catalog.time_field)?;

    if !has_stats && !has_keep {
        return Err(Rejection::new(
            "keep_required",
            "沒有 STATS 的明細查詢必須用 KEEP 列出需要的欄位（事件可能有上百個欄位），\
             例如 `| KEEP @timestamp, src_ip, dest_ip, alert.signature`。不確定欄位時先用 get_field_catalog。",
        ));
    }

    Ok(Analysis {
        protocols,
        has_stats,
    })
}

/// Appends the row cap. A trailing `LIMIT` never raises an earlier, smaller one.
pub fn with_row_cap(query: &str, max_rows: u16) -> String {
    format!("{}\n| LIMIT {max_rows}", query.trim())
}

fn command_name(text: &str) -> String {
    text.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase()
}

fn check_ecs_fields(commands: &[Command], catalog: &Catalog) -> Result<(), Rejection> {
    let hits: Vec<String> = commands
        .iter()
        .flat_map(|c| &c.identifiers)
        .filter_map(|id| {
            catalog
                .ecs_aliases
                .get(id)
                .map(|eve| format!("`{id}` → `{eve}`"))
        })
        .collect();
    if hits.is_empty() {
        return Ok(());
    }
    Err(Rejection::new(
        "ecs_field",
        format!(
            "資料是 Suricata 原生 EVE 欄位，不是 ECS。請改用：{}",
            dedup(hits).join("、")
        ),
    ))
}

/// Mistakes models make often, caught here with the fix instead of a generic
/// ES parsing error.
fn check_common_mistakes(commands: &[Command], time_field: &str) -> Result<(), Rejection> {
    for command in commands {
        if command
            .identifiers
            .iter()
            .any(|id| id.eq_ignore_ascii_case("WHEN"))
        {
            return Err(Rejection::new(
                "case_when",
                "ES|QL 沒有 `CASE WHEN … END`，請寫 `CASE(條件1, 值1, 條件2, 值2, 預設值)`。",
            ));
        }
        if command_name(&command.text) != "WHERE" {
            continue;
        }
        let code: Vec<char> = command.code.chars().collect();
        for (i, &c) in code.iter().enumerate() {
            let prev = i.checked_sub(1).map(|p| code[p]);
            if c == '='
                && !matches!(prev, Some('=' | '!' | '<' | '>'))
                && code.get(i + 1) != Some(&'=')
            {
                return Err(Rejection::new(
                    "equals_operator",
                    "WHERE 中比較相等要用 `==`（`=` 只用於 EVAL／STATS 命名），例如 `WHERE alert.action == \"allowed\"`。",
                ));
            }
        }
        if compared(&code, time_field) {
            return Err(Rejection::new(
                "time_in_query",
                format!(
                    "不要在 WHERE 比較 `{time_field}`：時間範圍請用工具參數 time_range（例如 \"24h\"）或 time_from／time_to，\
                     工具會自動套用並在回覆中列出。"
                ),
            ));
        }
        if quoted_flow_id(&code) {
            return Err(Rejection::new(
                "flow_id_quoted",
                "`flow_id` 是整數，不加引號：`WHERE flow_id == 1234567890123456789`。",
            ));
        }
        if let Some(pattern) =
            like_patterns(&command.text).find(|p| p.contains('%') && !p.contains('*'))
        {
            return Err(Rejection::new(
                "like_wildcard",
                format!(
                    "LIKE 的萬用字元是 `*`，不是 `%`：`{pattern}` 請改用 `*`，例如 `LIKE \"*admin*\"`。"
                ),
            ));
        }
    }
    Ok(())
}

/// Positions of `word` as a whole identifier in `code`.
fn word_positions<'a>(
    code: &'a [char],
    word: &'a str,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let w: Vec<char> = word.chars().collect();
    (0..code.len()).filter_map(move |i| {
        let end = i + w.len();
        let boundary = |c: Option<&char>| c.is_none_or(|c| !is_ident_char(*c));
        (code[i..].starts_with(&w)
            && boundary(i.checked_sub(1).and_then(|p| code.get(p)))
            && boundary(code.get(end)))
        .then_some((i, end))
    })
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '@')
}

fn skip_spaces(code: &[char], mut i: usize) -> usize {
    while code.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    i
}

/// `field` directly next to a comparison operator.
fn compared(code: &[char], field: &str) -> bool {
    word_positions(code, field).any(|(start, end)| {
        let after = code.get(skip_spaces(code, end));
        let mut b = start;
        while b > 0 && code[b - 1].is_whitespace() {
            b -= 1;
        }
        let before = b.checked_sub(1).map(|p| code[p]);
        matches!(after, Some('<' | '>' | '=' | '!')) || matches!(before, Some('<' | '>' | '='))
    })
}

/// `flow_id == ""` or `flow_id IN (""` (string literals are emptied in `code`).
fn quoted_flow_id(code: &[char]) -> bool {
    word_positions(code, "flow_id").any(|(_, end)| {
        let i = skip_spaces(code, end);
        let rest: String = code[i..]
            .iter()
            .take(4)
            .collect::<String>()
            .to_ascii_uppercase();
        let j = if rest.starts_with("==") || rest.starts_with("!=") {
            skip_spaces(code, i + 2)
        } else if rest.starts_with("IN") {
            let k = skip_spaces(code, i + 2);
            if code.get(k) != Some(&'(') {
                return false;
            }
            skip_spaces(code, k + 1)
        } else {
            return false;
        };
        code.get(j) == Some(&'"')
    })
}

/// String literals right after `LIKE`.
fn like_patterns(text: &str) -> impl Iterator<Item = String> + '_ {
    let chars: Vec<char> = text.chars().collect();
    let upper: Vec<char> = text.to_ascii_uppercase().chars().collect();
    word_positions(&upper, "LIKE")
        .filter_map(|(_, end)| {
            let i = skip_spaces(&upper, end);
            (chars.get(i) == Some(&'"'))
                .then(|| find_string_end(&chars, i + 1))
                .flatten()
                .map(|close| chars[i + 1..close].iter().collect())
        })
        .collect::<Vec<String>>()
        .into_iter()
}

/// Large raw fields (`drop_by_default`) and `_source` may be filtered on but
/// never returned, renamed or parsed into new columns.
fn check_dropped_fields(
    commands: &[Command],
    catalog: &Catalog,
    protocols: &[String],
) -> Result<(), Rejection> {
    let dropped: Vec<&str> = protocols
        .iter()
        .flat_map(|p| {
            catalog.protocols[p]
                .drop_by_default
                .iter()
                .map(String::as_str)
        })
        .collect();
    for (i, command) in commands.iter().enumerate() {
        let name = command_name(&command.text);
        for id in &command.identifiers {
            if id == "_source" {
                return Err(Rejection::new(
                    "dropped_field",
                    "不提供 `_source`（整份原始事件）。請用 KEEP 列出需要的欄位。",
                ));
            }
            let hit = dropped.iter().find(|d| is_same_or_child(id, d));
            if let Some(field) = hit
                && i > 0
                && !FILTER_ONLY.contains(&name.as_str())
            {
                return Err(Rejection::new(
                    "dropped_field",
                    format!(
                        "`{field}` 是大欄位（原始封包或內容），不提供輸出，只能在 WHERE 中當條件。\
                         需要內容時請改查已解析的欄位。"
                    ),
                ));
            }
        }
    }
    Ok(())
}

pub fn is_same_or_child(name: &str, parent: &str) -> bool {
    name == parent
        || name
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn check_from(source: &str, catalog: &Catalog) -> Result<Vec<String>, Rejection> {
    let mut words = source.splitn(2, char::is_whitespace);
    let keyword = words.next().unwrap_or_default();
    if !keyword.eq_ignore_ascii_case("FROM") {
        return Err(Rejection::new(
            "source_command",
            format!(
                "查詢必須以 `FROM <索引>` 開頭。可用的索引：{}",
                allowed_patterns(catalog)
            ),
        ));
    }
    let rest = words.next().unwrap_or_default();
    // Sources end at an optional METADATA clause.
    let sources = split_keyword(rest, "METADATA").0;
    let mut protocols = Vec::new();
    for raw in sources.split(',') {
        let name = raw.trim().trim_matches('"').trim();
        let protocol = catalog
            .protocols
            .iter()
            .find(|(_, def)| def.index_pattern == name)
            .map(|(p, _)| p.clone());
        match protocol {
            Some(p) if !protocols.contains(&p) => protocols.push(p),
            Some(_) => {}
            None => {
                return Err(Rejection::new(
                    "index_whitelist",
                    format!(
                        "不允許查詢索引 `{}`。只能使用：{}",
                        if name.is_empty() { "(空白)" } else { name },
                        allowed_patterns(catalog)
                    ),
                ));
            }
        }
    }
    Ok(protocols)
}

fn allowed_patterns(catalog: &Catalog) -> String {
    catalog
        .protocols
        .values()
        .map(|d| d.index_pattern.as_str())
        .collect::<Vec<_>>()
        .join("、")
}

/// Splits `text` at the first whole-word, case-insensitive `keyword`.
fn split_keyword<'a>(text: &'a str, keyword: &str) -> (&'a str, Option<&'a str>) {
    let upper = text.to_ascii_uppercase();
    let mut start = 0;
    while let Some(pos) = upper[start..].find(keyword) {
        let at = start + pos;
        let end = at + keyword.len();
        let before_ok = at == 0 || !is_ident_byte(upper.as_bytes()[at - 1]);
        let after_ok = end == upper.len() || !is_ident_byte(upper.as_bytes()[end]);
        if before_ok && after_ok {
            return (&text[..at], Some(&text[end..]));
        }
        start = end;
    }
    (text, None)
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'@'
}

fn dedup(mut items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert(i.clone()));
    items
}

/// One top-level command.
#[derive(Default)]
struct Command {
    /// Command text with string literals intact.
    text: String,
    /// Field-like identifiers outside string literals (quoted ones unquoted).
    identifiers: Vec<String>,
    /// Command text with string literals emptied to `""`.
    code: String,
}

impl Command {
    fn push(&mut self, c: char) {
        self.text.push(c);
        self.code.push(c);
    }
}

/// Splits on top-level `|` (outside parentheses), rejecting comments and
/// unbalanced brackets, and collects identifiers per command.
fn lex(query: &str) -> Result<Vec<Command>, Rejection> {
    let chars: Vec<char> = query.chars().collect();
    let mut commands = vec![Command::default()];
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let current = commands.last_mut().expect("at least one command");
        match c {
            '|' if depth == 0 => {
                commands.push(Command::default());
                i += 1;
            }
            '(' => {
                depth += 1;
                current.push(c);
                i += 1;
            }
            ')' => {
                let Some(d) = depth.checked_sub(1) else {
                    return Err(Rejection::new("syntax", "括號沒有成對（多了 `)`）。"));
                };
                depth = d;
                current.push(c);
                i += 1;
            }
            '\'' => {
                return Err(Rejection::new(
                    "single_quote",
                    "ES|QL 的字串要用雙引號：`WHERE alert.action == \"allowed\"`。",
                ));
            }
            '/' if matches!(chars.get(i + 1), Some('/' | '*')) => {
                return Err(Rejection::new(
                    "comment",
                    "查詢中不可包含註解（// 或 /* */），請移除。",
                ));
            }
            '"' => {
                let triple = chars.get(i + 1) == Some(&'"') && chars.get(i + 2) == Some(&'"');
                let end = if triple {
                    find_seq(&chars, i + 3, &['"', '"', '"']).map(|e| e + 3)
                } else {
                    find_string_end(&chars, i + 1).map(|e| e + 1)
                };
                let Some(end) = end else {
                    return Err(Rejection::new("syntax", "字串沒有結尾的引號。"));
                };
                current.text.extend(&chars[i..end]);
                current.code.push_str("\"\"");
                i = end;
            }
            '`' => {
                let Some(close) = chars[i + 1..].iter().position(|&ch| ch == '`') else {
                    return Err(Rejection::new("syntax", "反引號（`）沒有成對。"));
                };
                let end = i + 1 + close;
                current.identifiers.push(chars[i + 1..end].iter().collect());
                current.text.extend(&chars[i..=end]);
                current.code.extend(&chars[i..=end]);
                i = end + 1;
            }
            c if c.is_ascii_alphabetic() || c == '_' || c == '@' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '.' | '@'))
                {
                    i += 1;
                }
                let word: String = chars[start..i].iter().collect();
                current.text.push_str(&word);
                current.code.push_str(&word);
                current.identifiers.push(word);
            }
            c => {
                current.push(c);
                i += 1;
            }
        }
    }
    if depth != 0 {
        return Err(Rejection::new("syntax", "括號沒有成對（少了 `)`）。"));
    }
    Ok(commands)
}

/// Index of the closing `"` of a single-quoted-style string starting at `from`.
fn find_string_end(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '"' => return Some(i),
            _ => i += 1,
        }
    }
    None
}

fn find_seq(chars: &[char], from: usize, seq: &[char]) -> Option<usize> {
    (from..chars.len()).find(|&i| chars[i..].starts_with(seq))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Catalog {
        Catalog::from_yaml(include_str!("../config/protocols.yaml")).unwrap()
    }

    fn ok(q: &str) -> Analysis {
        analyze(q, &catalog()).unwrap_or_else(|r| panic!("{q}: {r:?}"))
    }

    fn rule(q: &str) -> &'static str {
        analyze(q, &catalog()).unwrap_err().rule
    }

    #[test]
    fn common_mistakes_are_rejected_with_the_fix() {
        let a = "FROM alert-rollover-* | ";
        for (q, expected) in [
            (
                "WHERE alert.action = \"allowed\" | KEEP src_ip",
                "equals_operator",
            ),
            (
                "WHERE alert.action == 'allowed' | KEEP src_ip",
                "single_quote",
            ),
            (
                "EVAL x = CASE WHEN alert.severity == 1 THEN 1 ELSE 0 END | STATS SUM(x)",
                "case_when",
            ),
            (
                "WHERE @timestamp > NOW() - 1 hour | KEEP src_ip",
                "time_in_query",
            ),
            (
                "WHERE NOW() - 1 hour <= @timestamp | KEEP src_ip",
                "time_in_query",
            ),
            ("WHERE flow_id == \"123\" | KEEP src_ip", "flow_id_quoted"),
            (
                "WHERE flow_id IN (\"1\", \"2\") | KEEP src_ip",
                "flow_id_quoted",
            ),
            (
                "WHERE alert.signature LIKE \"%Nmap%\" | KEEP src_ip",
                "like_wildcard",
            ),
        ] {
            assert_eq!(rule(&format!("{a}{q}")), expected, "{q}");
        }
        for q in [
            "WHERE alert.action == \"a=b\" AND alert.severity <= 2 AND alert.severity != 3 | KEEP src_ip",
            "EVAL recent = CASE(@timestamp >= NOW() - 24 hours, 1, 0) | STATS SUM(recent)",
            "WHERE DATE_EXTRACT(\"hour_of_day\", @timestamp) < 7 | KEEP src_ip",
            "WHERE flow_id == 123 | KEEP src_ip",
            "WHERE alert.signature LIKE \"*%2e*\" | KEEP src_ip",
            "WHERE alert.signature == \"it's\" | KEEP src_ip",
        ] {
            ok(&format!("{a}{q}"));
        }
    }

    #[test]
    fn accepts_whitelisted_sources() {
        let a = ok("FROM alert-rollover-* | STATS c = COUNT(*) BY alert.signature | SORT c DESC");
        assert_eq!(
            a,
            Analysis {
                protocols: vec!["alert".into()],
                has_stats: true
            }
        );
        let a = ok("from http-rollover-*, alert-rollover-* metadata _index | KEEP src_ip, _index");
        assert_eq!(a.protocols, vec!["http", "alert"]);
        assert!(!a.has_stats);
        assert_eq!(
            ok(r#"FROM "sip-rollover-*" | KEEP src_ip"#).protocols,
            vec!["sip"]
        );
    }

    #[test]
    fn rejects_sources_outside_whitelist() {
        for q in [
            "FROM *",
            "FROM *-rollover-*",
            "FROM .security-7",
            "FROM remote:alert-rollover-*",
            "FROM alert-rollover-*, logs-*",
            "FROM alert-rollover-000001",
            "FROM",
            "FROM , alert-rollover-*",
        ] {
            assert_eq!(rule(q), "index_whitelist", "{q}");
        }
        for q in ["ROW a = 1", "SHOW INFO", "TS alert-rollover-*", ""] {
            assert_eq!(rule(q), "source_command", "{q}");
        }
    }

    #[test]
    fn only_allowlisted_commands_pass() {
        for q in [
            "FROM alert-rollover-* | ENRICH p ON src_ip",
            "FROM alert-rollover-* | lookup join hosts ON src_ip",
            "FROM alert-rollover-* | FORK (STATS c = COUNT(*)) (KEEP src_ip)",
            "FROM alert-rollover-* | KEEP src_ip | COMPLETION r = src_ip WITH { \"inference_id\": \"x\" }",
            "FROM alert-rollover-* | KEEP src_ip | RERANK \"q\" ON src_ip",
            "FROM alert-rollover-* | STATS c = COUNT(*) BY t = BUCKET(@timestamp, 1 hour) | CHANGE_POINT c ON t",
            "FROM alert-rollover-* | INLINE STATS c = COUNT(*) BY src_ip",
            "FROM alert-rollover-* | SAMPLE 0.1 | KEEP src_ip",
        ] {
            assert_eq!(rule(q), "command_not_allowed", "{q}");
        }
        assert!(
            analyze("FROM alert-rollover-* | ENRICH x", &catalog())
                .unwrap_err()
                .message
                .contains("`ENRICH`")
        );
    }

    #[test]
    fn pipes_inside_parentheses_do_not_split() {
        let q = "FROM alert-rollover-* | FORK (WHERE alert.severity == 1 | STATS c = COUNT(*)) (WHERE alert.severity == 2 | KEEP @timestamp, src_ip)";
        assert_eq!(rule(q), "command_not_allowed");
        assert_eq!(
            rule("FROM alert-rollover-* | WHERE (a == 1 | KEEP src_ip"),
            "syntax"
        );
        assert_eq!(
            rule("FROM alert-rollover-* | WHERE a == 1) | KEEP src_ip"),
            "syntax"
        );
        assert!(ok("FROM alert-rollover-* | WHERE (alert.severity == 1 OR (src_ip IS NULL)) | STATS c = COUNT(*)").has_stats);
    }

    #[test]
    fn rejects_comments_and_misplaced_from() {
        assert_eq!(rule("FROM alert-rollover-* | WHERE true // x"), "comment");
        assert_eq!(rule("FROM alert-rollover-* /* x */ | LIMIT 1"), "comment");
        assert_eq!(rule("FROM alert-rollover-* || LIMIT 1"), "syntax");
        assert_eq!(
            rule("FROM alert-rollover-* | FROM http-rollover-*"),
            "syntax"
        );
    }

    #[test]
    fn raw_queries_need_keep() {
        assert_eq!(rule("FROM alert-rollover-*"), "keep_required");
        assert_eq!(
            rule("FROM alert-rollover-* | WHERE src_ip == \"1.1.1.1\" | SORT @timestamp"),
            "keep_required"
        );
        ok("FROM alert-rollover-* | KEEP @timestamp, src_ip");
        ok("FROM alert-rollover-* | STATS c = COUNT(*)");
    }

    #[test]
    fn large_fields_are_filter_only() {
        ok(r#"FROM alert-rollover-* | WHERE payload_printable LIKE "*cmd*" | KEEP src_ip"#);
        ok(r#"FROM alert-rollover-* | WHERE payload IS NOT NULL | KEEP src_ip"#);
        for q in [
            "FROM alert-rollover-* | EVAL p = payload | KEEP p",
            "FROM alert-rollover-* | KEEP src_ip, payload",
            "FROM alert-rollover-* | RENAME packet AS x | KEEP x",
            "FROM alert-rollover-* | STATS v = VALUES(payload_printable)",
            r#"FROM alert-rollover-* | GROK payload_printable "%{WORD:w}" | KEEP w"#,
            "FROM http-rollover-* | KEEP `http.http_response_body`",
            "FROM alert-rollover-* METADATA _source | KEEP _source",
        ] {
            assert_eq!(rule(q), "dropped_field", "{q}");
        }
        // payload is an alert field: not dropped for http-only queries.
        ok("FROM http-rollover-* | KEEP src_ip, http.url");
    }

    #[test]
    fn strings_do_not_confuse_the_lexer() {
        // Pipes, comment markers and ECS names inside strings are data.
        let a = ok(
            r#"FROM http-rollover-* | WHERE http.url == "/a|b//c source.ip (" | STATS c = COUNT(*)"#,
        );
        assert!(a.has_stats);
        ok(
            r#"FROM http-rollover-* | WHERE http.http_user_agent LIKE """*say "hi" | x*""" | KEEP src_ip"#,
        );
        ok(r#"FROM http-rollover-* | WHERE http.url == "a\"|b" | KEEP src_ip"#);
        assert_eq!(
            rule(r#"FROM http-rollover-* | WHERE http.url == "open"#),
            "syntax"
        );
    }

    #[test]
    fn rejects_ecs_field_names_with_suggestions() {
        let r = analyze(
            "FROM alert-rollover-* | WHERE source.ip == \"10.0.0.1\" | KEEP `source.ip`, destination.ip",
            &catalog(),
        )
        .unwrap_err();
        assert_eq!(r.rule, "ecs_field");
        assert!(r.message.contains("`source.ip` → `src_ip`"));
        assert!(r.message.contains("`destination.ip` → `dest_ip`"));
        assert_eq!(
            r.message.matches("source.ip").count(),
            1,
            "deduplicated: {}",
            r.message
        );
    }

    #[test]
    fn stats_detection_is_by_command() {
        assert!(!ok("FROM alert-rollover-* | EVAL stats = 1 | KEEP stats").has_stats);
        assert!(ok("FROM alert-rollover-* | stats c = COUNT(*)").has_stats);
    }

    #[test]
    fn row_cap_is_appended() {
        assert_eq!(
            with_row_cap("FROM alert-rollover-* | LIMIT 10\n", 100),
            "FROM alert-rollover-* | LIMIT 10\n| LIMIT 100"
        );
    }

    #[test]
    fn metadata_keyword_must_be_whole_word() {
        let (sources, rest) = split_keyword("a-rollover-*, metadata_x METADATA _id", "METADATA");
        assert_eq!(sources, "a-rollover-*, metadata_x ");
        assert_eq!(rest, Some(" _id"));
    }
}
