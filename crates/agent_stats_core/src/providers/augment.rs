use super::{Provider, ProviderFetchContext};
use crate::config::{ProviderCookieSource, ProviderSourceMode};
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use serde::Deserialize;
use time::OffsetDateTime;
use time::macros::format_description;

const CREDITS_ENDPOINT: &str = "https://app.augmentcode.com/api/credits";
const SUBSCRIPTION_ENDPOINT: &str = "https://app.augmentcode.com/api/subscription";

pub struct AugmentProvider;

impl Provider for AugmentProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Augment
    }

    fn display_name(&self) -> &'static str {
        "Augment"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let ((snapshot, account), source) = run_sources(
            context,
            || fetch_cli(context.now).map(|usage| (usage, None)),
            || {
                let manual = context
                    .provider_config
                    .cookie_header
                    .as_deref()
                    .is_some_and(|header| !header.trim().is_empty());
                let cookie_source = if manual
                    && context.provider_config.cookie_source != Some(ProviderCookieSource::Off)
                {
                    Some(&ProviderCookieSource::Manual)
                } else {
                    context.provider_config.cookie_source.as_ref()
                };
                let cookie_header = crate::browser_cookies::resolve(
                    cookie_source,
                    context.provider_config.cookie_header.as_deref(),
                    &["augmentcode.com", "app.augmentcode.com"],
                    &[
                        "session",
                        "_session",
                        "web_rpc_proxy_session",
                        "auth0",
                        "auth0.is.authenticated",
                        "a0.spajs.txs",
                        "__Secure-next-auth.session-token",
                        "next-auth.session-token",
                        "__Secure-authjs.session-token",
                        "__Host-authjs.csrf-token",
                        "authjs.session-token",
                    ],
                    context.now.unix_timestamp(),
                )
                .map_err(|error| provider_error(&format!("Augment browser cookies: {error:?}")))?;
                let credits = fetch_credits(&cookie_header)?;
                let subscription = fetch_subscription(&cookie_header).ok();
                let snapshot = build_snapshot(&credits, subscription.as_ref(), context.now);
                Ok((
                    snapshot,
                    subscription.and_then(|subscription| subscription.email),
                ))
            },
        )?;

        Ok(ProviderPayload {
            provider: ProviderId::Augment.to_string(),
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

fn run_sources<T>(
    context: &ProviderFetchContext,
    cli: impl FnOnce() -> Result<T, ProviderErrorPayload>,
    web: impl FnOnce() -> Result<T, ProviderErrorPayload>,
) -> Result<(T, &'static str), ProviderErrorPayload> {
    let selected_cookie = context.provider_config.cookie_source != Some(ProviderCookieSource::Off)
        && (context.provider_config.cookie_source == Some(ProviderCookieSource::Manual)
            || context
                .provider_config
                .cookie_header
                .as_deref()
                .is_some_and(|header| !header.trim().is_empty()));
    let web = || {
        if context.provider_config.cookie_source == Some(ProviderCookieSource::Off) {
            return Err(provider_error("Augment cookie source is disabled."));
        }
        web().map(|usage| (usage, "web"))
    };
    match context.source_mode() {
        ProviderSourceMode::Web => web(),
        ProviderSourceMode::Cli => cli().map(|usage| (usage, "cli")),
        ProviderSourceMode::Auto if selected_cookie => web(),
        ProviderSourceMode::Auto => match cli() {
            Ok(usage) => Ok((usage, "cli")),
            Err(error) => {
                log::debug!("Augment CLI unavailable: {}", error.message);
                web()
            }
        },
        _ => Err(provider_error(
            "Augment supports Auto/Web/CLI source modes only.",
        )),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AugmentCreditsResponse {
    usage_units_remaining: Option<f64>,
    usage_units_consumed_this_billing_cycle: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AugmentSubscriptionResponse {
    plan_name: Option<String>,
    billing_period_end: Option<String>,
    email: Option<String>,
    organization: Option<String>,
}

fn fetch_credits(cookie_header: &str) -> Result<AugmentCreditsResponse, ProviderErrorPayload> {
    let response = ureq::get(CREDITS_ENDPOINT)
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Cookie", cookie_header)
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body));
        }
        Err(error) => {
            return Err(provider_error(&format!("Augment network error: {error}")));
        }
    };

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Augment response invalid: {error}")))?;

    serde_json::from_str(&body)
        .map_err(|error| provider_error(&format!("Failed to parse Augment credits: {error}")))
}

fn fetch_subscription(
    cookie_header: &str,
) -> Result<AugmentSubscriptionResponse, ProviderErrorPayload> {
    let response = ureq::get(SUBSCRIPTION_ENDPOINT)
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Cookie", cookie_header)
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Augment subscription network error: {error}"
            )));
        }
    };

    if response.status() != 200 {
        return Err(provider_error("Failed to fetch Augment subscription."));
    }

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Augment subscription invalid: {error}")))?;

    serde_json::from_str(&body)
        .map_err(|error| provider_error(&format!("Failed to parse Augment subscription: {error}")))
}

