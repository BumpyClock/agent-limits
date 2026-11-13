use crate::config::{ProviderCookieSource, ProviderSourceMode};
use crate::models::NamedRateWindow;
use crate::models::{
    ProviderCostSnapshot, ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload,
    RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use crate::token_storage::{SecureTokenStorage, accounts};

use super::{Provider, ProviderFetchContext, ProviderRuntime};
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde::Deserialize;
use std::collections::HashSet;
use std::io::Write;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};
use time::OffsetDateTime;

pub struct ClaudeProvider;

impl Provider for ClaudeProvider {
    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let result = match selected_source(context) {
            ProviderSourceMode::Auto => fetch_auto(context),
            ProviderSourceMode::Oauth => fetch_via_oauth(context),
            ProviderSourceMode::Web => fetch_via_web(context),
            ProviderSourceMode::Cli => fetch_via_cli(),
            ProviderSourceMode::Api => {
                return Err(provider_error(
                    "Claude provider does not support the 'api' source mode. \
                     Use 'auto', 'oauth', 'web', or 'cli'.",
                ));
            }
        };

        let (usage_snapshot, source_name) = result?;

        Ok(ProviderPayload {
            provider: ProviderId::Claude.to_string(),
            account: usage_snapshot
                .identity
                .as_ref()
                .and_then(|identity| identity.account_email.clone()),
            version: detect_cli_version(),
            source: source_name.to_string(),
            status: None,
            usage: Some(usage_snapshot),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

fn selected_source(context: &ProviderFetchContext) -> ProviderSourceMode {
    match context.source_mode() {
        ProviderSourceMode::Auto if context.oauth_token_override.is_some() => {
            ProviderSourceMode::Oauth
        }
        ProviderSourceMode::Auto
            if context.provider_config.cookie_source != Some(ProviderCookieSource::Off)
                && (context.provider_config.cookie_source
                    == Some(ProviderCookieSource::Manual)
                    || context
                        .provider_config
                        .cookie_header
                        .as_deref()
                        .is_some_and(|header| !header.trim().is_empty())) =>
        {
            ProviderSourceMode::Web
        }
        source => source,
    }
}

fn auto_sources(runtime: ProviderRuntime, linux: bool) -> Vec<ProviderSourceMode> {
    match runtime {
        ProviderRuntime::App => vec![
            ProviderSourceMode::Oauth,
            ProviderSourceMode::Cli,
            ProviderSourceMode::Web,
        ],
        ProviderRuntime::Cli if linux => vec![
            ProviderSourceMode::Web,
            ProviderSourceMode::Oauth,
            ProviderSourceMode::Cli,
        ],
        ProviderRuntime::Cli => vec![ProviderSourceMode::Web, ProviderSourceMode::Cli],
    }
}

fn fetch_auto(
    context: &ProviderFetchContext,
) -> Result<(UsageSnapshot, &'static str), ProviderErrorPayload> {
    let mut last_error = None;
    for source in auto_sources(context.runtime, cfg!(target_os = "linux")) {
        let result = match source {
            ProviderSourceMode::Oauth => fetch_via_oauth(context),
            ProviderSourceMode::Cli if resolve_claude_binary().is_some() => fetch_via_cli(),
            ProviderSourceMode::Web
                if context.provider_config.cookie_source != Some(ProviderCookieSource::Off)
                    && context.provider_config.cookie_header.is_some() =>
            {
                fetch_via_web(context)
            }
            _ => continue,
        };
        match result {
            Ok(snapshot) => return Ok(snapshot),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| provider_error("No Claude usage source is available.")))
}

// ---------------------------------------------------------------------------
// OAuth strategy
// ---------------------------------------------------------------------------

const OAUTH_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const OAUTH_BETA_HEADER: &str = "oauth-2025-04-20";

fn fetch_via_oauth(
    context: &ProviderFetchContext,
) -> Result<(UsageSnapshot, &'static str), ProviderErrorPayload> {
    let credentials = load_oauth_credentials_with_override(context.oauth_token_override.as_deref())
        .map_err(|error| provider_error(&error))?;

    if credentials.is_expired() {
        return Err(provider_error(
            "Claude OAuth token expired. Run `claude` to refresh.",
        ));
    }
    if !credentials.has_usage_scope() {
        let scopes = credentials.scopes.join(", ");
        return Err(provider_error(&format!(
            "Claude OAuth token missing 'user:profile' scope (has: {scopes}). \
             Run `claude setup-token` to re-generate credentials, or switch Claude source to CLI."
        )));
    }

    let response = ureq::get(OAUTH_USAGE_URL)
        .timeout(Duration::from_secs(15))
        .set(
            "Authorization",
            &format!("Bearer {}", credentials.access_token),
        )
        .set("Accept", "application/json")
        .set("Content-Type", "application/json")
        .set("anthropic-beta", OAUTH_BETA_HEADER)
        .set("User-Agent", "AgentStats")
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(401, _)) => {
            return Err(provider_error(
                "Claude OAuth request unauthorized. Run `claude` to re-authenticate.",
            ));
        }
        Err(ureq::Error::Status(403, response)) => {
            let body = response.into_string().unwrap_or_default();
            if body.contains("user:profile") {
                return Err(provider_error(
                    "Claude OAuth token does not meet scope requirement 'user:profile'. \
                     Run `claude setup-token` to re-generate credentials, or switch Claude source to CLI.",
                ));
            }
            return Err(provider_error(&format!(
                "Claude OAuth error: HTTP 403 – {}",
                truncate_body(&body, 400)
            )));
        }
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(provider_error(&format!(
                "Claude OAuth error: HTTP {code} – {}",
                truncate_body(&body, 400)
            )));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Claude OAuth network error: {error}"
            )));
        }
    };

    let usage_response: OAuthUsageResponse = response.into_json().map_err(|error| {
        provider_error(&format!(
            "Failed to parse Claude OAuth usage response: {error}"
        ))
    })?;

    let snapshot = map_oauth_usage(&usage_response, &credentials)?;
    Ok((snapshot, "oauth"))
}

fn map_oauth_usage(
    usage: &OAuthUsageResponse,
    credentials: &OAuthCredentials,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let primary = map_oauth_window(&usage.five_hour, Some(5 * 60)).ok_or_else(|| {
        provider_error("Claude OAuth: missing session (five_hour) data in usage response")
    })?;

    let secondary = map_oauth_window(&usage.seven_day, Some(7 * 24 * 60));
    let tertiary_source = if usage.seven_day_sonnet.is_some() {
        &usage.seven_day_sonnet
    } else {
        &usage.seven_day_opus
    };
    let tertiary = map_oauth_window(tertiary_source, Some(7 * 24 * 60));

    let login_method = infer_plan_from_tier(credentials.rate_limit_tier.as_deref());
    let provider_cost = map_oauth_extra_usage(&usage.extra_usage, login_method.as_deref());

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Claude.to_string()),
        account_email: None,
        account_organization: None,
        login_method,
    };

    Ok(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: parse_extra_windows(&serde_json::Value::Object(
            usage.additional.clone(),
        )),
        primary: Some(primary),
        secondary,
        tertiary,
        provider_cost,
        updated_at: OffsetDateTime::now_utc(),
        identity: Some(identity),
    })
}

fn map_oauth_window(
    window: &Option<OAuthUsageWindow>,
    window_minutes: Option<i64>,
) -> Option<RateWindow> {
    let window = window.as_ref()?;
    let utilization = window.utilization?;
    let resets_at = window.resets_at.as_deref().and_then(parse_iso8601_datetime);
    let reset_description = resets_at.as_ref().map(format_reset_date);

    Some(RateWindow {
        next_regen_percent: None,
        used_percent: utilization,
        window_minutes,
        resets_at,
        reset_description,
    })
}

fn map_oauth_extra_usage(
    extra: &Option<OAuthExtraUsage>,
    login_method: Option<&str>,
) -> Option<ProviderCostSnapshot> {
    let extra = extra.as_ref()?;
    if extra.is_enabled != Some(true) {
        return None;
    }
    let used_cents = extra.used_credits?;
    let limit_cents = extra.monthly_limit?;

    let used = used_cents / 100.0;
    let limit = limit_cents / 100.0;

    let currency = extra
        .currency
        .as_deref()
        .map(|currency| currency.trim())
        .filter(|currency| !currency.is_empty())
        .unwrap_or("USD");

    let cost = ProviderCostSnapshot {
        next_regen_amount: None,
        used,
        limit,
        currency_code: currency.to_string(),
        period: Some(
            if login_method.is_some_and(|method| method.to_lowercase().contains("enterprise")) {
                "Spend limit".to_string()
            } else {
                "Monthly cap".to_string()
            },
        ),
        resets_at: None,
        updated_at: OffsetDateTime::now_utc(),
    };

    Some(cost)
}

fn rescale_extra_usage_cost_if_needed(
    cost: ProviderCostSnapshot,
    login_method: Option<&str>,
) -> Option<ProviderCostSnapshot> {
    let normalized = login_method.unwrap_or("").trim().to_lowercase();
    if normalized.contains("enterprise") {
        return Some(cost);
    }
    // Non-enterprise plans sometimes report values 100x too high
    if cost.limit >= 1000.0 {
        return Some(ProviderCostSnapshot {
            next_regen_amount: None,
            used: cost.used / 100.0,
            limit: cost.limit / 100.0,
            currency_code: cost.currency_code,
            period: cost.period,
            resets_at: cost.resets_at,
            updated_at: cost.updated_at,
        });
    }
    Some(cost)
}

fn infer_plan_from_tier(tier: Option<&str>) -> Option<String> {
    let tier = tier?.to_lowercase();
    if tier.contains("max") {
        return Some("Claude Max".to_string());
    }
    if tier.contains("pro") {
        return Some("Claude Pro".to_string());
    }
    if tier.contains("team") {
        return Some("Claude Team".to_string());
    }
    if tier.contains("enterprise") {
        return Some("Claude Enterprise".to_string());
    }
    None
}

// ---------------------------------------------------------------------------
// OAuth credentials loading
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct CredentialsFile {
    #[serde(rename = "claudeAiOauth")]
    claude_ai_oauth: Option<CredentialsOAuth>,
}

#[derive(Debug, Deserialize)]
struct CredentialsOAuth {
    #[serde(rename = "accessToken")]
    access_token: Option<String>,
    #[serde(rename = "refreshToken")]
    refresh_token: Option<String>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<f64>,
    scopes: Option<Vec<String>>,
    #[serde(rename = "rateLimitTier")]
    rate_limit_tier: Option<String>,
}

struct OAuthCredentials {
    access_token: String,
    #[allow(dead_code)]
    refresh_token: Option<String>,
    expires_at: Option<OffsetDateTime>,
    scopes: Vec<String>,
    rate_limit_tier: Option<String>,
    from_environment: bool,
}

impl OAuthCredentials {
    fn is_expired(&self) -> bool {
        match self.expires_at {
            Some(expires_at) => OffsetDateTime::now_utc() >= expires_at,
            None => !self.from_environment,
        }
    }

    fn has_usage_scope(&self) -> bool {
        self.scopes.iter().any(|scope| scope == "user:profile")
    }
}

fn load_oauth_credentials_with_override(
    override_token: Option<&str>,
) -> Result<OAuthCredentials, String> {
    if let Some(raw_token) = override_token {
        let token = raw_token.trim();
        if !token.is_empty() {
            return Ok(OAuthCredentials {
                access_token: token.to_string(),
                refresh_token: None,
                expires_at: None,
                scopes: vec!["user:profile".to_string()],
                rate_limit_tier: None,
                from_environment: true,
            });
        }
    }

    load_oauth_credentials()
}

fn load_oauth_credentials() -> Result<OAuthCredentials, String> {
    // Priority 2: Check environment variable override
    if let Ok(token) = std::env::var("CODEXBAR_CLAUDE_OAUTH_TOKEN") {
        let token = token.trim().to_string();
        if !token.is_empty() {
            let scopes = std::env::var("CODEXBAR_CLAUDE_OAUTH_SCOPES")
                .ok()
                .map(|raw| {
                    raw.split(',')
                        .map(|scope| scope.trim().to_string())
                        .filter(|scope| !scope.is_empty())
                        .collect::<Vec<_>>()
                })
                .filter(|scopes| !scopes.is_empty())
                .unwrap_or_else(|| vec!["user:profile".to_string()]);

            return Ok(OAuthCredentials {
                access_token: token,
                refresh_token: None,
                expires_at: None,
                scopes,
                rate_limit_tier: None,
                from_environment: true,
            });
        }
    }

    // Priority 3: Check secure storage
    let storage = SecureTokenStorage::default();
    if storage.is_available()
        && let Ok(stored_token) = storage.retrieve(accounts::CLAUDE)
    {
        let token = stored_token.trim().to_string();
        if !token.is_empty() {
            return Ok(OAuthCredentials {
                access_token: token,
                refresh_token: None,
                expires_at: None,
                scopes: vec!["user:profile".to_string()],
                rate_limit_tier: None,
                from_environment: true,
            });
        }
    }

    // Priority 4: Try reading the credentials file
    let home = dirs::home_dir().ok_or("Could not resolve home directory")?;
    let credentials_path = credentials_path(
        &home,
        std::env::var("CLAUDE_CONFIG_DIR").ok().as_deref(),
        std::env::var("CLAUDE_SECURESTORAGE_CONFIG_DIR")
            .ok()
            .as_deref(),
    );

    if !credentials_path.exists() {
        return Err(
            "Claude OAuth credentials not found. Run `claude` to authenticate.".to_string(),
        );
    }

    let contents = std::fs::read_to_string(&credentials_path).map_err(|error| {
        format!(
            "Failed to read Claude credentials at {}: {error}",
            credentials_path.display()
        )
    })?;

    parse_oauth_credentials(&contents)
}

fn credentials_path(
    home: &std::path::Path,
    config: Option<&str>,
    secure: Option<&str>,
) -> std::path::PathBuf {
    secure
        .or(config)
        .filter(|root| !root.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
        .join(".credentials.json")
}

fn parse_oauth_credentials(contents: &str) -> Result<OAuthCredentials, String> {
    let file: CredentialsFile = serde_json::from_str(contents)
        .map_err(|error| format!("Claude OAuth credentials file is invalid JSON: {error}"))?;

    let oauth = file
        .claude_ai_oauth
        .ok_or("Claude OAuth credentials missing. Run `claude` to authenticate.")?;

    let access_token = oauth
        .access_token
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty())
        .ok_or("Claude OAuth access token missing. Run `claude` to authenticate.")?;

    let expires_at = oauth
        .expires_at
        .and_then(|millis| OffsetDateTime::from_unix_timestamp((millis / 1000.0) as i64).ok());

    Ok(OAuthCredentials {
        access_token,
        refresh_token: oauth.refresh_token,
        expires_at,
        scopes: oauth.scopes.unwrap_or_default(),
        rate_limit_tier: oauth.rate_limit_tier,
        from_environment: false,
    })
}

