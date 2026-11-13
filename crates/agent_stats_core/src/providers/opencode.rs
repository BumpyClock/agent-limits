use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use regex::Regex;
use serde_json::Value;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const BASE_URL: &str = "https://opencode.ai";
const SERVER_URL: &str = "https://opencode.ai/_server";
const WORKSPACES_SERVER_ID: &str =
    "def39973159c7f0483d8793a822b8dbb10d067e12c65455fcb4608459ba0234f";
const SUBSCRIPTION_SERVER_ID: &str =
    "7abeebee372f304e050aaaf92be863f4a86490e382f8c79db68fd94040d691b4";

const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

pub struct OpenCodeProvider;

impl Provider for OpenCodeProvider {
    fn id(&self) -> ProviderId {
        ProviderId::OpenCode
    }

    fn display_name(&self) -> &'static str {
        "OpenCode"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Web => {}
            _ => {
                return Err(provider_error(
                    "OpenCode supports Auto/Web source modes only.",
                ));
            }
        }

        let imported = crate::browser_cookies::resolve(
            context.provider_config.cookie_source.as_ref(),
            context.provider_config.cookie_header.as_deref(),
            &["opencode.ai", "app.opencode.ai"],
            &["auth", "__Host-auth", "__Host-console_session"],
            context.now.unix_timestamp(),
        )
        .map_err(|error| provider_error(&format!("OpenCode browser cookies: {error:?}")))?;
        let cookie_header = request_cookie_header(&imported)
            .ok_or_else(|| provider_error("OpenCode session cookie missing."))?;

        if cookie_header.trim().is_empty() {
            return Err(provider_error(
                "OpenCode cookie header missing. Paste a Cookie header from opencode.ai.",
            ));
        }

        if cookie_header
            .split(';')
            .any(|cookie| cookie.trim().starts_with("__Host-console_session="))
        {
            return fetch_console(
                &cookie_header,
                context.provider_config.workspace_id.as_deref(),
                context.now,
            );
        }

        let workspace_id = if let Some(raw) = context.provider_config.workspace_id.as_ref() {
            normalize_workspace_id(raw)
        } else {
            None
        };

        let workspace_id = if let Some(workspace_id) = workspace_id {
            workspace_id
        } else {
            fetch_workspace_id(&cookie_header)?
        };

        let subscription_text = fetch_subscription_text(&cookie_header, &workspace_id)?;
        let usage = parse_subscription(&subscription_text, context.now)?;

        Ok(ProviderPayload {
            provider: ProviderId::OpenCode.to_string(),
            account: None,
            version: None,
            source: "web".to_string(),
            status: None,
            usage: Some(usage),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

// Mirrors OpenCodeWebCookieSupport.requestCookieHeader and CookieHeaderNormalizer.
fn request_cookie_header(raw: &str) -> Option<String> {
    let mut header = raw.trim().to_string();
    for pattern in [
        r"(?i)-H\s*'Cookie:\s*([^']+)'",
        r#"(?i)-H\s*"Cookie:\s*([^"]+)""#,
        r"(?i)\bcookie:\s*'([^']+)'",
        r#"(?i)\bcookie:\s*"([^"]+)""#,
        r"(?i)\bcookie:\s*([^\r\n]+)",
        r"(?i)(?:^|\s)(?:--cookie|-b)\s*'([^']+)'",
        r#"(?i)(?:^|\s)(?:--cookie|-b)\s*"([^"]+)""#,
        r"(?i)(?:^|\s)-b([^\s=]+=[^\s]+)",
        r"(?i)(?:^|\s)(?:--cookie|-b)\s+([^\s]+)",
    ] {
        if let Some(value) = Regex::new(pattern)
            .ok()?
            .captures(raw)
            .and_then(|captures| captures.get(1))
        {
            header = value.as_str().trim().to_string();
            break;
        }
    }
    let header = header.trim();
    let header = if (header.starts_with('\"') && header.ends_with('\"'))
        || (header.starts_with('\'') && header.ends_with('\''))
    {
        header.get(1..header.len().saturating_sub(1))?
    } else {
        header
    };
    let pairs: Vec<_> = header
        .split(';')
        .filter_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            let name = name.trim();
            matches!(name, "auth" | "__Host-auth" | "__Host-console_session")
                .then(|| format!("{name}={}", value.trim()))
        })
        .collect();
    (!pairs.is_empty()).then(|| pairs.join("; "))
}

