use crate::config::ProviderSourceMode;
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use crate::token_storage::{SecureTokenStorage, accounts};

use super::{Provider, ProviderFetchContext};
use serde::Deserialize;
use time::OffsetDateTime;

pub fn copilot_api_url(enterprise_host: Option<&str>, path: &str) -> Result<String, String> {
    let raw = enterprise_host.unwrap_or("github.com").trim();
    let raw = if raw.is_empty() { "github.com" } else { raw };
    let host = raw
        .split_once("://")
        .map_or(raw, |(_, host)| host)
        .split('/')
        .next()
        .unwrap_or("github.com")
        .trim_matches('.')
        .to_lowercase();
    if host.contains('@')
        || host.contains('?')
        || host.contains('#')
        || host.chars().any(char::is_whitespace)
    {
        return Err("Invalid Copilot enterprise host".into());
    }
    let host = host.strip_suffix(":443").unwrap_or(&host);
    let host = if host.starts_with("api.") {
        host.to_string()
    } else {
        format!("api.{host}")
    };
    Ok(format!("https://{host}{path}"))
}

// Device flow constants – used by the public device flow API below.
const DEVICE_CODE_URL: &str = "https://github.com/login/device/code";
const ACCESS_TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const VSCODE_CLIENT_ID: &str = "Iv1.b507a08c87ecfe98";

pub struct CopilotProvider;

