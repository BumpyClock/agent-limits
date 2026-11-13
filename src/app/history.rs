use agent_stats_core::models::{ProviderPayload, UsageSnapshot};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use time::{Date, OffsetDateTime, Time};

const HISTORY_ENV: &str = "AGENT_STATS_HISTORY";
static HISTORY_TRANSACTION: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryStore {
    version: u32,
    snapshots: Vec<HistoryEntry>,
}

impl Default for HistoryStore {
    fn default() -> Self {
        Self {
            version: 1,
            snapshots: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryEntry {
    provider: String,
    #[serde(with = "time::serde::rfc3339")]
    captured_at: OffsetDateTime,
    payload: ProviderPayload,
}

#[derive(Debug, Clone)]
pub(crate) struct HistorySummary {
    pub(crate) range_start: Date,
    pub(crate) range_end: Date,
    pub(crate) range_days: u32,
    pub(crate) providers: HashMap<String, ProviderHistorySummary>,
}

#[derive(Debug, Clone)]
pub(crate) struct ProviderHistorySummary {
    pub(crate) provider: String,
    pub(crate) daily: Vec<DailyUsageAggregate>,
    pub(crate) current: PeriodStats,
    pub(crate) previous: Option<PeriodStats>,
}

#[derive(Debug, Clone)]
pub(crate) struct DailyUsageAggregate {
    pub(crate) date: Date,
    pub(crate) average: f64,
    pub(crate) samples: usize,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct PeriodStats {
    pub(crate) total: f64,
    pub(crate) average: f64,
    pub(crate) days_with_data: usize,
}

pub(crate) fn snapshot_usage(payloads: &[ProviderPayload], retention_days: u32) -> Result<()> {
    snapshot_usage_at(
        &history_path(),
        payloads,
        retention_days,
        OffsetDateTime::now_utc(),
    )
}

fn snapshot_usage_at(
    path: &Path,
    payloads: &[ProviderPayload],
    retention_days: u32,
    now: OffsetDateTime,
) -> Result<()> {
    let _transaction = HISTORY_TRANSACTION
        .lock()
        .map_err(|error| anyhow::anyhow!("History transaction lock poisoned: {error}"))?;
    let mut store = load_store(path)?;
    let cutoff = now
        .checked_sub(time::Duration::days(i64::from(retention_days)))
        .context("History retention cutoff is outside the supported date range")?;

    let before_count = store.snapshots.len();
    store.snapshots.retain(|entry| entry.captured_at >= cutoff);
    let mut changed = store.snapshots.len() != before_count;

    let new_entries: Vec<HistoryEntry> = payloads
        .iter()
        .filter(|payload| has_usage_data(payload))
        .map(|payload| HistoryEntry {
            provider: payload.provider.clone(),
            captured_at: now,
            payload: payload.clone(),
        })
        .collect();

    if !new_entries.is_empty() {
        store.snapshots.extend(new_entries);
        changed = true;
    }

    if !changed {
        return Ok(());
    }

    write_store(path, &store)?;
    Ok(())
}

pub(crate) fn load_history_summary(range_days: u32, now: OffsetDateTime) -> Result<HistorySummary> {
    history_summary_at(&history_path(), range_days, now)
}

fn history_summary_at(path: &Path, range_days: u32, now: OffsetDateTime) -> Result<HistorySummary> {
    let range_days = range_days.max(1);
    let store = load_store(path)?;

    let today = now.date();
    let period = time::Duration::days(i64::from(range_days - 1));
    let range_start = today
        .checked_sub(period)
        .context("History range start is outside the supported date range")?;
    let range_end = today;

    let previous_end = range_start
        .checked_sub(time::Duration::days(1))
        .context("Previous history range end is outside the supported date range")?;
    let previous_start = previous_end
        .checked_sub(period)
        .context("Previous history range start is outside the supported date range")?;

    let mut providers: HashMap<String, ProviderHistoryAccumulator> = HashMap::new();

    for entry in store.snapshots.iter() {
        let date = entry.captured_at.date();
        if date < previous_start || date > range_end {
            continue;
        }

        let Some(value) = usage_value(&entry.payload) else {
            continue;
        };

        let accumulator = providers.entry(entry.provider.clone()).or_default();

        if date >= range_start {
            accumulator.add_current(date, value);
        } else {
            accumulator.add_previous(date, value);
        }
    }

    let mut summaries = HashMap::new();
    for (provider, accumulator) in providers {
        let daily = build_daily_aggregates(&accumulator.current_days, range_start, range_end);
        let current = compute_period_stats(&accumulator.current_days, range_start, range_end);
        let previous =
            compute_period_stats(&accumulator.previous_days, previous_start, previous_end);
        let summary = ProviderHistorySummary {
            provider: provider.clone(),
            daily,
            current,
            previous: if previous.days_with_data > 0 {
                Some(previous)
            } else {
                None
            },
        };
        summaries.insert(provider, summary);
    }

    Ok(HistorySummary {
        range_start,
        range_end,
        range_days,
        providers: summaries,
    })
}

fn has_usage_data(payload: &ProviderPayload) -> bool {
    payload.usage.is_some() || payload.credits.is_some() || payload.openai_dashboard.is_some()
}

fn history_path() -> PathBuf {
    if let Ok(path) = std::env::var(HISTORY_ENV) {
        return PathBuf::from(path);
    }
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".agent-stats").join("history.json")
}

fn load_store(path: &Path) -> Result<HistoryStore> {
    let contents = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(HistoryStore::default());
        }
        Err(error) => {
            return Err(error)
                .with_context(|| format!("Failed to read history at {}", path.display()));
        }
    };
    let store = serde_json::from_str(&contents).with_context(|| "Failed to parse history JSON")?;
    Ok(store)
}

fn write_store(path: &Path, store: &HistoryStore) -> Result<()> {
    ensure_parent_dir(path)?;
    let contents = serde_json::to_string_pretty(store)?;
    let temporary_path = path.with_file_name(format!(".history-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temporary_path).with_context(|| {
        format!(
            "Failed to create history temporary file {}",
            temporary_path.display()
        )
    })?;
    let result = (|| -> Result<()> {
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary_path, path)?;
        Ok(())
    })()
    .with_context(|| format!("Failed to replace history at {}", path.display()));
    if result.is_err()
        && let Err(error) = fs::remove_file(&temporary_path)
    {
        log::error!(
            "Failed to remove history temporary file {}: {error}",
            temporary_path.display()
        );
    }
    result
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create history directory {}", parent.display()))?;
    }
    Ok(())
}

