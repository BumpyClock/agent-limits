use super::{Provider, ProviderFetchContext};
use crate::config::{ProviderCookieSource, ProviderSourceMode};
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use serde::Deserialize;
use time::OffsetDateTime;
use time::macros::format_description;

const BASE_URL: &str = "https://app.factory.ai";

pub struct FactoryProvider;

impl Provider for FactoryProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Factory
    }

    fn display_name(&self) -> &'static str {
        "Factory"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source = selected_source(context);
        let api_key = if matches!(
            source,
            ProviderSourceMode::Auto | ProviderSourceMode::Api | ProviderSourceMode::Cli
        ) {
            context
                .provider_config
                .api_key
                .as_deref()
                .and_then(clean_key)
                .or_else(|| {
                    std::env::var("FACTORY_API_KEY")
                        .ok()
                        .as_deref()
                        .and_then(clean_key)
                })
                .or_else(|| {
                    dirs::home_dir()
                        .and_then(|home| std::fs::read_to_string(home.join(".factory/.env")).ok())
                        .and_then(|text| dotenv_key(&text))
                })
        } else {
            None
        };
        let ((auth, usage), source) =
            run_sources(source, api_key.as_deref(), fetch_bearer, || {
                let (cookie, token) = resolve_session(
                    context.provider_config.cookie_header.as_deref(),
                    context.provider_config.cookie_source.as_ref(),
                    import_session,
                )?;
                if cookie.trim().is_empty() && token.is_none() {
                    return Err(provider_error("Factory session missing."));
                }
                if cookie.is_empty() {
                    return fetch_bearer(
                        token
                            .as_deref()
                            .ok_or_else(|| provider_error("Factory session missing."))?,
                    );
                }
                let mut last_error = provider_error("Factory session missing.");
                for base in [
                    BASE_URL,
                    "https://auth.factory.ai",
                    "https://api.factory.ai",
                ] {
                    match fetch_session(base, &cookie, token.as_deref()) {
                        Ok(session) => return Ok(session),
                        Err(error) => last_error = error,
                    }
                }
                if let Some(token) = token {
                    return fetch_bearer(&token);
                }
                Err(last_error)
            })?;

        let snapshot = build_snapshot(&auth, &usage, context.now);
        let account = auth
            .user_profile
            .as_ref()
            .and_then(|user| user.email.clone());

        Ok(ProviderPayload {
            provider: ProviderId::Factory.to_string(),
            account,
            version: None,
            source: source.to_string(),
            status: None,
            usage: Some(snapshot),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

fn selected_source(context: &ProviderFetchContext) -> ProviderSourceMode {
    match context.source_mode() {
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactoryAuthResponse {
    user_profile: Option<FactoryUserProfile>,
    organization: Option<FactoryOrganization>,
}

#[derive(Debug, Deserialize)]
struct FactoryUserProfile {
    id: Option<String>,
    email: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactoryOrganization {
    name: Option<String>,
    subscription: Option<FactorySubscription>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactorySubscription {
    factory_tier: Option<String>,
    orb_subscription: Option<FactoryOrbSubscription>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactoryOrbSubscription {
    plan: Option<FactoryPlan>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactoryPlan {
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactoryUsageResponse {
    usage: Option<FactoryUsageData>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactoryUsageData {
    end_date: Option<i64>,
    standard: Option<FactoryTokenUsage>,
    premium: Option<FactoryTokenUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactoryTokenUsage {
    user_tokens: Option<i64>,
    total_allowance: Option<i64>,
    used_ratio: Option<f64>,
}

fn fetch_auth(
    base: &str,
    cookie_header: &str,
    bearer_token: Option<&str>,
) -> Result<FactoryAuthResponse, ProviderErrorPayload> {
    let mut request = ureq::get(&format!("{base}/api/app/auth/me"))
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Content-Type", "application/json")
        .set("Origin", BASE_URL)
        .set("Referer", "https://app.factory.ai/")
        .set("x-factory-client", "web-app");

    if !cookie_header.trim().is_empty() {
        request = request.set("Cookie", cookie_header);
    }
    if let Some(token) = bearer_token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }

    let response = request.call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body));
        }
        Err(error) => {
            return Err(provider_error(&format!("Factory network error: {error}")));
        }
    };

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Factory auth invalid: {error}")))?;

    serde_json::from_str(&body)
        .map_err(|error| provider_error(&format!("Failed to parse Factory auth: {error}")))
}

fn fetch_usage(
    base: &str,
    cookie_header: &str,
    bearer_token: Option<&str>,
    user_id: Option<&str>,
) -> Result<FactoryUsageResponse, ProviderErrorPayload> {
    let mut request = ureq::post(&format!("{base}/api/organization/subscription/usage"))
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Content-Type", "application/json")
        .set("Origin", BASE_URL)
        .set("Referer", "https://app.factory.ai/")
        .set("x-factory-client", "web-app");

    if !cookie_header.trim().is_empty() {
        request = request.set("Cookie", cookie_header);
    }
    if let Some(token) = bearer_token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }

    let mut body = serde_json::Map::new();
    body.insert("useCache".to_string(), serde_json::Value::Bool(true));
    if let Some(user_id) = user_id {
        body.insert(
            "userId".to_string(),
            serde_json::Value::String(user_id.to_string()),
        );
    }

    let response = request.send_json(serde_json::Value::Object(body));

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Factory usage network error: {error}"
            )));
        }
    };

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Factory usage invalid: {error}")))?;

    serde_json::from_str(&body)
        .map_err(|error| provider_error(&format!("Failed to parse Factory usage: {error}")))
}

