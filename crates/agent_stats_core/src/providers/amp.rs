use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use regex::Regex;
use time::{Duration, OffsetDateTime};

const SETTINGS_URL: &str = "https://ampcode.com/settings";
const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

pub struct AmpProvider;

impl Provider for AmpProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Amp
    }

    fn display_name(&self) -> &'static str {
        "Amp"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        run_sources(context.source_mode(), |source| match source {
            ProviderSourceMode::Cli => {
                fetch_cli(context.now, context.provider_config.api_key.as_deref())
            }
            ProviderSourceMode::Api => {
                let token = resolve_api_key(
                    context.provider_config.api_key.as_deref(),
                    std::env::var("AMP_API_KEY").ok().as_deref(),
                )
                .ok_or_else(|| {
                    provider_error("Amp API token missing. Set AMP_API_KEY or apiKey.")
                })?;
                fetch_api(token.trim(), context.now)
            }
            ProviderSourceMode::Web => fetch_web(context),
            _ => Err(provider_error("Unsupported Amp source.")),
        })
    }
}

fn fetch_web(context: &ProviderFetchContext) -> Result<ProviderPayload, ProviderErrorPayload> {
    if context.provider_config.cookie_source == Some(crate::config::ProviderCookieSource::Off) {
        return Err(provider_error("Amp cookie source is disabled."));
    }
    let cookie_header = context
        .provider_config
        .cookie_header
        .clone()
        .unwrap_or_default();

    if cookie_header.trim().is_empty() {
        return Err(provider_error(
            "Amp cookie header missing. Paste a Cookie header from ampcode.com.",
        ));
    }

    let html = fetch_settings_html(&cookie_header)?;
    let snapshot = parse_usage(&html, context.now)?;

    Ok(ProviderPayload {
        provider: ProviderId::Amp.to_string(),
        account: None,
        version: None,
        source: "web".to_string(),
        status: None,
        usage: Some(snapshot),
        credits: None,
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: None,
    })
}

fn fetch_settings_html(cookie_header: &str) -> Result<String, ProviderErrorPayload> {
    let response = ureq::get(SETTINGS_URL)
        .timeout(std::time::Duration::from_secs(30))
        .set("Cookie", cookie_header)
        .set(
            "Accept",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        )
        .set("User-Agent", USER_AGENT)
        .set("Accept-Language", "en-US,en;q=0.9")
        .set("Origin", "https://ampcode.com")
        .set("Referer", SETTINGS_URL)
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body));
        }
        Err(error) => {
            return Err(provider_error(&format!("Amp network error: {error}")));
        }
    };

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Amp response invalid: {error}")))?;

    Ok(body)
}

fn parse_usage(html: &str, now: OffsetDateTime) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let object = extract_usage_object(html).ok_or_else(|| {
        if looks_signed_out(html) {
            provider_error("Not logged in to Amp. Please log in to ampcode.com.")
        } else {
            provider_error("Missing Amp Free usage data.")
        }
    })?;

    let quota =
        number_for("quota", &object).ok_or_else(|| provider_error("Missing Amp quota value."))?;
    let used =
        number_for("used", &object).ok_or_else(|| provider_error("Missing Amp used value."))?;
    let hourly = number_for("hourlyReplenishment", &object)
        .ok_or_else(|| provider_error("Missing Amp hourly replenishment value."))?;
    let window_hours = number_for("windowHours", &object);

    let quota = quota.max(0.0);
    let used = used.max(0.0);
    let percent = if quota > 0.0 {
        (used / quota * 100.0).min(100.0)
    } else {
        0.0
    };

    let window_minutes = window_hours.and_then(|hours| {
        if hours > 0.0 {
            Some((hours * 60.0).round() as i64)
        } else {
            None
        }
    });

    let resets_at = if quota > 0.0 && hourly > 0.0 {
        let hours_to_full = used / hourly;
        let seconds = (hours_to_full * 3600.0).max(0.0);
        Some(now + Duration::seconds_f64(seconds))
    } else {
        None
    };

    let primary = RateWindow {
        next_regen_percent: None,
        used_percent: percent,
        window_minutes,
        resets_at,
        reset_description: None,
    };

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Amp.to_string()),
        account_email: None,
        account_organization: None,
        login_method: Some("Amp Free".to_string()),
    };

    Ok(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary: Some(primary),
        secondary: None,
        tertiary: None,
        provider_cost: None,
        updated_at: now,
        identity: Some(identity),
    })
}