#[derive(Default)]
struct ProviderHistoryAccumulator {
    current_days: HashMap<Date, DayAggregate>,
    previous_days: HashMap<Date, DayAggregate>,
}

impl ProviderHistoryAccumulator {
    fn add_current(&mut self, date: Date, value: f64) {
        add_day_value(&mut self.current_days, date, value);
    }

    fn add_previous(&mut self, date: Date, value: f64) {
        add_day_value(&mut self.previous_days, date, value);
    }
}

#[derive(Default, Clone, Copy)]
struct DayAggregate {
    sum: f64,
    count: usize,
}

fn add_day_value(map: &mut HashMap<Date, DayAggregate>, date: Date, value: f64) {
    let entry = map.entry(date).or_default();
    entry.sum += value;
    entry.count = entry.count.saturating_add(1);
}

fn build_daily_aggregates(
    days: &HashMap<Date, DayAggregate>,
    range_start: Date,
    range_end: Date,
) -> Vec<DailyUsageAggregate> {
    let mut entries = Vec::new();
    let mut cursor = OffsetDateTime::new_utc(range_start, Time::MIDNIGHT);
    let end_cursor = OffsetDateTime::new_utc(range_end, Time::MIDNIGHT);

    while cursor <= end_cursor {
        let date = cursor.date();
        if let Some(aggregate) = days.get(&date)
            && aggregate.count > 0
        {
            entries.push(DailyUsageAggregate {
                date,
                average: aggregate.sum / aggregate.count as f64,
                samples: aggregate.count,
            });
        }
        if cursor == end_cursor {
            break;
        }
        cursor += time::Duration::days(1);
    }

    entries
}