fn fetch_workspace_id(cookie_header: &str) -> Result<String, ProviderErrorPayload> {
    let text = fetch_server_text(
        ServerRequest {
            server_id: WORKSPACES_SERVER_ID,
            args: None,
            method: "GET",
            referer: BASE_URL,
        },
        cookie_header,
    )?;

    if looks_signed_out(&text) {
        return Err(provider_error(
            "OpenCode session cookie is invalid or expired.",
        ));
    }

    let mut ids = parse_workspace_ids(&text);
    if ids.is_empty() {
        ids = parse_workspace_ids_from_json(&text);
    }

    if ids.is_empty() {
        let fallback = fetch_server_text(
            ServerRequest {
                server_id: WORKSPACES_SERVER_ID,
                args: Some(vec![]),
                method: "POST",
                referer: BASE_URL,
            },
            cookie_header,
        )?;
        if looks_signed_out(&fallback) {
            return Err(provider_error(
                "OpenCode session cookie is invalid or expired.",
            ));
        }
        ids = parse_workspace_ids(&fallback);
        if ids.is_empty() {
            ids = parse_workspace_ids_from_json(&fallback);
        }
    }

    ids.into_iter()
        .next()
        .ok_or_else(|| provider_error("Missing OpenCode workspace id."))
}

fn fetch_subscription_text(
    cookie_header: &str,
    workspace_id: &str,
) -> Result<String, ProviderErrorPayload> {
    let referer = format!("{BASE_URL}/workspace/{workspace_id}/billing");
    let text = fetch_server_text(
        ServerRequest {
            server_id: SUBSCRIPTION_SERVER_ID,
            args: Some(vec![Value::String(workspace_id.to_string())]),
            method: "POST",
            referer: &referer,
        },
        cookie_header,
    )?;

    if looks_signed_out(&text) {
        return Err(provider_error(
            "OpenCode session cookie is invalid or expired.",
        ));
    }

    Ok(text)
}

fn parse_subscription(
    text: &str,
    now: OffsetDateTime,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    if let Some(snapshot) = parse_subscription_json(text, now) {
        return Ok(snapshot.to_usage_snapshot(now));
    }

    let rolling_percent = extract_double(
        r"rollingUsage[^}]*?usagePercent\s*:\s*([0-9]+(?:\.[0-9]+)?)",
        text,
    )
    .ok_or_else(|| provider_error("Missing OpenCode rolling usage percent."))?;
    let rolling_reset = extract_int(r"rollingUsage[^}]*?resetInSec\s*:\s*([0-9]+)", text)
        .ok_or_else(|| provider_error("Missing OpenCode rolling reset."))?;

    let weekly_percent = extract_double(
        r"weeklyUsage[^}]*?usagePercent\s*:\s*([0-9]+(?:\.[0-9]+)?)",
        text,
    )
    .ok_or_else(|| provider_error("Missing OpenCode weekly usage percent."))?;
    let weekly_reset = extract_int(r"weeklyUsage[^}]*?resetInSec\s*:\s*([0-9]+)", text)
        .ok_or_else(|| provider_error("Missing OpenCode weekly reset."))?;

    let snapshot = OpenCodeUsageSnapshot {
        rolling_usage_percent: rolling_percent,
        weekly_usage_percent: weekly_percent,
        rolling_reset_in_sec: Some(rolling_reset),
        weekly_reset_in_sec: Some(weekly_reset),
        rolling_reset_at: None,
        weekly_reset_at: None,
    };

    Ok(snapshot.to_usage_snapshot(now))
}

#[derive(Debug, Clone)]
struct OpenCodeUsageSnapshot {
    rolling_usage_percent: f64,
    weekly_usage_percent: f64,
    rolling_reset_in_sec: Option<i64>,
    weekly_reset_in_sec: Option<i64>,
    rolling_reset_at: Option<OffsetDateTime>,
    weekly_reset_at: Option<OffsetDateTime>,
}

