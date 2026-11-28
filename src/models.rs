use anyhow::{bail, Result};
use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct ReminderList {
    pub id: String,
    pub title: String,
    pub source: Option<String>,
    pub is_default: bool,
    pub allows_modifications: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    None,
    Low,
    Medium,
    High,
}

impl Priority {
    /// Convert Apple EventKit priority (0 = none, 1..=4 = high, 5 = medium, 6..=9 = low).
    pub fn from_ek(value: usize) -> Self {
        match value {
            1..=4 => Self::High,
            5 => Self::Medium,
            6..=9 => Self::Low,
            _ => Self::None,
        }
    }

    /// Convert to canonical Apple EventKit priority value.
    pub fn to_ek(self) -> usize {
        match self {
            Self::None => 0,
            Self::High => 1,
            Self::Medium => 5,
            Self::Low => 9,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Reminder {
    pub id: String,
    pub title: String,
    pub list_id: String,
    pub list_title: String,
    pub completed: bool,
    pub priority: Priority,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CompletionFilter {
    #[default]
    Incomplete,
    Completed,
    All,
}

#[derive(Debug, Clone, Default)]
pub struct ReminderFilter {
    pub list: Option<String>,
    pub status: CompletionFilter,
    pub search: Option<String>,
    pub priority: Option<Priority>,
    pub due_after: Option<DateTime<Utc>>,
    pub due_before: Option<DateTime<Utc>>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone)]
pub struct CreateReminderInput {
    pub title: String,
    pub list: Option<String>,
    pub notes: Option<String>,
    pub due_date: Option<ParsedDueDate>,
    pub priority: Option<Priority>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct UpdateReminderInput {
    pub id: String,
    pub title: Option<String>,
    pub list: Option<String>,
    pub notes: Option<String>,
    pub due_date: Option<ParsedDueDate>,
    pub clear_due_date: bool,
    pub priority: Option<Priority>,
    pub completed: Option<bool>,
    pub url: Option<String>,
}

/// Parsed due date preserving whether a specific time of day was supplied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedDueDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: Option<u32>,
    pub minute: Option<u32>,
    pub second: Option<u32>,
}

/// Parse flexible user/LLM date strings into a `ParsedDueDate` in local wall-clock time.
///
/// Supported formats:
/// - `YYYY-MM-DD` (all-day, no time component)
/// - `YYYY-MM-DD HH:MM` or `YYYY-MM-DD HH:MM:SS` (local time)
/// - `YYYY-MM-DDTHH:MM` or `YYYY-MM-DDTHH:MM:SS` (local time)
/// - RFC 3339 / ISO 8601 with timezone offset or `Z` (converted to local time)
pub fn parse_due_date(input: &str) -> Result<ParsedDueDate> {
    let s = input.trim();
    if s.is_empty() {
        bail!("due_date cannot be empty");
    }

    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        let local = dt.with_timezone(&Local);
        return Ok(ParsedDueDate {
            year: local.year(),
            month: local.month(),
            day: local.day(),
            hour: Some(local.hour()),
            minute: Some(local.minute()),
            second: Some(local.second()),
        });
    }

    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return Ok(ParsedDueDate {
                year: ndt.year(),
                month: ndt.month(),
                day: ndt.day(),
                hour: Some(ndt.hour()),
                minute: Some(ndt.minute()),
                second: Some(ndt.second()),
            });
        }
    }

    if let Ok(nd) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(ParsedDueDate {
            year: nd.year(),
            month: nd.month(),
            day: nd.day(),
            hour: None,
            minute: None,
            second: None,
        });
    }

    bail!(
        "Invalid date '{s}'. Use ISO 8601 (e.g. '2026-12-01', '2026-12-01 14:30', or '2026-12-01T14:30:00Z')"
    )
}

