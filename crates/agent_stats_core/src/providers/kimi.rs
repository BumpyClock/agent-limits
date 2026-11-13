use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use crate::token_storage::{SecureTokenStorage, accounts};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use regex::Regex;
use serde::Deserialize;
use time::OffsetDateTime;

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

pub struct KimiProvider;

impl Provider for KimiProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Kimi
    }

    fn display_name(&self) -> &'static str {
        "Kimi"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Web | ProviderSourceMode::Api => {}
            _ => {
                return Err(provider_error(
                    "Kimi supports Auto/Web/Api source modes only.",
                ));
            }
        }

        let token = resolve_token(context).ok_or_else(|| {
            provider_error(
                "Kimi auth token is missing. Please add your JWT token from the Kimi console.",
            )
        })?;

        let session_info = decode_session_info(&token);
        let timezone = std::env::var("TZ").unwrap_or_else(|_| "UTC".to_string());

        let origin = format!("https://www.{}", kimi_domain(context));
        let usage_url = format!("{origin}/apiv2/kimi.gateway.billing.v1.BillingService/GetUsages");
        let mut request = ureq::post(&usage_url)
            .timeout(std::time::Duration::from_secs(30))
            .set("Content-Type", "application/json")
            .set("Authorization", &format!("Bearer {token}"))
            .set("Cookie", &format!("kimi-auth={token}"))
            .set("Origin", &origin)
            .set("Referer", &format!("{origin}/code/console"))
            .set("Accept", "*/*")
            .set("Accept-Language", "en-US,en;q=0.9")
            .set("User-Agent", USER_AGENT)
            .set("connect-protocol-version", "1")
            .set("x-language", "en-US")
            .set("x-msh-platform", "web")
            .set("r-timezone", &timezone);

        if let Some(session_info) = session_info {
            if let Some(device_id) = session_info.device_id {
                request = request.set("x-msh-device-id", &device_id);
            }
            if let Some(session_id) = session_info.session_id {
                request = request.set("x-msh-session-id", &session_id);
            }
            if let Some(traffic_id) = session_info.traffic_id {
                request = request.set("x-traffic-id", &traffic_id);
            }
        }

        let response = request.send_json(serde_json::json!({"scope": ["FEATURE_CODING"]}));
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(code, response)) => {
                let body = response.into_string().unwrap_or_default();
                if code == 401 || code == 403 {
                    return Err(provider_error(
                        "Kimi auth token is invalid or expired. Please refresh your token.",
                    ));
                }
                if code == 400 {
                    return Err(provider_error("Invalid request: Bad request"));
                }
                return Err(provider_error(&format!(
                    "Kimi API error (HTTP {code}): {}",
                    body.chars().take(200).collect::<String>()
                )));
            }
            Err(error) => {
                return Err(provider_error(&format!("Kimi network error: {error}")));
            }
        };

        let body = response
            .into_string()
            .map_err(|error| provider_error(&format!("Kimi response invalid: {error}")))?;

        let usage_response: KimiUsageResponse = serde_json::from_str(&body)
            .map_err(|error| provider_error(&format!("Failed to parse Kimi usage: {error}")))?;

        let coding_usage = usage_response
            .usages
            .into_iter()
            .find(|usage| usage.scope == "FEATURE_CODING")
            .ok_or_else(|| provider_error("FEATURE_CODING scope not found in Kimi response."))?;

        let usage_snapshot = build_usage_snapshot(coding_usage, context.now);

        Ok(ProviderPayload {
            provider: ProviderId::Kimi.to_string(),
            account: None,
            version: None,
            source: "api".to_string(),
            status: None,
            usage: Some(usage_snapshot),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

#[derive(Debug, Deserialize)]
struct KimiUsageResponse {
    usages: Vec<KimiUsage>,
}

#[derive(Debug, Deserialize)]
struct KimiUsage {
    scope: String,
    detail: KimiUsageDetail,
    limits: Option<Vec<KimiRateLimit>>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct KimiUsageDetail {
    #[serde(deserialize_with = "numeric_string")]
    limit: String,
    #[serde(default, deserialize_with = "optional_numeric_string")]
    used: Option<String>,
    #[serde(default, deserialize_with = "optional_numeric_string")]
    remaining: Option<String>,
    #[serde(default, alias = "resetAt", alias = "reset_time", alias = "reset_at")]
    reset_time: Option<String>,
}

#[derive(Debug, Deserialize)]
struct KimiRateLimit {
    window: Option<KimiWindow>,
    detail: KimiUsageDetail,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KimiWindow {
    duration: i64,
    time_unit: String,
}

impl KimiWindow {
    fn minutes(&self) -> Option<i64> {
        if self.duration <= 0 {
            return None;
        }
        let multiplier = match self.time_unit.as_str() {
            "TIME_UNIT_MINUTE" => 1,
            "TIME_UNIT_HOUR" => 60,
            "TIME_UNIT_DAY" => 1440,
            _ => return None,
        };
        self.duration.checked_mul(multiplier)
    }
}

fn build_usage_snapshot(usage: KimiUsage, now: OffsetDateTime) -> UsageSnapshot {
    let weekly_window = build_rate_window(&usage.detail, Some(10080), |used, limit, _| {
        format!("{used}/{limit} requests")
    });

    let rate_window = usage
        .limits
        .as_ref()
        .and_then(|limits| limits.first())
        .and_then(|limit| {
            build_rate_window(
                &limit.detail,
                limit.window.as_ref().map_or(Some(300), KimiWindow::minutes),
                |used, total, minutes| match minutes {
                    Some(minutes) if minutes % 60 == 0 => {
                        format!("Rate: {used}/{total} per {} hours", minutes / 60)
                    }
                    Some(minutes) => format!("Rate: {used}/{total} per {minutes} minutes"),
                    None => format!("Rate: {used}/{total}"),
                },
            )
        });

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Kimi.to_string()),
        account_email: None,
        account_organization: None,
        login_method: None,
    };

    UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary: weekly_window,
        secondary: rate_window,
        tertiary: None,
        provider_cost: None,
        updated_at: now,
        identity: Some(identity),
    }
}

fn build_rate_window(
    detail: &KimiUsageDetail,
    window_minutes: Option<i64>,
    description: impl Fn(i64, i64, Option<i64>) -> String,
) -> Option<RateWindow> {
    let limit = parse_i64(&detail.limit).filter(|limit| *limit > 0)?;
    let remaining = detail
        .remaining
        .as_ref()
        .and_then(|value| parse_i64(value))
        .filter(|remaining| (0..=limit).contains(remaining));
    let used = detail
        .used
        .as_ref()
        .and_then(|value| parse_i64(value))
        .filter(|used| *used >= 0)
        .or_else(|| remaining.map(|remaining| limit - remaining))?;

    let used_percent = if limit > 0 {
        (used as f64 / limit as f64) * 100.0
    } else {
        0.0
    };

    let resets_at = detail.reset_time.as_deref().and_then(parse_rfc3339);

    Some(RateWindow {
        next_regen_percent: None,
        used_percent: used_percent.clamp(0.0, 100.0),
        window_minutes,
        resets_at,
        reset_description: Some(description(used, limit, window_minutes)),
    })
}

fn parse_i64(raw: &str) -> Option<i64> {
    raw.trim().parse::<i64>().ok()
}

fn parse_rfc3339(raw: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok()
}

struct SessionInfo {
    device_id: Option<String>,
    session_id: Option<String>,
    traffic_id: Option<String>,
}

fn decode_session_info(token: &str) -> Option<SessionInfo> {
    let mut parts = token.split('.');
    let _ = parts.next()?;
    let payload = parts.next()?;

    let payload_data = URL_SAFE_NO_PAD.decode(payload.as_bytes()).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&payload_data).ok()?;

    Some(SessionInfo {
        device_id: json
            .get("device_id")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        session_id: json
            .get("ssid")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
        traffic_id: json
            .get("sub")
            .and_then(|value| value.as_str())
            .map(|value| value.to_string()),
    })
}

