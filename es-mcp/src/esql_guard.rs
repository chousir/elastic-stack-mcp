//! Static checks on model-written ES|QL.
//!
//! This is not an ES|QL parser. A small lexer splits the query into
//! top-level pipe-separated commands (pipes inside parentheses, strings and
//! quoted identifiers do not split), which is enough to check the source
//! command, the command allowlist, field names and the query shape. Everything
//! else is left to Elasticsearch, and the ES role remains the real permission
//! boundary.

use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
};

use crate::{
    config::{Catalog, is_same_or_child},
    field_types::{TypeMap, is_number},
};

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
    /// Datasets named in `FROM`, in query order.
    pub datasets: Vec<String>,
    /// Time field shared by those datasets; `None` when they have none.
    pub time_field: Option<String>,
    /// The query aggregates with `STATS` (allows the longer time window).
    pub has_stats: bool,
    /// Named parameters the query uses.
    pub params: BTreeSet<String>,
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
/// Commands that may mention a `hidden_fields` field: filtering on it is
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
    let datasets = check_from(source, catalog)?;
    let time_field = shared_time_field(&datasets, catalog)?;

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

    check_hidden_fields(&commands, catalog, &datasets)?;
    check_common_mistakes(&commands, time_field.as_deref())?;

    if !has_stats && !has_keep {
        return Err(Rejection::new(
            "keep_required",
            format!(
                "沒有 STATS 的明細查詢必須用 KEEP 列出需要的欄位（一筆資料可能有上百個欄位），\
                 例如 `| KEEP {}`。不確定欄位時先用 get_field_catalog。",
                keep_example(&datasets[0], catalog)
            ),
        ));
    }

    Ok(Analysis {
        datasets,
        time_field,
        has_stats,
        params: commands
            .iter()
            .flat_map(|c| c.params.iter().cloned())
            .collect(),
    })
}

fn keep_example(dataset: &str, catalog: &Catalog) -> String {
    let mut fields: Vec<&str> = catalog.datasets[dataset]
        .time_field
        .as_deref()
        .into_iter()
        .collect();
    fields.extend(catalog.example_fields(dataset, 3));
    if fields.is_empty() {
        "欄位1, 欄位2".to_owned()
    } else {
        fields.join(", ")
    }
}

/// One time window is applied to the whole query, so every dataset in `FROM`
/// must agree on the field it applies to.
fn shared_time_field(datasets: &[String], catalog: &Catalog) -> Result<Option<String>, Rejection> {
    let field = |d: &String| catalog.datasets[d].time_field.as_deref();
    let first = datasets.first().and_then(field);
    if datasets.iter().all(|d| field(d) == first) {
        return Ok(first.map(str::to_owned));
    }
    let described: Vec<String> = datasets
        .iter()
        .map(|d| format!("{d}（{}）", field(d).unwrap_or("無時間欄位")))
        .collect();
    Err(Rejection::new(
        "time_field_mismatch",
        format!(
            "同一查詢的資料集必須使用相同的時間欄位，這些不同：{}。請分成多個查詢，或用關聯工具跨資料集比對。",
            described.join("、")
        ),
    ))
}

/// Checks that need the live mapping: guessed field names (`field_aliases`)
/// and numeric fields compared with strings. `types` follows
/// `analysis.datasets`; `None` means the mapping could not be read.
pub fn check_fields(
    query: &str,
    catalog: &Catalog,
    analysis: &Analysis,
    types: &[Option<Arc<TypeMap>>],
) -> Result<(), Rejection> {
    let commands = lex(query)?;
    let exists = |field: &str| {
        analysis.datasets.iter().zip(types).any(|(d, t)| match t {
            Some(t) => t.has(field),
            None => catalog.datasets[d].fields.contains_key(field),
        })
    };
    let mut created: HashSet<String> = HashSet::new();
    let mut aliases = BTreeSet::new();
    for command in &commands[1..] {
        created.extend(created_columns(command));
        for id in &command.identifiers {
            if created.contains(id) {
                continue;
            }
            if let Some(right) = catalog.field_aliases.get(id)
                && !exists(id)
            {
                aliases.insert(format!("`{id}` → `{right}`"));
            }
            let kinds: BTreeSet<&String> =
                types.iter().flatten().flat_map(|t| t.types(id)).collect();
            if !kinds.is_empty()
                && kinds.iter().all(|k| is_number(k))
                && compared_with_string(&command.code, id)
            {
                let kinds: Vec<&str> = kinds.iter().map(|k| k.as_str()).collect();
                return Err(Rejection::new(
                    "number_quoted",
                    format!(
                        "`{id}` 是數字欄位（{}），比較的值不加引號，例如 `WHERE {id} == 123`。",
                        kinds.join("、")
                    ),
                ));
            }
        }
    }
    if aliases.is_empty() {
        return Ok(());
    }
    Err(Rejection::new(
        "field_alias",
        format!(
            "這些欄位不存在，請改用右邊的名稱：{}",
            aliases.into_iter().collect::<Vec<_>>().join("、")
        ),
    ))
}