fn compute_period_stats(
    days: &HashMap<Date, DayAggregate>,
    range_start: Date,
    range_end: Date,
) -> PeriodStats {
    let mut total = 0.0;
    let mut days_with_data = 0usize;

    let mut cursor = OffsetDateTime::new_utc(range_start, Time::MIDNIGHT);
    let end_cursor = OffsetDateTime::new_utc(range_end, Time::MIDNIGHT);

    while cursor <= end_cursor {
        let date = cursor.date();
        if let Some(aggregate) = days.get(&date)
            && aggregate.count > 0
        {
            total += aggregate.sum / aggregate.count as f64;
            days_with_data += 1;
        }
        if cursor == end_cursor {
            break;
        }
        cursor += time::Duration::days(1);
    }

    let average = if days_with_data > 0 {
        total / days_with_data as f64
    } else {
        0.0
    };

    PeriodStats {
        total,
        average,
        days_with_data,
    }
}

fn usage_value(payload: &ProviderPayload) -> Option<f64> {
    let usage = payload.usage.as_ref()?;
    usage_window_percent(usage).or_else(|| usage_cost_percent(usage))
}

fn usage_window_percent(snapshot: &UsageSnapshot) -> Option<f64> {
    snapshot
        .primary
        .as_ref()
        .or(snapshot.secondary.as_ref())
        .or(snapshot.tertiary.as_ref())
        .map(|window| window.used_percent)
}

fn usage_cost_percent(snapshot: &UsageSnapshot) -> Option<f64> {
    let cost = snapshot.provider_cost.as_ref()?;
    if cost.limit <= 0.0 {
        return None;
    }
    Some((cost.used / cost.limit) * 100.0)
}

/// Which rate window of a snapshot a Plan Usage series follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlanUsageLane {
    Primary,
    Secondary,
    Tertiary,
}

impl PlanUsageLane {
    pub(crate) const ALL: [PlanUsageLane; 3] = [Self::Primary, Self::Secondary, Self::Tertiary];