impl Provider for CopilotProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Copilot
    }

    fn display_name(&self) -> &'static str {
        "Copilot"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Api => {}
            _ => {
                return Err(provider_error(
                    "Copilot only supports API access (Auto or Api mode).",
                ));
            }
        }

        let token = resolve_token(&context.provider_config.api_key)?;

        let usage_response = fetch_copilot_usage_for_host(
            &token,
            context.provider_config.enterprise_host.as_deref(),
        )
        .map_err(|error| ProviderErrorPayload {
            retry_after_seconds: None,
            code: 1,
            message: error,
            kind: Some("provider".to_string()),
        })?;

        if usage_response.access_type_sku == "subscription_ended" {
            return Err(provider_error("Copilot subscription ended"));
        }
        let mut usage_snapshot = build_usage_snapshot(&usage_response, context.now);
        if let Some(cookie) = budget_cookie(context) {
            let identity =
                fetch_copilot_identity(&token, context.provider_config.enterprise_host.as_deref())
                    .map_err(|error| provider_error(&error))?;
            usage_snapshot.extra_rate_windows = Some(
                fetch_copilot_budgets(cookie, &identity).map_err(|error| provider_error(&error))?,
            );
        }

        Ok(ProviderPayload {
            provider: ProviderId::Copilot.to_string(),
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

fn budget_cookie(context: &ProviderFetchContext) -> Option<&str> {
    context
        .provider_config
        .cookie_header
        .as_deref()
        .filter(|cookie| {
            !cookie.trim().is_empty()
                && context.provider_config.cookie_source
                    != Some(crate::config::ProviderCookieSource::Off)
        })
}

fn resolve_token(config_api_key: &Option<String>) -> Result<String, ProviderErrorPayload> {
    if let Some(config_token) = config_api_key {
        let token = clean_token(config_token);
        if !token.is_empty() {
            return Ok(token);
        }
    }

    if let Ok(env_token) = std::env::var("COPILOT_API_TOKEN") {
        let token = clean_token(&env_token);
        if !token.is_empty() {
            return Ok(token);
        }
    }

    let storage = SecureTokenStorage::default();
    if storage.is_available()
        && let Ok(stored_token) = storage.retrieve(accounts::COPILOT)
    {
        let token = clean_token(&stored_token);
        if !token.is_empty() {
            return Ok(token);
        }
    }

    Err(provider_error(
        "Copilot token missing. Set in config apiKey, COPILOT_API_TOKEN env var, or authenticate via device flow.",
    ))
}

/// Clean token by trimming whitespace and removing surrounding quotes.
/// Matches Swift ProviderTokenResolver.cleaned() behavior.
fn clean_token(raw: &str) -> String {
    let mut value = raw.trim();

    // Remove surrounding quotes (single or double)
    if ((value.starts_with('"') && value.ends_with('"'))
        || (value.starts_with('\'') && value.ends_with('\'')))
        && value.len() >= 2
    {
        value = &value[1..value.len() - 1];
    }

    value.trim().to_string()
}

// ---------------------------------------------------------------------------
// Usage API
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct CopilotQuotaSnapshot {
    #[serde(default, deserialize_with = "decode_number")]
    percent_remaining: Option<f64>,
    #[serde(default)]
    unlimited: bool,
    #[allow(dead_code)]
    #[serde(default, deserialize_with = "decode_number")]
    entitlement: Option<f64>,
    #[allow(dead_code)]
    #[serde(default, deserialize_with = "decode_number")]
    remaining: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct CopilotQuotaSnapshots {
    premium_interactions: Option<CopilotQuotaSnapshot>,
    chat: Option<CopilotQuotaSnapshot>,
}

#[derive(Debug, Deserialize)]
struct CopilotUsageResponse {
    #[serde(default)]
    quota_snapshots: CopilotQuotaSnapshots,
    #[serde(default)]
    copilot_plan: String,
    #[allow(dead_code)]
    #[serde(default)]
    quota_reset_date: String,
    #[serde(default)]
    access_type_sku: String,
    #[serde(default)]
    token_based_billing: bool,
}

fn decode_number<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<f64>, D::Error> {
    let value = serde_json::Value::deserialize(decoder)?;
    Ok(number(&value))
}

fn number(value: &serde_json::Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|value| value.is_finite())
}

fn parse_usage(value: serde_json::Value) -> Result<CopilotUsageResponse, String> {
    let mut response: CopilotUsageResponse =
        serde_json::from_value(value.clone()).map_err(|_| "Invalid Copilot usage response")?;
    for (slot, key) in [
        (
            &mut response.quota_snapshots.premium_interactions,
            "completions",
        ),
        (&mut response.quota_snapshots.chat, "chat"),
    ] {
        if slot
            .as_ref()
            .is_some_and(|quota| make_rate_window(quota, None).is_some())
        {
            continue;
        }
        if let Some((monthly, remaining)) = number(&value["monthly_quotas"][key])
            .filter(|v| *v > 0.0)
            .zip(number(&value["limited_user_quotas"][key]))
        {
            *slot = Some(CopilotQuotaSnapshot {
                entitlement: Some(monthly),
                remaining: Some(remaining.max(0.0)),
                percent_remaining: Some((remaining / monthly * 100.0).clamp(0.0, 100.0)),
                unlimited: false,
            });
        }
    }
    if response.access_type_sku == "subscription_ended" {
        return Err("Copilot subscription ended".into());
    }
    let quotas = [
        &response.quota_snapshots.premium_interactions,
        &response.quota_snapshots.chat,
    ];
    if !response.token_based_billing
        && !quotas
            .into_iter()
            .flatten()
            .any(|quota| quota.unlimited || make_rate_window(quota, None).is_some())
    {
        return Err("Copilot response contains no usable quota".into());
    }
    Ok(response)
}

pub fn fetch_copilot_identity(
    token: &str,
    enterprise_host: Option<&str>,
) -> Result<GitHubIdentity, String> {
    ureq::get(&copilot_api_url(enterprise_host, "/user")?)
        .timeout(std::time::Duration::from_secs(30))
        .set("Authorization", &format!("token {token}"))
        .set("Accept", "application/json")
        .call()
        .map_err(|_| "GitHub identity request failed")?
        .into_json()
        .map_err(|_| "Invalid GitHub identity response".into())
}

#[derive(Debug, Deserialize)]
pub struct GitHubIdentity {
    pub id: i64,
    pub login: String,
}

pub fn fetch_copilot_budgets(
    cookie: &str,
    identity: &GitHubIdentity,
) -> Result<Vec<crate::models::NamedRateWindow>, String> {
    let url = "https://github.com/settings/billing/budgets";
    let html = ureq::get(url)
        .timeout(std::time::Duration::from_secs(30))
        .set("Cookie", cookie)
        .set("Accept", "text/html")
        .call()
        .map_err(|_| "Copilot budget session request failed")?
        .into_string()
        .map_err(|_| "Invalid budget page")?;
    let metadata = budget_metadata(&html)?;
    if metadata.0.as_deref() != Some(identity.id.to_string().as_str()) {
        return Err("Copilot budget cookie does not match the API account".into());
    }
    let mut windows = Vec::new();
    for page in 1..=20 {
        let mut request = ureq::get(&format!("{url}?page={page}&page_size=10&scope=customer"))
            .timeout(std::time::Duration::from_secs(30))
            .set("Cookie", cookie)
            .set("Accept", "application/json")
            .set("Referer", url)
            .set("X-Requested-With", "XMLHttpRequest")
            .set("GitHub-Verified-Fetch", "true");
        if let Some(nonce) = &metadata.1 {
            request = request.set("X-Fetch-Nonce", nonce);
        }
        let value = request
            .call()
            .map_err(|_| "Copilot budget request failed")?
            .into_json()
            .map_err(|_| "Invalid Copilot budget response")?;
        let (mut page_windows, more) = parse_budgets(value)?;
        windows.append(&mut page_windows);
        if !more {
            return Ok(windows);
        }
    }
    Err("Copilot budget pagination exceeded 20 pages".into())
}

fn budget_metadata(html: &str) -> Result<(Option<String>, Option<String>), String> {
    let tags = regex::Regex::new(r"(?i)<meta\b[^>]*>").map_err(|error| error.to_string())?;
    let attributes = regex::Regex::new(r#"(?i)(name|content)\s*=\s*["']([^"']*)["']"#)
        .map_err(|error| error.to_string())?;
    let mut id = None;
    let mut nonce = None;
    for tag in tags.find_iter(html) {
        let pairs: std::collections::HashMap<_, _> = attributes
            .captures_iter(tag.as_str())
            .map(|capture| (capture[1].to_lowercase(), capture[2].to_string()))
            .collect();
        match pairs.get("name").map(|name| name.to_lowercase()).as_deref() {
            Some("octolytics-actor-id" | "analytics-user-id" | "user-id") => {
                id = pairs.get("content").cloned()
            }
            Some("x-fetch-nonce") => nonce = pairs.get("content").cloned(),
            _ => {}
        }
    }
    Ok((id, nonce))
}

fn parse_budgets(
    mut value: serde_json::Value,
) -> Result<(Vec<crate::models::NamedRateWindow>, bool), String> {
    if let Some(payload) = value.get("payload") {
        value = payload.clone();
    }
    let budgets = value
        .get("budgets")
        .and_then(|value| value.as_array())
        .ok_or("Invalid Copilot budget list")?;
    let mut windows = Vec::new();
    for budget in budgets {
        let limit = [
            "budget_amount",
            "budgetAmount",
            "target_amount",
            "targetAmount",
            "spending_limit",
            "spendingLimit",
            "limit",
            "amount",
            "max",
        ]
        .iter()
        .find_map(|key| number(&budget[*key]));
        let selectors = [
            "budget_product_skus",
            "budgetProductSkus",
            "budget_product_sku",
            "budgetProductSku",
            "product_skus",
            "productSkus",
            "skus",
            "sku",
            "product",
            "product_name",
            "productName",
            "pricing_target_id",
            "pricingTargetId",
            "name",
            "budget_type",
            "budgetType",
        ];
        let copilot = selectors
            .iter()
            .filter_map(|key| budget.get(*key))
            .any(|value| {
                let text = value.to_string().to_lowercase();
                text.contains("copilot")
                    || text.contains("premium_request")
                    || text.contains("premium request")
            });
        let Some(limit) = limit.filter(|limit| *limit > 0.0 && copilot) else {
            continue;
        };
        let used = [
            "current_usage",
            "currentUsage",
            "current_amount",
            "currentAmount",
            "usage_amount",
            "usageAmount",
            "usage",
            "spent",
            "amount_used",
            "amountUsed",
        ]
        .iter()
        .find_map(|key| number(&budget[*key]));
        let id = budget
            .get("id")
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string())
            })
            .unwrap_or_else(|| windows.len().to_string());
        windows.push(crate::models::NamedRateWindow {
            id: format!("copilot-budget-{id}"),
            title: "Budget - Copilot".into(),
            usage_known: used.is_some(),
            window: RateWindow {
                next_regen_percent: None,
                used_percent: used
                    .map(|used| (used / limit * 100.0).clamp(0.0, 999.0))
                    .unwrap_or(0.0),
                window_minutes: None,
                resets_at: None,
                reset_description: None,
            },
        });
    }
    Ok((
        windows,
        value
            .get("hasNextPage")
            .or_else(|| value.get("has_next_page"))
            .and_then(|value| value.as_bool())
            .unwrap_or(false),
    ))
}

