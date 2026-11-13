use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use regex::Regex;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use time::{Duration, OffsetDateTime};

pub struct JetBrainsProvider;

impl Provider for JetBrainsProvider {
    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Cli => {}
            _ => {
                return Err(provider_error(
                    "JetBrains supports Auto/CLI source modes only.",
                ));
            }
        }

        let custom = context
            .provider_config
            .extra
            .get("jetbrainsIDEBasePath")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let (ide, mut snapshot, from_log) = if let Some(custom) = custom {
            let base = if custom == "~" {
                dirs::home_dir().ok_or_else(|| provider_error("Home directory unavailable."))?
            } else if let Some(relative) = custom.strip_prefix("~/") {
                dirs::home_dir()
                    .ok_or_else(|| provider_error("Home directory unavailable."))?
                    .join(relative)
            } else {
                PathBuf::from(custom)
            };
            let ide = JetBrainsIDEInfo {
                quota_file_path: base
                    .join("options/AIAssistantQuotaManager2.xml")
                    .to_string_lossy()
                    .into_owned(),
                display_name: String::new(),
            };
            let (snapshot, from_log) = fetch_ide_snapshot(&ide)?;
            (ide, snapshot, from_log)
        } else if let Some(ide) = detect_latest_ide() {
            let (snapshot, from_log) = fetch_ide_snapshot(&ide)?;
            (ide, snapshot, from_log)
        } else {
            detected_ides(&jetbrains_base_paths(), true).into_iter()
                .filter_map(|ide| log_snapshot(&ide).map(|snapshot| (ide, snapshot, true)))
                .max_by_key(|(_, snapshot, _)| snapshot.updated_at)
                .ok_or_else(|| provider_error("No JetBrains IDE with AI Assistant detected. Install a JetBrains IDE and enable AI Assistant."))?
        };
        let credits = if from_log {
            read_log_entry(&ide)
                .and_then(|entry| entry.top_up)
                .map(|remaining| crate::models::CreditsSnapshot {
                    codex_credit_limit: None,
                    remaining,
                    events: Vec::new(),
                    updated_at: context.now,
                })
        } else {
            purchased_credits(&ide.quota_file_path, context.now)?
        };
        if let Some(credits) = credits {
            snapshot.details.push(crate::models::ProviderDetailSection {
                title: Some("Top-up credits".into()),
                chart: None,
                rows: vec![crate::models::ProviderDetailRow {
                    id: None,
                    label: "Remaining".into(),
                    value: format!("{:.2} credits", credits.remaining),
                    secondary_value: None,
                    severity: None,
                    progress: None,
                    usage_value: None,
                }],
            });
        }
        if !from_log {
            snapshot.updated_at = context.now;
        }

        Ok(ProviderPayload {
            provider: ProviderId::JetBrains.to_string(),
            account: None,
            version: None,
            source: "local".to_string(),
            status: None,
            usage: Some(snapshot),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

#[derive(Clone)]
struct JetBrainsIDEInfo {
    quota_file_path: String,
    display_name: String,
}

fn fetch_ide_snapshot(
    ide: &JetBrainsIDEInfo,
) -> Result<(UsageSnapshot, bool), ProviderErrorPayload> {
    let logged = log_snapshot(ide);
    let modified = fs::metadata(&ide.quota_file_path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .map(OffsetDateTime::from);
    select_ide_snapshot(
        parse_quota_file(&ide.quota_file_path, ide.display_name.clone()),
        logged,
        modified,
    )
}

fn select_ide_snapshot(
    xml: Result<UsageSnapshot, ProviderErrorPayload>,
    logged: Option<UsageSnapshot>,
    modified: Option<OffsetDateTime>,
) -> Result<(UsageSnapshot, bool), ProviderErrorPayload> {
    match xml {
        Ok(snapshot) => {
            if let Some(logged) =
                logged.filter(|entry| modified.is_some_and(|modified| entry.updated_at > modified))
            {
                Ok((logged, true))
            } else {
                Ok((snapshot, false))
            }
        }
        Err(error) => logged.map(|snapshot| (snapshot, true)).ok_or(error),
    }
}

fn detected_ides(roots: &[PathBuf], include_missing: bool) -> Vec<JetBrainsIDEInfo> {
    let mut candidates = Vec::new();
    for base in roots {
        let Ok(entries) = fs::read_dir(base) else {
            continue;
        };
        for entry in entries.flatten() {
            if let Some(info) = parse_ide_directory(&entry.file_name().to_string_lossy(), base)
                && (include_missing || Path::new(&info.quota_file_path).exists())
            {
                candidates.push(info);
            }
        }
    }
    candidates.sort_by(|left, right| {
        let (left_name, left_version) = left
            .display_name
            .rsplit_once(' ')
            .unwrap_or((&left.display_name, ""));
        let (right_name, right_version) = right
            .display_name
            .rsplit_once(' ')
            .unwrap_or((&right.display_name, ""));
        let version_parts = |value: &str| {
            value
                .split('.')
                .filter_map(|part| part.parse::<u32>().ok())
                .collect::<Vec<_>>()
        };
        let mut left_parts = version_parts(left_version);
        let mut right_parts = version_parts(right_version);
        let length = left_parts.len().max(right_parts.len());
        left_parts.resize(length, 0);
        right_parts.resize(length, 0);
        left_name
            .cmp(right_name)
            .then_with(|| right_parts.cmp(&left_parts))
    });
    candidates
}

fn detect_latest_ide() -> Option<JetBrainsIDEInfo> {
    latest_ide(detected_ides(&jetbrains_base_paths(), false))
}

fn latest_ide(candidates: Vec<JetBrainsIDEInfo>) -> Option<JetBrainsIDEInfo> {
    let modified = |ide: &JetBrainsIDEInfo| {
        fs::metadata(&ide.quota_file_path)
            .and_then(|metadata| metadata.modified())
            .ok()
    };
    candidates.into_iter().reduce(|latest, candidate| {
        if modified(&candidate) > modified(&latest) {
            candidate
        } else {
            latest
        }
    })
}

fn jetbrains_base_paths() -> Vec<PathBuf> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    if cfg!(target_os = "macos") {
        vec![
            home.join("Library/Application Support/JetBrains"),
            home.join("Library/Application Support/Google"),
        ]
    } else {
        vec![
            home.join(".config/JetBrains"),
            home.join(".local/share/JetBrains"),
            home.join(".config/Google"),
        ]
    }
}

fn parse_ide_directory(dirname: &str, base_path: &Path) -> Option<JetBrainsIDEInfo> {
    let patterns = [
        ("IntelliJIdea", "IntelliJ IDEA"),
        ("PyCharm", "PyCharm"),
        ("WebStorm", "WebStorm"),
        ("GoLand", "GoLand"),
        ("CLion", "CLion"),
        ("DataGrip", "DataGrip"),
        ("RubyMine", "RubyMine"),
        ("Rider", "Rider"),
        ("PhpStorm", "PhpStorm"),
        ("AppCode", "AppCode"),
        ("Fleet", "Fleet"),
        ("AndroidStudio", "Android Studio"),
        ("RustRover", "RustRover"),
        ("Aqua", "Aqua"),
        ("DataSpell", "DataSpell"),
    ];

    let lower = dirname.to_lowercase();
    for (prefix, display_name) in patterns {
        if lower.starts_with(&prefix.to_lowercase()) {
            let version_part = dirname.get(prefix.len()..).unwrap_or("");
            let version = if version_part.is_empty() {
                "Unknown"
            } else {
                version_part
            };
            let base = base_path.join(dirname);
            let quota_file_path = base.join("options").join("AIAssistantQuotaManager2.xml");
            let display_name = format!("{} {}", display_name, version);
            return Some(JetBrainsIDEInfo {
                quota_file_path: quota_file_path.to_string_lossy().to_string(),
                display_name,
            });
        }
    }
    None
}

fn parse_quota_file(path: &str, ide_name: String) -> Result<UsageSnapshot, ProviderErrorPayload> {
    if !Path::new(path).exists() {
        return Err(provider_error(&format!(
            "JetBrains AI quota file not found at {path}. Enable AI Assistant in your IDE.",
        )));
    }

    let content = fs::read_to_string(path).map_err(|error| {
        provider_error(&format!("Failed to read JetBrains quota file: {error}"))
    })?;

    let component_block = extract_component_block(&content).ok_or_else(|| {
        provider_error("No quota information found in the JetBrains AI configuration.")
    })?;

    let quota_raw = extract_option_value(&component_block, "quotaInfo").ok_or_else(|| {
        provider_error("No quota information found in the JetBrains AI configuration.")
    })?;
    let quota_decoded = decode_html_entities(&quota_raw);
    let quota = parse_quota_info(&quota_decoded)?;

    let refill_raw = extract_option_value(&component_block, "nextRefill");
    let refill = refill_raw
        .map(|value| decode_html_entities(&value))
        .and_then(|decoded| parse_refill_info(&decoded).ok());

    let reset_description = format_reset_description(refill.as_ref().and_then(|info| info.next));

    let primary = RateWindow {
        next_regen_percent: None,
        used_percent: quota.used_percent,
        window_minutes: None,
        resets_at: refill.as_ref().and_then(|info| info.next),
        reset_description,
    };

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::JetBrains.to_string()),
        account_email: None,
        account_organization: (!ide_name.is_empty()).then_some(ide_name),
        login_method: quota.quota_type.clone(),
    };

    Ok(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary: Some(primary),
        secondary: None,
        tertiary: None,
        provider_cost: None,
        updated_at: OffsetDateTime::now_utc(),
        identity: Some(identity),
    })
}