impl OpenCodeUsageSnapshot {
    fn to_usage_snapshot(&self, now: OffsetDateTime) -> UsageSnapshot {
        let primary = RateWindow {
            next_regen_percent: None,
            used_percent: clamp_percent(self.rolling_usage_percent),
            window_minutes: None,
            resets_at: self.rolling_reset_at.or_else(|| {
                self.rolling_reset_in_sec
                    .map(|sec| now + Duration::seconds(sec))
            }),
            reset_description: None,
        };

        let secondary = RateWindow {
            next_regen_percent: None,
            used_percent: clamp_percent(self.weekly_usage_percent),
            window_minutes: None,
            resets_at: self.weekly_reset_at.or_else(|| {
                self.weekly_reset_in_sec
                    .map(|sec| now + Duration::seconds(sec))
            }),
            reset_description: None,
        };

        let identity = ProviderIdentitySnapshot {
            provider_id: Some(ProviderId::OpenCode.to_string()),
            account_email: None,
            account_organization: None,
            login_method: Some("OpenCode".to_string()),
        };

        UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            extra_rate_windows: None,
            primary: Some(primary),
            secondary: Some(secondary),
            tertiary: None,
            provider_cost: None,
            updated_at: now,
            identity: Some(identity),
        }
    }
}

struct ServerRequest<'a> {
    server_id: &'a str,
    args: Option<Vec<Value>>,
    method: &'a str,
    referer: &'a str,
}

fn fetch_server_text(
    request: ServerRequest<'_>,
    cookie_header: &str,
) -> Result<String, ProviderErrorPayload> {
    let url = server_request_url(request.server_id, request.args.as_ref(), request.method);

    let mut builder = if request.method.eq_ignore_ascii_case("GET") {
        ureq::get(&url)
    } else {
        ureq::post(SERVER_URL)
    };

    builder = builder
        .timeout(std::time::Duration::from_secs(30))
        .set("Cookie", cookie_header)
        .set("X-Server-Id", request.server_id)
        .set(
            "X-Server-Instance",
            &format!("server-fn:{}", Uuid::new_v4()),
        )
        .set("User-Agent", USER_AGENT)
        .set("Origin", BASE_URL)
        .set("Referer", request.referer)
        .set(
            "Accept",
            "text/javascript, application/json;q=0.9, */*;q=0.8",
        );

    if !request.method.eq_ignore_ascii_case("GET")
        && let Some(args) = request.args
    {
        builder = builder.set("Content-Type", "application/json");
        let response = builder.send_json(Value::Array(args));
        return handle_server_response(response);
    }

    handle_server_response(builder.call())
}

fn handle_server_response(
    response: Result<ureq::Response, ureq::Error>,
) -> Result<String, ProviderErrorPayload> {
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            if code == 401 || code == 403 || looks_signed_out(&body) {
                return Err(provider_error(
                    "OpenCode session cookie is invalid or expired.",
                ));
            }
            return Err(provider_error(&format!("OpenCode API error (HTTP {code})")));
        }
        Err(error) => {
            return Err(provider_error(&format!("OpenCode network error: {error}")));
        }
    };

    response
        .into_string()
        .map_err(|error| provider_error(&format!("OpenCode response invalid: {error}")))
}

fn server_request_url(server_id: &str, _args: Option<&Vec<Value>>, method: &str) -> String {
    if !method.eq_ignore_ascii_case("GET") {
        return SERVER_URL.to_string();
    }

    format!("{SERVER_URL}?id={server_id}")
}

fn parse_workspace_ids(text: &str) -> Vec<String> {
    let Some(regex) = Regex::new("id\\s*:\\s*\\\"(wrk_[^\\\"]+)\\\"").ok() else {
        return Vec::new();
    };
    regex
        .captures_iter(text)
        .filter_map(|captures| captures.get(1).map(|value| value.as_str().to_string()))
        .collect()
}

fn parse_workspace_ids_from_json(text: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    collect_workspace_ids(&value, &mut ids);
    ids
}

fn collect_workspace_ids(value: &Value, ids: &mut Vec<String>) {
    match value {
        Value::String(value) => {
            if value.starts_with("wrk_") && !ids.contains(value) {
                ids.push(value.clone());
            }
        }
        Value::Array(values) => {
            for entry in values {
                collect_workspace_ids(entry, ids);
            }
        }
        Value::Object(map) => {
            for value in map.values() {
                collect_workspace_ids(value, ids);
            }
        }
        _ => {}
    }
}

fn parse_subscription_json(text: &str, now: OffsetDateTime) -> Option<OpenCodeUsageSnapshot> {
    let value: Value = serde_json::from_str(text).ok()?;
    parse_usage_json(&value, now)
}