fn fetch_copilot_usage_for_host(
    token: &str,
    enterprise_host: Option<&str>,
) -> Result<CopilotUsageResponse, String> {
    let response = ureq::get(&copilot_api_url(enterprise_host, "/copilot_internal/user")?)
        .timeout(std::time::Duration::from_secs(30))
        .set("Authorization", &format!("token {token}"))
        .set("Accept", "application/json")
        .set("Editor-Version", "vscode/1.96.2")
        .set("Editor-Plugin-Version", "copilot-chat/0.26.7")
        .set("User-Agent", "GitHubCopilotChat/0.26.7")
        .set("X-Github-Api-Version", "2025-04-01")
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _response)) => {
            if code == 401 || code == 403 {
                return Err(format!(
                    "Invalid or expired Copilot credentials (HTTP {code}). \
                     Re-authenticate via device flow or update your token."
                ));
            }
            return Err(format!("Copilot API error (HTTP {code})"));
        }
        Err(error) => return Err(format!("Copilot network error: {error}")),
    };

    let value = response
        .into_json()
        .map_err(|_| "Invalid Copilot API response")?;
    parse_usage(value)
}

// ---------------------------------------------------------------------------
// Snapshot mapping
// ---------------------------------------------------------------------------

fn make_rate_window(
    snapshot: &CopilotQuotaSnapshot,
    reset_date: Option<OffsetDateTime>,
) -> Option<RateWindow> {
    if snapshot.unlimited || (snapshot.entitlement == Some(0.0) && snapshot.remaining == Some(0.0))
    {
        return None;
    }
    let remaining = snapshot.percent_remaining.or_else(|| {
        snapshot
            .entitlement
            .filter(|value| *value > 0.0)
            .zip(snapshot.remaining)
            .map(|(limit, remaining)| remaining / limit * 100.0)
    })?;
    let used_percent = (100.0 - remaining).max(0.0);
    let reset_description = (used_percent > 100.0).then(|| format!("{used_percent:.0}% used"));

    Some(RateWindow {
        next_regen_percent: None,
        used_percent,
        window_minutes: None,
        resets_at: reset_date,
        reset_description,
    })
}