fn log_path(ide: &JetBrainsIDEInfo) -> Option<PathBuf> {
    let base = Path::new(&ide.quota_file_path).parent()?.parent()?;
    let home = dirs::home_dir()?;
    log_path_in_home(base, &home)
}

fn log_path_in_home(base: &Path, home: &Path) -> Option<PathBuf> {
    let vendor_path = base.parent()?;
    let vendor = vendor_path.file_name()?;
    if vendor != "JetBrains" && vendor != "Google" {
        return None;
    }
    let roots = if cfg!(target_os = "macos") {
        vec![home.join("Library/Application Support").join(vendor)]
    } else {
        vec![
            home.join(".config").join(vendor),
            home.join(".local/share").join(vendor),
        ]
    };
    if !roots.iter().any(|root| root == vendor_path) {
        return None;
    }
    let root = if cfg!(target_os = "macos") {
        home.join("Library/Logs")
    } else {
        home.join(".cache")
    };
    let directory = root.join(vendor).join(base.file_name()?);
    Some(directory.join(if cfg!(target_os = "macos") {
        "idea.log"
    } else {
        "log/idea.log"
    }))
}

struct LogEntry {
    timestamp: OffsetDateTime,
    quota: QuotaInfo,
    refill: Option<OffsetDateTime>,
    top_up: Option<f64>,
}

fn read_log_entry(ide: &JetBrainsIDEInfo) -> Option<LogEntry> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = fs::File::open(log_path(ide)?).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(4 * 1024 * 1024);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let end = bytes.iter().rposition(|byte| *byte == b'\n')? + 1;
    let offset = if start > 0 {
        bytes.iter().position(|byte| *byte == b'\n')? + 1
    } else {
        0
    };
    latest_log_entry(std::str::from_utf8(bytes.get(offset..end)?).ok()?)
}

fn log_snapshot(ide: &JetBrainsIDEInfo) -> Option<UsageSnapshot> {
    let entry = read_log_entry(ide)?;
    Some(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary: Some(RateWindow {
            next_regen_percent: None,
            used_percent: entry.quota.used_percent,
            window_minutes: None,
            resets_at: entry.refill,
            reset_description: format_reset_description(entry.refill),
        }),
        secondary: None,
        tertiary: None,
        provider_cost: None,
        updated_at: entry.timestamp,
        identity: Some(ProviderIdentitySnapshot {
            provider_id: Some(ProviderId::JetBrains.to_string()),
            account_email: None,
            account_organization: (!ide.display_name.is_empty()).then(|| ide.display_name.clone()),
            login_method: entry.quota.quota_type,
        }),
    })
}

fn log_timestamp(line: &str) -> Option<OffsetDateTime> {
    use chrono::TimeZone;
    let prefix = line.get(..23)?;
    let timestamp = chrono::NaiveDateTime::parse_from_str(prefix, "%Y-%m-%d %H:%M:%S,%3f").ok()?;
    if timestamp.format("%Y-%m-%d %H:%M:%S,%3f").to_string() != prefix {
        return None;
    }
    let timestamp = chrono::Local.from_local_datetime(&timestamp).earliest()?;
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(timestamp.timestamp_millis()) * 1_000_000)
        .ok()
}