fn resolve_token(context: &ProviderFetchContext) -> Option<String> {
    // Priority 1: Config api_key (existing behavior)
    if let Some(api_key) = context.provider_config.api_key.as_ref()
        && let Some(cleaned) = cleaned(api_key)
    {
        return Some(cleaned);
    }

    // Priority 2: Cookie header from config (existing behavior)
    if let Some(cookie_header) = context.provider_config.cookie_header.as_ref()
        && let Some(token) = override_from(cookie_header)
    {
        return Some(token);
    }

    // Priority 3: Secure storage
    let storage = SecureTokenStorage::default();
    if storage.is_available()
        && let Ok(stored_token) = storage.retrieve(accounts::KIMI)
        && let Some(token) = override_from(&stored_token)
    {
        return Some(token);
    }

    if matches!(
        context.provider_config.cookie_source,
        None | Some(crate::config::ProviderCookieSource::Auto)
    ) && let Some(home) = dirs::home_dir()
    {
        let database = home.join("Library/Application Support/kimi-desktop/Cookies");
        if let Some(token) = desktop_cookie(&database, kimi_domain(context), context.now) {
            return Some(token);
        }
    }

    // Priority 4: Environment variables
    if let Ok(env_token) = std::env::var("KIMI_AUTH_TOKEN")
        && let Some(token) = override_from(&env_token)
    {
        return Some(token);
    }
    if let Ok(env_token) = std::env::var("kimi_auth_token")
        && let Some(token) = override_from(&env_token)
    {
        return Some(token);
    }
    if let Ok(env_token) = std::env::var("KIMI_MANUAL_COOKIE")
        && let Some(token) = override_from(&env_token)
    {
        return Some(token);
    }

    None
}