fn build_usage_snapshot(response: &CopilotUsageResponse, now: OffsetDateTime) -> UsageSnapshot {
    let raw = response.quota_reset_date.trim();
    let reset_date = OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339)
        .ok()
        .or_else(|| {
            time::Date::parse(
                raw,
                time::macros::format_description!("[year]-[month]-[day]"),
            )
            .ok()
            .map(|date| date.midnight().assume_utc())
        });
    let primary = response
        .quota_snapshots
        .premium_interactions
        .as_ref()
        .and_then(|snapshot| make_rate_window(snapshot, reset_date));
    let secondary = response
        .quota_snapshots
        .chat
        .as_ref()
        .and_then(|snapshot| make_rate_window(snapshot, reset_date));

    let plan_label = if response.copilot_plan.trim().is_empty() {
        None
    } else {
        Some(capitalize_first(&response.copilot_plan))
    };

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Copilot.to_string()),
        account_email: None,
        account_organization: None,
        login_method: plan_label,
    };

    UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary,
        secondary,
        tertiary: None,
        provider_cost: None,
        updated_at: now,
        identity: Some(identity),
    }
}

// ---------------------------------------------------------------------------
// Device flow (GitHub OAuth)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct DeviceCodeResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Deserialize)]
struct AccessTokenResponse {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct DeviceFlowErrorResponse {
    error: Option<String>,
    error_description: Option<String>,
}

#[derive(Debug)]
pub enum DeviceFlowPollResult {
    Token(String),
    Pending,
    SlowDown,
}

pub fn request_device_code() -> Result<DeviceCodeResponse, ProviderErrorPayload> {
    let body = format!("client_id={VSCODE_CLIENT_ID}&scope=read:user");

    let response = ureq::post(DEVICE_CODE_URL)
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&body);

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _response)) => {
            return Err(provider_error(&format!(
                "Failed to request device code (HTTP {code})"
            )));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Device code request failed: {error}"
            )));
        }
    };

    response
        .into_json()
        .map_err(|error| provider_error(&format!("Failed to parse device code response: {error}")))
}

pub fn poll_for_token(device_code: &str) -> Result<DeviceFlowPollResult, ProviderErrorPayload> {
    poll_for_token_at(device_code, ACCESS_TOKEN_URL)
}

fn poll_for_token_at(
    device_code: &str,
    endpoint: &str,
) -> Result<DeviceFlowPollResult, ProviderErrorPayload> {
    let body = format!(
        "client_id={VSCODE_CLIENT_ID}&device_code={device_code}&grant_type=urn:ietf:params:oauth:grant-type:device_code"
    );

    let response = ureq::post(endpoint)
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&body);

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _response)) => {
            return Err(provider_error(&format!("Token poll failed (HTTP {code})")));
        }
        Err(error) => {
            return Err(provider_error(&format!("Token poll failed: {error}")));
        }
    };

    let body_string = response
        .into_string()
        .map_err(|error| provider_error(&format!("Failed to read token poll response: {error}")))?;

    if let Ok(error_response) = serde_json::from_str::<DeviceFlowErrorResponse>(&body_string)
        && let Some(error_code) = &error_response.error
    {
        match error_code.as_str() {
            "authorization_pending" => return Ok(DeviceFlowPollResult::Pending),
            "slow_down" => return Ok(DeviceFlowPollResult::SlowDown),
            "expired_token" => {
                return Err(provider_error(
                    "Device flow expired. Please restart the login process.",
                ));
            }
            "access_denied" => {
                return Err(provider_error("User denied the device flow authorization."));
            }
            _ => {
                let description = error_response
                    .error_description
                    .as_deref()
                    .unwrap_or("unknown error");
                return Err(provider_error(&format!(
                    "Device flow error ({error_code}): {description}"
                )));
            }
        }
    }

    let token_response: AccessTokenResponse =
        serde_json::from_str(&body_string).map_err(|error| {
            provider_error(&format!("Failed to parse access token response: {error}"))
        })?;

    // Store the token in secure storage
    let storage = SecureTokenStorage::default();
    if storage.is_available() {
        let store_result = storage.store(accounts::COPILOT, &token_response.access_token);
        if let Err(error) = store_result {
            log::warn!("Failed to store Copilot token in secure storage: {error}");
        }
    }

    Ok(DeviceFlowPollResult::Token(token_response.access_token))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn capitalize_first(value: &str) -> String {
    let trimmed = value.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(first) => {
            let upper: String = first.to_uppercase().collect();
            format!("{upper}{}", chars.as_str())
        }
        None => String::new(),
    }
}