fn parse_usage_json(value: &Value, now: OffsetDateTime) -> Option<OpenCodeUsageSnapshot> {
    if let Some(snapshot) = parse_usage_dictionary(value) {
        return Some(snapshot);
    }

    if let Value::Object(map) = value {
        for key in ["data", "result", "usage", "billing", "payload"] {
            if let Some(nested) = map.get(key)
                && let Some(snapshot) = parse_usage_dictionary(nested)
            {
                return Some(snapshot);
            }
        }
        if let Some(snapshot) = parse_usage_nested(map, 0) {
            return Some(snapshot);
        }
    }

    parse_usage_from_candidates(value, now)
}

fn parse_usage_dictionary(value: &Value) -> Option<OpenCodeUsageSnapshot> {
    let Value::Object(map) = value else {
        return None;
    };
    if let Some(usage) = map.get("usage")
        && let Some(snapshot) = parse_usage_dictionary(usage)
    {
        return Some(snapshot);
    }

    let rolling = find_window(
        map,
        &[
            "rollingUsage",
            "rolling",
            "rolling_usage",
            "rollingWindow",
            "rolling_window",
        ],
    );
    let weekly = find_window(
        map,
        &[
            "weeklyUsage",
            "weekly",
            "weekly_usage",
            "weeklyWindow",
            "weekly_window",
        ],
    );

    match (rolling, weekly) {
        (Some(rolling), Some(weekly)) => build_snapshot(&rolling, &weekly),
        _ => None,
    }
}

#[derive(Clone)]
struct WindowCandidate {
    id: usize,
    percent: f64,
    reset_in_sec: i64,
    path_lower: String,
}

fn parse_usage_from_candidates(
    value: &Value,
    now: OffsetDateTime,
) -> Option<OpenCodeUsageSnapshot> {
    let mut candidates = Vec::new();
    collect_window_candidates(value, now, &mut Vec::new(), &mut candidates);

    if candidates.is_empty() {
        return None;
    }

    let rolling_candidates: Vec<_> = candidates
        .iter()
        .filter(|candidate| {
            candidate.path_lower.contains("rolling")
                || candidate.path_lower.contains("hour")
                || candidate.path_lower.contains("5h")
                || candidate.path_lower.contains("5-hour")
        })
        .cloned()
        .collect();

    let weekly_candidates: Vec<_> = candidates
        .iter()
        .filter(|candidate| {
            candidate.path_lower.contains("weekly") || candidate.path_lower.contains("week")
        })
        .cloned()
        .collect();

    let rolling = pick_candidate(&rolling_candidates, &candidates, true, None)?;
    let weekly = pick_candidate(&weekly_candidates, &candidates, false, Some(rolling.id))?;

    Some(OpenCodeUsageSnapshot {
        rolling_usage_percent: rolling.percent,
        weekly_usage_percent: weekly.percent,
        rolling_reset_in_sec: Some(rolling.reset_in_sec),
        weekly_reset_in_sec: Some(weekly.reset_in_sec),
        rolling_reset_at: None,
        weekly_reset_at: None,
    })
}

fn collect_window_candidates(
    value: &Value,
    now: OffsetDateTime,
    path: &mut Vec<String>,
    out: &mut Vec<WindowCandidate>,
) {
    match value {
        Value::Object(map) => {
            if let Some(window) = parse_window(map, now) {
                let path_lower = path.join(".").to_lowercase();
                let id = out.len();
                out.push(WindowCandidate {
                    id,
                    percent: window.0,
                    reset_in_sec: window.1,
                    path_lower,
                });
            }
            for (key, value) in map {
                path.push(key.clone());
                collect_window_candidates(value, now, path, out);
                path.pop();
            }
        }
        Value::Array(values) => {
            for (index, value) in values.iter().enumerate() {
                path.push(format!("[{index}]"));
                collect_window_candidates(value, now, path, out);
                path.pop();
            }
        }
        _ => {}
    }
}

fn pick_candidate(
    preferred: &[WindowCandidate],
    fallback: &[WindowCandidate],
    pick_shorter: bool,
    excluding: Option<usize>,
) -> Option<WindowCandidate> {
    let preferred_filtered: Vec<_> = preferred
        .iter()
        .filter(|candidate| Some(candidate.id) != excluding)
        .cloned()
        .collect();
    if let Some(candidate) = pick_candidate_from(&preferred_filtered, pick_shorter) {
        return Some(candidate);
    }

    let fallback_filtered: Vec<_> = fallback
        .iter()
        .filter(|candidate| Some(candidate.id) != excluding)
        .cloned()
        .collect();
    pick_candidate_from(&fallback_filtered, pick_shorter)
}