fn build_snapshot(
    auth: &FactoryAuthResponse,
    usage: &FactoryUsageResponse,
    now: OffsetDateTime,
) -> UsageSnapshot {
    let usage_data = usage.usage.as_ref();
    let standard = usage_data.and_then(|data| data.standard.as_ref());
    let premium = usage_data.and_then(|data| data.premium.as_ref());

    let period_end = usage_data
        .and_then(|data| data.end_date)
        .and_then(parse_epoch_timestamp);

    let reset_description = period_end.and_then(format_reset_description);

    let window = |usage: &FactoryTokenUsage| {
        let percent =
            calculate_usage_percent(usage.user_tokens, usage.total_allowance, usage.used_ratio)?;
        Some(RateWindow {
            next_regen_percent: None,
            used_percent: percent,
            window_minutes: None,
            resets_at: period_end,
            reset_description: reset_description.clone(),
        })
    };
    let primary = standard.and_then(window);
    let secondary = premium.and_then(window);

    let tier = auth
        .organization
        .as_ref()
        .and_then(|org| org.subscription.as_ref())
        .and_then(|sub| sub.factory_tier.clone());
    let plan = auth
        .organization
        .as_ref()
        .and_then(|org| org.subscription.as_ref())
        .and_then(|sub| sub.orb_subscription.as_ref())
        .and_then(|orb| orb.plan.as_ref())
        .and_then(|plan| plan.name.clone());

    let login_method = format_login_method(tier.as_deref(), plan.as_deref());

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Factory.to_string()),
        account_email: auth
            .user_profile
            .as_ref()
            .and_then(|user| user.email.clone()),
        account_organization: auth.organization.as_ref().and_then(|org| org.name.clone()),
        login_method,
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

fn calculate_usage_percent(
    used: Option<i64>,
    allowance: Option<i64>,
    api_ratio: Option<f64>,
) -> Option<f64> {
    let unlimited_threshold: i64 = 1_000_000_000_000;
    let allowance = allowance.unwrap_or(0);

    if let Some(ratio) = api_ratio
        && let Some(percent) = percent_from_api_ratio(ratio, allowance, unlimited_threshold)
    {
        return Some(percent);
    }

    let used = used?;
    if allowance > unlimited_threshold {
        let reference_tokens: f64 = 100_000_000.0;
        return Some((used as f64 / reference_tokens * 100.0).clamp(0.0, 100.0));
    }

    if allowance > 0 {
        return Some((used as f64 / allowance as f64 * 100.0).clamp(0.0, 100.0));
    }

    None
}

