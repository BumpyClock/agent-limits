mod cache;
mod claude;
mod codex;
mod parser;
mod pricing;

use cache::CostScanner;
#[cfg(test)]
use parser::parse_file;
use pricing::estimate_cost;

use std::collections::{BTreeMap, HashMap};
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Days, Local, NaiveDate};
use serde::{Deserialize, Serialize};
#[cfg(test)]
use serde_json::Value;
use time::OffsetDateTime;

use crate::provider_metadata::ProviderId;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cache_write_long: u64,
    pub output: u64,
}

impl Tokens {
    pub fn total(&self) -> u64 {
        self.input + self.cache_read + self.cache_write + self.cache_write_long + self.output
    }

    fn add(&mut self, other: &Self) {
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.cache_write_long += other.cache_write_long;
        self.output += other.output;
    }
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostTotals {
    pub tokens: Tokens,
    pub estimated_cost_usd: f64,
    pub requests: u64,
    pub unpriced_requests: u64,
}

impl CostTotals {
    fn add(&mut self, tokens: &Tokens, cost: Option<f64>) {
        self.tokens.add(tokens);
        self.requests += 1;
        if let Some(cost) = cost {
            self.estimated_cost_usd += cost;
        } else {
            self.unpriced_requests += 1;
        }
    }