fn pick_candidate_from(
    candidates: &[WindowCandidate],
    pick_shorter: bool,
) -> Option<WindowCandidate> {
    let mut best: Option<WindowCandidate> = None;
    for candidate in candidates {
        let replace = match &best {
            None => true,
            Some(current) => {
                if pick_shorter {
                    if candidate.reset_in_sec == current.reset_in_sec {
                        candidate.percent > current.percent
                    } else {
                        candidate.reset_in_sec < current.reset_in_sec
                    }
                } else if candidate.reset_in_sec == current.reset_in_sec {
                    candidate.percent > current.percent
                } else {
                    candidate.reset_in_sec > current.reset_in_sec
                }
            }
        };
        if replace {
            best = Some(candidate.clone());
        }
    }
    best
}

fn parse_window(map: &serde_json::Map<String, Value>, now: OffsetDateTime) -> Option<(f64, i64)> {
    let percent = value_from_keys(
        map,
        &[
            "usagePercent",
            "usedPercent",
            "percentUsed",
            "percent",
            "usage_percent",
            "used_percent",
            "utilization",
            "utilizationPercent",
            "utilization_percent",
            "usage",
        ],
    )
    .and_then(number_from_value);

    let resolved_percent = if let Some(percent) = percent {
        if (0.0..=1.0).contains(&percent) {
            percent * 100.0
        } else {
            percent
        }
    } else {
        let used = value_from_keys(map, &["used", "usage", "consumed", "count", "usedTokens"])
            .and_then(number_from_value);
        let limit = value_from_keys(
            map,
            &["limit", "total", "quota", "max", "cap", "tokenLimit"],
        )
        .and_then(number_from_value);
        let (used, limit) = (used?, limit?);
        if limit <= 0.0 {
            return None;
        }
        used / limit * 100.0
    };
    let resolved_percent = clamp_percent(resolved_percent);

    let reset_in_sec = value_from_keys(
        map,
        &[
            "resetInSec",
            "resetInSeconds",
            "resetSeconds",
            "reset_sec",
            "reset_in_sec",
            "resetsInSec",
            "resetsInSeconds",
            "resetIn",
            "resetSec",
        ],
    )
    .and_then(integer_from_value)
    .or_else(|| {
        let reset_at = value_from_keys(
            map,
            &[
                "resetAt",
                "resetsAt",
                "reset_at",
                "resets_at",
                "nextReset",
                "next_reset",
                "renewAt",
                "renew_at",
            ],
        )?;
        parse_date_value(reset_at).map(|date| (date - now).whole_seconds().max(0))
    })
    .unwrap_or(0);

    Some((resolved_percent, reset_in_sec))
}

fn value_from_keys<'a>(
    map: &'a serde_json::Map<String, Value>,
    keys: &[&str],
) -> Option<&'a Value> {
    for key in keys {
        if let Some(value) = map.get(*key) {
            return Some(value);
        }
    }
    None
}

fn number_from_value(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(raw) => raw.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn integer_from_value(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64)),
        Value::String(raw) => raw.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_date_value(value: &Value) -> Option<OffsetDateTime> {
    match value {
        Value::Number(number) => {
            let raw = number.as_f64()?;
            if raw > 1_000_000_000_000.0 {
                return OffsetDateTime::from_unix_timestamp((raw / 1000.0) as i64).ok();
            }
            if raw > 1_000_000_000.0 {
                return OffsetDateTime::from_unix_timestamp(raw as i64).ok();
            }
            None
        }
        Value::String(raw) => {
            let trimmed = raw.trim();
            if let Ok(number) = trimmed.parse::<f64>() {
                let value = Value::Number(serde_json::Number::from_f64(number)?);
                return parse_date_value(&value);
            }
            OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339).ok()
        }
        _ => None,
    }
}