// ---------------------------------------------------------------------------
// Web API strategy (cookie-based, claude.ai endpoints)
// ---------------------------------------------------------------------------

const WEB_API_BASE: &str = "https://claude.ai/api";

fn fetch_via_web(
    context: &ProviderFetchContext,
) -> Result<(UsageSnapshot, &'static str), ProviderErrorPayload> {
    if context.provider_config.cookie_source == Some(ProviderCookieSource::Off) {
        return Err(provider_error("Claude cookie source is disabled."));
    }
    let cookie_header = context
        .provider_config
        .cookie_header
        .as_deref()
        .unwrap_or("");

    let session_key = extract_session_key(cookie_header).ok_or_else(|| {
        provider_error(
            "No valid Claude session key found. Provide a Cookie header containing \
             'sessionKey=sk-ant-...' in the provider config.",
        )
    })?;

    let org = fetch_web_organization(&session_key)?;

    let usage = fetch_web_usage(&org.id, &session_key)?;

    let account = fetch_web_account_info(&session_key, Some(&org.id));
    let extra_cost = fetch_web_extra_usage_cost(&org.id, &session_key);

    Ok((build_web_snapshot(&org, usage, account, extra_cost), "web"))
}

fn build_web_snapshot(
    org: &WebOrganizationInfo,
    usage: WebUsageData,
    account: Option<WebAccountInfo>,
    extra_cost: Option<ProviderCostSnapshot>,
) -> UsageSnapshot {
    let account_email = account
        .as_ref()
        .and_then(|account| account.email.clone())
        .or(usage.account_email);
    let login_method = account
        .as_ref()
        .and_then(|account| account.login_method.clone())
        .or(usage.login_method);
    let account_organization = usage.account_organization.or_else(|| org.name.clone());

    let extra_cost = extra_cost
        .and_then(|cost| rescale_extra_usage_cost_if_needed(cost, login_method.as_deref()));

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Claude.to_string()),
        account_email,
        account_organization,
        login_method,
    };

    UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: usage.extra_rate_windows,
        primary: Some(usage.primary),
        secondary: usage.secondary,
        tertiary: usage.tertiary,
        provider_cost: extra_cost.or(usage.provider_cost),
        updated_at: OffsetDateTime::now_utc(),
        identity: Some(identity),
    }
}

fn extract_session_key(cookie_header: &str) -> Option<String> {
    for segment in cookie_header.split(';') {
        let segment = segment.trim();
        if let Some(value) = segment.strip_prefix("sessionKey=") {
            let value = value.trim();
            if value.starts_with("sk-ant-") {
                return Some(value.to_string());
            }
        }
    }
    // Also accept a bare token starting with sk-ant- (no cookie-name prefix)
    let trimmed = cookie_header.trim();
    if trimmed.starts_with("sk-ant-") && !trimmed.contains(';') && !trimmed.contains('=') {
        return Some(trimmed.to_string());
    }
    None
}

#[derive(Debug)]
struct WebOrganizationInfo {
    id: String,
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WebOrganizationResponse {
    uuid: String,
    name: Option<String>,
    capabilities: Option<Vec<String>>,
}

impl WebOrganizationResponse {
    fn has_chat_capability(&self) -> bool {
        self.capabilities
            .as_ref()
            .map(|capabilities| {
                capabilities
                    .iter()
                    .any(|capability| capability.eq_ignore_ascii_case("chat"))
            })
            .unwrap_or(false)
    }

    fn is_api_only(&self) -> bool {
        match &self.capabilities {
            Some(capabilities) if !capabilities.is_empty() => {
                capabilities.len() == 1
                    && capabilities
                        .first()
                        .map(|capability| capability.eq_ignore_ascii_case("api"))
                        .unwrap_or(false)
            }
            _ => false,
        }
    }
}

fn fetch_web_organization(session_key: &str) -> Result<WebOrganizationInfo, ProviderErrorPayload> {
    let url = format!("{WEB_API_BASE}/organizations");
    let cookie = format!("sessionKey={session_key}");

    let response = ureq::get(&url)
        .set("Cookie", &cookie)
        .set("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(15))
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(401 | 403, _)) => {
            return Err(provider_error(
                "Unauthorized. Your Claude session may have expired. \
                 Update the cookie header in provider config.",
            ));
        }
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(provider_error(&format!(
                "Claude web API organizations error: HTTP {code} – {}",
                truncate_body(&body, 400)
            )));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Claude web API organizations network error: {error}"
            )));
        }
    };

    let organizations: Vec<WebOrganizationResponse> = response.into_json().map_err(|error| {
        provider_error(&format!(
            "Failed to parse Claude organizations response: {error}"
        ))
    })?;

    let selected = organizations
        .iter()
        .find(|org| org.has_chat_capability())
        .or_else(|| organizations.iter().find(|org| !org.is_api_only()))
        .or(organizations.first())
        .ok_or_else(|| provider_error("No Claude organization found for this account."))?;

    let name = selected
        .name
        .as_deref()
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string());

    Ok(WebOrganizationInfo {
        id: selected.uuid.clone(),
        name,
    })
}

struct WebUsageData {
    extra_rate_windows: Option<Vec<NamedRateWindow>>,
    primary: RateWindow,
    secondary: Option<RateWindow>,
    tertiary: Option<RateWindow>,
    provider_cost: Option<ProviderCostSnapshot>,
    account_email: Option<String>,
    account_organization: Option<String>,
    login_method: Option<String>,
}

fn fetch_web_usage(org_id: &str, session_key: &str) -> Result<WebUsageData, ProviderErrorPayload> {
    let url = format!("{WEB_API_BASE}/organizations/{org_id}/usage");
    let cookie = format!("sessionKey={session_key}");

    let response = ureq::get(&url)
        .set("Cookie", &cookie)
        .set("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(15))
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(401 | 403, _)) => {
            return Err(provider_error(
                "Unauthorized. Your Claude session may have expired.",
            ));
        }
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(provider_error(&format!(
                "Claude web API usage error: HTTP {code} – {}",
                truncate_body(&body, 400)
            )));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Claude web API usage network error: {error}"
            )));
        }
    };

    let json: serde_json::Value = response.into_json().map_err(|error| {
        provider_error(&format!(
            "Failed to parse Claude web usage response: {error}"
        ))
    })?;

    parse_web_usage_response(&json)
}

fn parse_web_usage_response(
    json: &serde_json::Value,
) -> Result<WebUsageData, ProviderErrorPayload> {
    let session_percent = json
        .get("five_hour")
        .and_then(|window| window.get("utilization"))
        .and_then(|value| value.as_f64())
        .or_else(|| {
            json.get("five_hour")
                .and_then(|window| window.get("utilization"))
                .and_then(|value| value.as_i64())
                .map(|value| value as f64)
        });

    let session_percent = session_percent.ok_or_else(|| {
        provider_error(
            "Claude web API: missing session (five_hour) utilization data. \
             The API response format may have changed.",
        )
    })?;

    let session_resets_at = json
        .get("five_hour")
        .and_then(|window| window.get("resets_at"))
        .and_then(|value| value.as_str())
        .and_then(parse_iso8601_datetime);

    let primary = RateWindow {
        next_regen_percent: None,
        used_percent: session_percent,
        window_minutes: Some(5 * 60),
        resets_at: session_resets_at,
        reset_description: session_resets_at.as_ref().map(format_reset_date),
    };

    let secondary = parse_web_window(json, "seven_day", Some(7 * 24 * 60));
    let tertiary = parse_web_window(json, "seven_day_sonnet", Some(7 * 24 * 60))
        .or_else(|| parse_web_window(json, "seven_day_opus", Some(7 * 24 * 60)));

    Ok(WebUsageData {
        extra_rate_windows: parse_extra_windows(json),
        primary,
        secondary,
        tertiary,
        provider_cost: None,
        account_email: None,
        account_organization: None,
        login_method: None,
    })
}

fn parse_extra_windows(json: &serde_json::Value) -> Option<Vec<NamedRateWindow>> {
    let slug = |text: &str| {
        text.to_lowercase()
            .split(|character: char| !character.is_alphanumeric())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    };
    let mut windows = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for entry in json
        .get("limits")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        if entry.get("kind").and_then(serde_json::Value::as_str) != Some("weekly_scoped")
            || entry.get("group").and_then(serde_json::Value::as_str) != Some("weekly")
        {
            continue;
        }
        let Some(percent) = entry
            .get("percent")
            .and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite())
        else {
            continue;
        };
        let model = &entry["scope"]["model"];
        let Some(name) = model["display_name"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        else {
            continue;
        };
        let identity = model["id"]
            .as_str()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .unwrap_or(name);
        let identity = slug(identity);
        if identity.is_empty()
            || slug(name) == "all-models"
            || identity == "all-models"
            || identity.ends_with("-all-models")
        {
            continue;
        }
        let id = format!("claude-weekly-scoped-{identity}");
        if !seen.insert(id.clone()) {
            continue;
        }
        windows.push(NamedRateWindow {
            id,
            title: format!("{name} only"),
            usage_known: true,
            window: RateWindow {
                used_percent: percent,
                window_minutes: Some(10080),
                resets_at: entry["resets_at"].as_str().and_then(parse_iso8601_datetime),
                reset_description: None,
                next_regen_percent: None,
            },
        });
    }
    for key in [
        "seven_day_routines",
        "seven_day_claude_routines",
        "claude_routines",
        "routines",
        "routine",
        "seven_day_cowork",
        "cowork",
    ] {
        if json.get(key).is_some_and(serde_json::Value::is_object) {
            if let Some(window) = parse_web_window(json, key, Some(10080)) {
                windows.push(NamedRateWindow {
                    id: "claude-routines".into(),
                    title: "Daily Routines".into(),
                    window,
                    usage_known: true,
                });
            }
            break;
        }
    }
    (!windows.is_empty()).then_some(windows)
}

fn parse_web_window(
    json: &serde_json::Value,
    key: &str,
    window_minutes: Option<i64>,
) -> Option<RateWindow> {
    let window = json.get(key)?;
    let utilization = window.get("utilization").and_then(|value| {
        value
            .as_f64()
            .or_else(|| value.as_i64().map(|value| value as f64))
    })?;

    let resets_at = window
        .get("resets_at")
        .and_then(|value| value.as_str())
        .and_then(parse_iso8601_datetime);

    Some(RateWindow {
        next_regen_percent: None,
        used_percent: utilization,
        window_minutes,
        resets_at,
        reset_description: resets_at.as_ref().map(format_reset_date),
    })
}

#[derive(Debug, Deserialize)]
struct WebOverageSpendLimitResponse {
    #[serde(rename = "monthly_credit_limit")]
    monthly_credit_limit: Option<f64>,
    currency: Option<String>,
    #[serde(rename = "used_credits")]
    used_credits: Option<f64>,
    #[serde(rename = "is_enabled")]
    is_enabled: Option<bool>,
}

fn fetch_web_extra_usage_cost(org_id: &str, session_key: &str) -> Option<ProviderCostSnapshot> {
    let url = format!("{WEB_API_BASE}/organizations/{org_id}/overage_spend_limit");
    let cookie = format!("sessionKey={session_key}");

    let response = ureq::get(&url)
        .set("Cookie", &cookie)
        .set("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(15))
        .call()
        .ok()?;

    let decoded: WebOverageSpendLimitResponse = response.into_json().ok()?;

    if decoded.is_enabled != Some(true) {
        return None;
    }

    let used_cents = decoded.used_credits?;
    let limit_cents = decoded.monthly_credit_limit?;
    let currency = decoded
        .currency
        .as_deref()
        .map(|currency| currency.trim())
        .filter(|currency| !currency.is_empty())
        .unwrap_or("USD");

    let used = used_cents / 100.0;
    let limit = limit_cents / 100.0;

    let cost = ProviderCostSnapshot {
        next_regen_amount: None,
        used,
        limit,
        currency_code: currency.to_string(),
        period: Some("Monthly".to_string()),
        resets_at: None,
        updated_at: OffsetDateTime::now_utc(),
    };

    Some(cost)
}

struct WebAccountInfo {
    email: Option<String>,
    login_method: Option<String>,
}

#[derive(Debug, Deserialize)]
struct WebAccountResponse {
    #[serde(rename = "email_address")]
    email_address: Option<String>,
    memberships: Option<Vec<WebAccountMembership>>,
}

#[derive(Debug, Deserialize)]
struct WebAccountMembership {
    organization: WebAccountOrganization,
}

#[derive(Debug, Deserialize)]
struct WebAccountOrganization {
    uuid: Option<String>,
    #[allow(dead_code)]
    name: Option<String>,
    #[serde(rename = "rate_limit_tier")]
    rate_limit_tier: Option<String>,
    #[serde(rename = "billing_type")]
    billing_type: Option<String>,
}

fn fetch_web_account_info(session_key: &str, org_id: Option<&str>) -> Option<WebAccountInfo> {
    let url = format!("{WEB_API_BASE}/account");
    let cookie = format!("sessionKey={session_key}");

    let response = ureq::get(&url)
        .set("Cookie", &cookie)
        .set("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(15))
        .call()
        .ok()?;

    let account: WebAccountResponse = response.into_json().ok()?;

    let email = account
        .email_address
        .as_deref()
        .map(|email| email.trim())
        .filter(|email| !email.is_empty())
        .map(|email| email.to_string());

    let membership = select_membership(&account.memberships, org_id);
    let login_method = membership.and_then(|membership| {
        infer_plan_from_web_account(
            membership.organization.rate_limit_tier.as_deref(),
            membership.organization.billing_type.as_deref(),
        )
    });

    Some(WebAccountInfo {
        email,
        login_method,
    })
}

fn select_membership<'a>(
    memberships: &'a Option<Vec<WebAccountMembership>>,
    org_id: Option<&str>,
) -> Option<&'a WebAccountMembership> {
    let memberships = memberships.as_ref()?;
    if memberships.is_empty() {
        return None;
    }
    if let Some(org_id) = org_id
        && let Some(matched) = memberships
            .iter()
            .find(|membership| membership.organization.uuid.as_deref() == Some(org_id))
    {
        return Some(matched);
    }
    memberships.first()
}

fn infer_plan_from_web_account(
    rate_limit_tier: Option<&str>,
    billing_type: Option<&str>,
) -> Option<String> {
    let tier = rate_limit_tier.unwrap_or("").to_lowercase();
    let billing = billing_type.unwrap_or("").to_lowercase();

    if tier.contains("max") {
        return Some("Claude Max".to_string());
    }
    if tier.contains("pro") {
        return Some("Claude Pro".to_string());
    }
    if tier.contains("team") {
        return Some("Claude Team".to_string());
    }
    if tier.contains("enterprise") {
        return Some("Claude Enterprise".to_string());
    }
    if billing.contains("stripe") && tier.contains("claude") {
        return Some("Claude Pro".to_string());
    }
    None
}