fn percent_from_api_ratio(ratio: f64, allowance: i64, unlimited_threshold: i64) -> Option<f64> {
    if !ratio.is_finite() {
        return None;
    }

    if (-0.001..=1.001).contains(&ratio) {
        return Some((ratio * 100.0).clamp(0.0, 100.0));
    }

    let allowance_is_reliable = allowance > 0 && allowance <= unlimited_threshold;
    if !allowance_is_reliable && (-0.1..=100.1).contains(&ratio) {
        return Some(ratio.clamp(0.0, 100.0));
    }

    None
}

fn format_login_method(tier: Option<&str>, plan: Option<&str>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(tier) = tier {
        let trimmed = tier.trim();
        if !trimmed.is_empty() {
            let mut chars = trimmed.chars();
            let first = chars.next()?;
            let mut label = String::from("Factory ");
            label.push_str(&first.to_uppercase().to_string());
            label.push_str(chars.as_str());
            parts.push(label);
        }
    }
    if let Some(plan) = plan {
        let trimmed = plan.trim();
        if !trimmed.is_empty() && !trimmed.to_lowercase().contains("factory") {
            parts.push(trimmed.to_string());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" - "))
    }
}

fn parse_epoch_timestamp(raw: i64) -> Option<OffsetDateTime> {
    let timestamp = if raw > 1_000_000_000_000 {
        raw / 1000
    } else {
        raw
    };
    OffsetDateTime::from_unix_timestamp(timestamp).ok()
}

fn format_reset_description(date: OffsetDateTime) -> Option<String> {
    let format = format_description!(
        "[month repr:short] [day] at [hour repr:12]:[minute][period case:upper]"
    );
    date.format(&format)
        .ok()
        .map(|value| format!("Resets {value}"))
}