fn build_snapshot(
    credits: &AugmentCreditsResponse,
    subscription: Option<&AugmentSubscriptionResponse>,
    now: OffsetDateTime,
) -> UsageSnapshot {
    let remaining = credits.usage_units_remaining;
    let used = credits.usage_units_consumed_this_billing_cycle;
    let limit = match (remaining, used) {
        (Some(remaining), Some(used)) => Some(remaining + used),
        _ => None,
    };

    let percent_used = match (used, limit) {
        (Some(used), Some(limit)) if limit > 0.0 => Some((used / limit) * 100.0),
        _ => None,
    };

    let resets_at = subscription
        .and_then(|sub| sub.billing_period_end.as_ref())
        .and_then(|raw| parse_timestamp(raw));

    let reset_description = resets_at.and_then(format_reset_description);

    let primary = percent_used.map(|percent_used| RateWindow {
        next_regen_percent: None,
        used_percent: clamp_percent(percent_used),
        window_minutes: None,
        resets_at,
        reset_description,
    });

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Augment.to_string()),
        account_email: subscription.and_then(|sub| sub.email.clone()),
        account_organization: subscription.and_then(|sub| sub.organization.clone()),
        login_method: subscription.and_then(|sub| sub.plan_name.clone()),
    };

    UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary,
        secondary: None,
        tertiary: None,
        provider_cost: None,
        updated_at: now,
        identity: Some(identity),
    }
}

fn parse_timestamp(raw: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok()
}

fn format_reset_description(date: OffsetDateTime) -> Option<String> {
    let format = format_description!(
        "[month repr:short] [day] at [hour repr:12]:[minute][period case:upper]"
    );
    date.format(&format)
        .ok()
        .map(|value| format!("Resets {value}"))
}

fn status_error(code: u16, body: &str) -> ProviderErrorPayload {
    if code == 401 {
        return provider_error("Augment session expired. Please log in again.");
    }
    if code == 403 {
        return provider_error("Not logged in to Augment. Please log in to app.augmentcode.com.");
    }

    let snippet = body.trim();
    let snippet = if snippet.is_empty() {
        String::new()
    } else {
        format!(": {}", snippet.chars().take(200).collect::<String>())
    };
    provider_error(&format!("Augment API error (HTTP {code}){snippet}"))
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

fn fetch_cli(now: OffsetDateTime) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let mut command = std::process::Command::new("auggie");
    command.args(["account", "status"]);
    let output = super::process::capture(command, None, std::time::Duration::from_secs(15))
        .map_err(|error| provider_error(&format!("Auggie CLI: {error}")))?;
    let output = String::from_utf8(output.stdout)
        .map_err(|_| provider_error("Auggie output unreadable."))?;
    parse_cli(&output, now)
}