fn parse_usage_nested(
    map: &serde_json::Map<String, Value>,
    depth: usize,
) -> Option<OpenCodeUsageSnapshot> {
    if depth > 3 {
        return None;
    }

    let mut rolling = None;
    let mut weekly = None;

    for (key, value) in map {
        if let Value::Object(_) = value {
            let lower = key.to_lowercase();
            if lower.contains("rolling") {
                rolling = Some(value.clone());
            } else if lower.contains("weekly") || lower.contains("week") {
                weekly = Some(value.clone());
            }
        }
    }

    if let (Some(rolling), Some(weekly)) = (rolling, weekly)
        && let Some(snapshot) = build_snapshot(&rolling, &weekly)
    {
        return Some(snapshot);
    }

    for value in map.values() {
        if let Value::Object(nested) = value
            && let Some(snapshot) = parse_usage_nested(nested, depth + 1)
        {
            return Some(snapshot);
        }
    }

    None
}

fn find_window(map: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<Value> {
    for key in keys {
        if let Some(value) = map.get(*key)
            && value.is_object()
        {
            return Some(value.clone());
        }
    }
    None
}

fn build_snapshot(rolling: &Value, weekly: &Value) -> Option<OpenCodeUsageSnapshot> {
    let rolling_percent = extract_percent(rolling)?;
    let weekly_percent = extract_percent(weekly)?;
    let rolling_reset_in_sec = extract_reset_seconds(rolling);
    let weekly_reset_in_sec = extract_reset_seconds(weekly);
    let rolling_reset_at = extract_reset_at(rolling);
    let weekly_reset_at = extract_reset_at(weekly);

    Some(OpenCodeUsageSnapshot {
        rolling_usage_percent: rolling_percent,
        weekly_usage_percent: weekly_percent,
        rolling_reset_in_sec,
        weekly_reset_in_sec,
        rolling_reset_at,
        weekly_reset_at,
    })
}

fn extract_percent(value: &Value) -> Option<f64> {
    let Value::Object(map) = value else {
        return None;
    };
    let keys = [
        "usagePercent",
        "usedPercent",
        "percentUsed",
        "percent",
        "usage_percent",
        "used_percent",
        "utilization",
        "utilizationPercent",
        "utilization_percent",
        "usage",
    ];
    for key in keys {
        if let Some(value) = map.get(key)
            && let Some(percent) = value
                .as_f64()
                .or_else(|| value.as_i64().map(|value| value as f64))
        {
            return Some(if percent <= 1.0 {
                percent * 100.0
            } else {
                percent
            });
        }
    }
    None
}

fn extract_reset_seconds(value: &Value) -> Option<i64> {
    let Value::Object(map) = value else {
        return None;
    };
    let keys = [
        "resetInSec",
        "resetInSeconds",
        "resetSeconds",
        "reset_sec",
        "reset_in_sec",
        "resetsInSec",
        "resetsInSeconds",
        "resetIn",
        "resetSec",
    ];
    for key in keys {
        if let Some(value) = map.get(key)
            && let Some(seconds) = value
                .as_i64()
                .or_else(|| value.as_f64().map(|value| value as i64))
        {
            return Some(seconds);
        }
    }
    None
}

fn extract_reset_at(value: &Value) -> Option<OffsetDateTime> {
    let Value::Object(map) = value else {
        return None;
    };
    let keys = [
        "resetAt",
        "resetsAt",
        "reset_at",
        "resets_at",
        "nextReset",
        "next_reset",
        "renewAt",
        "renew_at",
    ];
    for key in keys {
        if let Some(value) = map.get(key)
            && let Some(raw) = value.as_str()
            && let Ok(parsed) =
                OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
        {
            return Some(parsed);
        }
    }
    None
}

fn extract_double(pattern: &str, text: &str) -> Option<f64> {
    let regex = Regex::new(pattern).ok()?;
    let captures = regex.captures(text)?;
    captures
        .get(1)
        .and_then(|value| value.as_str().parse::<f64>().ok())
}

fn extract_int(pattern: &str, text: &str) -> Option<i64> {
    let regex = Regex::new(pattern).ok()?;
    let captures = regex.captures(text)?;
    captures
        .get(1)
        .and_then(|value| value.as_str().parse::<i64>().ok())
}

fn looks_signed_out(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("sign in") || lower.contains("log in") || lower.contains("/login")
}

fn normalize_workspace_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("wrk_") && trimmed.len() > 4 {
        return Some(trimmed.to_string());
    }
    if let Some(index) = trimmed.find("/workspace/") {
        let tail = &trimmed[index + "/workspace/".len()..];
        let candidate = tail.split('/').next().unwrap_or("");
        if candidate.starts_with("wrk_") && candidate.len() > 4 {
            return Some(candidate.to_string());
        }
    }
    if let Some(match_str) = Regex::new(r"wrk_[A-Za-z0-9]+").ok().and_then(|regex| {
        regex
            .find(trimmed)
            .map(|match_| match_.as_str().to_string())
    }) {
        return Some(match_str);
    }
    None
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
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

fn console_json(
    path: &str,
    cookie: &str,
    workspace: Option<&str>,
) -> Result<Value, ProviderErrorPayload> {
    let mut request = ureq::get(&format!("{BASE_URL}/console/api/{path}"))
        .timeout(std::time::Duration::from_secs(30))
        .set("Cookie", cookie)
        .set("Accept", "application/json");
    if let Some(workspace) = workspace {
        request = request.set("x-org-id", workspace);
    }
    let response = request.call().map_err(|error| match error {
        ureq::Error::Status(status, _) => {
            provider_error(&format!("OpenCode Console HTTP {status}"))
        }
        _ => provider_error("OpenCode Console network request failed."),
    })?;
    response
        .into_json()
        .map_err(|_| provider_error("Invalid OpenCode Console JSON."))
}

fn fetch_console(
    cookie: &str,
    workspace: Option<&str>,
    now: OffsetDateTime,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    let valid_id = |id: &str| {
        (id.starts_with("wrk_") || id.starts_with("org_"))
            && id.len() > 4
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    };
    let workspace = match workspace {
        Some(id) if valid_id(id.trim()) => id.trim().to_string(),
        Some(_) => {
            return Err(provider_error(
                "Invalid OpenCode Console workspace override.",
            ));
        }
        None => console_json("orgs", cookie, None)?
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .filter_map(|row| row.get("id").and_then(Value::as_str))
                    .find(|id| valid_id(id))
            })
            .map(str::to_string)
            .ok_or_else(|| provider_error("Missing OpenCode Console workspace."))?,
    };
    let status = console_json("go/status", cookie, Some(&workspace))?;
    let usage = if status.is_null() || status.get("access").is_some_and(Value::is_null) {
        let organization = console_json("orgs/current", cookie, Some(&workspace))?;
        if organization
            .get("hasGoSubscription")
            .and_then(Value::as_bool)
            != Some(false)
        {
            return Err(provider_error("Console subscription usage is unavailable."));
        }
        let billing = console_json("billing/status", cookie, Some(&workspace))?;
        if billing.get("mode").and_then(Value::as_str) != Some("pay-as-you-go") {
            return Err(provider_error(
                "No supported Console pay-as-you-go billing is available.",
            ));
        }
        let summary = console_json("usage/summary?range=30d", cookie, Some(&workspace))?;
        let _spend = console_summary(&summary)?;
        return Err(provider_error(
            "Console PAYG usage requires an optional-limit cost snapshot, which is not yet supported.",
        ));
    } else {
        console_quota(&status, now)?
    };
    Ok(ProviderPayload {
        provider: ProviderId::OpenCode.to_string(),
        account: None,
        version: None,
        source: "web".into(),
        status: None,
        usage: Some(usage),
        credits: None,
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: None,
    })
}