// ---------------------------------------------------------------------------
// CLI fallback strategy
// ---------------------------------------------------------------------------

fn fetch_via_cli() -> Result<(UsageSnapshot, &'static str), ProviderErrorPayload> {
    let claude_binary = resolve_claude_binary().ok_or_else(|| {
        let diagnostics = format_cli_environment_diagnostics(resolve_login_shell_path().as_deref());
        provider_error(&format!(
            "Claude CLI is not installed or not on PATH. \
                 Install it from https://docs.anthropic.com/en/docs/claude-code.{diagnostics}"
        ))
    })?;

    let usage_capture = run_claude_pty_usage(&claude_binary)
        .map_err(|error| provider_error(&format!("Claude CLI usage probe failed: {error}")))?;

    let clean = replay_claude_screen(&usage_capture.usage_text);
    let status_clean = usage_capture
        .status_text
        .as_ref()
        .map(|text| replay_claude_screen(text));

    if let Some(cli_error) = detect_cli_error(&clean) {
        return Err(provider_error(&cli_error));
    }

    let snapshot = parse_cli_usage_with_status(&clean, status_clean.as_deref())?;
    Ok((snapshot, "cli"))
}

fn resolve_claude_binary() -> Option<String> {
    // Check CLAUDE_BINARY environment variable
    if let Ok(binary) = std::env::var("CLAUDE_BINARY") {
        let binary = binary.trim().to_string();
        if !binary.is_empty() {
            return Some(binary);
        }
    }

    // Use `which` crate to locate the binary on PATH
    if let Some(path) = which::which("claude")
        .ok()
        .and_then(|path| path.to_str().map(|path| path.to_string()))
    {
        return Some(path);
    }

    if let Some(path) = resolve_claude_binary_from_login_shell() {
        return Some(path);
    }

    resolve_claude_binary_from_common_paths()
}

fn resolve_claude_binary_from_login_shell() -> Option<String> {
    run_login_shell_command("command -v claude")
}

fn resolve_login_shell_path() -> Option<String> {
    run_login_shell_command("echo $PATH")
}

fn resolve_claude_binary_from_common_paths() -> Option<String> {
    const COMMON_CLAUDE_PATHS: &[&str] = &["/opt/homebrew/bin/claude", "/usr/local/bin/claude"];
    for candidate in COMMON_CLAUDE_PATHS {
        if std::path::Path::new(candidate).is_file() {
            return Some((*candidate).to_string());
        }
    }
    None
}

fn run_login_shell_command(command: &str) -> Option<String> {
    let mut shell = std::process::Command::new("/bin/zsh");
    shell.args(["-lc", command]);
    let output = match super::process::capture(shell, None, Duration::from_secs(5)) {
        Ok(output) => output,
        Err(error) => {
            log::debug!("Claude login-shell discovery failed: {error}");
            return None;
        }
    };
    if !output.status.is_some_and(|status| status.success()) {
        return None;
    }

    let stdout = String::from_utf8(output.stdout).ok()?;
    let trimmed = stdout.lines().next().unwrap_or("").trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

#[derive(Debug, Clone)]
struct ClaudeCliCapture {
    usage_text: String,
    status_text: Option<String>,
}

fn run_claude_pty_usage(binary: &str) -> Result<ClaudeCliCapture, String> {
    let output = run_claude_pty_usage_with_args(binary, &["--allowed-tools", ""]);
    match output {
        Ok(value) => Ok(value),
        Err(error) => {
            if is_cli_unknown_option_allowed_tools(&error) {
                run_claude_pty_usage_with_args(binary, &[])
            } else {
                Err(error)
            }
        }
    }
}

#[derive(Debug, Clone)]
enum ClaudePtyStopReason {
    Timeout,
    StopNeedle(String),
    ChannelClosed,
}

#[derive(Debug, Clone)]
enum ClaudePtySessionError {
    LaunchFailed(String),
    ProcessExited(String),
}

#[derive(Debug, Clone, Copy)]
struct ClaudePtyPromptInfo {
    prompt_seen: bool,
    prompt_wait_ms: u128,
}

struct ClaudePtyCapture {
    output: Vec<u8>,
    stop_reason: ClaudePtyStopReason,
    prompt_info: ClaudePtyPromptInfo,
}

struct ClaudeCaptureOptions<'a> {
    timeout: Duration,
    idle_timeout: Option<Duration>,
    stop_on_substrings: &'a [&'a str],
    settle_after_stop: Duration,
    send_enter_every: Option<Duration>,
    prompt_tracking: bool,
    wait_for_prompt: Option<Duration>,
}

struct ClaudePtySession {
    child: super::process::OwnedPtyChild,
    // ConPTY pipe clones do not keep the pseudoconsole alive.
    master: Option<Box<dyn portable_pty::MasterPty + Send>>,
    writer: Box<dyn Write + Send>,
    receiver: mpsc::Receiver<Vec<u8>>,
    reader_thread: Option<thread::JoinHandle<std::io::Result<()>>>,
    reader_stopped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    started_at: Instant,
}

