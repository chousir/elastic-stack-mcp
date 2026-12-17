//! Time windows.
//!
//! The model never writes time conditions itself: tools take a window as
//! parameters and the server turns it into an Elasticsearch range `filter`,
//! which also lets ES skip whole rollover shards outside the window.

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

const DISPLAY_TZ: &str = "Asia/Taipei";
/// Clock skew tolerated for a `time_to` slightly in the future.
const FUTURE_SLACK: SignedDuration = SignedDuration::from_mins(5);

/// A relative length such as `30m`, `24h` or `7d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Length(pub SignedDuration);

impl Length {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let invalid =
            || format!("時間長度 `{text}` 格式錯誤，請用數字加單位 m / h / d，例如 30m、24h、7d。");
        let Some(unit) = text.chars().last() else {
            return Err(invalid());
        };
        let digits = &text[..text.len() - unit.len_utf8()];
        if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        let n: i64 = digits.parse().map_err(|_| invalid())?;
        if n == 0 {
            return Err(invalid());
        }
        let duration = match unit {
            'm' => SignedDuration::from_mins(n),
            'h' => SignedDuration::from_hours(n),
            'd' => SignedDuration::from_hours(n.checked_mul(24).ok_or_else(invalid)?),
            _ => return Err(invalid()),
        };
        Ok(Self(duration))
    }

    /// Human form for messages: `24 小時`, `7 天`, `30 分鐘`.
    pub fn describe(self) -> String {
        let mins = self.0.as_mins();
        if mins % (24 * 60) == 0 {
            format!("{} 天", mins / (24 * 60))
        } else if mins % 60 == 0 {
            format!("{} 小時", mins / 60)
        } else {
            format!("{mins} 分鐘")
        }
    }
}

impl<'de> Deserialize<'de> for Length {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// The time parameters every query tool accepts.
#[derive(Debug, Default, Clone)]
pub struct WindowArgs<'a> {
    /// Relative length ending at `time_to` (or now), e.g. `24h`.
    pub time_range: Option<&'a str>,
    /// Absolute RFC 3339 start, e.g. `2026-12-09T02:00:00Z`.
    pub time_from: Option<&'a str>,
    /// Absolute RFC 3339 end; defaults to now.
    pub time_to: Option<&'a str>,
}