fn console_summary(value: &Value) -> Result<f64, ProviderErrorPayload> {
    let value = value
        .get("totalCostMicroCents")
        .ok_or_else(|| provider_error("Invalid Console usage summary."))?;
    let number = match value {
        Value::String(raw) if !raw.is_empty() && raw.bytes().all(|byte| byte.is_ascii_digit()) => {
            raw.parse::<f64>().ok()
        }
        Value::Number(number) => number.as_u64().map(|number| number as f64),
        _ => None,
    }
    .filter(|number| number.is_finite())
    .ok_or_else(|| provider_error("Invalid Console usage summary."))?;
    Ok(number / 100_000_000.0)
}

fn console_quota(
    value: &Value,
    now: OffsetDateTime,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let access = &value["access"];
    let meters = &access["meters"];
    let meter =
        |name: &str, minutes: Option<i64>| -> Result<Option<RateWindow>, ProviderErrorPayload> {
            let Some(value) = meters.get(name).filter(|value| !value.is_null()) else {
                return Ok(None);
            };
            let used = value.get("usedMicroCents").and_then(number_from_value);
            let limit = value.get("limitMicroCents").and_then(number_from_value);
            let (Some(used), Some(limit)) = (used, limit) else {
                return Err(provider_error("Invalid Console usage meter."));
            };
            if !used.is_finite() || !limit.is_finite() || used < 0.0 || limit <= 0.0 {
                return Err(provider_error("Invalid Console usage meter."));
            }
            Ok(Some(RateWindow {
                next_regen_percent: None,
                used_percent: (used / limit * 100.0).clamp(0.0, 100.0),
                window_minutes: minutes,
                resets_at: value
                    .get("resetsAt")
                    .and_then(parse_date_value)
                    .or_else(|| {
                        if name == "month" {
                            access.get("endsAt").and_then(parse_date_value)
                        } else {
                            None
                        }
                    }),
                reset_description: None,
            }))
        };
    let primary = meter("fiveHour", Some(300))?
        .ok_or_else(|| provider_error("Missing Console five-hour usage."))?;
    Ok(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        primary: Some(primary),
        secondary: meter("week", Some(10080))?,
        tertiary: meter("month", None)?,
        extra_rate_windows: None,
        provider_cost: None,
        updated_at: now,
        identity: Some(ProviderIdentitySnapshot {
            provider_id: Some("opencode".into()),
            account_email: None,
            account_organization: None,
            login_method: Some("OpenCode".into()),
        }),
    })
}