impl ClaudePtySession {
    fn start(binary: &str, extra_args: &[&str]) -> Result<Self, ClaudePtySessionError> {
        let pty_system = native_pty_system();
        let pty_pair = pty_system
            .openpty(PtySize {
                rows: 200,
                cols: 160,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;

        let working_dir = claude_probe_working_directory();
        if claude_cli_debug_enabled() {
            log::debug!(
                "Claude PTY starting (binary={binary}, args={:?}, cwd={})",
                extra_args,
                working_dir.display()
            );
        }

        let command = claude_cli_command(binary, extra_args, &working_dir);

        super::process::prepare_pty_reader(&*pty_pair.master)
            .map_err(ClaudePtySessionError::LaunchFailed)?;
        let mut reader = pty_pair
            .master
            .try_clone_reader()
            .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;
        let writer = pty_pair
            .master
            .take_writer()
            .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;
        let child = pty_pair
            .slave
            .spawn_command(command)
            .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;
        let child = super::process::OwnedPtyChild::new(child);
        drop(pty_pair.slave);
        let (sender, receiver) = mpsc::channel::<Vec<u8>>();
        let reader_stopped = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let reader_thread = thread::Builder::new()
            .spawn({
                let reader_stopped = reader_stopped.clone();
                move || {
                    super::process::read_pty(&mut reader, &reader_stopped, |chunk| {
                        Ok(sender.send(chunk.to_vec()).is_ok())
                    })
                }
            })
            .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;

        Ok(Self {
            child,
            master: Some(pty_pair.master),
            writer,
            receiver,
            reader_thread: Some(reader_thread),
            reader_stopped,
            started_at: Instant::now(),
        })
    }

    fn capture(
        &mut self,
        subcommand: &str,
        options: ClaudeCaptureOptions<'_>,
    ) -> Result<ClaudePtyCapture, ClaudePtySessionError> {
        let ClaudeCaptureOptions {
            timeout,
            idle_timeout,
            stop_on_substrings,
            settle_after_stop,
            send_enter_every,
            prompt_tracking,
            wait_for_prompt,
        } = options;
        let session_deadline = self.started_at + Duration::from_secs(45);
        let since_start = self.started_at.elapsed();
        if since_start < Duration::from_millis(400) {
            thread::sleep(Duration::from_millis(400) - since_start);
        }

        if wait_for_prompt.is_none() {
            self.drain_output();
        }
        let mut startup_output = Vec::new();

        let stop_needles: Vec<Vec<u8>> = stop_on_substrings
            .iter()
            .map(|item| item.as_bytes().to_vec())
            .collect();
        let send_on_substrings = [
            ("Do you trust the files in this folder?", "y\r"),
            ("Ready to code here?", "\r"),
            ("Press Enter to continue", "\r"),
            ("Show plan usage limits", "\r"),
            ("Show Claude Code status", "\r"),
        ];
        let send_needles: Vec<(Vec<u8>, Vec<u8>)> = send_on_substrings
            .iter()
            .map(|(needle, response)| (needle.as_bytes().to_vec(), response.as_bytes().to_vec()))
            .collect();
        let prompt_needles = ["❯", "Try \""];
        let prompt_needles: Vec<Vec<u8>> = prompt_needles
            .iter()
            .map(|needle| needle.as_bytes().to_vec())
            .collect();

        let cursor_query = [0x1B, 0x5B, 0x36, 0x6E];
        let cursor_reply = [0x1B, 0x5B, 0x31, 0x3B, 0x31, 0x52];

        let max_needle = stop_needles
            .iter()
            .map(|item| item.len())
            .chain(send_needles.iter().map(|item| item.0.len()))
            .chain(prompt_needles.iter().map(|item| item.len()))
            .chain([cursor_query.len()])
            .max()
            .unwrap_or(1);
        let mut rolling = RollingBuffer::new(max_needle);
        let mut triggered_sends: HashSet<Vec<u8>> = HashSet::new();
        let mut prompt_info = ClaudePtyPromptInfo {
            prompt_seen: false,
            prompt_wait_ms: 0,
        };
        let prompt_start = Instant::now();
        let mut next_cursor_check = Instant::now();

        if let Some(wait_duration) = wait_for_prompt {
            let prompt_deadline = (Instant::now() + wait_duration).min(session_deadline);
            let settle_idle_threshold = Duration::from_millis(500);
            let max_settle = Duration::from_secs(3);

            let mut needle_detected = false;
            let mut trust_keys_left = 4;
            let mut settle_start: Option<Instant> = None;
            let mut last_chunk_at = Instant::now();
            let mut prompt_wait_buffer: Vec<u8> = Vec::new();

            loop {
                let effective_deadline = match settle_start {
                    Some(began) => (began + max_settle).min(prompt_deadline + max_settle),
                    None => prompt_deadline,
                };
                if Instant::now() >= effective_deadline.min(session_deadline) {
                    break;
                }

                match self.receiver.recv_timeout(Duration::from_millis(80)) {
                    Ok(chunk) => {
                        last_chunk_at = Instant::now();
                        prompt_wait_buffer.extend_from_slice(&chunk);
                        let scan_data = rolling.append(&chunk);

                        if Instant::now() >= next_cursor_check
                            && !scan_data.is_empty()
                            && contains_bytes(&scan_data, &cursor_query)
                        {
                            self.writer.write_all(&cursor_reply).map_err(|error| {
                                ClaudePtySessionError::LaunchFailed(error.to_string())
                            })?;
                            next_cursor_check = Instant::now() + Duration::from_secs(1);
                        }

                        let stripped_for_send = if !send_needles.is_empty() {
                            Some(strip_ansi_bytes(&prompt_wait_buffer))
                        } else {
                            None
                        };
                        for (needle, response) in &send_needles {
                            if !triggered_sends.contains(needle)
                                && (contains_bytes(&scan_data, needle)
                                    || stripped_for_send
                                        .as_ref()
                                        .is_some_and(|stripped| contains_bytes(stripped, needle)))
                            {
                                self.writer.write_all(response).map_err(|error| {
                                    ClaudePtySessionError::LaunchFailed(error.to_string())
                                })?;
                                triggered_sends.insert(needle.clone());
                            }
                        }

                        let screen =
                            replay_claude_screen(&String::from_utf8_lossy(&prompt_wait_buffer));
                        let trust_pending =
                            screen.to_ascii_lowercase().contains("trust this folder")
                                || screen.to_ascii_lowercase().contains("quick safety check:");
                        if trust_pending
                            && trust_keys_left > 0
                            && let Some(keys) = workspace_trust_keys(&screen)
                        {
                            self.writer.write_all(keys.as_bytes()).map_err(|error| {
                                ClaudePtySessionError::LaunchFailed(error.to_string())
                            })?;
                            trust_keys_left -= 1;
                        }
                        if !needle_detected
                            && !trust_pending
                            && prompt_needles
                                .iter()
                                .any(|needle| contains_bytes(&scan_data, needle))
                        {
                            prompt_info.prompt_seen = true;
                            prompt_info.prompt_wait_ms = prompt_start.elapsed().as_millis();
                            needle_detected = true;
                            settle_start = Some(Instant::now());
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if needle_detected && last_chunk_at.elapsed() >= settle_idle_threshold {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break;
                    }
                }

                if needle_detected && last_chunk_at.elapsed() >= settle_idle_threshold {
                    break;
                }
            }

            startup_output = prompt_wait_buffer;
            rolling = RollingBuffer::new(max_needle);
        }

        let trimmed = subcommand.trim();
        if !trimmed.is_empty() {
            self.send_text(trimmed)
                .and_then(|()| self.send_text("\r"))
                .map_err(|_| {
                    ClaudePtySessionError::ProcessExited(
                        String::from_utf8_lossy(&startup_output).into_owned(),
                    )
                })?;
        }

        let start = Instant::now();
        let deadline = (start + timeout).min(session_deadline);
        let mut last_output_at = Instant::now();
        let mut last_enter_at = Instant::now();
        let mut stopped_early = false;
        let mut stop_reason = ClaudePtyStopReason::Timeout;
        let mut buffer: Vec<u8> = startup_output;

        while Instant::now() < deadline {
            let mut new_data: Vec<u8> = Vec::new();
            match self.receiver.recv_timeout(Duration::from_millis(60)) {
                Ok(chunk) => {
                    new_data.extend_from_slice(&chunk);
                    while let Ok(chunk) = self.receiver.try_recv() {
                        new_data.extend_from_slice(&chunk);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    stop_reason = ClaudePtyStopReason::ChannelClosed;
                    break;
                }
            }

            if !new_data.is_empty() {
                buffer.extend_from_slice(&new_data);
                last_output_at = Instant::now();
            }

            let scan_data = rolling.append(&new_data);

            if Instant::now() >= next_cursor_check
                && !scan_data.is_empty()
                && contains_bytes(&scan_data, &cursor_query)
            {
                self.writer
                    .write_all(&cursor_reply)
                    .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;
                next_cursor_check = Instant::now() + Duration::from_secs(1);
            }

            // Compute ANSI-stripped buffer once per iteration when new data arrived,
            // so cursor-positioning escapes don't prevent needle matching.
            let stripped_buffer =
                if !new_data.is_empty() && (!stop_needles.is_empty() || !send_needles.is_empty()) {
                    Some(strip_ansi_bytes(&buffer))
                } else {
                    None
                };

            for (needle, response) in &send_needles {
                if !triggered_sends.contains(needle)
                    && (contains_bytes(&scan_data, needle)
                        || stripped_buffer
                            .as_ref()
                            .is_some_and(|stripped| contains_bytes(stripped, needle)))
                {
                    self.writer
                        .write_all(response)
                        .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;
                    triggered_sends.insert(needle.clone());
                }
            }

            if prompt_tracking
                && !prompt_info.prompt_seen
                && prompt_needles
                    .iter()
                    .any(|needle| contains_bytes(&scan_data, needle))
            {
                prompt_info.prompt_seen = true;
                prompt_info.prompt_wait_ms = prompt_start.elapsed().as_millis();
            }

            if let Some((index, _)) = stop_needles.iter().enumerate().find(|(_, needle)| {
                contains_bytes(&scan_data, needle)
                    || stripped_buffer
                        .as_ref()
                        .is_some_and(|stripped| contains_bytes(stripped, needle))
            }) {
                stopped_early = true;
                stop_reason = ClaudePtyStopReason::StopNeedle(
                    String::from_utf8_lossy(&stop_needles[index]).to_string(),
                );
                break;
            }

            if let Some(idle_limit) = idle_timeout
                && !buffer.is_empty()
                && last_output_at.elapsed() >= idle_limit
            {
                stopped_early = true;
                stop_reason = ClaudePtyStopReason::StopNeedle("IdleTimeout".to_string());
                break;
            }

            if let Some(every) = send_enter_every
                && last_enter_at.elapsed() >= every
            {
                self.writer
                    .write_all(b"\r")
                    .map_err(|error| ClaudePtySessionError::LaunchFailed(error.to_string()))?;
                last_enter_at = Instant::now();
            }

            match self.child.try_wait() {
                Ok(Some(_)) => {
                    while let Ok(chunk) = self.receiver.try_recv() {
                        buffer.extend_from_slice(&chunk);
                    }
                    return Err(ClaudePtySessionError::ProcessExited(
                        String::from_utf8_lossy(&buffer).into_owned(),
                    ));
                }
                Ok(None) => {}
                Err(_) => {
                    return Err(ClaudePtySessionError::ProcessExited(
                        String::from_utf8_lossy(&buffer).into_owned(),
                    ));
                }
            }
        }

        if stopped_early {
            let settle_deadline = (Instant::now() + settle_after_stop).min(session_deadline);
            while Instant::now() < settle_deadline {
                match self.receiver.recv_timeout(Duration::from_millis(50)) {
                    Ok(chunk) => buffer.extend_from_slice(&chunk),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        stop_reason = ClaudePtyStopReason::ChannelClosed;
                        break;
                    }
                }
            }
        }

        Ok(ClaudePtyCapture {
            output: buffer,
            stop_reason,
            prompt_info,
        })
    }

    fn drain_output(&mut self) {
        while self.receiver.try_recv().is_ok() {}
    }

    fn send_text(&mut self, text: &str) -> Result<(), ClaudePtySessionError> {
        self.writer
            .write_all(text.as_bytes())
            .map_err(|_| ClaudePtySessionError::ProcessExited(String::new()))
    }

    fn shutdown(mut self) -> Result<(), String> {
        let cleanup = self.child.stop();
        drop(self.master.take());
        let reader = self
            .reader_thread
            .take()
            .map(|reader| super::process::finish_pty_reader(&self.reader_stopped, reader))
            .transpose();
        cleanup?;
        reader?;
        Ok(())
    }
}

impl Drop for ClaudePtySession {
    fn drop(&mut self) {
        if let Err(error) = self.child.stop() {
            log::error!("Claude child cleanup failed: {error}");
        }
        drop(self.master.take());
        if let Some(reader) = self.reader_thread.take()
            && let Err(error) = super::process::finish_pty_reader(&self.reader_stopped, reader)
        {
            log::error!("Claude reader cleanup failed: {error}");
        }
    }
}

fn run_claude_pty_usage_with_args(
    binary: &str,
    extra_args: &[&str],
) -> Result<ClaudeCliCapture, String> {
    let working_dir = claude_probe_working_directory();
    let mut session = ClaudePtySession::start(binary, extra_args).map_err(|error| match error {
        ClaudePtySessionError::LaunchFailed(message) => {
            format!("Failed to launch Claude CLI session: {message}")
        }
        ClaudePtySessionError::ProcessExited(output) => {
            format!("Claude CLI session exited. {output}")
        }
    })?;

    let usage_capture = session.capture(
        "/usage",
        ClaudeCaptureOptions {
            timeout: Duration::from_secs(20),
            idle_timeout: None,
            stop_on_substrings: &[
                "Current session",
                "Failed to load usage data",
                "failed to load usage data",
            ],
            settle_after_stop: Duration::from_secs(2),
            send_enter_every: Some(Duration::from_millis(800)),
            prompt_tracking: true,
            wait_for_prompt: Some(Duration::from_secs(6)),
        },
    );
    let status_capture = session.capture(
        "/status",
        ClaudeCaptureOptions {
            timeout: Duration::from_secs(12),
            idle_timeout: Some(Duration::from_secs(3)),
            stop_on_substrings: &[],
            settle_after_stop: Duration::from_millis(250),
            send_enter_every: None,
            prompt_tracking: false,
            wait_for_prompt: None,
        },
    );

    session.shutdown()?;

    let usage_capture = usage_capture.map_err(|error| match error {
        ClaudePtySessionError::LaunchFailed(message) => {
            format!("Failed to launch Claude CLI session: {message}")
        }
        ClaudePtySessionError::ProcessExited(output) => {
            format!("Claude CLI session exited. {output}")
        }
    })?;

    if usage_capture.output.is_empty() {
        return Err("Claude CLI session timed out.".to_string());
    }

    if claude_cli_debug_enabled() {
        dump_claude_cli_debug(
            binary,
            extra_args,
            &working_dir,
            &usage_capture.output,
            &usage_capture.stop_reason,
            usage_capture.prompt_info,
        );
    }

    let usage_text = String::from_utf8(usage_capture.output)
        .map_err(|_| "Claude CLI session timed out.".to_string())?;
    if is_cli_unknown_option_allowed_tools(&usage_text) {
        return Err(usage_text);
    }

    let status_text = match status_capture {
        Ok(capture) => String::from_utf8(capture.output).ok(),
        Err(_) => None,
    };

    Ok(ClaudeCliCapture {
        usage_text,
        status_text,
    })
}

fn is_cli_unknown_option_allowed_tools(error: &str) -> bool {
    let lower = error.to_ascii_lowercase();
    let mentions_unknown = lower.contains("unknown option")
        || lower.contains("unrecognized option")
        || lower.contains("unknown flag")
        || lower.contains("unrecognized flag");
    let mentions_allowed_tools =
        lower.contains("--allowed-tools") || lower.contains("--allowed tools");
    mentions_unknown && mentions_allowed_tools
}

fn claude_cli_debug_enabled() -> bool {
    match std::env::var("AGENT_STATS_CLAUDE_PTY_DEBUG") {
        Ok(value) => {
            let trimmed = value.trim();
            !trimmed.is_empty() && trimmed != "0"
        }
        Err(_) => false,
    }
}

fn dump_claude_cli_debug(
    binary: &str,
    extra_args: &[&str],
    working_dir: &std::path::Path,
    output: &[u8],
    stop_reason: &ClaudePtyStopReason,
    prompt_info: ClaudePtyPromptInfo,
) {
    let Some(path) = claude_cli_debug_path() else {
        return;
    };

    let timestamp = OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| OffsetDateTime::now_utc().to_string());
    let reason = format_stop_reason(stop_reason);
    let capture = replay_claude_screen(&String::from_utf8_lossy(output)).to_ascii_lowercase();
    let content = format!(
        "bytes={} session={} weekly={} percent={} loading={} subscription={} trust={} prompt={}",
        output.len(),
        capture.contains("current session"),
        capture.contains("current week"),
        capture.contains('%'),
        capture.contains("loading usage"),
        capture.contains("currently using your subscription"),
        capture.contains("trust"),
        capture.contains('❯')
    );
    let log_body = format!(
        "timestamp={timestamp}\nreason={reason}\nbinary={binary}\nargs={:?}\ncwd={}\nprompt_seen={}\nprompt_wait_ms={}\nraw_output:\n{}\n",
        extra_args,
        working_dir.display(),
        prompt_info.prompt_seen,
        prompt_info.prompt_wait_ms,
        content
    );

    if let Err(error) = std::fs::write(&path, log_body) {
        log::error!("Failed to write Claude CLI debug output: {error}");
    } else {
        log::debug!("Claude CLI debug output written to {}", path.display());
    }
}

fn format_stop_reason(reason: &ClaudePtyStopReason) -> String {
    match reason {
        ClaudePtyStopReason::Timeout => "Timeout".to_string(),
        ClaudePtyStopReason::StopNeedle(needle) => format!("StopNeedle({needle})"),
        ClaudePtyStopReason::ChannelClosed => "ChannelClosed".to_string(),
    }
}

fn claude_cli_debug_path() -> Option<std::path::PathBuf> {
    let base = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
    let dir = base.join(".agent-stats");
    if let Err(error) = std::fs::create_dir_all(&dir) {
        log::error!("Failed to create Claude CLI debug directory: {error}");
        return None;
    }
    Some(dir.join("claude-cli-debug.txt"))
}

fn claude_cli_command(
    binary: &str,
    extra_args: &[&str],
    working_dir: &std::path::Path,
) -> CommandBuilder {
    let mut command = CommandBuilder::new(binary);
    command.args(extra_args);
    command.cwd(working_dir);
    command.env_clear();
    for (key, value) in build_claude_cli_environment(working_dir) {
        command.env(key, value);
    }
    command
}

fn build_claude_cli_environment(working_dir: &std::path::Path) -> Vec<(String, String)> {
    let mut env: std::collections::HashMap<String, String> = std::env::vars().collect();
    env.remove("CODEXBAR_CLAUDE_OAUTH_TOKEN");
    env.remove("CODEXBAR_CLAUDE_OAUTH_SCOPES");
    let keys: Vec<String> = env.keys().cloned().collect();
    for key in keys {
        if key.starts_with("ANTHROPIC_") {
            env.remove(&key);
        }
    }
    if let Some(path) = resolve_login_shell_path() {
        env.insert("PATH".to_string(), path);
    }
    let home_dir = dirs::home_dir().unwrap_or_else(std::env::temp_dir);
    if env
        .get("HOME")
        .map(|value| value.is_empty())
        .unwrap_or(true)
    {
        env.insert("HOME".to_string(), home_dir.to_string_lossy().to_string());
    }
    if env
        .get("TERM")
        .map(|value| value.is_empty())
        .unwrap_or(true)
    {
        env.insert("TERM".to_string(), "xterm-256color".to_string());
    }
    if env
        .get("COLORTERM")
        .map(|value| value.is_empty())
        .unwrap_or(true)
    {
        env.insert("COLORTERM".to_string(), "truecolor".to_string());
    }
    if env
        .get("LANG")
        .map(|value| value.is_empty())
        .unwrap_or(true)
    {
        env.insert("LANG".to_string(), "en_US.UTF-8".to_string());
    }
    if !env.contains_key("CI") {
        env.insert("CI".to_string(), "0".to_string());
    }
    env.insert("PWD".to_string(), working_dir.to_string_lossy().to_string());
    env.into_iter().collect()
}

fn claude_probe_working_directory() -> std::path::PathBuf {
    let base = dirs::data_local_dir()
        .or_else(dirs::home_dir)
        .unwrap_or_else(std::env::temp_dir);
    let probe_dir = base.join("AgentStats").join("ClaudeProbe");
    if std::fs::create_dir_all(&probe_dir).is_ok() {
        probe_dir
    } else {
        std::env::temp_dir()
    }
}

struct RollingBuffer {
    max_len: usize,
    tail: Vec<u8>,
}

impl RollingBuffer {
    fn new(max_len: usize) -> Self {
        Self {
            max_len: max_len.max(1),
            tail: Vec::new(),
        }
    }

    fn append(&mut self, data: &[u8]) -> Vec<u8> {
        if data.is_empty() {
            return Vec::new();
        }
        let mut combined = Vec::with_capacity(self.tail.len() + data.len());
        combined.extend_from_slice(&self.tail);
        combined.extend_from_slice(data);
        if self.max_len > 1 {
            if combined.len() >= self.max_len - 1 {
                self.tail = combined[combined.len() - (self.max_len - 1)..].to_vec();
            } else {
                self.tail = combined.clone();
            }
        } else {
            self.tail.clear();
        }
        combined
    }
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

fn format_cli_environment_diagnostics(login_shell_path: Option<&str>) -> String {
    let current_path = std::env::var("PATH").ok();
    let configured_binary = std::env::var("CLAUDE_BINARY").ok();
    let mut parts = Vec::new();
    parts.push(format!(
        "PATH={}",
        current_path.as_deref().unwrap_or("<unset>")
    ));
    parts.push(format!(
        "CLAUDE_BINARY={}",
        configured_binary.as_deref().unwrap_or("<unset>")
    ));
    if let Some(path) = login_shell_path {
        parts.push(format!("login_shell_PATH={path}"));
    } else {
        parts.push("login_shell_PATH=<unavailable>".to_string());
    }
    format!(" ({})", parts.join(", "))
}

fn detect_cli_error(text: &str) -> Option<String> {
    let lower = text.to_lowercase();

    if lower.contains("token_expired") || lower.contains("token has expired") {
        return Some("Claude CLI token expired. Run `claude login` to refresh.".to_string());
    }
    if lower.contains("authentication_error") {
        return Some("Claude CLI authentication error. Run `claude login`.".to_string());
    }
    if lower.contains("failed to load usage data") {
        // Try to extract JSON error details
        if let Some(json_error) = extract_json_error_from_cli(text) {
            return Some(json_error);
        }
        return Some(
            "Claude CLI could not load usage data. Open the CLI and retry `/usage`.".to_string(),
        );
    }
    if lower.contains("do you trust the files in this folder?")
        && !lower.contains("current session")
    {
        return Some(
            "Claude CLI is waiting for a folder trust prompt. \
             Open `claude` once, choose \"Yes, proceed\", then retry."
                .to_string(),
        );
    }

    None
}

fn extract_json_error_from_cli(text: &str) -> Option<String> {
    // Look for a JSON object after "Failed to load usage data:"
    let marker = "Failed to load usage data:";
    let start = text.find(marker)?;
    let after = &text[start + marker.len()..];
    let brace_start = after.find('{')?;
    let brace_end = find_matching_brace(&after[brace_start..])?;
    let json_str = &after[brace_start..brace_start + brace_end + 1];

    let parsed: serde_json::Value = serde_json::from_str(json_str).ok()?;
    let error_obj = parsed.get("error")?;
    let message = error_obj
        .get("message")
        .and_then(|value| value.as_str())
        .map(|value| value.trim());
    let error_code = error_obj
        .get("details")
        .and_then(|details| details.get("error_code"))
        .and_then(|value| value.as_str())
        .map(|value| value.trim());

    let mut parts = Vec::new();
    if let Some(message) = message
        && !message.is_empty()
    {
        parts.push(message.to_string());
    }
    if let Some(code) = error_code
        && !code.is_empty()
    {
        parts.push(format!("({code})"));
    }

    if parts.is_empty() {
        return None;
    }

    let hint = parts.join(" ");
    if let Some(code) = error_code
        && code.to_lowercase().contains("token")
    {
        return Some(format!("{hint}. Run `claude login` to refresh."));
    }
    Some(format!("Claude CLI error: {hint}"))
}

fn find_matching_brace(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (index, character) in text.char_indices() {
        match character {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_cli_usage_with_status(
    text: &str,
    status_text: Option<&str>,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let lower = text.to_ascii_lowercase();
    let text = lower
        .rfind("settings:")
        .and_then(|offset| {
            let tail = &lower[offset..];
            (tail.contains("usage") && (tail.contains('%') || tail.contains("loading usage")))
                .then(|| &text[offset..])
        })
        .unwrap_or(text);
    if text.to_ascii_lowercase().contains("loading usage") && !text.contains('%') {
        return Err(provider_error(
            "Claude CLI /usage is still loading usage data.",
        ));
    }
    let lines: Vec<&str> = text.lines().collect();

    let session_percent = extract_percent_near_label(&lines, "Current session");
    let weekly_percent = extract_percent_near_label(&lines, "Current week (all models)");
    let opus_percent = extract_percent_near_labels(
        &lines,
        &[
            "Current week (Opus)",
            "Current week (Sonnet only)",
            "Current week (Sonnet)",
        ],
    );

    if session_percent.is_none() && weekly_percent.is_none() && opus_percent.is_none() {
        return Err(provider_error(
            "Could not parse Claude CLI usage: missing usage window data.",
        ));
    }

    let session_reset = extract_reset_near_label(&lines, "Current session");
    let weekly_reset = extract_reset_near_label(&lines, "Current week (all models)");
    let opus_reset = extract_reset_near_labels(
        &lines,
        &[
            "Current week (Opus)",
            "Current week (Sonnet only)",
            "Current week (Sonnet)",
        ],
    );

    let identity = parse_cli_identity_with_status(text, status_text);

    let primary =
        session_percent.map(|percent| make_cli_rate_window(percent, session_reset.as_deref()));
    let secondary =
        weekly_percent.map(|percent| make_cli_rate_window(percent, weekly_reset.as_deref()));
    let tertiary = opus_percent.map(|percent| make_cli_rate_window(percent, opus_reset.as_deref()));

    Ok(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary,
        secondary,
        tertiary,
        provider_cost: None,
        updated_at: OffsetDateTime::now_utc(),
        identity: Some(identity),
    })
}

fn make_cli_rate_window(percent_left: f64, reset_text: Option<&str>) -> RateWindow {
    let used_percent = (100.0 - percent_left).clamp(0.0, 100.0);
    let reset_description = reset_text
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());

    RateWindow {
        next_regen_percent: None,
        used_percent,
        window_minutes: None,
        resets_at: None,
        reset_description,
    }
}

fn parse_cli_identity_with_status(
    usage_text: &str,
    status_text: Option<&str>,
) -> ProviderIdentitySnapshot {
    let status_text = status_text.unwrap_or("");
    let email = extract_cli_field(usage_text, "Account:")
        .or_else(|| extract_cli_field(usage_text, "Email:"))
        .or_else(|| extract_cli_field(status_text, "Account:"))
        .or_else(|| extract_cli_field(status_text, "Email:"))
        .or_else(|| find_email_in_text(usage_text))
        .or_else(|| find_email_in_text(status_text));

    let organization = extract_cli_field(usage_text, "Org:")
        .or_else(|| extract_cli_field(usage_text, "Organization:"))
        .or_else(|| extract_cli_field(status_text, "Org:"))
        .or_else(|| extract_cli_field(status_text, "Organization:"))
        .and_then(|organization| {
            let trimmed = organization.trim().to_string();
            if trimmed.is_empty() {
                return None;
            }
            if let Some(ref email) = email
                && trimmed.to_lowercase().starts_with(&email.to_lowercase())
            {
                return None;
            }
            Some(trimmed)
        });

    let login_method =
        extract_login_method(status_text).or_else(|| extract_login_method(usage_text));

    ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Claude.to_string()),
        account_email: email,
        account_organization: organization,
        login_method,
    }
}

fn extract_cli_field(text: &str, label: &str) -> Option<String> {
    let lower_text = text.to_lowercase();
    let lower_label = label.to_lowercase();
    let pos = lower_text.find(&lower_label)?;
    // Advance past the label in the lowercased text first, then map back to the original text.
    // Both `pos` and the label length are measured in the lowercased domain; for ASCII labels
    // this matches the original, but for safety we index the lowercased text and then use
    // char-count to find the equivalent position in the original.
    let label_end_in_lower = pos + lower_label.len();
    let char_offset = lower_text[..label_end_in_lower].chars().count();
    let byte_offset: usize = text
        .char_indices()
        .nth(char_offset)
        .map(|(index, _)| index)?;
    let after = &text[byte_offset..];
    let line_end = after.find('\n').unwrap_or(after.len());
    let value = after[..line_end].trim().to_string();
    if value.is_empty() { None } else { Some(value) }
}

fn find_email_in_text(text: &str) -> Option<String> {
    // Simple email detection: look for word@word.word patterns
    for word in text.split_whitespace() {
        let trimmed = word.trim_matches(|character: char| {
            !character.is_alphanumeric()
                && character != '@'
                && character != '.'
                && character != '+'
                && character != '-'
                && character != '_'
        });
        if let Some(at_pos) = trimmed.find('@')
            && at_pos > 0
            && let Some(dot_pos) = trimmed[at_pos..].find('.')
            && dot_pos > 1
            && at_pos + dot_pos + 1 < trimmed.len()
        {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn extract_login_method(text: &str) -> Option<String> {
    // Try explicit "Login method:" field
    if let Some(method) = extract_cli_field(text, "Login method:") {
        let cleaned = clean_plan_name(&method);
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }

    // Look for "Claude <plan>" patterns like "Claude Max", "Claude Pro", etc.
    let lower = text.to_lowercase();
    for plan in ["max", "pro", "team", "enterprise", "ultra"] {
        let needle = format!("claude {plan}");
        if lower.contains(&needle) {
            let capitalized_plan = plan[..1].to_uppercase() + &plan[1..];
            return Some(format!("Claude {capitalized_plan}"));
        }
    }

    None
}

fn clean_plan_name(text: &str) -> String {
    // Strip residual ANSI-like bracket codes (e.g. "[22m")
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '[' {
            // Consume digits + trailing letter
            let mut is_ansi = false;
            let mut skipped = String::new();
            while let Some(&next) = chars.peek() {
                if next.is_ascii_digit() || next == ';' {
                    skipped.push(next);
                    chars.next();
                } else if next.is_ascii_alphabetic() && !skipped.is_empty() {
                    chars.next();
                    is_ansi = true;
                    break;
                } else {
                    break;
                }
            }
            if !is_ansi {
                result.push('[');
                result.push_str(&skipped);
            }
        } else {
            result.push(character);
        }
    }
    result.trim().to_string()
}

// ---------------------------------------------------------------------------
// CLI output parsing helpers
// ---------------------------------------------------------------------------

fn extract_percent_near_label(lines: &[&str], label: &str) -> Option<f64> {
    let label_lower = label.to_lowercase();
    let label_normalized = normalize_for_label(&label_lower).replace(' ', "");

    for (index, line) in lines.iter().enumerate() {
        let line_normalized = normalize_for_label(&line.to_lowercase()).replace(' ', "");
        if line_normalized.contains(&label_normalized) {
            // Scan up to 12 lines ahead for a percent value
            let window_end = (index + 12).min(lines.len());
            for (offset, candidate) in lines[index..window_end].iter().enumerate() {
                if offset > 0
                    && normalize_for_label(&candidate.to_lowercase()).starts_with("current")
                {
                    break;
                }
                if let Some(percent) = parse_percent_from_line(candidate) {
                    return Some(percent);
                }
            }
        }
    }
    None
}

fn extract_percent_near_labels(lines: &[&str], labels: &[&str]) -> Option<f64> {
    for label in labels {
        if let Some(value) = extract_percent_near_label(lines, label) {
            return Some(value);
        }
    }
    None
}

fn parse_percent_from_line(line: &str) -> Option<f64> {
    parse_percent_from_line_inner(line, false)
}

fn parse_percent_from_line_inner(line: &str, assume_remaining: bool) -> Option<f64> {
    // Look for patterns like "42%", "42.5 %", "42.5%"
    // Uses char iteration to handle Unicode whitespace (e.g. non-breaking space) before '%',
    // matching the Swift reference's \p{Zs}* pattern.
    let chars: Vec<char> = line.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_ascii_digit() {
            let start = index;
            while index < chars.len() && (chars[index].is_ascii_digit() || chars[index] == '.') {
                index += 1;
            }
            let number_str: String = chars[start..index].iter().collect();
            // Skip optional whitespace (including Unicode separator spaces)
            let mut search = index;
            while search < chars.len() && chars[search].is_whitespace() {
                search += 1;
            }
            if search < chars.len()
                && chars[search] == '%'
                && let Ok(value) = number_str.parse::<f64>()
            {
                let clamped = value.clamp(0.0, 100.0);
                let lower = line.to_lowercase();
                let used_keywords = ["used", "spent", "consumed"];
                let remaining_keywords = ["left", "remaining", "available"];

                if used_keywords.iter().any(|keyword| lower.contains(keyword)) {
                    return Some((100.0 - clamped).max(0.0));
                }
                if remaining_keywords
                    .iter()
                    .any(|keyword| lower.contains(keyword))
                {
                    return Some(clamped);
                }
                if assume_remaining {
                    return Some(clamped);
                }
                return None;
            }
        }
        index += 1;
    }
    None
}

fn extract_reset_near_label(lines: &[&str], label: &str) -> Option<String> {
    let label_lower = label.to_lowercase();
    let label_normalized = normalize_for_label(&label_lower);

    for (index, line) in lines.iter().enumerate() {
        let line_normalized = normalize_for_label(&line.to_lowercase());
        if line_normalized.contains(&label_normalized) {
            let window_end = (index + 14).min(lines.len());
            for (offset, candidate) in lines[index..window_end].iter().enumerate() {
                if offset > 0
                    && normalize_for_label(&candidate.to_lowercase()).starts_with("current")
                {
                    break;
                }
                if let Some(reset_text) = extract_reset_from_line(candidate) {
                    return Some(clean_reset_line(&reset_text));
                }
            }
        }
    }
    None
}

fn extract_reset_from_line(line: &str) -> Option<String> {
    let lower = line.to_lowercase();
    let pos_in_lower = lower.find("resets")?;
    // Map byte position from lowercased back to original using char count
    let char_offset = lower[..pos_in_lower].chars().count();
    let byte_offset: usize = line
        .char_indices()
        .nth(char_offset)
        .map(|(index, _)| index)?;
    Some(line[byte_offset..].trim().to_string())
}

fn extract_reset_near_labels(lines: &[&str], labels: &[&str]) -> Option<String> {
    for label in labels {
        if let Some(value) = extract_reset_near_label(lines, label) {
            return Some(value);
        }
    }
    None
}

fn clean_reset_line(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches(')').trim_end();
    let open_count = trimmed
        .chars()
        .filter(|&character| character == '(')
        .count();
    let close_count = trimmed
        .chars()
        .filter(|&character| character == ')')
        .count();
    if open_count > close_count {
        format!("{trimmed})")
    } else {
        trimmed.to_string()
    }
}

fn normalize_for_label(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
fn has_label_ci(text: &str, label: &str) -> bool {
    let normalized_text = normalize_for_label(&text.to_lowercase());
    let normalized_label = normalize_for_label(&label.to_lowercase());
    normalized_text.contains(&normalized_label)
}

// ---------------------------------------------------------------------------
// Version detection
// ---------------------------------------------------------------------------

fn detect_cli_version() -> Option<String> {
    let binary = resolve_claude_binary()?;
    let mut command = std::process::Command::new(&binary);
    command.arg("--version");
    let output = match super::process::capture(command, None, Duration::from_secs(5)) {
        Ok(output) => output,
        Err(error) => {
            log::debug!("Claude version detection failed: {error}");
            return None;
        }
    };
    if !output.status.is_some_and(|status| status.success()) {
        return None;
    }

    let text = String::from_utf8(output.stdout).ok()?;
    let cleaned = strip_ansi_codes(&text).trim().to_string();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

// ---------------------------------------------------------------------------
// ANSI stripping
// ---------------------------------------------------------------------------

fn strip_ansi_bytes(input: &[u8]) -> Vec<u8> {
    let mut result = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        if input[index] == 0x1b {
            index += 1;
            if index >= input.len() {
                break;
            }
            match input[index] {
                b'[' => {
                    // CSI sequence: ESC [ ... <final byte 0x40-0x7E>
                    index += 1;
                    while index < input.len() {
                        let byte = input[index];
                        index += 1;
                        if (0x40..=0x7E).contains(&byte) {
                            break;
                        }
                    }
                }
                b']' => {
                    // OSC sequence: ESC ] ... (BEL | ESC \)
                    index += 1;
                    while index < input.len() {
                        if input[index] == 0x07 {
                            index += 1;
                            break;
                        }
                        if input[index] == 0x1b
                            && index + 1 < input.len()
                            && input[index + 1] == b'\\'
                        {
                            index += 2;
                            break;
                        }
                        index += 1;
                    }
                }
                byte if (0x40..=0x5F).contains(&byte) => {
                    // Two-byte Fe sequence: ESC + byte in 0x40-0x5F
                    index += 1;
                }
                _ => {
                    // Unknown escape; skip the ESC and keep the next byte
                }
            }
        } else {
            result.push(input[index]);
            index += 1;
        }
    }
    result
}

fn workspace_trust_keys(screen: &str) -> Option<&'static str> {
    if !claude_probe_working_directory().ends_with("ClaudeProbe") {
        return Some("\x1b");
    }
    let lines: Vec<_> = screen.lines().collect();
    let option = lines.iter().position(|line| {
        line.to_ascii_lowercase()
            .contains("yes, i trust this folder")
    })?;
    let mut first = option;
    while first > 0 && !lines[first - 1].trim().is_empty() {
        first -= 1;
    }
    let mut last = option;
    while last + 1 < lines.len() && !lines[last + 1].trim().is_empty() {
        last += 1;
    }
    let marker = (first..=last).find(|index| {
        let line = lines[*index].trim_start();
        line.starts_with('❯') || line.starts_with('>')
    })?;
    Some(if marker == option {
        "\r"
    } else if marker < option {
        "\x1b[B"
    } else {
        "\x1b[A"
    })
}

fn replay_claude_screen(text: &str) -> String {
    if !text.contains("\x1b[") && !text.contains('\r') {
        return strip_ansi_codes(text);
    }
    let mut screen = vec![vec![' '; 160]; 200];
    let (mut row, mut column) = (0usize, 0usize);
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            '\x1b' => match characters.next() {
                Some('[') => {
                    let mut parameters = String::new();
                    let mut command = None;
                    for next in characters.by_ref() {
                        if ('@'..='~').contains(&next) {
                            command = Some(next);
                            break;
                        }
                        parameters.push(next);
                    }
                    if !parameters
                        .chars()
                        .all(|value| value.is_ascii_digit() || value == ';')
                    {
                        continue;
                    }
                    let values: Vec<usize> = parameters
                        .split(';')
                        .map(|value| value.parse::<usize>().unwrap_or(0).min(200))
                        .collect();
                    let first = values.first().copied().unwrap_or(0);
                    let distance = first.max(1);
                    match command {
                        Some('A') => row = row.saturating_sub(distance),
                        Some('B') => row = (row + distance).min(199),
                        Some('C') => column = (column + distance).min(159),
                        Some('D') => column = column.saturating_sub(distance),
                        Some('G') => column = distance.saturating_sub(1).min(159),
                        Some('H' | 'f') => {
                            row = distance.saturating_sub(1).min(199);
                            column = values
                                .get(1)
                                .copied()
                                .unwrap_or(1)
                                .max(1)
                                .saturating_sub(1)
                                .min(159);
                        }
                        Some('K') => match first {
                            0 => screen[row][column.min(159)..].fill(' '),
                            1 => screen[row][..=column.min(159)].fill(' '),
                            2 => screen[row].fill(' '),
                            _ => {}
                        },
                        Some('J') => match first {
                            0 => {
                                screen[row][column.min(159)..].fill(' ');
                                for line in screen.iter_mut().skip(row + 1) {
                                    line.fill(' ');
                                }
                            }
                            1 => {
                                for line in screen.iter_mut().take(row) {
                                    line.fill(' ');
                                }
                                screen[row][..=column.min(159)].fill(' ');
                            }
                            2 | 3 => {
                                for line in &mut screen {
                                    line.fill(' ');
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
                Some(']') => {
                    while let Some(next) = characters.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && characters.peek() == Some(&'\\') {
                            characters.next();
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' => column = 0,
            '\n' => {
                row += 1;
                column = 0;
            }
            '\x08' => column = column.saturating_sub(1),
            '\t' => column = ((column / 8 + 1) * 8).min(159),
            value if !value.is_control() => {
                if column >= 160 {
                    row += 1;
                    column = 0;
                }
                if row >= 200 {
                    screen.remove(0);
                    screen.push(vec![' '; 160]);
                    row = 199;
                }
                screen[row][column] = value;
                column += 1;
            }
            _ => {}
        }
        if row >= 200 {
            screen.remove(0);
            screen.push(vec![' '; 160]);
            row = 199;
        }
    }
    screen
        .iter()
        .map(|line| line.iter().collect::<String>().trim_end().to_string())
        .collect::<Vec<_>>()
        .join("\n")
        .trim_end()
        .to_string()
}

fn strip_ansi_codes(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\x1b' {
            match chars.peek() {
                Some(&'[') => {
                    // CSI sequence: ESC [ ... <final byte>
                    chars.next();
                    loop {
                        match chars.next() {
                            Some(next) if next.is_ascii_alphabetic() || next == '~' => break,
                            Some(_) => continue,
                            None => break,
                        }
                    }
                }
                Some(&']') => {
                    // OSC sequence: ESC ] ... (BEL | ESC \)
                    chars.next();
                    loop {
                        match chars.next() {
                            Some('\x07') => break,
                            Some('\x1b') if chars.peek() == Some(&'\\') => {
                                chars.next();
                                break;
                            }
                            Some(_) => continue,
                            None => break,
                        }
                    }
                }
                _ => {}
            }
        } else {
            result.push(character);
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Date/time helpers
// ---------------------------------------------------------------------------

fn parse_iso8601_datetime(text: &str) -> Option<OffsetDateTime> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339).ok()
}

fn format_reset_date(date: &OffsetDateTime) -> String {
    let format_description = time::format_description::parse(
        "[month repr:short] [day] at [hour repr:12]:[minute][period case:lower]",
    );
    match format_description {
        Ok(format) => date.format(&format).unwrap_or_else(|_| date.to_string()),
        Err(_) => date.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some("provider".to_string()),
    }
}

fn truncate_body(body: &str, max_length: usize) -> String {
    let cleaned = body.replace('\n', " ").replace('\r', "").trim().to_string();
    if cleaned.len() > max_length {
        // Find a char boundary at or before max_length to avoid panicking on multi-byte chars
        let truncation_point = (0..=max_length)
            .rev()
            .find(|&index| cleaned.is_char_boundary(index))
            .unwrap_or(0);
        format!("{}…", &cleaned[..truncation_point])
    } else {
        cleaned
    }
}

// ---------------------------------------------------------------------------
// OAuth API response types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct OAuthUsageResponse {
    #[serde(flatten)]
    additional: serde_json::Map<String, serde_json::Value>,
    five_hour: Option<OAuthUsageWindow>,
    seven_day: Option<OAuthUsageWindow>,
    #[allow(dead_code)]
    seven_day_oauth_apps: Option<OAuthUsageWindow>,
    seven_day_opus: Option<OAuthUsageWindow>,
    seven_day_sonnet: Option<OAuthUsageWindow>,
    #[allow(dead_code)]
    iguana_necktie: Option<OAuthUsageWindow>,
    extra_usage: Option<OAuthExtraUsage>,
}

#[derive(Debug, Deserialize)]
struct OAuthUsageWindow {
    utilization: Option<f64>,
    resets_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OAuthExtraUsage {
    is_enabled: Option<bool>,
    monthly_limit: Option<f64>,
    used_credits: Option<f64>,
    #[allow(dead_code)]
    utilization: Option<f64>,
    currency: Option<String>,
}

#[cfg(test)]
mod tests {
    #[test]
    fn reset_lookahead_does_not_borrow_the_next_window() {
        let snapshot = parse_cli_usage_with_status(
            "Current session\n10% used\nCurrent week (all models)\n20% used\nResets tomorrow",
            None,
        )
        .expect("CLI fixture");
        assert!(
            snapshot
                .primary
                .expect("session")
                .reset_description
                .is_none()
        );
        assert_eq!(
            snapshot
                .secondary
                .expect("week")
                .reset_description
                .as_deref(),
            Some("Resets tomorrow")
        );
    }
    #[test]
    fn auto_source_order_matches_runtime_and_platform() {
        assert_eq!(
            auto_sources(ProviderRuntime::App, false),
            vec![
                ProviderSourceMode::Oauth,
                ProviderSourceMode::Cli,
                ProviderSourceMode::Web
            ]
        );
        assert_eq!(
            auto_sources(ProviderRuntime::Cli, false),
            vec![ProviderSourceMode::Web, ProviderSourceMode::Cli]
        );
        assert_eq!(
            auto_sources(ProviderRuntime::Cli, true),
            vec![
                ProviderSourceMode::Web,
                ProviderSourceMode::Oauth,
                ProviderSourceMode::Cli
            ]
        );
    }

    #[test]
    fn trust_dialog_keys_follow_selected_option() {
        assert_eq!(
            workspace_trust_keys(
                "Quick safety check:\n  > No, exit\n    Yes, I trust this folder\nEnter to confirm"
            ),
            Some("\x1b[B")
        );
        assert_eq!(
            workspace_trust_keys(
                "Quick safety check:\n    No, exit\n  > Yes, I trust this folder\nEnter to confirm"
            ),
            Some("\r")
        );
        assert_eq!(
            workspace_trust_keys(
                "Quick safety check:\n❯ 1. Yes, I trust this folder\n  2. No, exit"
            ),
            Some("\r")
        );
        assert_eq!(
            workspace_trust_keys(
                "Quick safety check:\n  1. Yes, I trust this folder\n❯ 2. No, exit"
            ),
            Some("\x1b[A")
        );
        assert_eq!(
            workspace_trust_keys("❯ unrelated prompt\n\n1. Yes, I trust this folder"),
            None
        );
    }

    #[test]
    fn replay_replaces_old_usage_and_positions_labels() {
        let screen = replay_claude_screen(
            "\x1b[2J\x1b[1;1HCurrent session\r\n90% used\x1b[2;1H\x1b[2K23% used",
        );
        let snapshot = parse_cli_usage_with_status(&screen, None).expect("replayed quota");
        assert_eq!(snapshot.primary.expect("session").used_percent, 23.0);
    }

    #[test]
    fn latest_loading_panel_does_not_return_old_usage() {
        assert!(
            parse_cli_usage_with_status(
                "Settings: Usage\nCurrent session\n90% used\nSettings: Usage\nLoading usage data",
                None
            )
            .is_err()
        );
    }

    #[test]
    #[ignore = "Reads live CLI usage; emits only known-state flags"]
    fn live_cli_capture_shape() {
        let binary = resolve_claude_binary().expect("installed CLI");
        let capture = run_claude_pty_usage(&binary).expect("capture");
        let screen = replay_claude_screen(&capture.usage_text);
        let lower = screen.to_ascii_lowercase();
        for marker in [
            "current session",
            "current week",
            "%",
            "loading usage",
            "currently using your subscription",
            "trust",
            "usage",
            "settings",
            "login",
            "sign in",
            "welcome",
            "❯",
        ] {
            eprintln!("{marker}: {}", lower.contains(marker));
        }
        eprintln!(
            "raw_bytes={} screen_chars={} parsed={}",
            capture.usage_text.len(),
            screen.chars().count(),
            parse_cli_usage_with_status(&screen, None).is_ok()
        );
    }

    #[test]
    fn cursor_positioned_session_label_is_recognized() {
        let snapshot =
            parse_cli_usage_with_status("Currentsession\n23% used", None).expect("session quota");
        assert_eq!(snapshot.primary.expect("session").used_percent, 23.0);
    }

    #[test]
    fn weekly_only_does_not_invent_session_usage() {
        let snapshot = parse_cli_usage_with_status("Current week (all models)\n42% used", None)
            .expect("weekly quota");
        assert!(snapshot.primary.is_none());
        assert_eq!(snapshot.secondary.expect("weekly").used_percent, 42.0);
    }

    #[test]
    fn unrelated_context_meter_is_not_usage() {
        assert!(parse_cli_usage_with_status("Context remaining 90%", None).is_err());
    }

    #[test]
    fn missing_session_percentage_does_not_borrow_weekly_value() {
        let snapshot = parse_cli_usage_with_status(
            "Current session\nLoading...\nCurrent week (all models)\n42% used",
            None,
        )
        .expect("weekly quota");
        assert!(snapshot.primary.is_none());
        assert_eq!(snapshot.secondary.expect("weekly").used_percent, 42.0);
    }

    #[test]
    fn named_windows_flow_through_web_and_oauth_parsing() {
        let fixture = serde_json::json!({
            "five_hour": {"utilization": 10},
            "limits": [
                {"kind":"weekly_scoped","group":"weekly","percent":42,"is_active":false,"scope":{"model":{"id":"fable","display_name":"Fable"}}},
                {"kind":"weekly_scoped","group":"weekly","percent":99,"scope":{"model":{"id":"all-models","display_name":"All models"}}}
            ],
            "routines":{"utilization":15}
        });
        let oauth: OAuthUsageResponse =
            serde_json::from_value(fixture.clone()).expect("oauth fixture");
        let credentials = OAuthCredentials {
            access_token: String::new(),
            refresh_token: None,
            expires_at: None,
            scopes: vec![],
            rate_limit_tier: None,
            from_environment: true,
        };
        let windows = map_oauth_usage(&oauth, &credentials)
            .expect("oauth usage")
            .extra_rate_windows
            .expect("oauth windows");
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].id, "claude-weekly-scoped-fable");
        assert_eq!(windows[0].window.used_percent, 42.0);
        assert_eq!(windows[1].title, "Daily Routines");
        assert_eq!(windows[1].window.used_percent, 15.0);
        let web = parse_web_usage_response(&fixture).expect("web fixture");
        assert_eq!(web.extra_rate_windows, Some(windows));
    }

    use super::*;

    #[test]
    fn credential_paths_respect_secure_storage_precedence() {
        let home = std::path::Path::new("/fixture");
        assert_eq!(
            credentials_path(home, Some("/profile"), Some("/secure")),
            std::path::PathBuf::from("/secure/.credentials.json")
        );
        assert_eq!(
            credentials_path(home, Some("/profile"), Some("")),
            std::path::PathBuf::from("/fixture/.claude/.credentials.json")
        );
        assert_eq!(
            credentials_path(home, Some("/profile"), None),
            std::path::PathBuf::from("/profile/.credentials.json")
        );
    }

    #[test]
    fn repeated_credential_reads_preserve_expiry_and_scopes() {
        let fixture = r#"{"claudeAiOauth":{"accessToken":"fixture","expiresAt":1000,"scopes":["user:inference"]}}"#;
        for _ in 0..2 {
            let credentials = parse_oauth_credentials(fixture).expect("fixture");
            assert!(credentials.is_expired());
            assert!(!credentials.has_usage_scope());
        }
        assert!(parse_oauth_credentials("{}").is_err());
        assert!(parse_oauth_credentials("{").is_err());
        let missing_expiry = parse_oauth_credentials(
            r#"{"claudeAiOauth":{"accessToken":"fixture","scopes":["user:profile"]}}"#,
        )
        .expect("fixture");
        assert!(missing_expiry.is_expired());
    }

    #[test]
    fn oauth_extra_usage_converts_cents_once_even_for_large_caps() {
        let extra = serde_json::from_str::<OAuthExtraUsage>(
            r#"{"is_enabled":true,"used_credits":150000,"monthly_limit":200000,"currency":" USD "}"#
        ).expect("cost fixture");
        for (plan, period) in [
            (Some("Claude Pro"), "Monthly cap"),
            (Some("Claude Enterprise"), "Spend limit"),
            (None, "Monthly cap"),
        ] {
            let cost = map_oauth_extra_usage(&Some(serde_json::from_str::<OAuthExtraUsage>(
                r#"{"is_enabled":true,"used_credits":150000,"monthly_limit":200000,"currency":" USD "}"#
            ).expect("cost fixture")), plan).expect("enabled cost");
            assert_eq!((cost.used, cost.limit), (1500.0, 2000.0));
            assert_eq!(cost.currency_code, "USD");
            assert_eq!(cost.period.as_deref(), Some(period));
        }
        assert!(
            map_oauth_extra_usage(
                &Some(OAuthExtraUsage {
                    is_enabled: Some(false),
                    ..extra
                }),
                None
            )
            .is_none()
        );
    }

    #[test]
    fn test_strip_ansi_codes() {
        assert_eq!(
            strip_ansi_codes("hello \x1b[32mworld\x1b[0m"),
            "hello world"
        );
        assert_eq!(strip_ansi_codes("no codes"), "no codes");
        assert_eq!(strip_ansi_codes("\x1b[1;34mblue\x1b[0m"), "blue");
    }

    #[test]
    fn test_parse_percent_from_line() {
        assert_eq!(parse_percent_from_line("42% remaining"), Some(42.0));
        assert_eq!(parse_percent_from_line("75% used"), Some(25.0));
        assert_eq!(parse_percent_from_line("100% left"), Some(100.0));
        assert_eq!(parse_percent_from_line("0% remaining"), Some(0.0));
        assert_eq!(parse_percent_from_line("50.5 % remaining"), Some(50.5));
        assert_eq!(parse_percent_from_line("no percent here"), None);
    }

    #[test]
    fn test_extract_percent_near_label() {
        let lines = vec![
            "Current session",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━",
            "75% remaining",
            "",
            "Current week (all models)",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━",
            "60% remaining",
        ];
        assert_eq!(
            extract_percent_near_label(&lines, "Current session"),
            Some(75.0)
        );
        assert_eq!(
            extract_percent_near_label(&lines, "Current week"),
            Some(60.0)
        );
    }

    #[test]
    fn test_infer_plan_from_tier() {
        assert_eq!(
            infer_plan_from_tier(Some("max_5x")),
            Some("Claude Max".to_string())
        );
        assert_eq!(
            infer_plan_from_tier(Some("pro")),
            Some("Claude Pro".to_string())
        );
        assert_eq!(
            infer_plan_from_tier(Some("team_default")),
            Some("Claude Team".to_string())
        );
        assert_eq!(
            infer_plan_from_tier(Some("enterprise")),
            Some("Claude Enterprise".to_string())
        );
        assert_eq!(infer_plan_from_tier(Some("free")), None);
        assert_eq!(infer_plan_from_tier(None), None);
    }

    #[test]
    fn test_is_cli_unknown_option_allowed_tools() {
        assert!(is_cli_unknown_option_allowed_tools(
            "error: unknown option '--allowed-tools'"
        ));
        assert!(is_cli_unknown_option_allowed_tools(
            "Error: unrecognized option '--allowed tools'"
        ));
        assert!(!is_cli_unknown_option_allowed_tools(
            "error: unknown option '--no-input'"
        ));
        assert!(!is_cli_unknown_option_allowed_tools(
            "claude exited with status 1"
        ));
    }

    #[test]
    fn test_detect_cli_error() {
        assert!(detect_cli_error("Your token_expired, please login again").is_some());
        assert!(detect_cli_error("authentication_error occurred").is_some());
        assert!(detect_cli_error("Failed to load usage data: something").is_some());
        assert!(detect_cli_error("Current session\n75% remaining").is_none());
    }

    #[test]
    fn test_find_email_in_text() {
        assert_eq!(
            find_email_in_text("Account: user@example.com"),
            Some("user@example.com".to_string())
        );
        assert_eq!(find_email_in_text("no email here"), None);
    }

    #[test]
    fn test_clean_plan_name() {
        assert_eq!(clean_plan_name("Claude Max"), "Claude Max");
        assert_eq!(clean_plan_name("[22mClaude Pro"), "Claude Pro");
        assert_eq!(clean_plan_name("Claude [1mMax[22m"), "Claude Max");
    }

    #[test]
    fn test_truncate_body() {
        assert_eq!(truncate_body("short", 100), "short");
        assert_eq!(truncate_body("hello world", 5), "hello…");
    }

    #[test]
    fn test_extract_reset_near_label() {
        let lines = vec![
            "Current session",
            "━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━",
            "75% remaining",
            "Resets at 3pm (America/New_York)",
        ];
        let result = extract_reset_near_label(&lines, "Current session");
        assert!(result.is_some());
        let reset = result.as_deref().unwrap_or("");
        assert!(reset.contains("Resets"));
    }

    #[test]
    fn test_extract_json_error_from_cli() {
        let text = r#"Failed to load usage data: {"error":{"message":"Token expired","details":{"error_code":"token_expired"}}}"#;
        let result = extract_json_error_from_cli(text);
        assert!(result.is_some());
        let msg = result.as_deref().unwrap_or("");
        assert!(msg.contains("Token expired"));
        assert!(msg.contains("token_expired"));
    }

    #[test]
    fn test_find_matching_brace() {
        assert_eq!(find_matching_brace("{}"), Some(1));
        assert_eq!(find_matching_brace("{\"a\":{}}"), Some(7));
        assert_eq!(find_matching_brace("{unclosed"), None);
    }

    #[test]
    fn test_normalize_for_label() {
        assert_eq!(
            normalize_for_label("  current   session  "),
            "current session"
        );
    }

    #[test]
    fn test_has_label_ci() {
        assert!(has_label_ci("  Current  WEEK  stuff", "current week"));
        assert!(!has_label_ci("something else", "current week"));
    }

    #[test]
    fn test_clean_reset_line() {
        assert_eq!(
            clean_reset_line("Resets at 3pm (America/New_York)"),
            "Resets at 3pm (America/New_York)"
        );
        assert_eq!(
            clean_reset_line("Resets at 3pm (America/New_York))"),
            "Resets at 3pm (America/New_York)"
        );
    }

    #[test]
    fn test_map_oauth_window() {
        let window = OAuthUsageWindow {
            utilization: Some(42.5),
            resets_at: Some("2026-01-28T15:00:00Z".to_string()),
        };
        let result = map_oauth_window(&Some(window), Some(300));
        assert!(result.is_some());
        let rate_window = result.as_ref().unwrap();
        assert_eq!(rate_window.used_percent, 42.5);
        assert_eq!(rate_window.window_minutes, Some(300));
        assert!(rate_window.resets_at.is_some());
    }

    #[test]
    fn test_map_oauth_window_missing_utilization() {
        let window = OAuthUsageWindow {
            utilization: None,
            resets_at: Some("2026-01-28T15:00:00Z".to_string()),
        };
        let result = map_oauth_window(&Some(window), Some(300));
        assert!(result.is_none());
    }

    #[test]
    fn test_parse_cli_usage_full() {
        let text = "\
Current session
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
75% remaining
Resets at 5pm (UTC)

Current week (all models)
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
60% remaining
Resets Jan 30 at 12am (UTC)

Account: user@example.com
Org: My Team
";
        let result = parse_cli_usage_with_status(text, None);
        assert!(result.is_ok());
        let snapshot = result.unwrap();
        let primary = snapshot.primary.as_ref().unwrap();
        assert!((primary.used_percent - 25.0).abs() < 0.01);
        let secondary = snapshot.secondary.as_ref().unwrap();
        assert!((secondary.used_percent - 40.0).abs() < 0.01);
        let identity = snapshot.identity.as_ref().unwrap();
        assert_eq!(identity.account_email.as_deref(), Some("user@example.com"));
        assert_eq!(identity.account_organization.as_deref(), Some("My Team"));
    }

    #[test]
    fn test_parse_cli_usage_current_format() {
        let text = "\
▐▛███▜▌   Claude Code v2.1.20
▝▜█████▛▘  Opus 4.5 · Claude Max
  ▘▘ ▝▝    ~/Projects/agent-limits

❯ /usage
────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
 ──────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────
  Settings:  Status   Config   Usage  (←/→ or tab to cycle)


  Current session
  ██████████                                         20% used
  Resets 8:59pm (America/Los_Angeles)

  Current week (all models)
  ███████████                                        22% used
  Resets 4:59am (America/Los_Angeles)

  Current week (Sonnet only)
  █▌                                                 3% used
  Resets Feb 2 at 11:59am (America/Los_Angeles)

  Esc to cancel
";
        let result = parse_cli_usage_with_status(text, None);
        assert!(result.is_ok());
        let snapshot = result.unwrap();
        let primary = snapshot.primary.as_ref().unwrap();
        assert!((primary.used_percent - 20.0).abs() < 0.01);
        let secondary = snapshot.secondary.as_ref().unwrap();
        assert!((secondary.used_percent - 22.0).abs() < 0.01);
        let tertiary = snapshot.tertiary.as_ref().unwrap();
        assert!((tertiary.used_percent - 3.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_cli_identity_status_fallback() {
        let usage = "\
Current session
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
75% remaining
Resets at 5pm (UTC)
";
        let status = "\
Account: status@example.com
Org: Status Team
Login method: Claude Pro
";
        let result = parse_cli_usage_with_status(usage, Some(status));
        assert!(result.is_ok());
        let snapshot = result.unwrap();
        let identity = snapshot.identity.as_ref().unwrap();
        assert_eq!(
            identity.account_email.as_deref(),
            Some("status@example.com")
        );
        assert_eq!(
            identity.account_organization.as_deref(),
            Some("Status Team")
        );
        assert_eq!(identity.login_method.as_deref(), Some("Claude Pro"));
    }

    #[test]
    fn test_rescale_extra_usage_non_enterprise() {
        let cost = ProviderCostSnapshot {
            next_regen_amount: None,
            used: 50.0,
            limit: 2000.0,
            currency_code: "USD".to_string(),
            period: Some("Monthly".to_string()),
            resets_at: None,
            updated_at: OffsetDateTime::now_utc(),
        };
        let rescaled = rescale_extra_usage_cost_if_needed(cost, Some("Claude Pro"));
        assert!(rescaled.is_some());
        let rescaled = rescaled.unwrap();
        assert!((rescaled.limit - 20.0).abs() < 0.01);
        assert!((rescaled.used - 0.5).abs() < 0.01);
    }

    #[test]
    fn test_rescale_extra_usage_enterprise_no_rescale() {
        let cost = ProviderCostSnapshot {
            next_regen_amount: None,
            used: 5000.0,
            limit: 50000.0,
            currency_code: "USD".to_string(),
            period: Some("Monthly".to_string()),
            resets_at: None,
            updated_at: OffsetDateTime::now_utc(),
        };
        let rescaled = rescale_extra_usage_cost_if_needed(cost, Some("Claude Enterprise"));
        assert!(rescaled.is_some());
        let rescaled = rescaled.unwrap();
        assert!((rescaled.limit - 50000.0).abs() < 0.01);
    }

    // -----------------------------------------------------------------------
    // Web API tests
    // -----------------------------------------------------------------------

    #[test]
    fn test_extract_session_key_from_cookie_header() {
        assert_eq!(
            extract_session_key("sessionKey=sk-ant-abc123"),
            Some("sk-ant-abc123".to_string())
        );
        assert_eq!(
            extract_session_key("other=foo; sessionKey=sk-ant-xyz; bar=baz"),
            Some("sk-ant-xyz".to_string())
        );
        assert_eq!(extract_session_key("sessionKey=not-valid"), None);
        assert_eq!(extract_session_key("nokey=here"), None);
        assert_eq!(extract_session_key(""), None);
    }

    #[test]
    fn test_extract_session_key_bare_token() {
        assert_eq!(
            extract_session_key("sk-ant-bare-token"),
            Some("sk-ant-bare-token".to_string())
        );
        // With semicolons it should not match as bare token
        assert_eq!(extract_session_key("sk-ant-x; other=y"), None);
    }

    #[test]
    fn test_parse_web_usage_response() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{
                "five_hour": {"utilization": 35.0, "resets_at": "2026-01-28T15:00:00Z"},
                "seven_day": {"utilization": 20.5, "resets_at": "2026-02-03T00:00:00Z"},
                "seven_day_sonnet": {"utilization": 10.0, "resets_at": "2026-02-03T00:00:00Z"}
            }"#,
        )
        .expect("valid JSON");

        let result = parse_web_usage_response(&json);
        assert!(result.is_ok());
        let data = result.unwrap();
        assert!((data.primary.used_percent - 35.0).abs() < 0.01);
        assert_eq!(data.primary.window_minutes, Some(300));
        assert!(data.primary.resets_at.is_some());
        assert!(data.secondary.is_some());
        let secondary = data.secondary.unwrap();
        assert!((secondary.used_percent - 20.5).abs() < 0.01);
        assert!(data.tertiary.is_some());
        let tertiary = data.tertiary.unwrap();
        assert!((tertiary.used_percent - 10.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_web_usage_response_integer_utilization() {
        let json: serde_json::Value =
            serde_json::from_str(r#"{"five_hour": {"utilization": 42, "resets_at": null}}"#)
                .expect("valid JSON");

        let result = parse_web_usage_response(&json);
        assert!(result.is_ok());
        let data = result.unwrap();
        assert!((data.primary.used_percent - 42.0).abs() < 0.01);
    }

    #[test]
    fn test_parse_web_usage_response_missing_session() {
        let json: serde_json::Value =
            serde_json::from_str(r#"{"seven_day": {"utilization": 20.0}}"#).expect("valid JSON");

        let result = parse_web_usage_response(&json);
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_web_window() {
        let json: serde_json::Value = serde_json::from_str(
            r#"{"seven_day": {"utilization": 55.5, "resets_at": "2026-02-03T00:00:00Z"}}"#,
        )
        .expect("valid JSON");

        let window = parse_web_window(&json, "seven_day", Some(10080));
        assert!(window.is_some());
        let window = window.unwrap();
        assert!((window.used_percent - 55.5).abs() < 0.01);
        assert_eq!(window.window_minutes, Some(10080));
        assert!(window.resets_at.is_some());
    }

    #[test]
    fn test_parse_web_window_missing_key() {
        let json: serde_json::Value = serde_json::from_str(r#"{}"#).expect("valid JSON");
        assert!(parse_web_window(&json, "seven_day", None).is_none());
    }

    #[test]
    fn test_parse_web_window_missing_utilization() {
        let json: serde_json::Value =
            serde_json::from_str(r#"{"seven_day": {"resets_at": "2026-02-03T00:00:00Z"}}"#)
                .expect("valid JSON");
        assert!(parse_web_window(&json, "seven_day", None).is_none());
    }

    #[test]
    fn test_infer_plan_from_web_account() {
        assert_eq!(
            infer_plan_from_web_account(Some("max_5x"), None),
            Some("Claude Max".to_string())
        );
        assert_eq!(
            infer_plan_from_web_account(Some("pro"), None),
            Some("Claude Pro".to_string())
        );
        assert_eq!(
            infer_plan_from_web_account(Some("team_default"), None),
            Some("Claude Team".to_string())
        );
        assert_eq!(
            infer_plan_from_web_account(Some("enterprise"), None),
            Some("Claude Enterprise".to_string())
        );
        assert_eq!(
            infer_plan_from_web_account(Some("claude_tier"), Some("stripe")),
            Some("Claude Pro".to_string())
        );
        assert_eq!(infer_plan_from_web_account(Some("free"), None), None);
        assert_eq!(infer_plan_from_web_account(None, None), None);
    }

    #[test]
    fn test_web_organization_response_capabilities() {
        let org = WebOrganizationResponse {
            uuid: "test-uuid".to_string(),
            name: Some("Test Org".to_string()),
            capabilities: Some(vec!["chat".to_string(), "api".to_string()]),
        };
        assert!(org.has_chat_capability());
        assert!(!org.is_api_only());

        let api_only = WebOrganizationResponse {
            uuid: "api-uuid".to_string(),
            name: None,
            capabilities: Some(vec!["api".to_string()]),
        };
        assert!(!api_only.has_chat_capability());
        assert!(api_only.is_api_only());

        let empty = WebOrganizationResponse {
            uuid: "empty-uuid".to_string(),
            name: None,
            capabilities: None,
        };
        assert!(!empty.has_chat_capability());
        assert!(!empty.is_api_only());
    }

    // -----------------------------------------------------------------------
    // truncate_body UTF-8 safety
    // -----------------------------------------------------------------------

    #[test]
    fn test_truncate_body_multibyte_safety() {
        // "héllo" – 'é' is 2 bytes in UTF-8, so truncating at byte 2 would split it
        let result = truncate_body("héllo", 2);
        // Should truncate to "h" (1 char) rather than panicking
        assert_eq!(result, "h…");
    }

    #[test]
    fn test_truncate_body_emoji_safety() {
        // "🎉ab" – '🎉' is 4 bytes
        let result = truncate_body("🎉ab", 3);
        // max_length=3 is inside the emoji, so it truncates before it
        assert_eq!(result, "…");
    }

    // -----------------------------------------------------------------------
    // Unicode whitespace before % (parity with Swift's \p{Zs}*)
    // -----------------------------------------------------------------------

    #[test]
    fn test_parse_percent_unicode_whitespace() {
        // Non-breaking space (U+00A0) before %
        assert_eq!(parse_percent_from_line("42\u{00A0}% remaining"), Some(42.0));
    }

    #[test]
    fn test_parse_percent_no_whitespace() {
        assert_eq!(parse_percent_from_line("75% remaining"), Some(75.0));
    }

    // -----------------------------------------------------------------------
    // extract_cli_field
    // -----------------------------------------------------------------------

    #[test]
    fn test_extract_cli_field_basic() {
        assert_eq!(
            extract_cli_field("Account: user@example.com\nOrg: test", "Account:"),
            Some("user@example.com".to_string())
        );
        assert_eq!(
            extract_cli_field("Account: user@example.com\nOrg: test", "Org:"),
            Some("test".to_string())
        );
    }

    #[test]
    fn test_extract_cli_field_case_insensitive() {
        assert_eq!(
            extract_cli_field("ACCOUNT: user@example.com", "Account:"),
            Some("user@example.com".to_string())
        );
    }

    #[test]
    fn test_extract_cli_field_missing() {
        assert_eq!(extract_cli_field("no label here", "Account:"), None);
    }

    // -----------------------------------------------------------------------
    // extract_reset_from_line
    // -----------------------------------------------------------------------

    #[test]
    fn test_extract_reset_from_line() {
        let result = extract_reset_from_line("Resets at 3pm (America/New_York)");
        assert_eq!(result.as_deref(), Some("Resets at 3pm (America/New_York)"));
    }

    #[test]
    fn test_extract_reset_from_line_no_reset() {
        assert_eq!(extract_reset_from_line("75% remaining"), None);
    }

    // -----------------------------------------------------------------------
    // strip_ansi_bytes
    // -----------------------------------------------------------------------

    #[test]
    fn test_strip_ansi_bytes_csi() {
        // CSI cursor positioning: ESC[15;3H
        let input = b"\x1b[15;3HCurrent\x1b[15;11Hsession";
        let stripped = strip_ansi_bytes(input);
        assert_eq!(stripped, b"Currentsession");
    }

    #[test]
    fn test_strip_ansi_bytes_osc_bel_terminated() {
        // OSC terminated by BEL (0x07)
        let input = b"\x1b]0;window title\x07hello";
        let stripped = strip_ansi_bytes(input);
        assert_eq!(stripped, b"hello");
    }

    #[test]
    fn test_strip_ansi_bytes_osc_st_terminated() {
        // OSC terminated by ST (ESC \)
        let input = b"\x1b]0;window title\x1b\\hello";
        let stripped = strip_ansi_bytes(input);
        assert_eq!(stripped, b"hello");
    }

    #[test]
    fn test_strip_ansi_bytes_fe_sequence() {
        // Two-byte Fe sequence (e.g. ESC D = index)
        let input = b"before\x1bDafter";
        let stripped = strip_ansi_bytes(input);
        assert_eq!(stripped, b"beforeafter");
    }

    #[test]
    fn test_strip_ansi_bytes_no_escapes() {
        let input = b"plain text with no escapes";
        let stripped = strip_ansi_bytes(input);
        assert_eq!(stripped, input.to_vec());
    }

    #[test]
    fn test_strip_ansi_bytes_mixed() {
        // Color codes + cursor positioning
        let input = b"\x1b[32mCurrent\x1b[0m \x1b[15;11Hsession";
        let stripped = strip_ansi_bytes(input);
        assert_eq!(stripped, b"Current session");
    }

    #[test]
    fn test_fragmented_needle_matches_after_stripping() {
        // Simulates how Claude Code TUI renders "Current session" with
        // cursor-positioning escapes between characters.
        let raw_output = b"\x1b[15;3HCurrent\x1b[15;11Hsession";
        let needle = b"Currentsession";

        // Raw match should fail because escape sequences sit between words
        assert!(!contains_bytes(raw_output, needle));

        // After stripping ANSI, the needle matches
        let stripped = strip_ansi_bytes(raw_output);
        assert!(contains_bytes(&stripped, needle));
    }

    // -----------------------------------------------------------------------
    // strip_ansi_codes (updated for OSC)
    // -----------------------------------------------------------------------

    #[test]
    fn test_strip_ansi_codes_osc_bel() {
        assert_eq!(strip_ansi_codes("\x1b]0;My Title\x07visible"), "visible");
    }

    #[test]
    fn test_strip_ansi_codes_osc_st() {
        assert_eq!(strip_ansi_codes("\x1b]0;My Title\x1b\\visible"), "visible");
    }
}

#[cfg(test)]
mod auth_state_tests {
    use super::*;

    #[test]
    fn pty_session_remains_alive_until_shutdown() {
        #[cfg(windows)]
        let (binary, arguments, command) = ("cmd.exe", &["/D", "/Q"][..], "echo pty-lifetime-^o^k");
        #[cfg(not(windows))]
        let (binary, arguments, command) = ("/bin/sh", &[][..], "printf 'pty-lifetime-%s\\n' ok");
        let mut session = ClaudePtySession::start(binary, arguments).expect("start fixture shell");
        let capture = session
            .capture(
                command,
                ClaudeCaptureOptions {
                    timeout: Duration::from_secs(5),
                    idle_timeout: None,
                    stop_on_substrings: &["pty-lifetime-ok"],
                    settle_after_stop: Duration::ZERO,
                    send_enter_every: None,
                    prompt_tracking: false,
                    wait_for_prompt: None,
                },
            )
            .expect("capture fixture response");
        assert!(String::from_utf8_lossy(&capture.output).contains("pty-lifetime-ok"));
        assert!(session.child.try_wait().expect("child status").is_none());
        session.shutdown().expect("close terminal and join reader");
    }

    #[cfg(unix)]
    #[test]
    fn pty_filters_inherited_credentials_and_retries_unsupported_flag_once() {
        use std::os::unix::fs::PermissionsExt;
        const FIXTURE: &str = "AGENT_LIMITS_PTY_AUTH_FIXTURE";
        if std::env::var_os(FIXTURE).is_none() {
            let home = tempfile::tempdir().expect("isolated HOME");
            let status = std::process::Command::new(std::env::current_exe().expect("test executable"))
                .args(["--exact", "providers::claude::auth_state_tests::pty_filters_inherited_credentials_and_retries_unsupported_flag_once", "--nocapture"])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", home.path())
                .env("SHELL", "/bin/sh")
                .env(FIXTURE, "1")
                .env("ANTHROPIC_API_KEY", "ambient-fixture")
                .env("ANTHROPIC_AUTH_TOKEN", "ambient-fixture")
                .env("CODEXBAR_CLAUDE_OAUTH_TOKEN", "ambient-fixture")
                .env("CODEXBAR_CLAUDE_OAUTH_SCOPES", "ambient-fixture")
                .status().expect("isolated PTY test");
            assert!(status.success());
            return;
        }
        let directory = tempfile::tempdir().expect("fake CLI directory");
        let binary = directory.path().join("claude-fixture");
        std::fs::write(&binary, r#"#!/bin/sh
printf '%s\n' "$*" >> "$0.calls"
if [ "${ANTHROPIC_API_KEY+x}${ANTHROPIC_AUTH_TOKEN+x}${CODEXBAR_CLAUDE_OAUTH_TOKEN+x}${CODEXBAR_CLAUDE_OAUTH_SCOPES+x}" != "" ]; then
    echo 'fixture inherited credentials'
    exit 1
fi
if [ "$1" = "--allowed-tools" ]; then
    echo "error: unknown option '--allowed-tools'"
    exit 2
fi
printf '❯\n'
while IFS= read -r command; do
    case "$command" in
        *usage*) printf 'Current session\n10%% used\n' ;;
        *status*) printf 'Account: fixture@example.invalid\n' ;;
        *exit*) exit 0 ;;
    esac
done
"#).expect("fake CLI");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700))
            .expect("executable fixture");
        let capture = run_claude_pty_usage(binary.to_str().expect("fixture path"))
            .expect("compatibility retry");
        assert_eq!(
            parse_cli_usage_with_status(&capture.usage_text, capture.status_text.as_deref())
                .expect("CLI usage")
                .primary
                .expect("session")
                .used_percent,
            10.0
        );
        assert_eq!(
            std::fs::read_to_string(binary.with_extension("calls")).expect("invocations"),
            "--allowed-tools \n\n"
        );

        std::fs::write(&binary, "#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.calls\"\necho \"error: unknown option '--allowed-tools'\"\nexit 2\n").expect("unsupported fixture");
        std::fs::remove_file(binary.with_extension("calls")).expect("reset calls");
        let result = run_claude_pty_usage(binary.to_str().expect("fixture path"));
        assert_eq!(
            std::fs::read_to_string(binary.with_extension("calls"))
                .expect("bounded invocations")
                .lines()
                .count(),
            2
        );
        assert!(
            result
                .expect_err("second unsupported flag failure")
                .contains("--allowed-tools")
        );
    }
    fn context(
        mode: ProviderSourceMode,
        cookie_source: Option<ProviderCookieSource>,
        header: Option<&str>,
    ) -> ProviderFetchContext {
        let mut provider_config: crate::config::ProviderConfig =
            serde_json::from_value(serde_json::json!({"id":"claude", "apiKey":"other-account"}))
                .expect("config fixture");
        provider_config.source = Some(mode);
        provider_config.cookie_source = cookie_source;
        provider_config.cookie_header = header.map(str::to_owned);
        ProviderFetchContext {
            runtime: super::super::ProviderRuntime::App,
            provider_id: ProviderId::Claude,
            provider_config,
            source_override: None,
            include_status: false,
            now: OffsetDateTime::UNIX_EPOCH,
            oauth_token_override: None,
        }
    }

    #[test]
    fn selected_cookie_account_pins_auto_but_not_explicit_sources() {
        for cookie_source in [
            None,
            Some(ProviderCookieSource::Auto),
            Some(ProviderCookieSource::Manual),
        ] {
            let selected = context(
                ProviderSourceMode::Auto,
                cookie_source,
                Some("session=selected-account"),
            );
            assert_eq!(selected_source(&selected), ProviderSourceMode::Web);
        }
        assert_eq!(
            selected_source(&context(
                ProviderSourceMode::Auto,
                Some(ProviderCookieSource::Manual),
                Some(" ")
            )),
            ProviderSourceMode::Web
        );
        for mode in [
            ProviderSourceMode::Api,
            ProviderSourceMode::Cli,
            ProviderSourceMode::Oauth,
            ProviderSourceMode::Web,
        ] {
            let mut selected = context(
                mode.clone(),
                Some(ProviderCookieSource::Manual),
                Some("session=selected-account"),
            );
            selected.oauth_token_override = Some("selected-oauth-account".into());
            assert_eq!(selected_source(&selected), mode);
            selected.source_override = Some(ProviderSourceMode::Cli);
            assert_eq!(selected_source(&selected), ProviderSourceMode::Cli);
        }
        assert_eq!(
            selected_source(&context(
                ProviderSourceMode::Auto,
                Some(ProviderCookieSource::Off),
                Some("session=stale-account")
            )),
            ProviderSourceMode::Auto
        );
        assert_eq!(
            selected_source(&context(ProviderSourceMode::Auto, None, None)),
            ProviderSourceMode::Auto
        );
    }
    #[test]
    fn selected_oauth_account_pins_auto_and_cookie_off_blocks_web() {
        let mut selected = context(ProviderSourceMode::Auto, None, None);
        selected.oauth_token_override = Some("selected-oauth-account".into());
        assert_eq!(selected_source(&selected), ProviderSourceMode::Oauth);
        let selected = context(
            ProviderSourceMode::Web,
            Some(ProviderCookieSource::Off),
            Some("sessionKey=sk-ant-fixture"),
        );
        assert!(
            fetch_via_web(&selected)
                .expect_err("disabled cookies")
                .message
                .contains("disabled")
        );
    }

    #[test]
    fn web_identity_is_resolved_before_extra_usage_scaling() {
        for (account_plan, usage_plan, expected_limit) in [
            (Some("Claude Enterprise"), None, 2000.0),
            (Some("Claude Enterprise"), Some("Claude Pro"), 2000.0),
            (Some("Claude Pro"), Some("Claude Enterprise"), 20.0),
            (None, Some("Claude Enterprise"), 2000.0),
            (None, None, 20.0),
        ] {
            let mut usage =
                parse_web_usage_response(&serde_json::json!({"five_hour":{"utilization":0}}))
                    .expect("usage fixture");
            usage.login_method = usage_plan.map(str::to_owned);
            let cost = ProviderCostSnapshot {
                next_regen_amount: None,
                used: 1000.0,
                limit: 2000.0,
                currency_code: "USD".into(),
                period: Some("Monthly".into()),
                resets_at: None,
                updated_at: OffsetDateTime::UNIX_EPOCH,
            };
            let snapshot = build_web_snapshot(
                &WebOrganizationInfo {
                    id: "selected-org".into(),
                    name: None,
                },
                usage,
                account_plan.map(|plan| WebAccountInfo {
                    email: Some("selected@example.invalid".into()),
                    login_method: Some(plan.into()),
                }),
                Some(cost),
            );
            assert_eq!(
                snapshot.identity.expect("identity").login_method.as_deref(),
                account_plan.or(usage_plan)
            );
            let cost = snapshot.provider_cost.expect("extra usage");
            assert_eq!(cost.limit, expected_limit);
            assert_eq!(cost.used, expected_limit / 2.0);
        }
    }
}