fn extract_usage_object(html: &str) -> Option<String> {
    for token in ["freeTierUsage", "getFreeTierUsage"] {
        if let Some(object) = extract_object_named(token, html) {
            return Some(object);
        }
    }
    None
}

fn extract_object_named(token: &str, html: &str) -> Option<String> {
    let token_index = html.find(token)?;
    let after = &html[token_index + token.len()..];
    let brace_offset = after.find('{')?;
    let start = token_index + token.len() + brace_offset;
    let tail = &html[start..];
    let end_offset = find_matching_brace(tail)?;
    Some(tail[..=end_offset].to_string())
}

fn number_for(key: &str, text: &str) -> Option<f64> {
    let pattern = format!(r"\b{}\b\s*:\s*([0-9]+(?:\.[0-9]+)?)", regex::escape(key));
    let regex = Regex::new(&pattern).ok()?;
    let captures = regex.captures(text)?;
    captures
        .get(1)
        .and_then(|value| value.as_str().parse::<f64>().ok())
}

fn looks_signed_out(html: &str) -> bool {
    let lower = html.to_lowercase();
    lower.contains("sign in")
        || lower.contains("log in")
        || lower.contains("login")
        || lower.contains("/login")
        || lower.contains("ampcode.com/login")
}

fn find_matching_brace(text: &str) -> Option<usize> {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;

    for (index, ch) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        match ch {
            '"' => in_string = true,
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

fn status_error(code: u16, _body: &str) -> ProviderErrorPayload {
    if code == 401 || code == 403 {
        return provider_error("Amp session cookie expired or invalid.");
    }
    provider_error(&format!("Amp request failed (HTTP {code})"))
}

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some("provider".to_string()),
    }
}

fn fetch_cli(
    now: OffsetDateTime,
    configured_key: Option<&str>,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    let mut command = std::process::Command::new("amp");
    if let Some(key) = resolve_api_key(configured_key, None) {
        command.env("AMP_API_KEY", key);
    }
    command.arg("usage").env("NO_COLOR", "1");
    let output = super::process::capture(command, None, std::time::Duration::from_secs(15))
        .map_err(|error| provider_error(&format!("Amp CLI: {error}")))?;
    let stdout_bytes = output.stdout;
    let stderr_bytes = output.stderr;
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    parse_cli(
        if stdout.trim().is_empty() {
            &stderr
        } else {
            &stdout
        },
        now,
    )
}

fn renewal_date(now: OffsetDateTime, count: i64, unit: &str) -> Option<OffsetDateTime> {
    if unit.starts_with("month") {
        let month_index =
            (i64::from(now.year()) * 12 + i64::from(now.month() as u8) - 1).checked_add(count)?;
        let year = i32::try_from(month_index.div_euclid(12)).ok()?;
        let month = time::Month::try_from((month_index.rem_euclid(12) + 1) as u8).ok()?;
        (1..=now.day())
            .rev()
            .find_map(|day| time::Date::from_calendar_date(year, month, day).ok())
            .map(|date| now.replace_date(date))
    } else {
        now.checked_add(Duration::seconds(count.checked_mul(86400)?))
    }
}