#[cfg(test)]
fn parse_reset_date(value: &str) -> Option<OffsetDateTime> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Try RFC 3339 first
    if let Ok(date) = OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339)
    {
        return Some(date);
    }
    // Try date-only format (YYYY-MM-DD) as midnight UTC
    if let Ok(date) = time::Date::parse(
        trimmed,
        &time::format_description::well_known::Iso8601::DATE,
    ) {
        return OffsetDateTime::new_utc(date, time::Time::MIDNIGHT).into();
    }
    None
}

#[cfg(test)]
fn format_reset_date(date: &OffsetDateTime) -> String {
    let format = time::format_description::parse(
        "[month repr:short] [day] at [hour repr:12]:[minute][period case:lower]",
    );
    match format {
        Ok(ref format) => date.format(format).unwrap_or_else(|_| date.to_string()),
        Err(_) => date.to_string(),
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

    #[test]
    fn cookie_off_disables_optional_budgets() {
        let mut context = ProviderFetchContext {
            runtime: super::super::ProviderRuntime::App, provider_id: ProviderId::Copilot,
            provider_config: serde_json::from_value(serde_json::json!({"id":"copilot", "cookieHeader":"session=fixture", "cookieSource":"off"})).expect("config fixture"),
            source_override: None, include_status: false, now: OffsetDateTime::UNIX_EPOCH,
            oauth_token_override: None,
        };
        assert!(budget_cookie(&context).is_none());
        context.provider_config.cookie_source = Some(crate::config::ProviderCookieSource::Manual);
        assert_eq!(budget_cookie(&context), Some("session=fixture"));
    }

    #[test]
    fn poll_http_errors_do_not_expose_device_code() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("fixture server");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let address = listener.local_addr().expect("fixture address");
        let server = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(10))
                    }
                    Err(error) => panic!("fixture accept failed: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .expect("read deadline");
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            loop {
                let count = stream.read(&mut chunk).expect("request bytes");
                assert!(count > 0, "request ended before body");
                request.extend_from_slice(&chunk[..count]);
                let text = String::from_utf8_lossy(&request);
                if text.contains("device_code=fixture-device-secret")
                    && text.contains("grant_type=")
                {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 21\r\nConnection: close\r\n\r\nfixture-device-secret").expect("fixture response");
        });
        let error = poll_for_token_at("fixture-device-secret", &format!("http://{address}"))
            .expect_err("HTTP error");
        server.join().expect("server finished");
        assert!(error.message.contains("500"));
        assert!(!error.message.contains("fixture-device-secret"));
        assert!(!error.message.contains("client_id="));
    }

    #[test]
    fn budget_missing_usage_is_unknown_but_zero_is_known() {
        let (windows, _) = parse_budgets(serde_json::json!({"budgets":[
            {"id":"missing","product":"copilot","budget_amount":20},
            {"id":"zero","product":"copilot","budget_amount":20,"current_usage":0},
            {"id":"no-limit","product":"copilot","current_usage":0},
            {"id":"zero-limit","product":"copilot","budget_amount":0,"current_usage":0}
        ]}))
        .expect("budgets fixture");
        assert_eq!(windows.len(), 2);
        assert!(!windows[0].usage_known);
        assert!(windows[1].usage_known);
        assert_eq!(windows[1].window.used_percent, 0.0);
    }

    #[test]
    fn legacy_numeric_strings_and_validation() {
        let response = parse_usage(serde_json::json!({"monthly_quotas":{"chat":"100"},"limited_user_quotas":{"chat":"25"}})).expect("legacy");
        assert_eq!(
            build_usage_snapshot(&response, OffsetDateTime::UNIX_EPOCH)
                .secondary
                .expect("chat")
                .used_percent,
            75.0
        );
        for value in [
            serde_json::json!({}),
            serde_json::json!({"quota_snapshots":{"chat":{}}}),
            serde_json::json!({"monthly_quotas":{"chat":100}}),
        ] {
            assert!(parse_usage(value).is_err());
        }
        assert!(parse_usage(serde_json::json!({"token_based_billing":true})).is_ok());
        assert!(
            parse_usage(serde_json::json!({"quota_snapshots":{"chat":{"unlimited":true}}})).is_ok()
        );
        let response =
            parse_usage(serde_json::json!({"quota_snapshots":{"chat":{"percent_remaining":"20"}}}))
                .expect("numeric string");
        assert_eq!(
            build_usage_snapshot(&response, OffsetDateTime::UNIX_EPOCH)
                .secondary
                .expect("chat")
                .used_percent,
            80.0
        );
    }

    #[test]
    fn enterprise_routing_and_budget_fixtures() {
        assert_eq!(
            copilot_api_url(Some("https://Company.ghe.com:443/"), "/user").expect("url"),
            "https://api.company.ghe.com/user"
        );
        assert!(copilot_api_url(Some("user@host"), "/user").is_err());
        let metadata = budget_metadata("<meta content='42' name='octolytics-actor-id'><meta name='x-fetch-nonce' content='fixture'>").expect("metadata");
        assert_eq!(metadata, (Some("42".into()), Some("fixture".into())));
        let (windows, more) = parse_budgets(serde_json::json!({"payload":{"budgets":[{"id":"one","product":"copilot","budget_amount":"20","current_usage":"5"},{"product":"actions","budget_amount":20}],"has_next_page":true}})).expect("budget");
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].window.used_percent, 25.0);
        assert!(more);
    }

    #[test]
    fn quota_fixtures_preserve_slots_and_reset_dates() {
        for (quota, expected) in [
            (r#"{"percent_remaining":-20}"#, Some(120.0)),
            (r#"{"entitlement":100,"remaining":25}"#, Some(75.0)),
            (r#"{"unlimited":true,"percent_remaining":100}"#, None),
            (
                r#"{"entitlement":0,"remaining":0,"percent_remaining":100}"#,
                None,
            ),
            (r#"{}"#, None),
        ] {
            let fixture = format!(
                r#"{{"quota_snapshots":{{"chat":{quota}}},"quota_reset_date":"2026-06-01"}}"#
            );
            let response = serde_json::from_str(&fixture).expect("fixture");
            let snapshot = build_usage_snapshot(&response, OffsetDateTime::UNIX_EPOCH);
            assert!(snapshot.primary.is_none());
            assert_eq!(
                snapshot
                    .secondary
                    .as_ref()
                    .map(|window| window.used_percent),
                expected
            );
            if let Some(window) = snapshot.secondary {
                assert!(window.resets_at.is_some());
            }
        }
    }

    #[test]
    fn test_capitalize_first() {
        assert_eq!(capitalize_first("business"), "Business");
        assert_eq!(capitalize_first("individual"), "Individual");
        assert_eq!(capitalize_first(""), "");
        assert_eq!(capitalize_first("  pro  "), "Pro");
    }

    #[test]
    fn test_parse_reset_date_rfc3339() {
        let result = parse_reset_date("2026-02-01T00:00:00Z");
        assert!(result.is_some());
        let date = result.expect("should parse");
        assert_eq!(date.month(), time::Month::February);
        assert_eq!(date.day(), 1);
    }

    #[test]
    fn test_parse_reset_date_date_only() {
        let result = parse_reset_date("2026-02-01");
        assert!(result.is_some());
        let date = result.expect("should parse");
        assert_eq!(date.month(), time::Month::February);
        assert_eq!(date.day(), 1);
    }

    #[test]
    fn test_parse_reset_date_empty() {
        assert!(parse_reset_date("").is_none());
        assert!(parse_reset_date("   ").is_none());
    }

    #[test]
    fn test_parse_reset_date_invalid() {
        assert!(parse_reset_date("not-a-date").is_none());
    }

    #[test]
    fn test_make_rate_window_100_percent_remaining() {
        let snapshot = CopilotQuotaSnapshot {
            percent_remaining: Some(100.0),
            unlimited: false,
            entitlement: Some(300.0),
            remaining: Some(300.0),
        };
        let window = make_rate_window(&snapshot, None).expect("window");
        assert!((window.used_percent - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_make_rate_window_0_percent_remaining() {
        let snapshot = CopilotQuotaSnapshot {
            percent_remaining: Some(0.0),
            unlimited: false,
            entitlement: Some(300.0),
            remaining: Some(0.0),
        };
        let window = make_rate_window(&snapshot, None).expect("window");
        assert!((window.used_percent - 100.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_make_rate_window_with_reset_date() {
        let snapshot = CopilotQuotaSnapshot {
            percent_remaining: Some(75.0),
            unlimited: false,
            entitlement: None,
            remaining: None,
        };
        let reset = OffsetDateTime::from_unix_timestamp(1738368000).ok();
        let window = make_rate_window(&snapshot, reset).expect("window");
        assert!((window.used_percent - 25.0).abs() < f64::EPSILON);
        assert!(window.resets_at.is_some());
        assert!(window.reset_description.is_none());
    }

    #[test]
    fn test_build_usage_snapshot_full() {
        let response = CopilotUsageResponse {
            quota_snapshots: CopilotQuotaSnapshots {
                premium_interactions: Some(CopilotQuotaSnapshot {
                    percent_remaining: Some(80.0),
                    unlimited: false,
                    entitlement: Some(300.0),
                    remaining: Some(240.0),
                }),
                chat: Some(CopilotQuotaSnapshot {
                    percent_remaining: Some(50.0),
                    unlimited: false,
                    entitlement: Some(1000.0),
                    remaining: Some(500.0),
                }),
            },
            copilot_plan: "business".to_string(),
            quota_reset_date: "2026-02-01T00:00:00Z".to_string(),
            access_type_sku: String::new(),
            token_based_billing: false,
        };

        let now = OffsetDateTime::now_utc();
        let snapshot = build_usage_snapshot(&response, now);

        let primary = snapshot.primary.as_ref().expect("primary should exist");
        assert!((primary.used_percent - 20.0).abs() < f64::EPSILON);
        assert!(primary.resets_at.is_some());

        let secondary = snapshot.secondary.as_ref().expect("secondary should exist");
        assert!((secondary.used_percent - 50.0).abs() < f64::EPSILON);

        let identity = snapshot.identity.as_ref().expect("identity should exist");
        assert_eq!(identity.login_method.as_deref(), Some("Business"));
    }

    #[test]
    fn test_build_usage_snapshot_no_premium() {
        let response = CopilotUsageResponse {
            quota_snapshots: CopilotQuotaSnapshots {
                premium_interactions: None,
                chat: None,
            },
            copilot_plan: String::new(),
            quota_reset_date: String::new(),
            access_type_sku: String::new(),
            token_based_billing: false,
        };

        let now = OffsetDateTime::now_utc();
        let snapshot = build_usage_snapshot(&response, now);

        assert!(snapshot.primary.is_none());
        assert!(snapshot.secondary.is_none());
        assert_eq!(
            snapshot
                .identity
                .as_ref()
                .and_then(|identity| identity.login_method.as_deref()),
            None
        );
    }

    #[test]
    fn test_build_usage_snapshot_clamping() {
        let response = CopilotUsageResponse {
            quota_snapshots: CopilotQuotaSnapshots {
                premium_interactions: Some(CopilotQuotaSnapshot {
                    percent_remaining: Some(-10.0),
                    unlimited: false,
                    entitlement: None,
                    remaining: None,
                }),
                chat: Some(CopilotQuotaSnapshot {
                    percent_remaining: Some(200.0),
                    unlimited: false,
                    entitlement: None,
                    remaining: None,
                }),
            },
            copilot_plan: "individual".to_string(),
            quota_reset_date: String::new(),
            access_type_sku: String::new(),
            token_based_billing: false,
        };

        let now = OffsetDateTime::now_utc();
        let snapshot = build_usage_snapshot(&response, now);

        let primary = snapshot.primary.as_ref().expect("primary should exist");
        assert!((primary.used_percent - 110.0).abs() < f64::EPSILON);

        let secondary = snapshot.secondary.as_ref().expect("secondary should exist");
        assert!((secondary.used_percent - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_clean_token_no_quotes() {
        assert_eq!(clean_token("test-token-123"), "test-token-123");
        assert_eq!(clean_token("  test-token-123  "), "test-token-123");
    }

    #[test]
    fn test_clean_token_double_quotes() {
        assert_eq!(clean_token("\"test-token-123\""), "test-token-123");
        assert_eq!(clean_token("  \"test-token-123\"  "), "test-token-123");
    }

    #[test]
    fn test_clean_token_single_quotes() {
        assert_eq!(clean_token("'test-token-123'"), "test-token-123");
        assert_eq!(clean_token("  'test-token-123'  "), "test-token-123");
    }

    #[test]
    fn test_clean_token_mismatched_quotes() {
        assert_eq!(clean_token("\"test-token-123'"), "\"test-token-123'");
        assert_eq!(clean_token("'test-token-123\""), "'test-token-123\"");
    }

    #[test]
    fn test_clean_token_empty() {
        assert_eq!(clean_token(""), "");
        assert_eq!(clean_token("   "), "");
        assert_eq!(clean_token("\"\""), "");
        assert_eq!(clean_token("''"), "");
    }

    #[test]
    fn test_resolve_token_from_config() {
        let api_key = Some("test-token-123".to_string());
        let result = resolve_token(&api_key);
        assert!(result.is_ok());
        assert_eq!(result.expect("should resolve"), "test-token-123");
    }

    #[test]
    fn test_resolve_token_with_quotes() {
        let api_key = Some("\"test-token-123\"".to_string());
        let result = resolve_token(&api_key);
        assert!(result.is_ok());
        assert_eq!(result.expect("should resolve"), "test-token-123");
    }

    #[test]
    fn test_resolve_token_empty_returns_error() {
        let api_key = Some("   ".to_string());
        let result = resolve_token(&api_key);
        assert!(result.is_err());
        let error = result.expect_err("should fail");
        assert!(error.message.contains("token missing"));
    }

    #[test]
    fn test_resolve_token_none_without_env_returns_error() {
        // This test depends on COPILOT_API_TOKEN not being set in the test env.
        // If it is set, the test will pass the token resolution but that's acceptable.
        let api_key: Option<String> = None;
        let result = resolve_token(&api_key);
        if std::env::var("COPILOT_API_TOKEN").is_err() {
            assert!(result.is_err());
        }
    }

    #[test]
    fn test_format_reset_date() {
        let date = OffsetDateTime::from_unix_timestamp(1738368000);
        if let Ok(date) = date {
            let formatted = format_reset_date(&date);
            assert!(!formatted.is_empty());
        }
    }

    #[test]
    fn test_deserialize_usage_response() {
        let json = r#"{
            "quota_snapshots": {
                "premium_interactions": {
                    "percent_remaining": 85.5,
                    "entitlement": 300,
                    "remaining": 256,
                    "quota_id": "premium"
                },
                "chat": {
                    "percent_remaining": 60.0,
                    "entitlement": 1000,
                    "remaining": 600,
                    "quota_id": "chat"
                }
            },
            "copilot_plan": "business",
            "assigned_date": "2025-01-01",
            "quota_reset_date": "2026-02-01T00:00:00Z"
        }"#;

        let response: CopilotUsageResponse =
            serde_json::from_str(json).expect("should deserialize");
        assert_eq!(response.copilot_plan, "business");
        assert_eq!(response.quota_reset_date, "2026-02-01T00:00:00Z");

        let premium = response
            .quota_snapshots
            .premium_interactions
            .as_ref()
            .expect("premium_interactions should exist");
        assert!((premium.percent_remaining.expect("percent") - 85.5).abs() < f64::EPSILON);
        assert_eq!(premium.entitlement, Some(300.0));
        assert_eq!(premium.remaining, Some(256.0));

        let chat = response
            .quota_snapshots
            .chat
            .as_ref()
            .expect("chat should exist");
        assert!((chat.percent_remaining.expect("percent") - 60.0).abs() < f64::EPSILON);
    }

    #[test]
    fn test_deserialize_usage_response_minimal() {
        let json = r#"{
            "quota_snapshots": {}
        }"#;

        let response: CopilotUsageResponse =
            serde_json::from_str(json).expect("should deserialize minimal");
        assert!(response.quota_snapshots.premium_interactions.is_none());
        assert!(response.quota_snapshots.chat.is_none());
        assert!(response.copilot_plan.is_empty());
        assert!(response.quota_reset_date.is_empty());
    }

    #[test]
    fn test_device_flow_error_response_parsing() {
        let json = r#"{"error": "authorization_pending", "error_description": "waiting for user"}"#;
        let response: DeviceFlowErrorResponse =
            serde_json::from_str(json).expect("should deserialize");
        assert_eq!(response.error.as_deref(), Some("authorization_pending"));
        assert_eq!(
            response.error_description.as_deref(),
            Some("waiting for user")
        );
    }
}

#[cfg(test)]
mod credential_precedence_tests {
    use super::*;

    #[test]
    fn explicit_account_overrides_environment() {
        if std::env::var_os("AGENT_LIMITS_CREDENTIAL_FIXTURE").is_some() {
            assert_eq!(
                resolve_token(&Some("selected-account".to_string())).expect("selected credential"),
                "selected-account"
            );
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "providers::copilot::credential_precedence_tests::explicit_account_overrides_environment"])
            .env("AGENT_LIMITS_CREDENTIAL_FIXTURE", "1")
            .env("COPILOT_API_TOKEN", "other-account")
            .status()
            .expect("run isolated credential fixture");
        assert!(status.success());
    }
}