impl WindowArgs<'_> {
    fn is_given(&self) -> bool {
        [self.time_range, self.time_from, self.time_to]
            .into_iter()
            .any(|a| nonempty(a).is_some())
    }

    /// Output note for data without a time field, where these are ignored.
    pub fn ignored_note(&self) -> &'static str {
        if self.is_given() {
            "沒有時間欄位，已忽略時間參數"
        } else {
            "沒有時間欄位，未套用時間範圍"
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeWindow {
    pub from: Timestamp,
    pub to: Timestamp,
}

impl TimeWindow {
    /// Resolves tool arguments into an absolute window no longer than `max`.
    pub fn resolve(
        args: &WindowArgs<'_>,
        default: Length,
        max: Length,
        now: Timestamp,
    ) -> Result<Self, String> {
        let to = match nonempty(args.time_to) {
            Some(text) => parse_timestamp("time_to", text)?,
            None => now,
        };
        let from = match (nonempty(args.time_range), nonempty(args.time_from)) {
            (Some(_), Some(_)) => {
                return Err("time_range 和 time_from 只能擇一使用。".to_owned());
            }
            (Some(range), None) => subtract(to, Length::parse(range)?)?,
            (None, Some(text)) => parse_timestamp("time_from", text)?,
            (None, None) => subtract(to, default)?,
        };

        if from >= to {
            return Err("時間範圍的起點必須早於終點。".to_owned());
        }
        if to > now + FUTURE_SLACK {
            return Err("time_to 不能晚於現在時間。".to_owned());
        }
        if to.duration_since(from) > max.0 {
            return Err(format!("時間範圍超過上限 {}，請縮小範圍。", max.describe()));
        }
        Ok(Self { from, to })
    }

    /// Range filter for the `filter` body parameter of ES requests.
    pub fn es_filter(&self, time_field: &str) -> Value {
        json!({
            "range": {
                time_field: {
                    "gte": self.from.to_string(),
                    "lte": self.to.to_string(),
                    "format": "strict_date_optional_time"
                }
            }
        })
    }

    /// `2026-12-09T02:00:00Z ~ 2026-12-10T02:00:00Z（台北 2026-12-09 10:00 ~ 2026-12-10 10:00）`
    pub fn describe(&self) -> String {
        format!(
            "{} ~ {}（台北 {} ~ {}）",
            self.from.round(jiff::Unit::Second).unwrap_or(self.from),
            self.to.round(jiff::Unit::Second).unwrap_or(self.to),
            local(self.from),
            local(self.to)
        )
    }
}

fn nonempty(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

fn parse_timestamp(name: &str, text: &str) -> Result<Timestamp, String> {
    text.parse().map_err(|_| {
        format!("{name} `{text}` 不是 RFC 3339 時間，請用含時區的格式，例如 2026-12-09T02:00:00Z 或 2026-12-09T10:00:00+08:00。")
    })
}

fn subtract(to: Timestamp, length: Length) -> Result<Timestamp, String> {
    to.checked_sub(length.0)
        .map_err(|_| "時間範圍超出可表示的範圍。".to_owned())
}

fn local(ts: Timestamp) -> String {
    ts.in_tz(DISPLAY_TZ).map_or_else(
        |_| ts.to_string(),
        |zoned| zoned.strftime("%Y-%m-%d %H:%M").to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    const NOW: &str = "2026-12-10T02:00:00Z";

    fn resolve(args: WindowArgs<'_>) -> Result<TimeWindow, String> {
        TimeWindow::resolve(
            &args,
            Length::parse("24h").unwrap(),
            Length::parse("7d").unwrap(),
            ts(NOW),
        )
    }

    #[test]
    fn parses_lengths() {
        assert_eq!(
            Length::parse("30m").unwrap().0,
            SignedDuration::from_mins(30)
        );
        assert_eq!(
            Length::parse("7d").unwrap().0,
            SignedDuration::from_hours(168)
        );
        for bad in ["", "h", "0h", "-1h", "1w", "1.5h", "24", "24時", "9999999d"] {
            assert!(Length::parse(bad).is_err(), "{bad}");
        }
        assert_eq!(Length::parse("7d").unwrap().describe(), "7 天");
        assert_eq!(Length::parse("90m").unwrap().describe(), "90 分鐘");
    }

    #[test]
    fn default_and_relative_windows_end_now() {
        let w = resolve(WindowArgs::default()).unwrap();
        assert_eq!(w.from, ts("2026-12-09T02:00:00Z"));
        assert_eq!(w.to, ts(NOW));
        let w = resolve(WindowArgs {
            time_range: Some("2h"),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(w.from, ts("2026-12-10T00:00:00Z"));
    }

    #[test]
    fn absolute_window_accepts_offsets() {
        let w = resolve(WindowArgs {
            time_from: Some("2026-12-09T10:00:00+08:00"),
            time_to: Some("2026-12-09T12:00:00+08:00"),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(w.from, ts("2026-12-09T02:00:00Z"));
        assert_eq!(
            w.describe(),
            "2026-12-09T02:00:00Z ~ 2026-12-09T04:00:00Z（台北 2026-12-09 10:00 ~ 2026-12-09 12:00）"
        );
    }

    #[test]
    fn rejects_bad_windows() {
        let cases = [
            WindowArgs {
                time_range: Some("8d"),
                ..Default::default()
            },
            WindowArgs {
                time_range: Some("1h"),
                time_from: Some(NOW),
                ..Default::default()
            },
            WindowArgs {
                time_from: Some("2026-12-10T03:00:00Z"),
                time_to: Some(NOW),
                ..Default::default()
            },
            WindowArgs {
                time_to: Some("2026-12-11T00:00:00Z"),
                ..Default::default()
            },
            WindowArgs {
                time_from: Some("yesterday"),
                ..Default::default()
            },
        ];
        for args in cases {
            assert!(resolve(args.clone()).is_err(), "{args:?}");
        }
    }

    #[test]
    fn filter_uses_configured_field() {
        let w = resolve(WindowArgs::default()).unwrap();
        let filter = w.es_filter("timestamp");
        assert_eq!(filter["range"]["timestamp"]["gte"], "2026-12-09T02:00:00Z");
        assert_eq!(filter["range"]["timestamp"]["lte"], NOW);
    }
}