fn latest_log_entry(content: &str) -> Option<LogEntry> {
    let mut quota = None;
    let mut refill = None;
    let mut found_refill = false;
    for line in content.lines().rev() {
        if line.contains("QuotaManager2Impl - New quota state is: Error(exception=com.intellij.ml.llm.core.AIAssistantForbiddenException") { continue; }
        if line.contains("QuotaManager2Impl - New quota state is: ")
            || line
                .contains("AiaActivationTransmitter - Received message from junie: quota_update:")
        {
            let parsed = parse_log_quota(line);
            if parsed.is_none() {
                quota.as_ref()?;
                break;
            }
            if quota.is_none() {
                quota = parsed;
            }
        } else if !found_refill && line.contains("QuotaManager2Impl - New quota refill state is: ")
        {
            found_refill = true;
            refill = parse_log_refill(line);
        }
        if quota.is_some() && found_refill {
            break;
        }
    }
    let mut quota = quota?;
    quota.refill = refill;
    Some(quota)
}

fn parse_log_refill(line: &str) -> Option<OffsetDateTime> {
    log_timestamp(line)?;
    let (_, state) = line.split_once("QuotaManager2Impl - New quota refill state is: ")?;
    let legacy = Regex::new(r"^Known\(next=([^,)\s]+), tariff=QuotaRefillInfoTariff\(amount=([0-9.eE+\-]+), duration=([^,)\s]+)\)\)$").ok()?;
    let modern = Regex::new(r"^Known\(refill=JbaiQuotaRefill\(tariff=JbaiQuotaTariff\(amount=([0-9.eE+\-]+), period=([^,)\s]+)\), next=([^,)\s]+), last=[^,)\s]+\)\)$").ok()?;
    let (next, amount) = if let Some(captures) = legacy.captures(state) {
        (captures.get(1)?.as_str(), captures.get(2)?.as_str())
    } else {
        let captures = modern.captures(state)?;
        (captures.get(3)?.as_str(), captures.get(1)?.as_str())
    };
    let amount: f64 = amount.parse().ok()?;
    if !amount.is_finite() || amount < 0.0 {
        return None;
    }
    OffsetDateTime::parse(next, &time::format_description::well_known::Rfc3339).ok()
}

fn parse_log_quota(line: &str) -> Option<LogEntry> {
    let timestamp = log_timestamp(line)?;
    if let Some((_, state)) =
        line.split_once("AiaActivationTransmitter - Received message from junie: quota_update:")
    {
        let value: Value = serde_json::from_str(state.trim()).ok()?;
        let tariff = value.get("tariffQuota")?;
        let amount = |quota: &Value, key: &str| {
            quota
                .get(key)?
                .get("amount")
                .and_then(string_to_double)
                .filter(|value| value.is_finite() && *value >= 0.0)
        };
        let used = amount(tariff, "current")?;
        let maximum = amount(tariff, "maximum")?;
        amount(tariff, "available")?;
        let until = value.get("until")?.as_f64()?;
        if maximum <= 0.0 || !until.is_finite() || until < 0.0 {
            return None;
        }
        let top_up = value.get("topUpQuota").and_then(|quota| {
            let maximum = amount(quota, "maximum")?;
            let available = amount(quota, "available")?;
            (maximum > 0.0).then_some(available.min(maximum) / 100_000.0)
        });
        return Some(LogEntry {
            timestamp,
            quota: QuotaInfo {
                quota_type: Some("Available".into()),
                used_percent: (used / maximum * 100.0).clamp(0.0, 100.0),
            },
            refill: None,
            top_up,
        });
    }
    let (_, state) = line.split_once("QuotaManager2Impl - New quota state is: ")?;
    let number = r"([0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)";
    let details =
        format!(r"QuotaDetails\(current={number}, maximum={number}, available={number}\)");
    let modern_details = details.replace("QuotaDetails", "Details");
    let legacy = Regex::new(&format!(r"^Available\(current={number}, maximum={number}, until=([^,)\s]+), tariffQuota={details}(?:, topUpQuota={details})?\)$")).ok()?;
    let modern = Regex::new(&format!(r"^Available\(quota=JbaiQuota\(license=[^,()]*, current={number}, maximum={number}, quotaID=JbaiQuotaId\([^()]*\), until=([^,)\s]+), tariffQuota={modern_details}(?:, topUpQuota={modern_details})?\)\)$")).ok()?;
    let captures = legacy.captures(state).or_else(|| modern.captures(state))?;
    OffsetDateTime::parse(
        captures.get(3)?.as_str(),
        &time::format_description::well_known::Rfc3339,
    )
    .ok()?;
    let number = |index| {
        captures
            .get(index)?
            .as_str()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value >= 0.0)
    };
    number(1)?;
    number(2)?;
    let used = number(4)?;
    let maximum = number(5)?;
    number(6)?;
    if maximum <= 0.0 {
        return None;
    }
    let top_up = number(8)
        .zip(number(9))
        .filter(|(maximum, _)| *maximum > 0.0)
        .map(|(maximum, available)| available.min(maximum) / 100_000.0);
    Some(LogEntry {
        timestamp,
        quota: QuotaInfo {
            quota_type: Some("Available".into()),
            used_percent: (used / maximum * 100.0).clamp(0.0, 100.0),
        },
        refill: None,
        top_up,
    })
}

#[cfg(test)]
fn quota_from_log(content: &str) -> Option<QuotaInfo> {
    latest_log_entry(content).map(|entry| entry.quota)
}

fn purchased_credits(
    path: &str,
    now: OffsetDateTime,
) -> Result<Option<crate::models::CreditsSnapshot>, ProviderErrorPayload> {
    let content = fs::read_to_string(path)
        .map_err(|_| provider_error("Unable to read JetBrains purchased credits."))?;
    let Some(raw) = extract_option_value(&content, "quotaInfo") else {
        return Ok(None);
    };
    let value: Value = serde_json::from_str(&decode_html_entities(&raw))
        .map_err(|_| provider_error("Invalid JetBrains quota information."))?;
    Ok(
        top_up_balance(&value).map(|remaining| crate::models::CreditsSnapshot {
            codex_credit_limit: None,
            remaining,
            events: Vec::new(),
            updated_at: now,
        }),
    )
}

fn top_up_balance(value: &Value) -> Option<f64> {
    let top_up = value.get("topUpQuota")?;
    let maximum = top_up.get("maximum").and_then(string_to_double)?;
    let available = top_up.get("available").and_then(string_to_double)?;
    (maximum.is_finite() && maximum > 0.0 && available.is_finite() && available >= 0.0)
        .then_some(available.min(maximum) / 100_000.0)
}