fn extract_cookie_value(header: &str, name: &str) -> Option<String> {
    for part in header.split(';') {
        let mut iter = part.trim().splitn(2, '=');
        let key = iter.next()?.trim();
        let value = iter.next()?.trim();
        if key == name && !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

fn status_error(code: u16, _body: &str) -> ProviderErrorPayload {
    let mut error = provider_error(&format!("Factory API error (HTTP {code})"));
    if code == 401 || code == 403 {
        error.kind = Some("authentication".into());
    }
    error
}

fn fetch_session(
    base: &str,
    cookie: &str,
    token: Option<&str>,
) -> Result<(FactoryAuthResponse, FactoryUsageResponse), ProviderErrorPayload> {
    let auth = fetch_auth(base, cookie, token)?;
    let usage = fetch_usage(
        base,
        cookie,
        token,
        auth.user_profile
            .as_ref()
            .and_then(|user| user.id.as_deref()),
    )?;
    Ok((auth, usage))
}

fn import_session() -> Result<(String, Option<String>), ProviderErrorPayload> {
    let Some(directory) = dirs::data_dir() else {
        return Ok((String::new(), None));
    };
    let path = directory.join("CodexBar/factory-session.json");
    match std::fs::read(path) {
        Ok(bytes) => parse_session(&bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok((String::new(), None)),
        Err(_) => Err(provider_error("Unable to read Factory session file.")),
    }
}

fn parse_session(bytes: &[u8]) -> Result<(String, Option<String>), ProviderErrorPayload> {
    let value: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|_| provider_error("Invalid Factory session file."))?;
    let cookies = value.get("cookies").unwrap_or(&value).as_array();
    let header = cookies
        .into_iter()
        .flatten()
        .filter_map(|cookie| {
            Some(format!(
                "{}={}",
                cookie.get("Name")?.as_str()?,
                cookie.get("Value")?.as_str()?
            ))
        })
        .collect::<Vec<_>>()
        .join("; ");
    Ok((
        header,
        value
            .get("bearerToken")
            .and_then(|token| token.as_str())
            .filter(|token| !token.trim().is_empty())
            .map(str::to_owned),
    ))
}

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some("provider".to_string()),
    }
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn missing_usage_does_not_report_zero_usage() {
        let auth = serde_json::from_str("{}").expect("auth fixture");
        for (json, expected) in [
            ("{}", None),
            (r#"{"usage":{}}"#, None),
            (r#"{"usage":{"standard":{}}}"#, None),
            (r#"{"usage":{"standard":{"totalAllowance":100}}}"#, None),
            (r#"{"usage":{"standard":{"userTokens":0}}}"#, None),
            (
                r#"{"usage":{"standard":{"userTokens":0,"totalAllowance":0}}}"#,
                None,
            ),
            (
                r#"{"usage":{"standard":{"userTokens":0,"totalAllowance":100}}}"#,
                Some(0.0),
            ),
            (r#"{"usage":{"standard":{"usedRatio":0}}}"#, Some(0.0)),
        ] {
            let usage = serde_json::from_str(json).expect("usage fixture");
            let snapshot = build_snapshot(&auth, &usage, OffsetDateTime::UNIX_EPOCH);
            assert_eq!(
                snapshot.primary.map(|window| window.used_percent),
                expected,
                "{json}"
            );
            assert!(snapshot.secondary.is_none());
        }
        let usage = serde_json::from_str(r#"{"usage":{"premium":{"usedRatio":0}}}"#)
            .expect("premium fixture");
        let snapshot = build_snapshot(&auth, &usage, OffsetDateTime::UNIX_EPOCH);
        assert!(snapshot.primary.is_none());
        assert_eq!(
            snapshot.secondary.expect("known premium zero").used_percent,
            0.0
        );
    }

    #[test]
    fn preserves_authenticated_user_and_usage_windows() {
        let auth: FactoryAuthResponse = serde_json::from_str(
            r#"{"userProfile":{"id":"fixture-user","email":"fixture@example.invalid"}}"#,
        )
        .expect("auth fixture");
        let usage: FactoryUsageResponse = serde_json::from_str(
            r#"{"usage":{"standard":{"userTokens":25,"totalAllowance":100},"premium":{"usedRatio":0.5}}}"#,
        ).expect("usage fixture");
        let snapshot = build_snapshot(&auth, &usage, OffsetDateTime::UNIX_EPOCH);
        assert_eq!(snapshot.primary.expect("standard").used_percent, 25.0);
        assert_eq!(snapshot.secondary.expect("premium").used_percent, 50.0);
        assert_eq!(
            snapshot
                .identity
                .expect("identity")
                .account_email
                .as_deref(),
            Some("fixture@example.invalid")
        );
        assert_eq!(
            auth.user_profile.expect("user").id.as_deref(),
            Some("fixture-user")
        );
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;
    #[test]
    fn imports_current_and_legacy_sessions() {
        let (cookie, token) = parse_session(
            br#"{"cookies":[{"Name":"session","Value":"fixture"}],"bearerToken":"fixture-token"}"#,
        )
        .expect("fixture");
        assert_eq!(cookie, "session=fixture");
        assert_eq!(token.as_deref(), Some("fixture-token"));
        assert_eq!(
            parse_session(br#"[{"Name":"session","Value":"legacy"}]"#)
                .expect("legacy")
                .0,
            "session=legacy"
        );
    }
    #[test]
    fn errors_do_not_echo_response_credentials() {
        assert!(
            !status_error(500, "fixture-secret")
                .message
                .contains("fixture-secret")
        );
        assert_eq!(
            status_error(401, "").kind.as_deref(),
            Some("authentication")
        );
    }
}

fn clean_key(raw: &str) -> Option<String> {
    let value = raw.trim();
    let value = if (value.starts_with('"') && value.ends_with('"'))
        || (value.starts_with('\'') && value.ends_with('\''))
    {
        value
            .get(1..value.len().saturating_sub(1))
            .unwrap_or("")
            .trim()
    } else {
        value
    };
    (!value.is_empty()).then(|| value.to_owned())
}

fn dotenv_key(text: &str) -> Option<String> {
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        if let Some(("FACTORY_API_KEY", value)) =
            line.split_once('=').map(|(key, value)| (key.trim(), value))
        {
            return clean_key(value);
        }
    }
    None
}

fn run_sources<T>(
    mode: ProviderSourceMode,
    key: Option<&str>,
    api: impl FnOnce(&str) -> Result<T, ProviderErrorPayload>,
    web: impl FnOnce() -> Result<T, ProviderErrorPayload>,
) -> Result<(T, &'static str), ProviderErrorPayload> {
    match mode {
        ProviderSourceMode::Api => {
            api(key.ok_or_else(|| provider_error("Factory API key missing."))?)
                .map(|value| (value, "api"))
        }
        ProviderSourceMode::Web => web().map(|value| (value, "web")),
        ProviderSourceMode::Auto | ProviderSourceMode::Cli => {
            if let Some(key) = key {
                match api(key) {
                    Ok(value) => return Ok((value, "api")),
                    Err(error) if error.kind.as_deref() == Some("cancelled") => return Err(error),
                    Err(_) => {}
                }
            }
            web().map(|value| (value, "web"))
        }
        _ => Err(provider_error(
            "Factory supports Auto/Api/Web/CLI source modes only.",
        )),
    }
}

fn fetch_bearer(
    key: &str,
) -> Result<(FactoryAuthResponse, FactoryUsageResponse), ProviderErrorPayload> {
    let mut last_error = provider_error("Factory authentication failed.");
    let mut auth_error = None;
    for base in ["https://api.factory.ai", BASE_URL] {
        match fetch_session(base, "", Some(key)) {
            Ok(value) => return Ok(value),
            Err(error) => {
                if auth_error.is_none() && error.kind.as_deref() == Some("authentication") {
                    auth_error = Some(error.clone());
                }
                last_error = error;
            }
        }
    }
    Err(auth_error.unwrap_or(last_error))
}

fn resolve_session(
    raw: Option<&str>,
    source: Option<&ProviderCookieSource>,
    import: impl FnOnce() -> Result<(String, Option<String>), ProviderErrorPayload>,
) -> Result<(String, Option<String>), ProviderErrorPayload> {
    if source == Some(&ProviderCookieSource::Off) {
        return Err(provider_error("Factory cookie source is disabled."));
    }
    if source == Some(&ProviderCookieSource::Manual) && raw.is_none_or(|raw| raw.trim().is_empty())
    {
        return Err(provider_error("Factory manual credentials missing."));
    }
    if let Some(raw) = raw.filter(|raw| !raw.trim().is_empty()) {
        let raw = raw.trim();
        let bearer =
            regex::Regex::new(r"(?i)(?:authorization\s*:\s*)?bearer\s+([A-Za-z0-9._~+/=-]+)")
                .map_err(|_| provider_error("Invalid Factory credential parser."))?
                .captures(raw)
                .and_then(|capture| capture.get(1))
                .map(|token| token.as_str().to_owned());
        let cookie = raw.strip_prefix("Cookie:").unwrap_or(raw).trim();
        if bearer.is_some() {
            return Ok((String::new(), bearer));
        }
        if cookie.contains('=') {
            return Ok((
                cookie.to_owned(),
                extract_cookie_value(cookie, "access-token"),
            ));
        }
        if !raw.contains([';', ' ', '\n']) && (raw.len() >= 40 || raw.split('.').count() >= 3) {
            return Ok((String::new(), Some(raw.to_owned())));
        }
        return Err(provider_error("Invalid Factory manual credentials."));
    }
    let (cookie, stored_token) = import()?;
    let token = extract_cookie_value(&cookie, "access-token").or(stored_token);
    Ok((cookie, token))
}

#[cfg(test)]
mod source_plan_tests {
    use super::*;

    #[test]
    fn explicit_sources_never_cross_accounts() {
        let error = run_sources::<()>(
            ProviderSourceMode::Api,
            Some("selected"),
            |_| Err(status_error(401, "")),
            || panic!("API mode must not import web credentials"),
        )
        .expect_err("unauthorized");
        assert_eq!(error.kind.as_deref(), Some("authentication"));
        assert!(
            run_sources::<()>(
                ProviderSourceMode::Api,
                None,
                |_| panic!("missing key"),
                || panic!("no web fallback")
            )
            .is_err()
        );
        assert_eq!(
            run_sources(
                ProviderSourceMode::Web,
                Some("ambient"),
                |_| panic!("web must not use API"),
                || Ok(7)
            )
            .expect("web"),
            (7, "web")
        );
    }

    #[test]
    fn auto_and_legacy_cli_fall_back_after_recoverable_errors() {
        for mode in [ProviderSourceMode::Auto, ProviderSourceMode::Cli] {
            assert_eq!(
                run_sources(
                    mode.clone(),
                    Some("key"),
                    |_| Err::<(), _>(status_error(401, "")),
                    || Ok(())
                )
                .expect("web fallback")
                .1,
                "web"
            );
            assert_eq!(
                run_sources(
                    mode.clone(),
                    Some("key"),
                    |_| Ok(1),
                    || panic!("API succeeded")
                )
                .expect("api"),
                (1, "api")
            );
            assert_eq!(
                run_sources(mode, None, |_| panic!("no API key"), || Ok(2)).expect("web"),
                (2, "web")
            );
        }
    }

    #[test]
    fn explicit_cookie_never_imports_another_owners_token() {
        for header in [None, Some(""), Some(" ")] {
            assert!(
                resolve_session(header, Some(&ProviderCookieSource::Manual), || panic!(
                    "manual source cannot import an ambient account"
                ))
                .is_err()
            );
        }
        assert!(
            resolve_session(
                Some("session=disabled-owner"),
                Some(&ProviderCookieSource::Off),
                || panic!("cookie Off cannot import")
            )
            .is_err()
        );
        let (cookie, token) = resolve_session(Some("session=selected-owner"), None, || {
            panic!("must not read ambient session")
        })
        .expect("manual");
        assert_eq!(cookie, "session=selected-owner");
        assert!(token.is_none());
        let (_, token) = resolve_session(Some("access-token=selected-owner"), None, || {
            panic!("must not import")
        })
        .expect("manual");
        assert_eq!(token.as_deref(), Some("selected-owner"));
        assert!(
            resolve_session(Some("invalid"), None, || panic!(
                "invalid explicit credentials must not fall back"
            ))
            .is_err()
        );
    }

    #[test]
    fn dotenv_matches_factory_settings_reader() {
        assert_eq!(
            dotenv_key("# comment\nOTHER=x\nexport FACTORY_API_KEY = 'selected'\n"),
            Some("selected".into())
        );
        assert_eq!(dotenv_key("FACTORY_API_KEY=\nFACTORY_API_KEY=later"), None);
    }
}

#[cfg(test)]
mod auth_state_tests {
    use super::*;
    fn context(
        mode: ProviderSourceMode,
        cookie_source: Option<ProviderCookieSource>,
        header: Option<&str>,
    ) -> ProviderFetchContext {
        let mut provider_config: crate::config::ProviderConfig =
            serde_json::from_value(serde_json::json!({"id":"factory", "apiKey":"other-account"}))
                .expect("config fixture");
        provider_config.source = Some(mode);
        provider_config.cookie_source = cookie_source;
        provider_config.cookie_header = header.map(str::to_owned);
        ProviderFetchContext {
            runtime: super::super::ProviderRuntime::App,
            provider_id: ProviderId::Factory,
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
    fn selected_cookie_failure_cannot_fall_back_to_ambient_api() {
        let selected = context(
            ProviderSourceMode::Auto,
            Some(ProviderCookieSource::Manual),
            Some("session=selected-account"),
        );
        let error = run_sources::<()>(
            selected_source(&selected),
            Some("other-account"),
            |_| panic!("manual account must not use ambient API"),
            || Err(status_error(401, "")),
        )
        .expect_err("selected session failure");
        assert_eq!(error.kind.as_deref(), Some("authentication"));
    }
}