/// Names a command may define: `name =`, `AS name`, and anything in a
/// DISSECT/GROK pattern.
fn created_columns(command: &Command) -> Vec<String> {
    let name = command_name(&command.text);
    match name.as_str() {
        "DISSECT" | "GROK" => command
            .text
            .split(|c: char| !is_ident_char(c))
            .filter(|w| !w.is_empty())
            .skip(2)
            .map(str::to_owned)
            .collect(),
        "EVAL" | "STATS" | "RENAME" => {
            let code: Vec<char> = command.code.chars().collect();
            command
                .identifiers
                .iter()
                .enumerate()
                .filter(|(i, id)| {
                    let after_as = *i > 0 && command.identifiers[i - 1].eq_ignore_ascii_case("AS");
                    after_as
                        || word_positions(&code, id).any(|(_, end)| {
                            let at = skip_spaces(&code, skip_backtick(&code, end));
                            code.get(at) == Some(&'=') && code.get(at + 1) != Some(&'=')
                        })
                })
                .map(|(_, id)| id.clone())
                .collect()
        }
        _ => Vec::new(),
    }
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

/// Mistakes models make often, caught here with the fix instead of a generic
/// ES parsing error.
fn check_common_mistakes(commands: &[Command], time_field: Option<&str>) -> Result<(), Rejection> {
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
                    "WHERE 中比較相等要用 `==`（`=` 只用於 EVAL／STATS 命名），例如 `WHERE <欄位> == \"值\"`。",
                ));
            }
        }
        if let Some(time_field) = time_field
            && compared(&code, time_field)
        {
            return Err(Rejection::new(
                "time_in_query",
                format!(
                    "不要在 WHERE 比較 `{time_field}`：時間範圍請用工具參數 time_range（例如 \"24h\"）或 time_from／time_to，\
                     工具會自動套用並在回覆中列出。"
                ),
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

fn skip_backtick(code: &[char], i: usize) -> usize {
    i + usize::from(code.get(i) == Some(&'`'))
}

/// `field == ""`, `field IN (""` or `"" == field` (string literals are emptied
/// in `code`).
fn compared_with_string(code: &str, field: &str) -> bool {
    const OPERATORS: [&str; 6] = ["==", "!=", "<=", ">=", "<", ">"];
    let code: Vec<char> = code.chars().collect();
    word_positions(&code, field).any(|(start, end)| {
        let after: String = code[skip_spaces(&code, skip_backtick(&code, end))..]
            .iter()
            .collect();
        let before: String = code[..start].iter().collect();
        let before = before.trim_end_matches('`').trim_end();
        let right = OPERATORS
            .iter()
            .find_map(|op| after.strip_prefix(op))
            .or_else(|| {
                let word = after.get(..2)?;
                let list = after[2..].trim_start().strip_prefix('(')?;
                word.eq_ignore_ascii_case("IN").then_some(list)
            });
        let left = OPERATORS.iter().find_map(|op| before.strip_suffix(op));
        right.is_some_and(|r| r.trim_start().starts_with('"'))
            || left.is_some_and(|l| l.trim_end().ends_with('"'))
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

/// `hidden_fields` and `_source` may be filtered on but
/// never returned, renamed or parsed into new columns.
fn check_hidden_fields(
    commands: &[Command],
    catalog: &Catalog,
    datasets: &[String],
) -> Result<(), Rejection> {
    let hidden: Vec<&String> = datasets
        .iter()
        .flat_map(|d| &catalog.datasets[d].hidden_fields)
        .collect();
    for (i, command) in commands.iter().enumerate() {
        let name = command_name(&command.text);
        for id in &command.identifiers {
            if id == "_source" {
                return Err(Rejection::new(
                    "hidden_field",
                    "不提供 `_source`（整份原始資料）。請用 KEEP 列出需要的欄位。",
                ));
            }
            let hit = hidden.iter().find(|h| is_same_or_child(id, h));
            if let Some(field) = hit
                && i > 0
                && !FILTER_ONLY.contains(&name.as_str())
            {
                return Err(Rejection::new(
                    "hidden_field",
                    hidden_message(catalog, id, field),
                ));
            }
        }
    }
    Ok(())
}

/// Why `id` cannot be returned, with its replacement when it is an alias.
pub fn hidden_message(catalog: &Catalog, id: &str, hidden: &str) -> String {
    let fix = catalog.field_aliases.get(id).map_or_else(
        || "請改用其他欄位".to_owned(),
        |right| format!("`{id}` 請改用 `{right}`"),
    );
    format!("`{hidden}` 設定為不輸出的欄位，只能在 WHERE 中當條件。{fix}。")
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
    let mut datasets = Vec::new();
    for raw in sources.split(',') {
        let name = raw.trim().trim_matches('"').trim();
        let dataset = catalog
            .datasets
            .iter()
            .find(|(_, def)| def.index == name)
            .map(|(d, _)| d.clone());
        match dataset {
            Some(d) if !datasets.contains(&d) => datasets.push(d),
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
    Ok(datasets)
}

fn allowed_patterns(catalog: &Catalog) -> String {
    catalog
        .datasets
        .values()
        .map(|d| d.index.as_str())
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

/// One top-level command.
#[derive(Default)]
struct Command {
    /// Command text with string literals intact.
    text: String,
    /// Field-like identifiers outside string literals (quoted ones unquoted).
    identifiers: Vec<String>,
    /// Command text with string literals emptied to `""`.
    code: String,
    /// Named parameters (`?name`), filled from the tool's `params`.
    params: Vec<String>,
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
                    "ES|QL 的字串要用雙引號：`WHERE <欄位> == \"值\"`。",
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
            '?' => {
                let start = i + 1;
                let end = (start..chars.len())
                    .find(|&j| !(chars[j].is_ascii_alphanumeric() || chars[j] == '_'))
                    .unwrap_or(chars.len());
                let name: String = chars[start..end].iter().collect();
                if chars.get(start) == Some(&'?') {
                    return Err(Rejection::new(
                        "param_identifier",
                        "不可用 `??` 把參數當成欄位名稱；欄位名稱直接寫在查詢中，參數只用於值。",
                    ));
                }
                if !is_param_name(&name) {
                    return Err(Rejection::new(
                        "param_name",
                        "參數要寫成 `?名稱`（小寫英數字與 _，不以數字開頭），值放在 params，例如 `?internal_domain`。",
                    ));
                }
                current.text.push('?');
                current.text.push_str(&name);
                current.code.push('?');
                current.code.push_str(&name);
                current.params.push(name);
                i = end;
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

pub fn is_param_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_lowercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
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
        Catalog::from_yaml(include_str!("../../examples/suricata/datasets.yaml")).unwrap()
    }

    fn ok(q: &str) -> Analysis {
        analyze(q, &catalog()).unwrap_or_else(|r| panic!("{q}: {r:?}"))
    }

    fn rule(q: &str) -> &'static str {
        analyze(q, &catalog()).unwrap_err().rule
    }

    #[test]
    fn named_params_are_values_only() {
        let a = "FROM alert-rollover-* | ";
        let analysis = ok(&format!(
            "{a}WHERE src_ip == ?ip AND alert.signature LIKE \"?not_a_param\" | STATS c = COUNT(*) BY dest_ip | WHERE c >= ?min_count"
        ));
        assert_eq!(
            analysis
                .params
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["ip", "min_count"]
        );
        for (query, expected) in [
            ("WHERE src_ip == ? | KEEP src_ip", "param_name"),
            ("WHERE src_ip == ?Ip | KEEP src_ip", "param_name"),
            ("WHERE src_ip == ?1 | KEEP src_ip", "param_name"),
            ("KEEP ??field", "param_identifier"),
            ("STATS c = COUNT(*) BY ??field", "param_identifier"),
        ] {
            assert_eq!(rule(&format!("{a}{query}")), expected, "{query}");
        }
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
                datasets: vec!["alert".into()],
                time_field: Some("@timestamp".into()),
                has_stats: true,
                params: BTreeSet::new(),
            }
        );
        let a = ok("from http-rollover-*, alert-rollover-* metadata _index | KEEP src_ip, _index");
        assert_eq!(a.datasets, vec!["http", "alert"]);
        assert!(!a.has_stats);
        assert_eq!(
            ok(r#"FROM "sip-rollover-*" | KEEP src_ip"#).datasets,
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
            assert_eq!(rule(q), "hidden_field", "{q}");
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
    fn hidden_aliases_still_name_the_replacement() {
        let r = analyze(
            "FROM alert-rollover-* | STATS c = COUNT(*) BY rule.name",
            &catalog(),
        )
        .unwrap_err();
        assert_eq!(r.rule, "hidden_field");
        assert!(r.message.contains("`alert.signature`"), "{}", r.message);
    }

    fn types(fields: &[(&str, &str)]) -> Option<Arc<TypeMap>> {
        let fields: serde_json::Map<String, serde_json::Value> = fields
            .iter()
            .map(|(name, kind)| ((*name).to_owned(), serde_json::json!({ *kind: {} })))
            .collect();
        let caps = serde_json::json!({ "indices": ["i"], "fields": fields });
        Some(Arc::new(TypeMap::new(
            &serde_json::from_value(caps).unwrap(),
        )))
    }

    fn fields_rule(query: &str, types: &[Option<Arc<TypeMap>>]) -> Option<Rejection> {
        check_fields(query, &catalog(), &ok(query), types).err()
    }

    #[test]
    fn aliases_are_rejected_unless_the_field_exists() {
        let q = "FROM alert-rollover-* | WHERE source.ip == \"10.0.0.1\" | KEEP `source.ip`, destination.ip";
        for known in [None, types(&[("src_ip", "ip")])] {
            let r = fields_rule(q, &[known]).unwrap();
            assert_eq!(r.rule, "field_alias");
            assert!(r.message.contains("`source.ip` → `src_ip`"));
            assert!(r.message.contains("`destination.ip` → `dest_ip`"));
            assert_eq!(r.message.matches("source.ip").count(), 1, "{}", r.message);
        }
        let real = types(&[("source.ip", "ip"), ("destination.ip", "ip")]);
        assert_eq!(fields_rule(q, &[real]), None);
        let two = "FROM alert-rollover-*, http-rollover-* | KEEP source.ip";
        assert_eq!(
            fields_rule(two, &[types(&[]), types(&[("source.ip", "ip")])]),
            None
        );
        let created = "FROM alert-rollover-* | EVAL event.action = \"x\" | KEEP event.action";
        assert_eq!(fields_rule(created, &[types(&[])]), None);
    }

    #[test]
    fn numbers_compared_with_strings_are_rejected_by_type() {
        let known = || {
            types(&[
                ("flow_id", "long"),
                ("ratio", "double"),
                ("code", "keyword"),
            ])
        };
        for condition in [
            "flow_id == \"123\"",
            "flow_id != \"123\"",
            "`flow_id` IN (\"1\", \"2\")",
            "ratio >= \"0.5\"",
            "\"123\" == flow_id",
            "code == \"x\" AND flow_id==\"1\"",
        ] {
            let q = format!("FROM alert-rollover-* | WHERE {condition} | KEEP code");
            let r = fields_rule(&q, &[known()]).unwrap_or_else(|| panic!("{q}"));
            assert_eq!(r.rule, "number_quoted", "{q}");
            assert_eq!(fields_rule(&q, &[None]), None, "{q}");
        }
        for q in [
            "WHERE flow_id == 123 AND code == \"1\" | KEEP code",
            "WHERE code IN (\"1\") | KEEP flow_id",
            "EVAL flow_id = TO_STRING(flow_id) | WHERE flow_id == \"1\" | KEEP code",
            "RENAME code AS ratio | WHERE ratio == \"1\" | KEEP ratio",
            "GROK code \"%{WORD:ratio}\" | WHERE ratio == \"1\" | KEEP ratio",
        ] {
            let q = format!("FROM alert-rollover-* | {q}");
            assert_eq!(fields_rule(&q, &[known()]), None, "{q}");
        }
        let q = "FROM alert-rollover-*, http-rollover-* | WHERE code == \"1\" | KEEP code";
        let mixed = [types(&[("code", "long")]), types(&[("code", "keyword")])];
        assert_eq!(fields_rule(q, &mixed), None);
    }

    #[test]
    fn datasets_in_one_query_must_share_the_time_field() {
        let orders =
            Catalog::from_yaml(include_str!("../../examples/orders/datasets.yaml")).unwrap();
        for q in [
            "FROM orders-*, shipments-* | STATS c = COUNT(*)",
            "FROM orders-*, products | STATS c = COUNT(*)",
        ] {
            let r = analyze(q, &orders).unwrap_err();
            assert_eq!(r.rule, "time_field_mismatch");
            assert!(r.message.contains("orders（ordered_at）"), "{}", r.message);
        }
        let a = analyze("FROM products | KEEP sku", &orders).unwrap();
        assert_eq!(a.time_field, None);
        let r = analyze("FROM orders-*", &orders).unwrap_err();
        assert!(
            r.message
                .contains("KEEP ordered_at, status, customer.email"),
            "{}",
            r.message
        );
        // ordinary fields stay comparable when the dataset has another time field
        let r = analyze(
            "FROM shipments-* | WHERE shipped_at > NOW() | KEEP sku",
            &orders,
        );
        assert_eq!(r.unwrap_err().rule, "time_in_query");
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