fn extract_component_block(content: &str) -> Option<String> {
    let pattern =
        r#"<component[^>]*name\s*=\s*["']AIAssistantQuotaManager2["'][^>]*>[\s\S]*?</component>"#;
    let regex = Regex::new(pattern).ok()?;
    let capture = regex.find(content)?;
    Some(content[capture.start()..capture.end()].to_string())
}

fn extract_option_value(content: &str, name: &str) -> Option<String> {
    let patterns = [
        format!(r#"<option[^>]*name\s*=\s*["']{name}["'][^>]*value\s*=\s*["']([^"']*)["']"#),
        format!(r#"<option[^>]*value\s*=\s*["']([^"']*)["'][^>]*name\s*=\s*["']{name}["']"#),
    ];

    for pattern in patterns {
        if let Ok(regex) = Regex::new(&pattern)
            && let Some(capture) = regex.captures(content).and_then(|captures| captures.get(1))
        {
            let value = capture.as_str().trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn decode_html_entities(raw: &str) -> String {
    raw.replace("&#10;", "\n")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&apos;", "'")
}

struct QuotaInfo {
    quota_type: Option<String>,
    used_percent: f64,
}

fn parse_quota_info(json: &str) -> Result<QuotaInfo, ProviderErrorPayload> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| provider_error(&format!("Invalid JSON format: {error}")))?;

    let quota_type = value
        .get("type")
        .and_then(|value| value.as_str())
        .map(|value| value.to_string());
    let quota = value
        .get("tariffQuota")
        .filter(|quota| {
            ["current", "maximum"]
                .iter()
                .all(|key| quota.get(key).and_then(string_to_double).is_some())
        })
        .unwrap_or(&value);
    let used = quota
        .get("current")
        .and_then(string_to_double)
        .filter(|value| value.is_finite() && *value >= 0.0)
        .ok_or_else(|| provider_error("JetBrains quota has no valid current usage."))?;
    let maximum = quota
        .get("maximum")
        .and_then(string_to_double)
        .filter(|value| value.is_finite() && *value >= 0.0)
        .ok_or_else(|| provider_error("JetBrains quota has no valid maximum."))?;
    let used_percent = if maximum > 0.0 {
        (used / maximum * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };

    Ok(QuotaInfo {
        quota_type,
        used_percent,
    })
}

struct RefillInfo {
    next: Option<OffsetDateTime>,
}

fn parse_refill_info(json: &str) -> Result<RefillInfo, ProviderErrorPayload> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| provider_error(&format!("Invalid JSON format: {error}")))?;
    let next = value.get("next").and_then(string_to_datetime);
    Ok(RefillInfo { next })
}

fn string_to_double(value: &Value) -> Option<f64> {
    match value {
        Value::String(raw) => raw.parse::<f64>().ok(),
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}

fn string_to_datetime(value: &Value) -> Option<OffsetDateTime> {
    match value {
        Value::String(raw) => {
            OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok()
        }
        _ => None,
    }
}

fn format_reset_description(date: Option<OffsetDateTime>) -> Option<String> {
    let date = date?;
    let now = OffsetDateTime::now_utc();
    let interval = date - now;
    if interval <= Duration::ZERO {
        return Some("Expired".to_string());
    }

    let total_minutes = interval.whole_minutes();
    let hours = total_minutes / 60;
    let minutes = total_minutes % 60;

    if hours > 24 {
        let days = hours / 24;
        let remaining_hours = hours % 24;
        Some(format!("Resets in {days}d {remaining_hours}h"))
    } else if hours > 0 {
        Some(format!("Resets in {hours}h {minutes}m"))
    } else {
        Some(format!("Resets in {minutes}m"))
    }
}

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some("provider".to_string()),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn test_parse_ide_directory_intellij() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("IntelliJIdea2024.3", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "IntelliJ IDEA 2024.3");
        assert!(
            Path::new(&info.quota_file_path)
                .ends_with("IntelliJIdea2024.3/options/AIAssistantQuotaManager2.xml")
        );
    }

    #[test]
    fn test_parse_ide_directory_pycharm() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("PyCharm2024.3", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "PyCharm 2024.3");
    }

    #[test]
    fn test_parse_ide_directory_webstorm() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("WebStorm2025.1", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "WebStorm 2025.1");
    }

    #[test]
    fn test_parse_ide_directory_goland() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("GoLand2024.2", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "GoLand 2024.2");
    }

    #[test]
    fn test_parse_ide_directory_clion() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("CLion2024.3", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "CLion 2024.3");
    }

    #[test]
    fn test_parse_ide_directory_rustrover() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("RustRover2024.3", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "RustRover 2024.3");
    }

    #[test]
    fn test_parse_ide_directory_android_studio() {
        let base = PathBuf::from("/home/user/.config/Google");
        let result = parse_ide_directory("AndroidStudio2024.3", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "Android Studio 2024.3");
    }

    #[test]
    fn test_parse_ide_directory_unknown() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("UnknownIDE2024.3", &base);
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_ide_directory_no_version() {
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("IntelliJIdea", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "IntelliJ IDEA Unknown");
    }

    #[test]
    fn test_parse_ide_directory_case_insensitive() {
        // The matching is case-insensitive but version extraction requires exact case
        // This is acceptable because actual JetBrains directories use standard casing
        let base = PathBuf::from("/home/user/.config/JetBrains");
        let result = parse_ide_directory("IntelliJIdea2024.3", &base);
        assert!(result.is_some());
        let info = result.unwrap();
        assert_eq!(info.display_name, "IntelliJ IDEA 2024.3");
    }

    #[test]
    fn test_extract_component_block_valid() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<application>
  <component name="AIAssistantQuotaManager2">
    <option name="quotaInfo" value="{&quot;type&quot;:&quot;pro&quot;}"/>
  </component>