fn override_from(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    if let Some(token) = extract_kimi_auth_token(raw) {
        return Some(token);
    }

    if let Some(header) = extract_cookie_header(raw)
        && let Some(token) = extract_kimi_auth_token(&header)
    {
        return Some(token);
    }

    if looks_like_jwt(raw) {
        return Some(raw.to_string());
    }

    None
}

fn extract_kimi_auth_token(raw: &str) -> Option<String> {
    let patterns = [
        r"(?i)kimi-auth=([A-Za-z0-9._\-+=/]+)",
        r"(?i)kimi-auth:\s*([A-Za-z0-9._\-+=/]+)",
    ];

    for pattern in patterns {
        if let Ok(regex) = Regex::new(pattern)
            && let Some(capture) = regex.captures(raw).and_then(|captures| captures.get(1))
        {
            let token = capture.as_str().trim();
            if !token.is_empty() {
                return Some(token.to_string());
            }
        }
    }

    None
}

fn extract_cookie_header(raw: &str) -> Option<String> {
    let patterns = [
        "(?i)-H\\s*'Cookie:\\s*([^']+)'",
        "(?i)-H\\s*\\\"Cookie:\\s*([^\\\"]+)\\\"",
        "(?i)\\bcookie:\\s*'([^']+)'",
        "(?i)\\bcookie:\\s*\\\"([^\\\"]+)\\\"",
        "(?i)\\bcookie:\\s*([^\\r\\n]+)",
    ];

    for pattern in patterns {
        if let Ok(regex) = Regex::new(pattern)
            && let Some(capture) = regex.captures(raw).and_then(|captures| captures.get(1))
        {
            let header = capture.as_str().trim();
            if !header.is_empty() {
                return Some(header.to_string());
            }
        }
    }

    None
}

fn looks_like_jwt(raw: &str) -> bool {
    raw.starts_with("eyJ") && raw.split('.').count() == 3
}

fn cleaned(raw: &str) -> Option<String> {
    let mut value = raw.trim().to_string();
    if value.is_empty() {
        return None;
    }

    if (value.starts_with('"') && value.ends_with('"'))
        || (value.starts_with('\'') && value.ends_with('\''))
    {
        value = value.trim_matches(&['"', '\''][..]).to_string();
    }

    let value = value.trim().to_string();
    if value.is_empty() { None } else { Some(value) }
}

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some("provider".to_string()),
    }
}

fn optional_numeric_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(match value {
        serde_json::Value::String(text) => Some(text),
        serde_json::Value::Number(number) => Some(number.to_string()),
        _ => None,
    })
}
fn numeric_string<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    optional_numeric_string(deserializer)?
        .ok_or_else(|| serde::de::Error::custom("missing usage limit"))
}
#[cfg(test)]
mod parity_tests {
    use super::*;
    #[test]
    fn numeric_counts_and_optional_reset() {
        let usage: KimiUsage = serde_json::from_value(
            serde_json::json!({"scope":"FEATURE_CODING", "detail":{"limit":100,"remaining":25}}),
        )
        .expect("fixture");
        let snapshot = build_usage_snapshot(usage, OffsetDateTime::UNIX_EPOCH);
        let primary = snapshot.primary.expect("weekly");
        assert_eq!(primary.used_percent, 75.0);
        assert_eq!(primary.window_minutes, Some(10080));
        assert!(primary.resets_at.is_none());
    }
}