fn parse_cli(output: &str, now: OffsetDateTime) -> Result<UsageSnapshot, ProviderErrorPayload> {
    if output.contains("Authentication failed") || output.contains("auggie login") {
        return Err(provider_error("Not authenticated. Run 'auggie login'."));
    }
    let capture = |pattern: &str, index| -> Option<f64> {
        regex::Regex::new(pattern)
            .ok()?
            .captures(output)?
            .get(index)?
            .as_str()
            .replace(',', "")
            .parse()
            .ok()
    };
    let monthly = capture(r"([\d,]+)\s+credits\s*/\s*month", 1);
    let remaining = capture(r"([\d,]+)\s+(?:credits\s+)?remaining", 1)
        .ok_or_else(|| provider_error("Auggie output has no remaining credits."))?;
    let total = capture(r"([\d,]+)\s*/\s*([\d,]+)\s+credits used", 2)
        .or(monthly)
        .ok_or_else(|| provider_error("Auggie output has no credit limit."))?;
    let used = capture(r"([\d,]+)\s*/\s*([\d,]+)\s+credits used", 1)
        .unwrap_or((total - remaining).max(0.0));
    let mut snapshot = build_snapshot(
        &AugmentCreditsResponse {
            usage_units_remaining: Some(remaining),
            usage_units_consumed_this_billing_cycle: Some(used),
        },
        None,
        now,
    );
    if let Some(primary) = &mut snapshot.primary {
        primary.used_percent = if total > 0.0 {
            clamp_percent(used / total * 100.0)
        } else {
            0.0
        };
        let date = regex::Regex::new(r"ends\s+(\d+)/(\d+)/(\d+)")
            .ok()
            .and_then(|pattern| {
                let fields = pattern.captures(output)?;
                let month =
                    time::Month::try_from(fields.get(1)?.as_str().parse::<u8>().ok()?).ok()?;
                time::Date::from_calendar_date(
                    fields.get(3)?.as_str().parse().ok()?,
                    month,
                    fields.get(2)?.as_str().parse().ok()?,
                )
                .ok()
            });
        primary.resets_at = date.map(|date| date.midnight().assume_utc());
        primary.reset_description = primary.resets_at.and_then(format_reset_description);
    }
    if let Some(identity) = &mut snapshot.identity {
        identity.login_method = monthly.map(|value| format!("{value} credits/month"));
    }
    Ok(snapshot)
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    fn context(
        mode: ProviderSourceMode,
        source: Option<ProviderCookieSource>,
        header: Option<&str>,
    ) -> ProviderFetchContext {
        let mut provider_config: crate::config::ProviderConfig =
            serde_json::from_value(serde_json::json!({"id":"augment"})).expect("config fixture");
        provider_config.source = Some(mode);
        provider_config.cookie_source = source;
        provider_config.cookie_header = header.map(str::to_owned);
        ProviderFetchContext {
            runtime: super::super::ProviderRuntime::App,
            provider_id: ProviderId::Augment,
            provider_config,
            source_override: None,
            include_status: false,
            now: OffsetDateTime::UNIX_EPOCH,
            oauth_token_override: None,
        }
    }

    #[test]
    fn explicit_sources_and_selected_accounts_do_not_fall_back() {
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
            let error = run_sources::<()>(
                &selected,
                || panic!("must not use ambient CLI"),
                || Err(provider_error("selected session expired")),
            )
            .expect_err("expired session");
            assert_eq!(error.message, "selected session expired");
        }
        let selected = context(
            ProviderSourceMode::Cli,
            Some(ProviderCookieSource::Manual),
            Some("session=other-account"),
        );
        assert_eq!(
            run_sources(&selected, || Ok(7), || panic!("explicit CLI")).expect("CLI"),
            (7, "cli")
        );
        assert!(
            run_sources::<()>(
                &selected,
                || Err(provider_error("CLI failed")),
                || panic!("no web fallback")
            )
            .is_err()
        );
        let mut selected = context(ProviderSourceMode::Auto, None, None);
        assert_eq!(
            run_sources(
                &selected,
                || Err(provider_error("CLI unavailable")),
                || Ok(9)
            )
            .expect("Auto fallback"),
            (9, "web")
        );
        selected.source_override = Some(ProviderSourceMode::Web);
        assert_eq!(
            run_sources(&selected, || panic!("explicit Web"), || Ok(10)).expect("Web override"),
            (10, "web")
        );
        selected.provider_config.cookie_source = Some(ProviderCookieSource::Off);
        assert!(
            run_sources::<()>(&selected, || panic!("Web mode"), || panic!("cookie Off"))
                .expect_err("disabled")
                .message
                .contains("disabled")
        );
        selected.source_override = Some(ProviderSourceMode::Auto);
        assert_eq!(
            run_sources(&selected, || Ok(11), || panic!("cookie Off"))
                .expect("CLI with cookies Off"),
            (11, "cli")
        );
        assert!(
            run_sources::<()>(
                &selected,
                || Err(provider_error("no CLI")),
                || panic!("cookie Off")
            )
            .is_err()
        );
    }
    #[test]
    fn missing_credits_do_not_report_zero_usage() {
        for (json, expected) in [
            ("{}", None),
            (r#"{"usageUnitsRemaining":100}"#, None),
            (r#"{"usageUnitsConsumedThisBillingCycle":0}"#, None),
            (
                r#"{"usageUnitsRemaining":0,"usageUnitsConsumedThisBillingCycle":0}"#,
                None,
            ),
            (
                r#"{"usageUnitsRemaining":100,"usageUnitsConsumedThisBillingCycle":0}"#,
                Some(0.0),
            ),
            (
                r#"{"usageUnitsRemaining":0,"usageUnitsConsumedThisBillingCycle":100}"#,
                Some(100.0),
            ),
        ] {
            let credits = serde_json::from_str(json).expect("credits fixture");
            assert_eq!(
                build_snapshot(&credits, None, OffsetDateTime::UNIX_EPOCH)
                    .primary
                    .map(|window| window.used_percent),
                expected,
                "{json}"
            );
        }
    }
    #[test]
    fn current_and_legacy_balances() {
        let current = parse_cli("319,054 credits remaining Max Plan\n450,000 credits / month\n9 days remaining in this billing cycle (ends 6/9/2026)", OffsetDateTime::UNIX_EPOCH).expect("fixture");
        let primary = current.primary.expect("primary");
        assert!((primary.used_percent - 29.099111111).abs() < 0.00001);
        assert!(primary.resets_at.is_some());
        let legacy = parse_cli(
            "Max Plan 450,000 credits / month\n11,657 remaining · 953,170 / 964,827 credits used",
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("fixture");
        assert!((legacy.primary.expect("primary").used_percent - 98.791804).abs() < 0.001);
        assert!(parse_cli("auggie login", OffsetDateTime::UNIX_EPOCH).is_err());
        assert!(
            parse_cli(
                "9 days remaining in this billing cycle",
                OffsetDateTime::UNIX_EPOCH
            )
            .is_err()
        );
    }
}

/// Pings the reference session endpoints. The caller must reimport and store browser
/// cookies after success; a successful ping alone does not renew the stored header.
pub fn ping_session(cookie_header: &str) -> Result<bool, ProviderErrorPayload> {
    if cookie_header.trim().is_empty() {
        return Ok(false);
    }
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(std::time::Duration::from_secs(30))
        .build();
    let mut unauthorized = false;
    for endpoint in [
        "https://app.augmentcode.com/api/auth/session",
        "https://app.augmentcode.com/api/session",
        "https://app.augmentcode.com/api/user",
    ] {
        match agent
            .get(endpoint)
            .set("Cookie", cookie_header)
            .set("Accept", "application/json")
            .set("Origin", "https://app.augmentcode.com")
            .set("Referer", "https://app.augmentcode.com")
            .call()
        {
            Ok(response) if response.status() == 200 => {
                if let Ok(body) = response.into_string()
                    && valid_session(&body)
                {
                    return Ok(true);
                }
            }
            Err(ureq::Error::Status(401, _)) => unauthorized = true,
            _ => {}
        }
    }
    if unauthorized {
        Err(provider_error(
            "Augment session expired. Please log in again.",
        ))
    } else {
        Ok(false)
    }
}

fn valid_session(body: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            value.as_object().map(|object| {
                ["user", "email", "session"]
                    .iter()
                    .any(|key| object.contains_key(*key))
            })
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod session_tests {
    use super::*;
    #[test]
    fn accepts_session_objects_only() {
        assert!(valid_session(r#"{"user":{"email":"fixture@example.com"}}"#));
        assert!(!valid_session("{}"));
        assert!(!valid_session("[]"));
        assert!(!valid_session("<html>Login</html>"));
        assert!(!ping_session("").expect("empty header makes no request"));
    }
}