fn parse_cli(text: &str, now: OffsetDateTime) -> Result<ProviderPayload, ProviderErrorPayload> {
    let ansi =
        Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").map_err(|_| provider_error("Invalid Amp parser."))?;
    let text = ansi.replace_all(text, "").replace("**", "");
    let capture = |pattern: &str| -> Option<Vec<String>> {
        let regex = Regex::new(pattern).ok()?;
        let matches = regex.captures(&text)?;
        Some(
            matches
                .iter()
                .skip(1)
                .map(|value| value.map_or("", |value| value.as_str()).to_string())
                .collect(),
        )
    };
    let number = |value: &str| value.replace(',', "").parse::<f64>().ok();
    let mut usage: UsageSnapshot = serde_json::from_value(serde_json::json!({"updatedAt": now.format(&time::format_description::well_known::Rfc3339).map_err(|_| provider_error("Invalid date."))?}))
        .map_err(|_| provider_error("Invalid Amp snapshot."))?;
    let identity = capture(r"(?im)^\s*Signed in as\s+([^\s(]+)(?:\s+\(([^\r\n)]+)\))?");
    let mut plan = "Amp".to_string();
    let window = |percent, minutes, resets_at, description| RateWindow {
        next_regen_percent: None,
        used_percent: percent,
        window_minutes: minutes,
        resets_at,
        reset_description: description,
    };
    if let Some(free) = capture(r"(?im)^\s*Amp Free:\s*([0-9.]+)\s*%\s+remaining") {
        usage.primary = Some(window(
            100.0 - number(&free[0]).unwrap_or(0.0).clamp(0.0, 100.0),
            Some(1440),
            None,
            Some("resets daily".into()),
        ));
        plan = "Amp Free".into();
    } else if let Some(free) = capture(
        r"(?im)^\s*Amp Free:\s*\$?([0-9,.]+)\s*/\s*\$?([0-9,.]+)\s+remaining(?:\s*\(replenishes\s*\+\$?([0-9,.]+)\s*/\s*hour\))?",
    ) {
        let quota = number(&free[1]).unwrap_or(0.0);
        let used = (quota - number(&free[0]).unwrap_or(0.0)).max(0.0);
        let hourly = number(&free[2]).unwrap_or(0.0);
        usage.primary = Some(window(
            if quota > 0.0 {
                (used / quota * 100.0).min(100.0)
            } else {
                0.0
            },
            (hourly > 0.0).then(|| (quota / hourly).round().max(1.0) as i64 * 60),
            (hourly > 0.0).then(|| now + Duration::seconds_f64(used / hourly * 3600.0)),
            None,
        ));
        plan = "Amp Free".into();
    }
    if let Some(subscription) = capture(
        r"(?im)^\s*(?:Subscription\s+(.+?)|Amp\s+(.+?)\s+Subscription):\s*([0-9.]+)%\s+other usage and\s+([0-9.]+)%\s+orb usage remaining\s*-\s*resets upon renewal in\s+(\d+)\s+(days?|months?)",
    ) {
        plan = if subscription[0].is_empty() {
            subscription[1].clone()
        } else {
            subscription[0].clone()
        };
        let count = subscription[4]
            .parse::<i64>()
            .map_err(|_| provider_error("Invalid Amp renewal."))?;
        let reset = renewal_date(now, count, &subscription[5]);
        if let Some(free) = usage.primary.take() {
            usage.extra_rate_windows = Some(vec![crate::models::NamedRateWindow {
                id: "amp-free".into(),
                title: "Amp Free".into(),
                window: free,
                usage_known: true,
            }]);
        }
        usage.primary = Some(window(
            100.0 - number(&subscription[2]).unwrap_or(0.0).clamp(0.0, 100.0),
            None,
            reset,
            Some(format!("renews in {} {}", count, subscription[5])),
        ));
        usage.secondary = Some(window(
            100.0 - number(&subscription[3]).unwrap_or(0.0).clamp(0.0, 100.0),
            None,
            reset,
            None,
        ));
    }
    if let Some(tier) = capture(
        r"(?im)^\s*Amp\s+([^\r\n]+?)\s+Tier:\s*agent usage\s+\$([0-9,.]+)\s+of\s+\$([0-9,.]+)\s+remaining\b([^\r\n]*?)resets upon renewal in\s+(\d+)\s+(days?|months?)",
    ) {
        let remaining = number(&tier[1]).ok_or_else(|| provider_error("Invalid Amp allowance."))?;
        let limit = number(&tier[2])
            .filter(|value| *value > 0.0)
            .ok_or_else(|| provider_error("Invalid Amp allowance limit."))?;
        let dates = Regex::new(r"period\s+(\d{4}-\d{2}-\d{2})\s+to\s+(\d{4}-\d{2}-\d{2})")
            .map_err(|_| provider_error("Invalid Amp parser."))?;
        let period = dates.captures(&tier[3]).and_then(|dates| {
            let parse = |index| {
                dates.get(index).and_then(|date| {
                    OffsetDateTime::parse(
                        &format!("{}T00:00:00Z", date.as_str()),
                        &time::format_description::well_known::Rfc3339,
                    )
                    .ok()
                })
            };
            let start = parse(1)?;
            let end = parse(2)?;
            (end > start).then_some((start, end))
        });
        let reset = period
            .map(|(_, end)| end)
            .or_else(|| renewal_date(now, tier[4].parse().ok()?, &tier[5]));
        if let Some(free) = usage.primary.take() {
            usage.extra_rate_windows = Some(vec![crate::models::NamedRateWindow {
                id: "amp-free".into(),
                title: "Amp Free".into(),
                window: free,
                usage_known: true,
            }]);
        }
        let minutes = period.map(|(start, end)| (end - start).whole_minutes());
        usage.primary = Some(window(
            ((limit - remaining) / limit * 100.0).clamp(0.0, 100.0),
            minutes,
            reset,
            Some(format!("renews in {} {}", tier[4], tier[5])),
        ));
        let orb = Regex::new(
            r"orb usage\s+([0-9,.]+)h\s+of\s+([0-9,.]+)h\s+a1\.small orb hours remaining",
        )
        .map_err(|_| provider_error("Invalid Amp parser."))?;
        if let Some(orb) = orb.captures(&tier[3])
            && let (Some(remaining), Some(limit)) = (
                orb.get(1).and_then(|value| number(value.as_str())),
                orb.get(2)
                    .and_then(|value| number(value.as_str()))
                    .filter(|value| *value > 0.0),
            )
        {
            usage.secondary = Some(window(
                ((limit - remaining) / limit * 100.0).clamp(0.0, 100.0),
                minutes,
                reset,
                None,
            ));
        }
        plan = tier[0].clone();
    }
    let credits = capture(r"(?im)^\s*Individual credits:\s*\$?([0-9,.]+)\s+remaining")
        .and_then(|values| number(&values[0]));
    if usage.primary.is_none() && credits.is_none() {
        return Err(provider_error("Missing Amp usage data."));
    }
    usage.identity = Some(ProviderIdentitySnapshot {
        provider_id: Some("amp".into()),
        account_email: identity.as_ref().map(|values| values[0].clone()),
        account_organization: identity
            .as_ref()
            .and_then(|values| values.get(1))
            .filter(|value| !value.is_empty())
            .cloned(),
        login_method: Some(plan),
    });
    Ok(ProviderPayload {
        provider: "amp".into(),
        account: None,
        version: None,
        source: "cli".into(),
        status: None,
        usage: Some(usage),
        credits: credits.map(|remaining| crate::models::CreditsSnapshot {
            remaining,
            events: vec![],
            updated_at: now,
            codex_credit_limit: None,
        }),
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: None,
    })
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    #[test]
    fn tier_month_countdown_clamps_to_calendar_month_end() -> anyhow::Result<()> {
        let now = OffsetDateTime::parse(
            "2026-01-31T12:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )?;
        let payload = parse_cli(
            "Amp Gigawatt Tier: agent usage $75 of $100 remaining resets upon renewal in 1 month",
            now,
        )
        .map_err(|error| anyhow::anyhow!(error.message))?;
        let reset = payload
            .usage
            .and_then(|usage| usage.primary)
            .and_then(|window| window.resets_at);
        assert_eq!(
            reset,
            Some(OffsetDateTime::parse(
                "2026-02-28T12:00:00Z",
                &time::format_description::well_known::Rfc3339
            )?)
        );
        Ok(())
    }

    #[test]
    fn subscription_and_free_are_separate() {
        let result = parse_cli("Signed in as fixture@example.test (example)\nAmp Free: 61% remaining today (resets daily)\nSubscription Gigawatt: 73% other usage and 91% orb usage remaining - resets upon renewal in 1 month\nIndividual credits: $17.23 remaining", OffsetDateTime::UNIX_EPOCH).expect("fixture");
        let usage = result.usage.expect("usage");
        assert_eq!(usage.primary.expect("primary").used_percent, 27.0);
        assert_eq!(usage.secondary.expect("secondary").used_percent, 9.0);
        assert_eq!(
            usage.extra_rate_windows.expect("free")[0]
                .window
                .used_percent,
            39.0
        );
        assert_eq!(result.credits.expect("credits").remaining, 17.23);
    }
    #[test]
    fn tier_dollars_and_explicit_period_are_authoritative() {
        let result = parse_cli("Amp Gigawatt Tier: agent usage $75 of $100 remaining, orb usage 10h of 40h a1.small orb hours remaining, period 2026-11-01 to 2026-12-01 resets upon renewal in 19 days", OffsetDateTime::UNIX_EPOCH).expect("tier fixture");
        let usage = result.usage.expect("usage");
        let primary = usage.primary.expect("agent allowance");
        assert_eq!(primary.used_percent, 25.0);
        assert_eq!(primary.window_minutes, Some(43200));
        assert_eq!(usage.secondary.expect("orb allowance").used_percent, 75.0);
    }

    #[test]
    fn signed_out_is_not_usage() {
        assert!(parse_cli("Please sign in", OffsetDateTime::UNIX_EPOCH).is_err());
    }
}

fn run_sources<T>(
    mode: ProviderSourceMode,
    mut fetch: impl FnMut(ProviderSourceMode) -> Result<T, ProviderErrorPayload>,
) -> Result<T, ProviderErrorPayload> {
    if mode != ProviderSourceMode::Auto {
        return match mode {
            ProviderSourceMode::Cli | ProviderSourceMode::Api | ProviderSourceMode::Web => {
                fetch(mode)
            }
            _ => Err(provider_error(
                "Amp supports Auto/CLI/Api/Web source modes only.",
            )),
        };
    }
    for source in [ProviderSourceMode::Cli, ProviderSourceMode::Api] {
        match fetch(source) {
            Ok(value) => return Ok(value),
            Err(error) if error.kind.as_deref() == Some("cancelled") => return Err(error),
            Err(_) => {}
        }
    }
    fetch(ProviderSourceMode::Web)
}

fn fetch_api(token: &str, now: OffsetDateTime) -> Result<ProviderPayload, ProviderErrorPayload> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(std::time::Duration::from_secs(30))
        .build();
    let response = agent
        .post("https://ampcode.com/api/internal?userDisplayBalanceInfo")
        .set("Authorization", &format!("Bearer {token}"))
        .set("Accept", "application/json")
        .send_json(serde_json::json!({"method": "userDisplayBalanceInfo", "params": {}}))
        .map_err(|error| match error {
            ureq::Error::Status(401 | 403, _) => provider_error("Amp API token invalid."),
            ureq::Error::Status(code, _) => {
                provider_error(&format!("Amp API request failed (HTTP {code})."))
            }
            _ => provider_error("Amp API network request failed."),
        })?;
    if response.status() != 200 {
        return Err(provider_error("Amp API request failed."));
    }
    let body = response
        .into_string()
        .map_err(|_| provider_error("Cannot read Amp API response."))?;
    parse_api(&body, now)
}