fn kimi_domain(context: &ProviderFetchContext) -> &'static str {
    if context.provider_config.region.as_deref() == Some("international") {
        "kimi.ai"
    } else {
        "kimi.com"
    }
}

fn desktop_cookie(database: &std::path::Path, domain: &str, now: OffsetDateTime) -> Option<String> {
    use crate::browser_cookies::{ImportError, with_sqlite_snapshot};
    use rusqlite::OptionalExtension;
    let token = match with_sqlite_snapshot(database, |connection| {
        connection.query_row(
            "SELECT value FROM cookies WHERE name='kimi-auth' AND host_key IN (?1,?2,?3,?4) ORDER BY last_access_utc DESC LIMIT 1",
            rusqlite::params![format!("www.{domain}"), format!(".www.{domain}"), format!(".{domain}"), domain],
            |row| row.get::<_, String>(0),
        ).optional().map_err(|_| ImportError::Database)
    }) {
        Ok(Some(token)) => token.trim().to_owned(),
        Ok(None) | Err(ImportError::Absent) => return None,
        Err(error) => {
            log::debug!("Kimi desktop cookie discovery failed: {error:?}");
            return None;
        }
    };
    if token.is_empty() {
        return None;
    }
    let expiry = token
        .split('.')
        .nth(1)
        .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|claims| claims.get("exp").and_then(|value| value.as_f64()));
    if expiry.is_some_and(|expiry| expiry <= now.unix_timestamp() as f64) {
        None
    } else {
        Some(token)
    }
}

#[cfg(test)]
mod desktop_tests {
    use super::*;
    #[test]
    fn desktop_cookie_includes_committed_wal_without_changing_source() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let database = directory.path().join("Cookies");
        let connection = rusqlite::Connection::open(&database)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "wal_autocheckpoint", 0)?;
        connection.execute_batch("CREATE TABLE cookies(name TEXT,host_key TEXT,value TEXT,last_access_utc INTEGER); INSERT INTO cookies VALUES('kimi-auth','.kimi.com','committed',1);")?;
        let original = std::fs::read(&database)?;
        let wal_path = database.with_file_name("Cookies-wal");
        let wal = std::fs::read(&wal_path)?;
        assert_eq!(
            desktop_cookie(&database, "kimi.com", OffsetDateTime::UNIX_EPOCH).as_deref(),
            Some("committed")
        );
        assert_eq!(std::fs::read(&database)?, original);
        assert_eq!(std::fs::read(&wal_path)?, wal);
        Ok(())
    }

    #[test]
    fn desktop_cookie_selects_region_and_latest_value() {
        let directory = tempfile::tempdir().expect("fixture directory");
        let database = directory.path().join("Cookies");
        let status = std::process::Command::new("sqlite3").arg(&database).arg(
            "CREATE TABLE cookies(name TEXT,host_key TEXT,value TEXT,last_access_utc INTEGER); INSERT INTO cookies VALUES('kimi-auth','.kimi.com','old',1),('kimi-auth','.kimi.ai','international',3),('kimi-auth','www.kimi.com','current',2);"
        ).status().expect("sqlite fixture");
        assert!(status.success());
        assert_eq!(
            desktop_cookie(&database, "kimi.com", OffsetDateTime::UNIX_EPOCH).as_deref(),
            Some("current")
        );
        assert_eq!(
            desktop_cookie(&database, "kimi.ai", OffsetDateTime::UNIX_EPOCH).as_deref(),
            Some("international")
        );
    }
}

#[cfg(test)]
mod provider_data_state_tests {
    use super::*;

    #[test]
    fn missing_and_zero_usage_are_distinct() {
        for (counters, expected) in [
            (serde_json::json!({}), None),
            (serde_json::json!({"used":0}), Some(0.0)),
            (serde_json::json!({"remaining":0}), Some(100.0)),
        ] {
            let mut fixture = serde_json::json!({"scope":"FEATURE_CODING","detail":{"limit":100}});
            fixture["detail"]
                .as_object_mut()
                .expect("detail")
                .extend(counters.as_object().expect("counters").clone());
            let usage = build_usage_snapshot(
                serde_json::from_value(fixture).expect("usage fixture"),
                OffsetDateTime::UNIX_EPOCH,
            );
            assert_eq!(usage.primary.map(|window| window.used_percent), expected);
        }
    }
}