/// Parse a filter bound (`due_after` / `due_before`) into a UTC `DateTime`.
/// Date-only strings (`YYYY-MM-DD`) expand to start-of-day (00:00:00) or end-of-day (23:59:59) local time.
pub fn parse_filter_datetime(input: &str, end_of_day: bool) -> Result<DateTime<Utc>> {
    let s = input.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }

    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            let local = Local
                .from_local_datetime(&ndt)
                .earliest()
                .ok_or_else(|| anyhow::anyhow!("Ambiguous or invalid local datetime '{s}'"))?;
            return Ok(local.with_timezone(&Utc));
        }
    }

    if let Ok(nd) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let ndt = if end_of_day {
            nd.and_hms_opt(23, 59, 59).unwrap()
        } else {
            nd.and_hms_opt(0, 0, 0).unwrap()
        };
        let local = Local
            .from_local_datetime(&ndt)
            .earliest()
            .ok_or_else(|| anyhow::anyhow!("Ambiguous or invalid local date '{s}'"))?;
        return Ok(local.with_timezone(&Utc));
    }

    bail!("Invalid filter date '{s}'. Use 'YYYY-MM-DD' or RFC 3339 format")
}

/// Validate that a reminder URL uses `http://` or `https://` with a non-empty host
/// and no control characters/whitespace.
pub fn validate_reminder_url(raw: &str) -> Result<&str> {
    let s = raw.trim();
    if s.is_empty() {
        bail!("URL cannot be empty");
    }
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        bail!("Invalid URL '{s}': must not contain whitespace or control characters");
    }

    let rest = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .or_else(|| {
            let lower = s.to_ascii_lowercase();
            if lower.starts_with("https://") {
                Some(&s[8..])
            } else if lower.starts_with("http://") {
                Some(&s[7..])
            } else {
                None
            }
        })
        .ok_or_else(|| anyhow::anyhow!("Invalid URL '{s}': only http:// and https:// schemes are allowed"))?;

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");

    if host.is_empty() {
        bail!("Invalid URL '{s}': host cannot be empty");
    }

    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priority_round_trip() {
        assert_eq!(Priority::from_ek(0), Priority::None);
        assert_eq!(Priority::from_ek(1), Priority::High);
        assert_eq!(Priority::from_ek(4), Priority::High);
        assert_eq!(Priority::from_ek(5), Priority::Medium);
        assert_eq!(Priority::from_ek(6), Priority::Low);
        assert_eq!(Priority::from_ek(9), Priority::Low);
        assert_eq!(Priority::High.to_ek(), 1);
        assert_eq!(Priority::Medium.to_ek(), 5);
        assert_eq!(Priority::Low.to_ek(), 9);
        assert_eq!(Priority::None.to_ek(), 0);
    }

    #[test]
    fn parses_date_only_without_time() {
        let parsed = parse_due_date("2026-12-15").unwrap();
        assert_eq!(
            parsed,
            ParsedDueDate {
                year: 2026,
                month: 12,
                day: 15,
                hour: None,
                minute: None,
                second: None,
            }
        );
    }

    #[test]
    fn parses_local_datetime() {
        let parsed = parse_due_date("2026-12-15 09:30").unwrap();
        assert_eq!(parsed.year, 2026);
        assert_eq!(parsed.month, 12);
        assert_eq!(parsed.day, 15);
        assert_eq!(parsed.hour, Some(9));
        assert_eq!(parsed.minute, Some(30));
        assert_eq!(parsed.second, Some(0));
    }

    #[test]
    fn parses_rfc3339_datetime() {
        let parsed = parse_due_date("2026-12-15T14:00:00Z").unwrap();
        assert!(parsed.hour.is_some());
        assert!(parsed.minute.is_some());
    }

    #[test]
    fn rejects_invalid_date() {
        assert!(parse_due_date("not-a-date").is_err());
        assert!(parse_due_date("").is_err());
    }

    #[test]
    fn filter_date_bounds_order() {
        let start = parse_filter_datetime("2026-12-15", false).unwrap();
        let end = parse_filter_datetime("2026-12-15", true).unwrap();
        assert!(end > start);
    }

    #[test]
    fn validates_http_and_https_urls_only() {
        assert_eq!(
            validate_reminder_url("https://example.com/path?a=1").unwrap(),
            "https://example.com/path?a=1"
        );
        assert_eq!(
            validate_reminder_url("http://localhost:8080/test").unwrap(),
            "http://localhost:8080/test"
        );
        assert!(validate_reminder_url("file:///etc/passwd").is_err());
        assert!(validate_reminder_url("shortcuts://run-shortcut?name=evil").is_err());
        assert!(validate_reminder_url("smb://attacker/share").is_err());
        assert!(validate_reminder_url("javascript:alert(1)").is_err());
        assert!(validate_reminder_url("https://").is_err());
        assert!(validate_reminder_url("https://example.com/has space").is_err());
    }
}