    fn window(self, usage: &UsageSnapshot) -> Option<&agent_stats_core::models::RateWindow> {
        match self {
            Self::Primary => usage.primary.as_ref(),
            Self::Secondary => usage.secondary.as_ref(),
            Self::Tertiary => usage.tertiary.as_ref(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlanUsagePoint {
    /// The reset boundary that closes the period.
    pub(crate) date: OffsetDateTime,
    pub(crate) used_percent: f64,
    /// False for periods without any captured snapshot, which render as an empty track.
    pub(crate) observed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PlanUsageSeries {
    pub(crate) lane: PlanUsageLane,
    pub(crate) window_minutes: i64,
    pub(crate) points: Vec<PlanUsagePoint>,
}

/// CodexBar's plan utilization chart shows at most 30 reset periods.
pub(crate) const PLAN_USAGE_MAX_POINTS: usize = 30;

/// Lanes whose snapshots never report `window_minutes` are left out, as in CodexBar: without a
/// window length there is no reset period to bucket by.
pub(crate) fn load_plan_usage(provider: &str, now: OffsetDateTime) -> Result<Vec<PlanUsageSeries>> {
    let store = load_store(&history_path())?;
    Ok(plan_usage_series(&store.snapshots, provider, now))
}

struct PeriodCandidate {
    display: i64,
    observed_at: OffsetDateTime,
    used_percent: f64,
    has_reset: bool,
}

/// Port of CodexBar's `PlanUtilizationHistoryChartMenuView.seriesPoints`: one bar per reset period
/// holding the period's highest observed usage, with unobserved periods kept as gaps.
fn plan_usage_series(
    entries: &[HistoryEntry],
    provider: &str,
    now: OffsetDateTime,
) -> Vec<PlanUsageSeries> {
    let mut series = Vec::new();
    for lane in PlanUsageLane::ALL {
        let samples: Vec<(OffsetDateTime, &agent_stats_core::models::RateWindow)> = entries
            .iter()
            .filter(|entry| entry.provider == provider)
            .filter_map(|entry| {
                let usage = entry.payload.usage.as_ref()?;
                Some((entry.captured_at, lane.window(usage)?))
            })
            .collect();
        if samples.is_empty() {
            continue;
        }
        let reported_minutes = samples
            .iter()
            .rev()
            .find_map(|(_, window)| window.window_minutes.filter(|minutes| *minutes > 0));
        let Some(window_minutes) = reported_minutes else {
            continue;
        };
        let points = period_points(&samples, window_minutes, now);
        if !points.is_empty() {
            series.push(PlanUsageSeries {
                lane,
                window_minutes,
                points,
            });
        }
    }
    series
}

fn period_points(
    samples: &[(OffsetDateTime, &agent_stats_core::models::RateWindow)],
    window_minutes: i64,
    now: OffsetDateTime,
) -> Vec<PlanUsagePoint> {
    let interval = window_minutes.saturating_mul(60).max(60);
    let lattice = samples
        .iter()
        .filter_map(|(_, window)| window.resets_at.map(OffsetDateTime::unix_timestamp))
        .max();
    let boundary_containing = |timestamp: i64| match lattice {
        Some(reference) => {
            reference
                + (timestamp - reference).div_euclid(interval) * interval
                + if (timestamp - reference).rem_euclid(interval) == 0 {
                    0
                } else {
                    interval
                }
        }
        None => (timestamp.div_euclid(interval) + 1) * interval,
    };
    let mut periods: HashMap<i64, PeriodCandidate> = HashMap::new();
    for (captured_at, window) in samples {
        let reset = window.resets_at.map(OffsetDateTime::unix_timestamp);
        let boundary = match (reset, lattice) {
            (Some(reset), Some(reference)) => {
                let offset = (reset - reference) as f64 / interval as f64;
                reference + offset.round() as i64 * interval
            }
            (Some(reset), None) => reset,
            (None, _) => boundary_containing(captured_at.unix_timestamp()),
        };
        let candidate = PeriodCandidate {
            display: reset.unwrap_or(boundary),
            observed_at: *captured_at,
            used_percent: window.used_percent.clamp(0.0, 100.0),
            has_reset: reset.is_some(),
        };
        let replace = match periods.get(&boundary) {
            None => true,
            Some(existing) => prefers(&candidate, existing),
        };
        if replace {
            periods.insert(boundary, candidate);
        }
    }
    let mut boundaries: Vec<i64> = periods.keys().copied().collect();
    boundaries.sort_unstable();
    let mut points = Vec::new();
    let mut previous: Option<i64> = None;
    let gap_point = |boundary: i64| PlanUsagePoint {
        date: OffsetDateTime::from_unix_timestamp(boundary).unwrap_or(OffsetDateTime::UNIX_EPOCH),
        used_percent: 0.0,
        observed: false,
    };
    for boundary in &boundaries {
        if let Some(previous) = previous {
            let mut cursor = previous + interval;
            while cursor < *boundary {
                points.push(gap_point(cursor));
                cursor += interval;
            }
        }
        if let Some(period) = periods.get(boundary) {
            points.push(PlanUsagePoint {
                date: OffsetDateTime::from_unix_timestamp(period.display)
                    .unwrap_or(OffsetDateTime::UNIX_EPOCH),
                used_percent: period.used_percent,
                observed: true,
            });
        }
        previous = Some(*boundary);
    }
    if let Some(last) = boundaries.last() {
        let current = boundary_containing(now.unix_timestamp());
        let mut cursor = last + interval;
        while cursor <= current {
            points.push(gap_point(cursor));
            cursor += interval;
        }
    }
    if points.len() > PLAN_USAGE_MAX_POINTS {
        points.drain(..points.len() - PLAN_USAGE_MAX_POINTS);
    }
    points
}

fn prefers(candidate: &PeriodCandidate, existing: &PeriodCandidate) -> bool {
    if candidate.used_percent != existing.used_percent {
        return candidate.used_percent > existing.used_percent;
    }
    if candidate.has_reset != existing.has_reset {
        return candidate.has_reset;
    }
    if candidate.display != existing.display {
        return candidate.display > existing.display;
    }
    candidate.observed_at >= existing.observed_at
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_stats_core::models::{RateWindow, UsageSnapshot};
    use tempfile::tempdir;
    use time::{Date, Month};

    #[test]
    fn snapshots_are_trimmed_to_the_retention_window() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("history.json");

        let now = OffsetDateTime::now_utc();
        let old_entry = HistoryEntry {
            provider: "codex".to_string(),
            captured_at: now - time::Duration::days(10),
            payload: sample_payload("codex", now - time::Duration::days(10)),
        };
        let recent_entry = HistoryEntry {
            provider: "claude".to_string(),
            captured_at: now - time::Duration::days(2),
            payload: sample_payload("claude", now - time::Duration::days(2)),
        };
        let store = HistoryStore {
            version: 1,
            snapshots: vec![old_entry, recent_entry],
        };
        write_store(&path, &store)?;

        let new_payload = sample_payload("cursor", now);
        snapshot_usage_at(&path, &[new_payload], 7, now)?;

        let updated = load_store(&path)?;
        let providers: Vec<&str> = updated
            .snapshots
            .iter()
            .map(|entry| entry.provider.as_str())
            .collect();
        assert_eq!(updated.snapshots.len(), 2);
        assert!(providers.contains(&"claude"));
        assert!(providers.contains(&"cursor"));
        Ok(())
    }

    #[test]
    fn history_summary_aggregates_daily_usage_and_period_stats() -> Result<()> {
        let dir = tempdir()?;
        let path = dir.path().join("history.json");

        let now = OffsetDateTime::new_utc(
            Date::from_calendar_date(2025, Month::January, 10)?,
            Time::MIDNIGHT,
        );
        let current_day_one = now - time::Duration::days(2);
        let current_day_two = now - time::Duration::days(1);
        let previous_day = now - time::Duration::days(5);

        let store = HistoryStore {
            version: 1,
            snapshots: vec![
                HistoryEntry {
                    provider: "codex".to_string(),
                    captured_at: current_day_one,
                    payload: sample_payload_with_usage("codex", 20.0, current_day_one),
                },
                HistoryEntry {
                    provider: "codex".to_string(),
                    captured_at: current_day_one + time::Duration::hours(2),
                    payload: sample_payload_with_usage("codex", 40.0, current_day_one),
                },
                HistoryEntry {
                    provider: "codex".to_string(),
                    captured_at: current_day_two,
                    payload: sample_payload_with_usage("codex", 50.0, current_day_two),
                },
                HistoryEntry {
                    provider: "codex".to_string(),
                    captured_at: previous_day,
                    payload: sample_payload_with_usage("codex", 10.0, previous_day),
                },
            ],
        };
        write_store(&path, &store)?;

        let summary = history_summary_at(&path, 3, now)?;
        let provider = summary
            .providers
            .get("codex")
            .context("codex summary missing")?;

        assert_eq!(provider.daily.len(), 2);
        assert_eq!(provider.current.days_with_data, 2);
        assert!((provider.current.total - 80.0).abs() < 0.01);
        assert!((provider.current.average - 40.0).abs() < 0.01);

        let previous = provider.previous.context("previous stats missing")?;
        assert_eq!(previous.days_with_data, 1);
        assert!((previous.average - 10.0).abs() < 0.01);
        Ok(())
    }

    #[test]
    fn concurrent_transactions_keep_every_snapshot() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        let now = OffsetDateTime::now_utc();
        let barrier = std::sync::Barrier::new(12);
        std::thread::scope(|scope| -> Result<()> {
            let mut workers = Vec::new();
            for worker in 0..12 {
                let path = &path;
                let barrier = &barrier;
                workers.push(scope.spawn(move || -> Result<()> {
                    barrier.wait();
                    for sample in 0..8 {
                        let payload = sample_payload(&format!("{worker}-{sample}"), now);
                        snapshot_usage_at(path, &[payload], 30, now)?;
                    }
                    Ok(())
                }));
            }
            for worker in workers {
                worker
                    .join()
                    .map_err(|_| anyhow::anyhow!("History worker panicked"))??;
            }
            Ok(())
        })?;
        let store = load_store(&path)?;
        let providers: std::collections::HashSet<_> = store
            .snapshots
            .iter()
            .map(|entry| &entry.provider)
            .collect();
        assert_eq!(store.snapshots.len(), 96);
        assert_eq!(providers.len(), 96);
        Ok(())
    }

    #[test]
    fn malformed_history_is_preserved_and_can_be_retried_after_repair() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        let now = OffsetDateTime::now_utc();
        for contents in [b"{broken".as_slice(), b"\xff", br#"{"version":1}"#] {
            fs::write(&path, contents)?;
            assert!(snapshot_usage_at(&path, &[sample_payload("codex", now)], 30, now).is_err());
            assert_eq!(fs::read(&path)?, contents);
        }
        write_store(&path, &HistoryStore::default())?;
        snapshot_usage_at(&path, &[sample_payload("codex", now)], 30, now)?;
        assert_eq!(load_store(&path)?.snapshots.len(), 1);
        Ok(())
    }

    #[test]
    fn read_failure_does_not_initialize_empty_history() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        fs::create_dir(&path)?;
        let now = OffsetDateTime::now_utc();
        assert!(snapshot_usage_at(&path, &[sample_payload("codex", now)], 30, now).is_err());
        assert!(path.is_dir());
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn out_of_range_retention_returns_error_without_changing_history() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        let now = OffsetDateTime::now_utc();
        snapshot_usage_at(&path, &[sample_payload("codex", now)], 30, now)?;
        let before = fs::read(&path)?;
        assert!(snapshot_usage_at(&path, &[sample_payload("claude", now)], u32::MAX, now).is_err());
        assert_eq!(fs::read(&path)?, before);
        Ok(())
    }

    #[test]
    fn retention_keeps_boundary_and_empty_refresh_still_prunes() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        let now = OffsetDateTime::now_utc();
        let cutoff = now - time::Duration::days(7);
        snapshot_usage_at(
            &path,
            &[sample_payload("expired", now)],
            30,
            cutoff - time::Duration::seconds(1),
        )?;
        snapshot_usage_at(&path, &[sample_payload("boundary", now)], 30, cutoff)?;
        snapshot_usage_at(&path, &[], 7, now)?;
        let store = load_store(&path)?;
        assert_eq!(store.snapshots.len(), 1);
        assert_eq!(
            store.snapshots.first().map(|entry| entry.provider.as_str()),
            Some("boundary")
        );
        Ok(())
    }