    pub fn cost_label(&self) -> String {
        if self.requests > 0 && self.unpriced_requests == self.requests {
            "Unavailable".to_string()
        } else if self.unpriced_requests > 0 {
            format!("${:.2}+", self.estimated_cost_usd)
        } else {
            format!("${:.2}", self.estimated_cost_usd)
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostDay {
    pub date: String,
    #[serde(flatten)]
    pub totals: CostTotals,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostSession {
    #[serde(with = "time::serde::rfc3339")]
    pub last_activity: OffsetDateTime,
    #[serde(flatten)]
    pub totals: CostTotals,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CostHistory {
    pub provider: String,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub days: Vec<CostDay>,
    pub total: CostTotals,
    pub today: CostTotals,
    pub latest_session: Option<CostSession>,
    pub models: BTreeMap<String, CostTotals>,
    pub source_files: usize,
    pub cached_files: usize,
    pub unreadable_files: usize,
    pub malformed_records: usize,
    pub pricing_date: &'static str,
}

impl CostHistory {
    pub fn is_partial(&self) -> bool {
        self.unreadable_files > 0 || self.malformed_records > 0
    }
}

pub fn scan(provider: ProviderId, now: OffsetDateTime) -> Result<CostHistory> {
    let home = dirs::home_dir().context("Home directory unavailable")?;
    let roots = match provider {
        ProviderId::Codex => {
            let home = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"));
            vec![home.join("sessions"), home.join("archived_sessions")]
        }
        ProviderId::Claude => {
            let home = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".claude"));
            vec![home.join("projects")]
        }
        _ => bail!("Local cost history is supported for Codex and Claude only"),
    };
    static CODEX_SCANNER: OnceLock<Mutex<CostScanner>> = OnceLock::new();
    static CLAUDE_SCANNER: OnceLock<Mutex<CostScanner>> = OnceLock::new();
    let scanner = match provider {
        ProviderId::Codex => &CODEX_SCANNER,
        ProviderId::Claude => &CLAUDE_SCANNER,
        _ => bail!("Unsupported local history provider: {provider}"),
    };
    let cache_path = dirs::cache_dir()
        .context("Cache directory unavailable")?
        .join("agent-stats")
        .join(format!("local-usage-{provider}.json"));
    let mut scanner = scanner
        .get_or_init(|| Mutex::new(CostScanner::load(&cache_path)))
        .lock()
        .map_err(|_| anyhow::anyhow!("Local cost scanner unavailable"))?;
    let history = scanner.scan_roots(provider, &roots, now)?;
    if let Err(error) = scanner.save(&cache_path) {
        log::warn!("Could not save local usage cache: {error:#}");
    }
    Ok(history)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct UsageEvent {
    key: String,
    session: String,
    timestamp: OffsetDateTime,
    model: String,
    tier: String,
    us_only: bool,
    tokens: Tokens,
    authoritative: bool,
    boundary: Option<codex::CounterBoundary>,
}

fn local_date(timestamp: OffsetDateTime) -> Result<NaiveDate> {
    DateTime::from_timestamp(timestamp.unix_timestamp(), timestamp.nanosecond())
        .map(|value| value.with_timezone(&Local).date_naive())
        .context("Usage timestamp is out of range")
}

fn summarize(
    provider: ProviderId,
    events: impl Iterator<Item = UsageEvent>,
    now: OffsetDateTime,
) -> Result<CostHistory> {
    let today = local_date(now)?;
    let first = today
        .checked_sub_days(Days::new(30))
        .context("History range is out of range")?;
    let mut daily = BTreeMap::new();
    for offset in 0..31 {
        let date = first
            .checked_add_days(Days::new(offset))
            .context("History date is out of range")?;
        daily.insert(date, CostTotals::default());
    }
    let mut total = CostTotals::default();
    let mut models = BTreeMap::<String, CostTotals>::new();
    let mut sessions = HashMap::<String, CostSession>::new();
    for event in events {
        let day = local_date(event.timestamp)?;
        if event.timestamp > now || day < first || day > today {
            continue;
        }
        let cost = estimate_cost(&event);
        if let Some(totals) = daily.get_mut(&day) {
            totals.add(&event.tokens, cost);
        }
        total.add(&event.tokens, cost);
        models
            .entry(event.model.clone())
            .or_default()
            .add(&event.tokens, cost);
        let session = sessions
            .entry(event.session.clone())
            .or_insert_with(|| CostSession {
                last_activity: event.timestamp,
                totals: CostTotals::default(),
            });
        session.last_activity = session.last_activity.max(event.timestamp);
        session.totals.add(&event.tokens, cost);
    }
    Ok(CostHistory {
        provider: provider.to_string(),
        updated_at: now,
        today: daily.get(&today).cloned().unwrap_or_default(),
        days: daily
            .into_iter()
            .map(|(date, totals)| CostDay {
                date: date.to_string(),
                totals,
            })
            .collect(),
        total,
        latest_session: sessions
            .into_values()
            .max_by_key(|session| session.last_activity),
        models,
        source_files: 0,
        cached_files: 0,
        unreadable_files: 0,
        malformed_records: 0,
        pricing_date: pricing::PRICING_DATE,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_mentions_do_not_mark_history_partial() -> Result<()> {
        let text = "{\"type\":\"file-history-snapshot\",\"note\":\"assistant\"}\n{\"type\":\"assistant\",\"message\":{\"content\":[]}}\n";
        let (events, malformed) = parse_file(
            ProviderId::Claude,
            Path::new("test"),
            text.as_bytes(),
            now() - time::Duration::days(32),
        )?;
        assert!(events.is_empty());
        assert_eq!(malformed, 0);
        Ok(())
    }

    fn now() -> OffsetDateTime {
        OffsetDateTime::parse(
            "2026-11-13T20:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .expect("test time")
    }

    fn write_rows(path: &Path, rows: &[Value]) {
        let body = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        fs::write(path, body).expect("fixture rows");
    }

    fn totals(input: u64, cached: u64, write: u64, output: u64) -> Value {
        json!({"input_tokens":input,"cached_input_tokens":cached,"cache_write_input_tokens":write,"output_tokens":output})
    }

    fn codex_row(kind: &str, payload: Value) -> Value {
        json!({"timestamp":"2026-11-13T12:00:00Z","type":kind,"payload":payload})
    }

    #[test]
    fn codex_ledger_replaces_mirrors_and_deduplicates_archived_copies() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let first = totals(100, 60, 10, 20);
        let second = totals(100, 60, 0, 30);
        let cumulative = totals(200, 120, 10, 50);
        let rows = vec![
            codex_row("session_meta", json!({"id":"session"})),
            codex_row("turn_context", json!({"model":"gpt-5.4"})),
            codex_row(
                "event_msg",
                json!({"type":"token_count","info":{"total_token_usage":first,"last_token_usage":first}}),
            ),
            codex_row(
                "token_usage_record",
                json!({"thread_id":"session","response_id":"one","usage":first,"thread_token_usage":first}),
            ),
            codex_row(
                "token_usage_record",
                json!({"thread_id":"session","response_id":"two","usage":second,"thread_token_usage":cumulative}),
            ),
            codex_row(
                "event_msg",
                json!({"type":"token_count","info":{"total_token_usage":cumulative,"last_token_usage":second}}),
            ),
        ];
        write_rows(&directory.path().join("session.jsonl"), &rows);
        write_rows(&directory.path().join("archived-copy.jsonl"), &rows);
        let history = CostScanner::default().scan_roots(
            ProviderId::Codex,
            &[directory.path().to_owned()],
            now(),
        )?;
        assert_eq!(history.total.requests, 2);
        assert_eq!(
            history.total.tokens,
            Tokens {
                input: 70,
                cache_read: 120,
                cache_write: 10,
                cache_write_long: 0,
                output: 50
            }
        );
        assert!((history.total.estimated_cost_usd - 0.00098625).abs() < 1e-10);
        assert_eq!(history.days.len(), 31);
        assert_eq!(
            history
                .latest_session
                .expect("latest")
                .totals
                .tokens
                .total(),
            250
        );
        Ok(())
    }

    fn claude_row(output: u64, timestamp: &str, model: &str) -> Value {
        json!({"type":"assistant","sessionId":"session","requestId":"request","timestamp":timestamp,
        "message":{"id":"message","model":model,"usage":{
            "input_tokens":100,"cache_read_input_tokens":200,"cache_creation_input_tokens":300,
            "cache_creation":{"ephemeral_1h_input_tokens":100},"output_tokens":output
        }}})
    }

    #[test]
    fn asymmetric_session_copies_reconcile_counter_and_ledger_records() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let usage = totals(100, 60, 0, 20);
        let metadata = codex_row("session_meta", json!({"id":"session"}));
        let context = codex_row("turn_context", json!({"model":"gpt-5.4"}));
        write_rows(
            &directory.path().join("archived.jsonl"),
            &[
                metadata.clone(),
                context.clone(),
                codex_row(
                    "event_msg",
                    json!({"type":"token_count","info":{"total_token_usage":usage,"last_token_usage":usage}}),
                ),
            ],
        );
        write_rows(
            &directory.path().join("active.jsonl"),
            &[
                metadata,
                context,
                codex_row(
                    "token_usage_record",
                    json!({"thread_id":"session","response_id":"one","usage":usage,"thread_token_usage":usage}),
                ),
            ],
        );
        let history = CostScanner::default().scan_roots(
            ProviderId::Codex,
            &[directory.path().to_owned()],
            now(),
        )?;
        assert_eq!(history.total.requests, 1);
        assert_eq!(history.total.tokens.total(), 120);
        assert!((history.total.estimated_cost_usd - 0.000415).abs() < 1e-10);
        Ok(())
    }

    #[test]
    fn claude_fragments_are_one_request_with_separate_cache_write_rates() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let rows = vec![
            claude_row(10, "2026-11-13T12:00:00Z", "claude-opus-5-5"),
            claude_row(50, "2026-11-13T12:00:01Z", "claude-opus-5-5"),
        ];
        write_rows(&directory.path().join("session.jsonl"), &rows);
        write_rows(&directory.path().join("subagent-copy.jsonl"), &rows);
        let history = CostScanner::default().scan_roots(
            ProviderId::Claude,
            &[directory.path().to_owned()],
            now(),
        )?;
        assert_eq!(history.total.requests, 1);
        assert_eq!(history.total.tokens.total(), 650);
        assert_eq!(history.total.tokens.cache_write_long, 100);
        assert!((history.total.estimated_cost_usd - 0.00324).abs() < 1e-10);
        Ok(())
    }

    #[test]
    fn cache_reuses_unchanged_files_and_replaces_changed_or_removed_files() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");
        write_rows(
            &path,
            &[claude_row(10, "2026-11-13T12:00:00Z", "claude-opus-5-5")],
        );
        let mut scanner = CostScanner::default();
        let roots = [directory.path().to_owned()];
        assert_eq!(
            scanner
                .scan_roots(ProviderId::Claude, &roots, now())?
                .cached_files,
            0
        );
        assert_eq!(
            scanner
                .scan_roots(ProviderId::Claude, &roots, now())?
                .cached_files,
            1
        );
        write_rows(
            &path,
            &[claude_row(1000, "2026-11-13T12:00:00Z", "claude-opus-5-5")],
        );
        let history = scanner.scan_roots(ProviderId::Claude, &roots, now())?;
        assert_eq!(history.cached_files, 0);
        assert_eq!(history.total.tokens.output, 1000);
        fs::remove_file(path)?;
        assert_eq!(
            scanner
                .scan_roots(ProviderId::Claude, &roots, now())?
                .total
                .requests,
            0
        );
        Ok(())
    }

    #[test]
    fn unknown_prices_keep_tokens_and_old_or_future_events_are_excluded() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut old = claude_row(10, "2026-01-01T12:00:00Z", "claude-opus-5-5");
        old["requestId"] = json!("old");
        let mut future = claude_row(10, "2027-01-01T12:00:00Z", "claude-opus-5-5");
        future["requestId"] = json!("future");
        write_rows(
            &directory.path().join("session.jsonl"),
            &[
                old,
                future,
                claude_row(10, "2026-11-13T12:00:00Z", "unpriced-model"),
            ],
        );
        let history = CostScanner::default().scan_roots(
            ProviderId::Claude,
            &[directory.path().to_owned()],
            now(),
        )?;
        assert_eq!(history.total.requests, 1);
        assert_eq!(history.total.tokens.total(), 610);
        assert_eq!(history.total.unpriced_requests, 1);
        assert_eq!(history.total.cost_label(), "Unavailable");
        Ok(())
    }

    #[test]
    fn disk_cache_reuses_records_prunes_expired_events_and_recovers_earlier_ranges() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let cache_path = directory.path().join("cache.json");
        let path = directory.path().join("session.jsonl");
        write_rows(
            &path,
            &[claude_row(10, "2026-11-13T12:00:00Z", "claude-opus-5-5")],
        );
        let roots = [directory.path().to_owned()];
        let mut scanner = CostScanner::default();
        scanner.scan_roots(ProviderId::Claude, &roots, now())?;
        scanner.save(&cache_path)?;
        let mut scanner = CostScanner::load(&cache_path);
        let history = scanner.scan_roots(ProviderId::Claude, &roots, now())?;
        assert_eq!(history.cached_files, 1);
        assert_eq!(history.total.requests, 1);
        let later = now() + time::Duration::days(40);
        assert_eq!(
            scanner
                .scan_roots(ProviderId::Claude, &roots, later)?
                .total
                .requests,
            0
        );
        scanner.save(&cache_path)?;
        let disk: Value = serde_json::from_slice(&fs::read(&cache_path)?)?;
        for file in disk["scanner"]["files"]
            .as_object()
            .expect("cached files")
            .values()
        {
            assert!(file["events"].as_array().expect("events").is_empty());
        }
        let mut scanner = CostScanner::load(&cache_path);
        let history = scanner.scan_roots(ProviderId::Claude, &roots, now())?;
        assert_eq!(history.cached_files, 0);
        assert_eq!(history.total.requests, 1);
        fs::write(&cache_path, "invalid cache")?;
        let history =
            CostScanner::load(&cache_path).scan_roots(ProviderId::Claude, &roots, now())?;
        assert_eq!(history.total.requests, 1);
        Ok(())
    }

    #[test]
    fn separate_requests_survive_counter_reset_with_repeated_boundary() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let first = totals(100, 0, 0, 10);
        let reset = totals(50, 0, 0, 5);
        let rows = [
            codex_row("session_meta", json!({"id":"session"})),
            codex_row(
                "token_usage_record",
                json!({"response_id":"one","usage":first,"thread_token_usage":first}),
            ),
            codex_row(
                "event_msg",
                json!({"type":"token_count","info":{"total_token_usage":reset,"last_token_usage":reset}}),
            ),
            codex_row(
                "event_msg",
                json!({"type":"token_count","info":{"total_token_usage":first,"last_token_usage":reset}}),
            ),
        ];
        write_rows(&directory.path().join("session.jsonl"), &rows);
        let history = CostScanner::default().scan_roots(
            ProviderId::Codex,
            &[directory.path().to_owned()],
            now(),
        )?;
        assert_eq!(history.total.requests, 3);
        assert_eq!(history.total.tokens.total(), 220);
        Ok(())
    }