fn parse_api(body: &str, now: OffsetDateTime) -> Result<ProviderPayload, ProviderErrorPayload> {
    #[derive(serde::Deserialize)]
    struct Response {
        ok: bool,
        result: Option<Display>,
        error: Option<ApiError>,
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Display {
        display_text: Option<String>,
    }
    #[derive(serde::Deserialize)]
    struct ApiError {
        code: Option<String>,
    }
    let response: Response = serde_json::from_str(body)
        .map_err(|_| provider_error("Invalid Amp usage API response."))?;
    if !response.ok {
        return Err(provider_error(
            if response.error.and_then(|error| error.code).as_deref() == Some("auth-required") {
                "Amp API token invalid."
            } else {
                "Amp usage API returned an error."
            },
        ));
    }
    let text = response
        .result
        .and_then(|result| result.display_text)
        .filter(|text| !text.is_empty())
        .ok_or_else(|| provider_error("Missing Amp usage display text."))?;
    let mut payload = parse_cli(&text, now)?;
    payload.source = "api".into();
    Ok(payload)
}

#[cfg(test)]
mod api_strategy_tests {
    use super::*;

    #[test]
    fn auto_tries_cli_then_api_then_web() {
        let mut calls = Vec::new();
        let result = run_sources(ProviderSourceMode::Auto, |source| {
            calls.push(source.clone());
            if source == ProviderSourceMode::Web {
                Ok(42)
            } else {
                Err(provider_error("unavailable"))
            }
        })
        .expect("fallback");
        assert_eq!(result, 42);
        assert_eq!(
            calls,
            vec![
                ProviderSourceMode::Cli,
                ProviderSourceMode::Api,
                ProviderSourceMode::Web
            ]
        );
        calls.clear();
        run_sources(ProviderSourceMode::Auto, |source| {
            calls.push(source.clone());
            if source == ProviderSourceMode::Api {
                Ok(())
            } else {
                Err(provider_error("unavailable"))
            }
        })
        .expect("API success");
        assert_eq!(
            calls,
            vec![ProviderSourceMode::Cli, ProviderSourceMode::Api]
        );
    }

    #[test]
    fn explicit_modes_do_not_fall_back() {
        for mode in [
            ProviderSourceMode::Cli,
            ProviderSourceMode::Api,
            ProviderSourceMode::Web,
        ] {
            let mut calls = Vec::new();
            assert!(
                run_sources::<()>(mode.clone(), |source| {
                    calls.push(source);
                    Err(provider_error("invalid credentials"))
                })
                .is_err()
            );
            assert_eq!(calls, vec![mode]);
        }
    }

    #[test]
    fn api_display_text_preserves_usage_and_identity() {
        let body = serde_json::json!({"ok": true, "result": {"displayText": "Signed in as selected@example.invalid (Fixture)\nAmp Free: 75% remaining"}});
        let result = parse_api(&body.to_string(), OffsetDateTime::UNIX_EPOCH).expect("API fixture");
        assert_eq!(result.source, "api");
        let usage = result.usage.expect("usage");
        assert_eq!(usage.primary.expect("free").used_percent, 25.0);
        assert_eq!(
            usage.identity.expect("identity").account_email.as_deref(),
            Some("selected@example.invalid")
        );
    }

    #[test]
    fn api_errors_and_missing_display_are_not_zero_usage() {
        for body in [
            r#"{}"#,
            r#"{"ok":true}"#,
            r#"{"ok":true,"result":{"displayText":""}}"#,
            r#"{"ok":true,"result":{"displayText":"unknown"}}"#,
        ] {
            assert!(parse_api(body, OffsetDateTime::UNIX_EPOCH).is_err());
        }
        let error = parse_api(
            r#"{"ok":false,"error":{"code":"auth-required","message":"secret"}}"#,
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect_err("auth error");
        assert_eq!(error.message, "Amp API token invalid.");
    }
}

fn resolve_api_key(configured: Option<&str>, environment: Option<&str>) -> Option<String> {
    let clean = |raw: &str| {
        let raw = raw.trim();
        let raw = if (raw.starts_with('"') && raw.ends_with('"'))
            || (raw.starts_with('\'') && raw.ends_with('\''))
        {
            raw.get(1..raw.len().saturating_sub(1)).unwrap_or("").trim()
        } else {
            raw
        };
        (!raw.is_empty()).then(|| raw.to_owned())
    };
    configured
        .and_then(clean)
        .or_else(|| environment.and_then(clean))
}

#[cfg(test)]
mod account_tests {
    use super::*;
    #[test]
    fn configured_key_is_projected_before_ambient_credentials() {
        assert_eq!(
            resolve_api_key(Some(" 'selected' "), Some("ambient")),
            Some("selected".into())
        );
        assert_eq!(
            resolve_api_key(Some("  "), Some(" 'ambient' ")),
            Some("ambient".into())
        );
        assert_eq!(resolve_api_key(None, None), None);
    }
}