    #[test]
    fn missing_history_with_no_samples_stays_missing() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        snapshot_usage_at(&path, &[], 30, OffsetDateTime::now_utc())?;
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn failed_replacement_preserves_target_and_removes_temporary_file() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        fs::create_dir(&path)?;
        fs::write(path.join("preserved"), "original")?;
        assert!(write_store(&path, &HistoryStore::default()).is_err());
        assert_eq!(fs::read_to_string(path.join("preserved"))?, "original");
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn replacement_is_atomic_for_existing_readers_and_private() -> Result<()> {
        use std::io::Read;
        use std::os::unix::fs::PermissionsExt;
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        write_store(&path, &HistoryStore::default())?;
        let before = fs::read_to_string(&path)?;
        let mut previous_reader = fs::File::open(&path)?;
        let now = OffsetDateTime::now_utc();
        snapshot_usage_at(&path, &[sample_payload("codex", now)], 30, now)?;
        let mut previous_contents = String::new();
        previous_reader.read_to_string(&mut previous_contents)?;
        assert_eq!(previous_contents, before);
        assert_eq!(load_store(&path)?.snapshots.len(), 1);
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn summary_date_boundaries_return_errors_or_complete_without_overflow() -> Result<()> {
        let directory = tempdir()?;
        let path = directory.path().join("history.json");
        let earliest = OffsetDateTime::new_utc(Date::MIN, Time::MIDNIGHT);
        let latest = OffsetDateTime::new_utc(Date::MAX, Time::MIDNIGHT);
        assert!(history_summary_at(&path, 1, earliest).is_err());
        assert!(history_summary_at(&path, u32::MAX, OffsetDateTime::now_utc()).is_err());
        let mut payload = sample_payload("codex", OffsetDateTime::now_utc());
        payload.usage.as_mut().context("usage missing")?.updated_at = latest;
        snapshot_usage_at(&path, &[payload], 30, latest)?;
        let summary = history_summary_at(&path, 1, latest)?;
        assert_eq!(
            summary
                .providers
                .get("codex")
                .context("summary missing")?
                .daily
                .len(),
            1
        );
        Ok(())
    }

    fn sample_payload(provider: &str, now: OffsetDateTime) -> ProviderPayload {
        ProviderPayload {
            provider: provider.to_string(),
            account: None,
            version: None,
            source: "test".to_string(),
            status: None,
            usage: Some(UsageSnapshot {
                details: Vec::new(),
                data_confidence: Default::default(),
                extra_rate_windows: None,
                primary: Some(RateWindow {
                    next_regen_percent: None,
                    used_percent: 10.0,
                    window_minutes: Some(60),
                    resets_at: Some(now),
                    reset_description: None,
                }),
                secondary: None,
                tertiary: None,
                provider_cost: None,
                updated_at: now,
                identity: None,
            }),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        }
    }

    fn sample_payload_with_usage(
        provider: &str,
        used_percent: f64,
        now: OffsetDateTime,
    ) -> ProviderPayload {
        ProviderPayload {
            provider: provider.to_string(),
            account: None,
            version: None,
            source: "test".to_string(),
            status: None,
            usage: Some(UsageSnapshot {
                details: Vec::new(),
                data_confidence: Default::default(),
                extra_rate_windows: None,
                primary: Some(RateWindow {
                    next_regen_percent: None,
                    used_percent,
                    window_minutes: Some(60),
                    resets_at: Some(now + time::Duration::hours(1)),
                    reset_description: None,
                }),
                secondary: None,
                tertiary: None,
                provider_cost: None,
                updated_at: now,
                identity: None,
            }),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        }
    }

    fn weekly_payload(
        used: f64,
        resets_at: OffsetDateTime,
        captured_at: OffsetDateTime,
    ) -> ProviderPayload {
        let mut payload = sample_payload("codex", captured_at);
        if let Some(usage) = payload.usage.as_mut() {
            usage.primary = None;
            usage.secondary = Some(RateWindow {
                next_regen_percent: None,
                used_percent: used,
                window_minutes: Some(7 * 24 * 60),
                resets_at: Some(resets_at),
                reset_description: None,
            });
        }
        payload
    }

    #[test]
    fn plan_usage_keeps_period_peaks_and_gaps() -> Result<()> {
        let reset_one = OffsetDateTime::new_utc(
            Date::from_calendar_date(2025, Month::January, 7)?,
            Time::MIDNIGHT,
        );
        let reset_three = reset_one + time::Duration::weeks(2);
        let now = reset_three - time::Duration::days(1);
        let entry = |used: f64, reset: OffsetDateTime, captured: OffsetDateTime| HistoryEntry {
            provider: "codex".to_string(),
            captured_at: captured,
            payload: weekly_payload(used, reset, captured),
        };
        let entries = vec![
            entry(20.0, reset_one, reset_one - time::Duration::days(3)),
            entry(45.0, reset_one, reset_one - time::Duration::days(1)),
            entry(10.0, reset_three, reset_three - time::Duration::days(2)),
        ];
        let series = plan_usage_series(&entries, "codex", now);
        assert_eq!(series.len(), 1);
        let points = &series[0].points;
        assert_eq!(series[0].lane, PlanUsageLane::Secondary);
        let summary: Vec<(f64, bool)> = points
            .iter()
            .map(|point| (point.used_percent, point.observed))
            .collect();
        assert_eq!(summary, vec![(45.0, true), (0.0, false), (10.0, true)]);
        assert_eq!(points[0].date, reset_one);
        assert!(plan_usage_series(&entries, "claude", now).is_empty());
        let mut unknown_length = entries.clone();
        for entry in &mut unknown_length {
            if let Some(window) = entry
                .payload
                .usage
                .as_mut()
                .and_then(|usage| usage.secondary.as_mut())
            {
                window.window_minutes = None;
            }
        }
        // A lane without a reported window length has no periods to bucket, so it gets no bars.
        assert!(plan_usage_series(&unknown_length, "codex", now).is_empty());
        Ok(())
    }
}