</application>"#;
        let result = extract_component_block(xml);
        assert!(result.is_some());
        let block = result.unwrap();
        assert!(block.contains("AIAssistantQuotaManager2"));
        assert!(block.contains("quotaInfo"));
    }

    #[test]
    fn test_extract_component_block_with_attributes() {
        let xml = r#"<application>
  <component name="AIAssistantQuotaManager2" version="1">
    <option name="quotaInfo" value="test"/>
  </component>
</application>"#;
        let result = extract_component_block(xml);
        assert!(result.is_some());
    }

    #[test]
    fn test_extract_component_block_not_found() {
        let xml = r#"<application>
  <component name="OtherComponent">
    <option name="quotaInfo" value="test"/>
  </component>
</application>"#;
        let result = extract_component_block(xml);
        assert!(result.is_none());
    }

    #[test]
    fn test_extract_component_block_empty() {
        let result = extract_component_block("");
        assert!(result.is_none());
    }

    #[test]
    fn test_extract_option_value_name_first() {
        let content = r#"<option name="quotaInfo" value="test-value"/>"#;
        let result = extract_option_value(content, "quotaInfo");
        assert_eq!(result, Some("test-value".to_string()));
    }

    #[test]
    fn test_extract_option_value_value_first() {
        let content = r#"<option value="test-value" name="quotaInfo"/>"#;
        let result = extract_option_value(content, "quotaInfo");
        assert_eq!(result, Some("test-value".to_string()));
    }

    #[test]
    fn test_extract_option_value_next_refill() {
        let content = r#"<option name="nextRefill" value="2025-02-01T00:00:00Z"/>"#;
        let result = extract_option_value(content, "nextRefill");
        assert_eq!(result, Some("2025-02-01T00:00:00Z".to_string()));
    }

    #[test]
    fn test_extract_option_value_not_found() {
        let content = r#"<option name="otherOption" value="test"/>"#;
        let result = extract_option_value(content, "quotaInfo");
        assert!(result.is_none());
    }

    #[test]
    fn test_extract_option_value_empty_value() {
        let content = r#"<option name="quotaInfo" value=""/>"#;
        let result = extract_option_value(content, "quotaInfo");
        assert!(result.is_none());
    }

    #[test]
    fn test_extract_option_value_whitespace_only() {
        let content = r#"<option name="quotaInfo" value="   "/>"#;
        let result = extract_option_value(content, "quotaInfo");
        assert!(result.is_none());
    }

    #[test]
    fn test_decode_html_entities() {
        let encoded = r#"{&quot;type&quot;:&quot;pro&quot;,&quot;current&quot;:&quot;50&quot;,&quot;maximum&quot;:&quot;100&quot;}"#;
        let decoded = decode_html_entities(encoded);
        assert_eq!(decoded, r#"{"type":"pro","current":"50","maximum":"100"}"#);
    }

    #[test]
    fn test_decode_html_entities_all_entities() {
        let encoded =
            "&lt;div&gt;Test &amp; &apos;example&apos; &quot;quoted&quot;&#10;newline&lt;/div&gt;";
        let decoded = decode_html_entities(encoded);
        assert_eq!(decoded, "<div>Test & 'example' \"quoted\"\nnewline</div>");
    }

    #[test]
    fn test_decode_html_entities_no_entities() {
        let plain = "Just plain text without entities";
        let decoded = decode_html_entities(plain);
        assert_eq!(decoded, plain);
    }

    #[test]
    fn test_parse_quota_info_valid() {
        let json = r#"{"type":"pro","current":"50","maximum":"100"}"#;
        let result = parse_quota_info(json);
        assert!(result.is_ok());
        let info = result.unwrap();
        assert_eq!(info.quota_type, Some("pro".to_string()));
        assert!((info.used_percent - 50.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_parse_quota_info_with_tariff_quota() {
        let json =
            r#"{"type":"pro","current":"30","maximum":"100","tariffQuota":{"available":"70"}}"#;
        let result = parse_quota_info(json);
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_quota_info_zero_maximum() {
        let json = r#"{"type":"free","current":"0","maximum":"0"}"#;
        let result = parse_quota_info(json);
        assert!(result.is_ok());
        let info = result.unwrap();
        assert!((info.used_percent - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_parse_quota_info_missing_type() {
        let json = r#"{"current":"50","maximum":"100"}"#;
        let result = parse_quota_info(json);
        assert!(result.is_ok());
        let info = result.unwrap();
        assert_eq!(info.quota_type, None);
    }

    #[test]
    fn test_parse_quota_info_invalid_json() {
        let json = "not valid json";
        let result = parse_quota_info(json);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_quota_info_numeric_values() {
        let json = r#"{"type":"pro","current":50,"maximum":100}"#;
        let result = parse_quota_info(json);
        assert!(result.is_ok());
        let info = result.unwrap();
        assert!((info.used_percent - 50.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_parse_refill_info_valid() {
        let json = r#"{"next":"2025-02-01T00:00:00Z","amount":"100","duration":"monthly"}"#;
        let result = parse_refill_info(json);
        assert!(result.is_ok());
        let info = result.unwrap();
        assert!(info.next.is_some());
        assert_eq!(
            info.next.unwrap().to_string(),
            "2025-02-01 0:00:00.0 +00:00:00"
        );
    }

    #[test]
    fn test_parse_refill_info_with_tariff() {
        let json = r#"{"type":"monthly","tariff":{"amount":"500","duration":"30d"}}"#;
        let result = parse_refill_info(json);
        assert!(result.is_ok());
    }

    #[test]
    fn test_parse_refill_info_no_next() {
        let json = r#"{"amount":"100"}"#;
        let result = parse_refill_info(json);
        assert!(result.is_ok());
        let info = result.unwrap();
        assert!(info.next.is_none());
    }

    #[test]
    fn test_parse_refill_info_invalid_date() {
        let json = r#"{"next":"not-a-date"}"#;
        let result = parse_refill_info(json);
        assert!(result.is_ok());
        let info = result.unwrap();
        assert!(info.next.is_none());
    }

    #[test]
    fn test_string_to_double_from_string() {
        let value = serde_json::json!("42.5");
        let result = string_to_double(&value);
        assert!((result.unwrap() - 42.5).abs() < f64::EPSILON);
    }

    #[test]
    fn test_string_to_double_from_number() {
        let value = serde_json::json!(42.5);
        let result = string_to_double(&value);
        assert!((result.unwrap() - 42.5).abs() < f64::EPSILON);
    }

    #[test]
    fn test_string_to_double_from_integer() {
        let value = serde_json::json!(42);
        let result = string_to_double(&value);
        assert!((result.unwrap() - 42.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_string_to_double_invalid_string() {
        let value = serde_json::json!("not-a-number");
        let result = string_to_double(&value);
        assert!(result.is_none());
    }

    #[test]
    fn test_string_to_datetime_valid_rfc3339() {
        let value = serde_json::json!("2025-02-01T00:00:00Z");
        let result = string_to_datetime(&value);
        assert!(result.is_some());
    }

    #[test]
    fn test_string_to_datetime_with_fractional_seconds() {
        let value = serde_json::json!("2025-02-01T00:00:00.000Z");
        let result = string_to_datetime(&value);
        assert!(result.is_some());
    }

    #[test]
    fn test_string_to_datetime_invalid() {
        let value = serde_json::json!("not-a-date");
        let result = string_to_datetime(&value);
        assert!(result.is_none());
    }

    #[test]
    fn test_string_to_datetime_not_a_string() {
        let value = serde_json::json!(12345);
        let result = string_to_datetime(&value);
        assert!(result.is_none());
    }

    #[test]
    fn test_format_reset_description_future_days() {
        let now = OffsetDateTime::now_utc();
        let future = now + Duration::days(3) + Duration::hours(5);
        let result = format_reset_description(Some(future));
        assert!(result.is_some());
        assert!(result.unwrap().contains("3d"));
    }

    #[test]
    fn test_format_reset_description_future_hours() {
        let now = OffsetDateTime::now_utc();
        let future = now + Duration::hours(5) + Duration::minutes(30);
        let result = format_reset_description(Some(future));
        assert!(result.is_some());
        let desc = result.unwrap();
        // Format is "Resets in Xh Ym" - check for hours
        assert!(desc.contains("5h"), "Expected '5h' in: {}", desc);
    }

    #[test]
    fn test_format_reset_description_future_minutes() {
        let now = OffsetDateTime::now_utc();
        let future = now + Duration::minutes(45);
        let result = format_reset_description(Some(future));
        assert!(result.is_some());
        let desc = result.unwrap();
        // Format is "Resets in Xm" - check format
        assert!(
            desc.starts_with("Resets in "),
            "Expected 'Resets in ' prefix in: {}",
            desc
        );
        assert!(desc.contains('m'), "Expected 'm' in: {}", desc);
    }

    #[test]
    fn test_format_reset_description_past() {
        let now = OffsetDateTime::now_utc();
        let past = now - Duration::hours(1);
        let result = format_reset_description(Some(past));
        assert_eq!(result, Some("Expired".to_string()));
    }

    #[test]
    fn test_format_reset_description_none() {
        let result = format_reset_description(None);
        assert!(result.is_none());
    }

    #[test]
    fn test_provider_error() {
        let error = provider_error("Test error message");
        assert_eq!(error.code, 1);
        assert_eq!(error.message, "Test error message");
        assert_eq!(error.kind, Some("provider".to_string()));
    }

    #[test]
    fn test_jetbrains_base_paths_macos() {
        if cfg!(target_os = "macos") {
            let paths = jetbrains_base_paths();
            assert!(paths.iter().any(|p| {
                p.to_string_lossy()
                    .contains("Application Support/JetBrains")
            }));
        }
    }

    #[test]
    fn test_jetbrains_base_paths_linux() {
        if cfg!(target_os = "linux") {
            let paths = jetbrains_base_paths();
            assert!(
                paths
                    .iter()
                    .any(|p| p.to_string_lossy().contains(".config/JetBrains"))
            );
        }
    }

    #[test]
    fn test_parse_quota_file_not_found() {
        let result = parse_quota_file("/nonexistent/path/file.xml", "Test IDE".to_string());
        assert!(result.is_err());
        let error = result.unwrap_err();
        assert!(error.message.contains("quota file not found"));
    }

    #[test]
    fn test_parse_quota_file_invalid_xml() {
        let temp_dir = TempDir::new().unwrap();
        let file_path = temp_dir.path().join("AIAssistantQuotaManager2.xml");
        let mut file = std::fs::File::create(&file_path).unwrap();
        write!(file, "not valid xml").unwrap();

        let result = parse_quota_file(file_path.to_str().unwrap(), "Test IDE".to_string());
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_quota_file_valid() {
        let temp_dir = TempDir::new().unwrap();
        let options_dir = temp_dir.path().join("options");
        std::fs::create_dir(&options_dir).unwrap();
        let file_path = options_dir.join("AIAssistantQuotaManager2.xml");
        let mut file = std::fs::File::create(&file_path).unwrap();
        write!(file, r#"<?xml version="1.0" encoding="UTF-8"?>
<application>
  <component name="AIAssistantQuotaManager2">
    <option name="quotaInfo" value="{{&quot;type&quot;:&quot;pro&quot;,&quot;current&quot;:&quot;50&quot;,&quot;maximum&quot;:&quot;100&quot;}}"/>
    <option name="nextRefill" value="{{&quot;next&quot;:&quot;2025-02-01T00:00:00Z&quot;}}"/>
  </component>
</application>"#).unwrap();

        let result = parse_quota_file(
            file_path.to_str().unwrap(),
            "IntelliJ IDEA 2024.3".to_string(),
        );
        assert!(result.is_ok());
        let snapshot = result.unwrap();
        assert!(snapshot.primary.is_some());
        assert!(snapshot.identity.is_some());
    }

    #[test]
    fn test_detect_latest_ide_empty_directory() {
        let temp_dir = TempDir::new().unwrap();
        // Mock the base paths by creating a temporary structure
        // Since we can't easily mock the base paths, we test the parsing logic
        let result = parse_ide_directory("IntelliJIdea2024.3", temp_dir.path());
        assert!(result.is_some());
    }

    #[test]
    fn test_all_ide_patterns() {
        let base = PathBuf::from("/tmp");
        let patterns = [
            ("IntelliJIdea2024.3", "IntelliJ IDEA"),
            ("PyCharm2024.3", "PyCharm"),
            ("WebStorm2024.3", "WebStorm"),
            ("GoLand2024.3", "GoLand"),
            ("CLion2024.3", "CLion"),
            ("DataGrip2024.3", "DataGrip"),
            ("RubyMine2024.3", "RubyMine"),
            ("Rider2024.3", "Rider"),
            ("PhpStorm2024.3", "PhpStorm"),
            ("AppCode2024.3", "AppCode"),
            ("Fleet2024.3", "Fleet"),
            ("AndroidStudio2024.3", "Android Studio"),
            ("RustRover2024.3", "RustRover"),
            ("Aqua2024.3", "Aqua"),
            ("DataSpell2024.3", "DataSpell"),
        ];

        for (dirname, expected_name) in patterns.iter() {
            let result = parse_ide_directory(dirname, &base);
            assert!(result.is_some(), "Failed to parse {}", dirname);
            let info = result.unwrap();
            assert!(
                info.display_name.starts_with(*expected_name),
                "Wrong display name for {}",
                dirname
            );
        }
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    #[test]
    fn tariff_balance_excludes_top_up() {
        let quota = parse_quota_info(
            r#"{"current":"90","maximum":"100","tariffQuota":{"current":"20","maximum":"50"}}"#,
        )
        .expect("fixture");
        assert_eq!(quota.used_percent, 40.0);
    }
}

#[cfg(test)]
mod purchased_credit_tests {
    use super::*;
    #[test]
    fn purchased_balance_uses_display_credit_units() {
        let value = serde_json::json!({"topUpQuota":{"maximum":"1000000","available":"250000"}});
        assert_eq!(top_up_balance(&value), Some(2.5));
        assert_eq!(
            top_up_balance(&serde_json::json!({"topUpQuota":{"maximum":0,"available":10}})),
            None
        );
    }
}

#[cfg(test)]
mod log_tests {
    use super::*;
    #[test]
    fn latest_error_invalidates_older_quota() {
        let line = "2026-06-01 12:00:00,000 QuotaManager2Impl - New quota state is: Available(current=80, maximum=100, until=2026-07-01T00:00:00Z, tariffQuota=QuotaDetails(current=20, maximum=100, available=80))\n";
        assert_eq!(quota_from_log(line).expect("fixture").used_percent, 20.0);
        assert!(
            quota_from_log(&format!(
                "{line}QuotaManager2Impl - New quota state is: Error(failed)\n"
            ))
            .is_none()
        );
    }
}

#[cfg(test)]
mod detection_parity_tests {
    use super::*;

    fn quota_line(date: &str, used: u32) -> String {
        format!(
            "{date} QuotaManager2Impl - New quota state is: Available(current=80, maximum=100, until=2026-07-01T00:00:00Z, tariffQuota=QuotaDetails(current={used}, maximum=100, available=80))\n"
        )
    }

    #[test]
    fn custom_config_cannot_borrow_another_installations_log() {
        let home = Path::new("/home/test");
        let standard = if cfg!(target_os = "macos") {
            home.join("Library/Application Support/JetBrains/PyCharm2026.1")
        } else {
            home.join(".config/JetBrains/PyCharm2026.1")
        };
        assert!(log_path_in_home(&standard, home).is_some());
        assert!(log_path_in_home(Path::new("/copied/JetBrains/PyCharm2026.1"), home).is_none());
        assert!(
            log_path_in_home(
                Path::new("/home/test/.config/Unrelated/PyCharm2026.1"),
                home
            )
            .is_none()
        );
    }

    #[test]
    fn log_only_ide_does_not_steal_xml_selection() {
        let directory = tempfile::tempdir().expect("directory");
        let root = directory.path().join("JetBrains");
        std::fs::create_dir_all(root.join("Aqua2026.1/options")).expect("log-only IDE");
        std::fs::create_dir_all(root.join("PyCharm2026.1/options")).expect("XML IDE");
        std::fs::write(
            root.join("PyCharm2026.1/options/AIAssistantQuotaManager2.xml"),
            "fixture",
        )
        .expect("XML");
        let candidates = detected_ides(std::slice::from_ref(&root), false);
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            latest_ide(candidates).expect("XML owner").display_name,
            "PyCharm 2026.1"
        );
        assert_eq!(detected_ides(&[root], true).len(), 2);
    }

    #[test]
    fn freshest_xml_wins_over_name_and_version() {
        let directory = tempfile::tempdir().expect("directory");
        for (name, seconds) in [("PyCharm2026.1", 100), ("Aqua2025.1", 200)] {
            let path = directory.path().join(name).join("options");
            std::fs::create_dir_all(&path).expect("directory");
            let file =
                std::fs::File::create(path.join("AIAssistantQuotaManager2.xml")).expect("XML");
            file.set_times(
                std::fs::FileTimes::new()
                    .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds)),
            )
            .expect("mtime");
        }
        assert_eq!(
            latest_ide(detected_ides(&[directory.path().into()], false))
                .expect("latest")
                .display_name,
            "Aqua 2025.1"
        );
    }

    #[test]
    fn version_sort_and_case_insensitive_detection_match_reference() {
        let directory = tempfile::tempdir().expect("directory");
        for name in ["PyCharm2026.9", "PyCharm2026.10"] {
            std::fs::create_dir(directory.path().join(name)).expect("IDE");
        }
        assert_eq!(
            detected_ides(&[directory.path().into()], true)
                .first()
                .expect("newest")
                .display_name,
            "PyCharm 2026.10"
        );
        assert_eq!(
            parse_ide_directory("pycharm2026.1", directory.path())
                .expect("IDE")
                .display_name,
            "PyCharm 2026.1"
        );
    }

    #[test]
    fn log_quota_and_refill_are_joined_without_resurrecting_old_account() {
        let quota = quota_line("2026-06-01 12:00:00,123", 20);
        let refill = "2026-06-01 12:00:01,000 QuotaManager2Impl - New quota refill state is: Known(next=2026-07-01T00:00:00Z, tariff=QuotaRefillInfoTariff(amount=100, duration=monthly))\n";
        let entry = latest_log_entry(&format!("{quota}{refill}")).expect("log");
        assert_eq!(entry.quota.used_percent, 20.0);
        assert_eq!(entry.timestamp.millisecond(), 123);
        assert_eq!(entry.refill.expect("refill").month(), time::Month::July);
        assert!(latest_log_entry(&format!("{quota}2026-06-01 12:01:00,000 QuotaManager2Impl - New quota state is: Error(failed)\n")).is_none());
        let disabled = "2026-06-01 12:01:00,000 QuotaManager2Impl - New quota state is: Error(exception=com.intellij.ml.llm.core.AIAssistantForbiddenException)\n";
        assert_eq!(
            latest_log_entry(&format!("{quota}{disabled}"))
                .expect("disabled assistant does not invalidate Junie account")
                .quota
                .used_percent,
            20.0
        );
    }

    #[test]
    fn junie_requires_complete_quota_and_preserves_top_up() {
        let line = r#"2026-06-01 12:00:00,000 AiaActivationTransmitter - Received message from junie: quota_update:{"until":1800000000000,"tariffQuota":{"current":{"amount":"25"},"maximum":{"amount":"100"},"available":{"amount":"75"}},"topUpQuota":{"current":{"amount":0},"maximum":{"amount":1000000},"available":{"amount":250000}}}"#;
        let entry = latest_log_entry(line).expect("Junie");
        assert_eq!(entry.quota.used_percent, 25.0);
        assert_eq!(entry.top_up, Some(2.5));
        assert!(latest_log_entry(&line.replace(r#","available":{"amount":"75"}"#, "")).is_none());
    }

    #[test]
    fn malformed_quota_is_not_zero_usage() {
        for value in [
            "{}",
            r#"{"current":25}"#,
            r#"{"maximum":100}"#,
            r#"{"current":"NaN","maximum":"100"}"#,
        ] {
            assert!(parse_quota_info(value).is_err());
        }
        assert!(latest_log_entry("2026-06-01 12:00:00,000 QuotaManager2Impl - New quota state is: Available(current=20, maximum=100)\n").is_none());
    }

    #[test]
    fn historical_timestamps_match_system_timezone_for_winter_and_summer() {
        for date in ["2026-01-15 12:00:00", "2026-07-15 12:00:00"] {
            let mut command = std::process::Command::new(if cfg!(windows) {
                "powershell.exe"
            } else {
                "date"
            });
            if cfg!(windows) {
                command.args(["-NoProfile", "-NonInteractive", "-Command", &format!(
                    "[DateTimeOffset]::new([DateTime]::SpecifyKind([DateTime]::ParseExact('{date}', 'yyyy-MM-dd HH:mm:ss', [Globalization.CultureInfo]::InvariantCulture), [DateTimeKind]::Local)).ToUnixTimeSeconds()"
                )]);
            } else if cfg!(target_os = "macos") {
                command.args(["-j", "-f", "%Y-%m-%d %H:%M:%S", date, "+%s"]);
            } else {
                command.args(["-d", date, "+%s"]);
            }
            let output = command.output().expect("system date");
            assert!(output.status.success());
            let expected: i64 = std::str::from_utf8(&output.stdout)
                .expect("timestamp")
                .trim()
                .parse()
                .expect("seconds");
            assert_eq!(
                log_timestamp(&format!("{date},000"))
                    .expect("local timestamp")
                    .unix_timestamp(),
                expected
            );
        }
        assert!(log_timestamp("2026-02-31 12:00:00,000").is_none());
    }
}

#[cfg(test)]
mod snapshot_precedence_tests {
    use super::*;
    #[test]
    fn newer_log_overrides_xml_but_older_log_does_not() {
        let snapshot = |used_percent, seconds| UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            primary: Some(RateWindow {
                next_regen_percent: None,
                used_percent,
                window_minutes: None,
                resets_at: None,
                reset_description: None,
            }),
            secondary: None,
            tertiary: None,
            extra_rate_windows: None,
            provider_cost: None,
            updated_at: OffsetDateTime::UNIX_EPOCH + Duration::seconds(seconds),
            identity: None,
        };
        let xml = snapshot(10.0, 0);
        let logged = snapshot(70.0, 200);
        let modified = Some(OffsetDateTime::UNIX_EPOCH + Duration::seconds(100));
        let (selected, from_log) =
            select_ide_snapshot(Ok(xml.clone()), Some(logged.clone()), modified).expect("new log");
        assert!(from_log);
        assert_eq!(selected.primary.expect("quota").used_percent, 70.0);
        let (selected, from_log) =
            select_ide_snapshot(Ok(xml), Some(snapshot(70.0, 50)), modified).expect("new XML");
        assert!(!from_log);
        assert_eq!(selected.primary.expect("quota").used_percent, 10.0);
        assert!(
            select_ide_snapshot(Err(provider_error("invalid XML")), Some(logged), modified)
                .expect("log fallback")
                .1
        );
    }
}

#[cfg(test)]
mod provider_data_state_tests {
    use super::*;

    #[test]
    fn log_snapshot_preserves_observation_age_and_complete_lines() {
        let directory = tempfile::tempdir().expect("fixture home");
        for partial in [true, false] {
            let status =
                std::process::Command::new(std::env::current_exe().expect("test executable"))
                    .args([
                        "--exact",
                        "providers::jetbrains::provider_data_state_tests::log_fixture_child",
                        "--nocapture",
                    ])
                    .env("HOME", directory.path())
                    .env(
                        "JETBRAINS_PROVIDER_DATA_FIXTURE",
                        if partial { "partial" } else { "complete" },
                    )
                    .status()
                    .expect("fixture process");
            assert!(status.success(), "partial={partial}");
        }
    }

    #[test]
    fn log_fixture_child() {
        let Ok(mode) = std::env::var("JETBRAINS_PROVIDER_DATA_FIXTURE") else {
            return;
        };
        let home = dirs::home_dir().expect("fixture home");
        let base = home.join(if cfg!(target_os = "macos") {
            "Library/Application Support/JetBrains/PyCharm2026.1"
        } else {
            ".config/JetBrains/PyCharm2026.1"
        });
        let log = log_path_in_home(&base, &home).expect("fixture log path");
        fs::create_dir_all(log.parent().expect("log parent")).expect("log directory");
        let line = "2026-01-01 12:00:00,000 QuotaManager2Impl - New quota state is: Available(current=80, maximum=100, until=2026-07-01T00:00:00Z, tariffQuota=QuotaDetails(current=20, maximum=100, available=80))\n";
        let content = if mode == "partial" {
            format!(
                "{line}2026-01-01 12:01:00,000 QuotaManager2Impl - New quota state is: Avail\u{00e9}"
            )
        } else {
            line.into()
        };
        let mut bytes = content.into_bytes();
        if mode == "partial" {
            bytes.push(0xc3);
        }
        fs::write(&log, bytes).expect("log fixture");
        let mut config: crate::config::ProviderConfig =
            serde_json::from_value(serde_json::json!({"id":"jetbrains"})).expect("fixture config");
        config
            .extra
            .insert("jetbrainsIDEBasePath".into(), serde_json::json!(base));
        let payload = JetBrainsProvider
            .fetch(&ProviderFetchContext {
                runtime: super::super::ProviderRuntime::Cli,
                provider_id: ProviderId::JetBrains,
                provider_config: config,
                source_override: Some(ProviderSourceMode::Cli),
                include_status: false,
                now: OffsetDateTime::UNIX_EPOCH + Duration::days(22000),
                oauth_token_override: None,
            })
            .expect("log snapshot");
        let usage = payload.usage.expect("usage");
        assert_eq!(
            usage.updated_at,
            log_timestamp(line).expect("observation time")
        );
        assert_eq!(usage.primary.expect("quota").used_percent, 20.0);
    }
}