#[cfg(test)]
mod console_tests {
    use super::*;
    #[test]
    fn summary_requires_unsigned_microcents() {
        assert_eq!(
            console_summary(&serde_json::json!({"totalCostMicroCents":"125000000"}))
                .expect("summary"),
            1.25
        );
        for invalid in [
            serde_json::json!(-1),
            serde_json::json!(1.5),
            serde_json::json!("1e8"),
            serde_json::json!(true),
        ] {
            assert!(console_summary(&serde_json::json!({"totalCostMicroCents": invalid})).is_err());
        }
    }
    #[test]
    fn console_windows_preserve_missing_week_and_month_renewal() {
        let snapshot = console_quota(&serde_json::json!({"access":{"endsAt":"2026-12-01T00:00:00Z", "meters":{
            "fiveHour":{"usedMicroCents":25,"limitMicroCents":100},"month":{"usedMicroCents":90,"limitMicroCents":100}}}}), OffsetDateTime::UNIX_EPOCH).expect("quota");
        assert_eq!(snapshot.primary.expect("primary").used_percent, 25.0);
        assert!(snapshot.secondary.is_none());
        assert!(snapshot.tertiary.expect("month").resets_at.is_some());
        assert!(
            console_quota(
                &serde_json::json!({"access":null}),
                OffsetDateTime::UNIX_EPOCH
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod cookie_discovery_tests {
    use super::request_cookie_header;

    #[test]
    fn explicit_cookie_filters_tracking_and_preserves_session_values() {
        assert_eq!(
            request_cookie_header(
                "Cookie: tracking=discard; auth=a=b; __Host-console_session=console"
            ),
            Some("auth=a=b; __Host-console_session=console".into())
        );
        assert_eq!(
            request_cookie_header("curl example -H 'Cookie: __Host-auth=fixture; tracking=no'"),
            Some("__Host-auth=fixture".into())
        );
        assert_eq!(
            request_cookie_header("--cookie 'auth=fixture'"),
            Some("auth=fixture".into())
        );
        assert_eq!(request_cookie_header("tracking=only"), None);
        assert_eq!(request_cookie_header(""), None);
    }
}

#[cfg(test)]
mod provider_data_state_tests {
    use super::*;

    #[test]
    fn computed_small_percent_is_not_scaled_as_a_fraction() {
        let usage = parse_subscription(
            r#"{"rolling":{"used":1,"limit":100},"weekly":{"used":0.5,"limit":100}}"#,
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("counter fixture");
        assert_eq!(usage.primary.expect("rolling").used_percent, 1.0);
        assert_eq!(usage.secondary.expect("weekly").used_percent, 0.5);
    }

    #[test]
    fn explicit_percent_fraction_compatibility_is_retained() {
        let usage = parse_subscription(
            r#"{"rolling":{"usagePercent":0.25},"weekly":{"usagePercent":0}}"#,
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("fraction fixture");
        assert_eq!(usage.primary.expect("rolling").used_percent, 25.0);
        assert_eq!(usage.secondary.expect("weekly").used_percent, 0.0);
    }
}
