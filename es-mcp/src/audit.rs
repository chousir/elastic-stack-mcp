//! Structured audit records: one JSON log line with `target = "audit"` per tool
//! call, written to stderr like every other log line, and with
//! `ES_MCP_AUDIT_DIR` also appended to `audit-YYYY-MM-DD.jsonl` (UTC days).

use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result};
use jiff::{Span, Timestamp, civil::Date, tz::TimeZone};
use serde_json::{Value, json};

pub enum Outcome<'a> {
    Ok { rows: usize },
    Rejected { rule: &'a str, reason: &'a str },
    Failed { error: &'a str },
}

static FILES: OnceLock<Mutex<DailyFiles>> = OnceLock::new();

struct DailyFiles {
    dir: PathBuf,
    keep_days: u16,
    day: Option<Date>,
    file: Option<File>,
}

impl DailyFiles {
    fn new(dir: &Path, keep_days: u16) -> Self {
        Self {
            dir: dir.to_owned(),
            keep_days,
            day: None,
            file: None,
        }
    }

    /// Opens the file of `now`'s day, deleting expired days when the day changes.
    fn open(&mut self, now: Timestamp) -> Result<&mut File> {
        let day = now.to_zoned_datetime(TimeZone::UTC).date();
        if self.day != Some(day) || self.file.is_none() {
            let path = self.dir.join(format!("audit-{day}.jsonl"));
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .mode(0o600)
                .open(&path)
                .with_context(|| format!("cannot open audit file {}", path.display()))?;
            self.file = Some(file);
            self.day = Some(day);
            self.prune(day);
        }
        Ok(self.file.as_mut().expect("opened above"))
    }

    fn append(&mut self, now: Timestamp, line: &str) -> Result<()> {
        writeln!(self.open(now)?, "{line}").context("cannot write audit file")
    }

    /// Keeps the files of the last `keep_days` days, today included.
    fn prune(&self, today: Date) {
        let Ok(oldest) = today.checked_sub(Span::new().days(i64::from(self.keep_days) - 1)) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(day) = name
                .to_str()
                .and_then(|n| n.strip_prefix("audit-")?.strip_suffix(".jsonl"))
                .and_then(|d| d.parse::<Date>().ok())
            else {
                continue;
            };
            if day < oldest
                && let Err(error) = std::fs::remove_file(entry.path())
            {
                tracing::warn!(%error, file = ?entry.path(), "cannot delete old audit file");
            }
        }
    }
}

/// Starts writing audit files to `dir`; fails when the directory is not writable.
pub fn init_files(dir: &Path, keep_days: u16) -> Result<()> {
    let mut files = DailyFiles::new(dir, keep_days);
    files.open(Timestamp::now())?;
    FILES
        .set(Mutex::new(files))
        .map_err(|_| anyhow::anyhow!("audit files already initialised"))
}

pub fn tool_call(client: &str, tool: &str, args: &Value, outcome: &Outcome<'_>, elapsed: Duration) {
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let args_text = args.to_string();
    let args_text = args_text.as_str();
    let mut record = json!({
        "event": "tool_call", "client": client, "tool": tool, "args": args, "elapsed_ms": elapsed_ms,
    });
    match outcome {
        Outcome::Ok { rows } => {
            tracing::info!(
                target: "audit", event = "tool_call", client, tool, args = args_text, outcome = "ok", rows, elapsed_ms
            );
            record["outcome"] = json!("ok");
            record["rows"] = json!(rows);
        }
        Outcome::Rejected { rule, reason } => {
            tracing::warn!(
                target: "audit", event = "tool_call", client, tool, args = args_text, outcome = "rejected", rule, reason, elapsed_ms
            );
            record["outcome"] = json!("rejected");
            record["rule"] = json!(rule);
            record["reason"] = json!(reason);
        }
        Outcome::Failed { error } => {
            tracing::error!(
                target: "audit", event = "tool_call", client, tool, args = args_text, outcome = "failed", error, elapsed_ms
            );
            record["outcome"] = json!("failed");
            record["error"] = json!(error);
        }
    }
    let Some(files) = FILES.get() else {
        return;
    };
    let now = Timestamp::now();
    record["timestamp"] = json!(now.to_string());
    let mut files = files
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Err(error) = files.append(now, &record.to_string()) {
        tracing::error!(
            error = format!("{error:#}"),
            "audit record not written to file"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_rotate_daily_and_expired_days_are_deleted() {
        let dir = std::env::temp_dir().join(format!("es-mcp-audit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for old in [
            "audit-2026-01-01.jsonl",
            "audit-2026-01-02.jsonl",
            "notes.txt",
        ] {
            std::fs::write(dir.join(old), "x\n").unwrap();
        }
        let mut files = DailyFiles::new(&dir, 2);
        let day1: Timestamp = "2026-01-03T23:59:00Z".parse().unwrap();
        let day2: Timestamp = "2026-01-04T00:01:00Z".parse().unwrap();
        files.append(day1, r#"{"a":1}"#).unwrap();
        files.append(day1, r#"{"a":2}"#).unwrap();
        files.append(day2, r#"{"a":3}"#).unwrap();
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "audit-2026-01-03.jsonl",
                "audit-2026-01-04.jsonl",
                "notes.txt"
            ]
        );
        let day1 = dir.join("audit-2026-01-03.jsonl");
        assert_eq!(
            std::fs::read_to_string(&day1).unwrap(),
            "{\"a\":1}\n{\"a\":2}\n"
        );
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&day1).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unwritable_directory_fails_at_start() {
        let message = format!(
            "{:#}",
            DailyFiles::new(Path::new("/no/such/audit/dir"), 90)
                .open(Timestamp::now())
                .unwrap_err()
        );
        assert!(message.contains("cannot open audit file"), "{message}");
    }
}