    #[test]
    fn incomplete_last_line_is_retried_and_malformed_complete_records_mark_partial() -> Result<()> {
        use std::io::Write;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session.jsonl");
        let row = claude_row(10, "2026-11-13T12:00:00Z", "claude-opus-5-5").to_string();
        fs::write(&path, &row[..row.len() - 2])?;
        let roots = [directory.path().to_owned()];
        let mut scanner = CostScanner::default();
        let history = scanner.scan_roots(ProviderId::Claude, &roots, now())?;
        assert_eq!(history.total.requests, 0);
        assert!(!history.is_partial());
        let mut file = fs::OpenOptions::new().append(true).open(&path)?;
        writeln!(file, "{}", &row[row.len() - 2..])?;
        writeln!(file, "{{\"type\":\"assistant\", broken")?;
        let history = scanner.scan_roots(ProviderId::Claude, &roots, now())?;
        assert_eq!(history.total.requests, 1);
        assert_eq!(history.malformed_records, 1);
        assert!(history.is_partial());
        Ok(())
    }

    #[test]
    fn counter_resets_use_last_request_and_do_not_drop_a_repeated_total() -> Result<()> {
        let first = totals(100, 0, 0, 10);
        let second = totals(50, 0, 0, 5);
        let rows = [
            codex_row("turn_context", json!({"model":"gpt-6.1-sol"})),
            codex_row(
                "event_msg",
                json!({"type":"token_count","info":{"total_token_usage":first,"last_token_usage":first}}),
            ),
            codex_row(
                "event_msg",
                json!({"type":"token_count","info":{"total_token_usage":second,"last_token_usage":second}}),
            ),
        ];
        let text = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let (events, malformed) = parse_file(
            ProviderId::Codex,
            Path::new("test"),
            text.as_bytes(),
            now() - time::Duration::days(32),
        )?;
        assert_eq!(malformed, 0);
        assert_eq!(
            events.iter().map(|event| event.tokens.total()).sum::<u64>(),
            165
        );
        Ok(())
    }

    #[test]
    fn current_rates_apply_context_tier_and_cache_categories_without_reasoning_double_count() {
        let event = UsageEvent {
            key: String::new(),
            session: String::new(),
            timestamp: now(),
            model: "gpt-6.1-sol".into(),
            tier: "priority".into(),
            us_only: false,
            tokens: Tokens {
                input: 300_000,
                cache_read: 100_000,
                output: 1000,
                ..Tokens::default()
            },
            authoritative: true,
            boundary: None,
        };
        assert!((estimate_cost(&event).expect("priced") - 2.47).abs() < 1e-10);
        let event = UsageEvent {
            model: "claude-haiku-5-5".into(),
            tier: "standard".into(),
            tokens: Tokens {
                input: 100_001,
                output: 1000,
                ..Tokens::default()
            },
            ..event
        };
        assert!((estimate_cost(&event).expect("priced") - 0.0525005).abs() < 1e-10);
    }
}
