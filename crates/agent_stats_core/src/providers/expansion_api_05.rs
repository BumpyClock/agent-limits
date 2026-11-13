use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{ProviderErrorPayload, ProviderPayload, RateWindow};
use crate::provider_metadata::ProviderId;
use serde_json::Value;
use std::sync::Arc;
use time::OffsetDateTime;

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    vec![
        Arc::new(Linkup),
        Arc::new(Expansion(ProviderId::Langdock)),
        Arc::new(Expansion(ProviderId::LithosAI)),
        Arc::new(Expansion(ProviderId::LLMMan)),
        Arc::new(Expansion(ProviderId::Kilo)),
    ]
}

struct Linkup;
impl Provider for Linkup {
    fn id(&self) -> ProviderId {
        ProviderId::Linkup
    }
    fn display_name(&self) -> &'static str {
        "Linkup"
    }
    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        if !matches!(
            context.source_mode(),
            ProviderSourceMode::Auto | ProviderSourceMode::Api
        ) {
            return Err(error("source", "Linkup supports Auto/Api only"));
        }
        let key = context
            .provider_config
            .api_key
            .clone()
            .filter(|key| !key.trim().is_empty())
            .or_else(|| {
                std::env::var("LINKUP_API_KEY")
                    .ok()
                    .filter(|key| !key.trim().is_empty())
            })
            .ok_or_else(|| {
                error(
                    "missingCredential",
                    "Set a Linkup API key in Settings or LINKUP_API_KEY.",
                )
            })?;
        let value = get(
            "https://api.linkup.so/v1/credits/balance",
            &[("Authorization".into(), format!("Bearer {}", key.trim()))],
            30,
        )?;
        let balance = linkup_balance(&value.to_string())?;
        snapshot(
            context,
            "api",
            serde_json::json!({"details":[{"title":"Account balance","rows":[{"label":"Credit balance","value":format!("${balance:.2}")}]}],"dataConfidence":"exact","identity":{"providerID":"linkup","loginMethod":"API"}}),
        )
    }
}
fn error(kind: &str, message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        code: 1,
        message: message.into(),
        kind: Some(kind.into()),
        retry_after_seconds: None,
    }
}
fn http_error(status: u16) -> ProviderErrorPayload {
    error(
        match status {
            401 => "authenticationExpired",
            403 => "permissionDenied",
            429 => "rateLimited",
            500..=599 => "providerUnavailable",
            _ => "apiFailure",
        },
        &format!("Linkup returned HTTP {status}."),
    )
}
fn linkup_balance(body: &str) -> Result<f64, ProviderErrorPayload> {
    let value: Value =
        serde_json::from_str(body).map_err(|_| error("parseFailure", "Invalid Linkup JSON"))?;
    value
        .get("balance")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite())
        .ok_or_else(|| {
            error(
                "parseFailure",
                "Linkup returned an unrecognized credit balance.",
            )
        })
}

fn langdock_windows(
    value: &Value,
) -> Result<(Option<RateWindow>, Option<RateWindow>), ProviderErrorPayload> {
    let invalid = || {
        error(
            "parseFailure",
            "Langdock returned an unexpected personal usage response.",
        )
    };
    let entries = value
        .as_array()
        .filter(|entries| entries.len() == 1)
        .ok_or_else(invalid)?;
    let entry = entries.first().ok_or_else(invalid)?;
    if let Some(failure) = entry.get("error") {
        let code = failure
            .pointer("/json/data/code")
            .and_then(Value::as_str)
            .ok_or_else(invalid)?;
        return Err(error(
            match code {
                "UNAUTHORIZED" => "authenticationExpired",
                "FORBIDDEN" => "permissionDenied",
                "TOO_MANY_REQUESTS" => "rateLimited",
                "INTERNAL_SERVER_ERROR" | "TIMEOUT" => "providerUnavailable",
                _ => "apiFailure",
            },
            "Langdock rejected the personal usage request.",
        ));
    }
    let payload = entry
        .pointer("/result/data/json")
        .filter(|value| value.is_object())
        .ok_or_else(invalid)?;
    if let Some(flag) = payload.get("hasIncludedUsageLimits")
        && !flag.is_boolean()
    {
        return Err(invalid());
    }
    if payload.get("hasIncludedUsageLimits") == Some(&Value::Bool(false))
        || payload.get("planUsage").is_none_or(Value::is_null)
    {
        return Ok((None, None));
    }
    let plan = &payload["planUsage"];
    let enabled = plan
        .get("sessionUsageLimitsEnabled")
        .and_then(Value::as_bool)
        .ok_or_else(invalid)?;
    let reset = |name: &str| -> Result<Option<OffsetDateTime>, ProviderErrorPayload> {
        match plan.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => OffsetDateTime::parse(
                value.as_str().ok_or_else(invalid)?,
                &time::format_description::well_known::Rfc3339,
            )
            .map(Some)
            .map_err(|_| invalid()),
        }
    };
    let session_reset = reset("sessionResetsAt")?;
    let weekly_reset = reset("weeklyResetsAt")?;
    let window = |name: &str, minutes, resets_at| -> Result<RateWindow, ProviderErrorPayload> {
        Ok(RateWindow {
            used_percent: plan
                .get(name)
                .and_then(Value::as_f64)
                .filter(|value| value.is_finite())
                .ok_or_else(invalid)?,
            window_minutes: Some(minutes),
            resets_at,
            reset_description: None,
            next_regen_percent: None,
        })
    };
    Ok((
        if enabled {
            Some(window("sessionUsagePercent", 300, session_reset)?)
        } else {
            None
        },
        Some(window("weeklyUsagePercent", 10080, weekly_reset)?),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn linkup_valid_missing_malformed() {
        assert_eq!(
            linkup_balance(r#"{"balance":-2.5}"#).expect("balance"),
            -2.5
        );
        for input in ["{}", "null", "[]", "broken", r#"{"balance":"3"}"#] {
            assert!(linkup_balance(input).is_err());
        }
        assert_eq!(
            http_error(401).kind.as_deref(),
            Some("authenticationExpired")
        );
        assert_eq!(http_error(403).kind.as_deref(), Some("permissionDenied"));
        assert_eq!(http_error(429).kind.as_deref(), Some("rateLimited"));
        assert_eq!(http_error(503).kind.as_deref(), Some("providerUnavailable"));
    }
    #[test]
    fn langdock_overage_reset_and_empty() {
        let value = json!([{"result":{"data":{"json":{"planUsage":{"sessionUsageLimitsEnabled":true,"sessionUsagePercent":125,"weeklyUsagePercent":20,"sessionResetsAt":"2026-11-01T00:00:00Z"}}}}}]);
        let (session, weekly) = langdock_windows(&value).expect("windows");
        let session = session.expect("session");
        assert_eq!(session.used_percent, 125.0);
        assert!(session.resets_at.is_some());
        assert_eq!(weekly.expect("weekly").window_minutes, Some(10080));
        assert_eq!(
            langdock_windows(
                &json!([{"result":{"data":{"json":{"hasIncludedUsageLimits":false}}}}])
            )
            .expect("no limits"),
            (None, None)
        );
        assert!(langdock_windows(&json!([])).is_err());
        assert_eq!(
            langdock_windows(&json!([{"error":{"json":{"data":{"code":"UNAUTHORIZED"}}}}]))
                .expect_err("expired")
                .kind
                .as_deref(),
            Some("authenticationExpired")
        );
    }
}

use serde_json::json;
struct Expansion(ProviderId);
impl Provider for Expansion {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::Kilo => "Kilo",
            ProviderId::Langdock => "Langdock",
            ProviderId::LithosAI => "LithosAI",
            _ => "llmman",
        }
    }
    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        match self.0 {
            ProviderId::Langdock => fetch_langdock(context),
            ProviderId::LithosAI => fetch_lithos(context),
            ProviderId::LLMMan => fetch_llmman(context),
            ProviderId::Kilo => fetch_kilo(context),
            _ => unreachable!(),
        }
    }
}
fn snapshot(
    context: &ProviderFetchContext,
    source: &str,
    mut usage: Value,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    usage["updatedAt"] = json!(
        context
            .now
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|failure| error("parseFailure", &failure.to_string()))?
    );
    serde_json::from_value(
        json!({"provider":context.provider_id.to_string(),"source":source,"usage":usage}),
    )
    .map_err(|failure| {
        error(
            "parseFailure",
            &format!("Snapshot model mismatch: {failure}"),
        )
    })
}
fn setting(context: &ProviderFetchContext, key: &str, secret: bool) -> Option<String> {
    let config = &context.provider_config;
    let configured = if secret {
        config
            .api_key
            .clone()
            .or_else(|| config.plugin_secrets.as_ref()?.get(key).cloned())
    } else {
        config
            .plugin_settings
            .as_ref()
            .and_then(|settings| settings.get(key).cloned())
    };
    configured
        .filter(|value| !value.trim().is_empty())
        .or_else(|| std::env::var(key).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}
fn get(
    url: &str,
    headers: &[(String, String)],
    timeout: u64,
) -> Result<Value, ProviderErrorPayload> {
    let mut request = ureq::get(url).timeout(std::time::Duration::from_secs(timeout));
    for (key, value) in headers {
        request = request.set(key, value);
    }
    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            let mut failure = http_error(status);
            failure.message = format!("Provider returned HTTP {status}.");
            if status == 429 {
                let delay = response
                    .header("retry-after")
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(1.0)
                    .min(10.0);
                let mut serialized = serde_json::to_value(&failure)
                    .map_err(|_| error("parseFailure", "Error encoding failure"))?;
                serialized["retryAfterSeconds"] = json!(delay);
                failure = serde_json::from_value(serialized)
                    .map_err(|_| error("parseFailure", "Error decoding failure"))?;
            }
            return Err(failure);
        }
        Err(failure) => return Err(error("networkFailure", &failure.to_string())),
    };
    if response.status() != 200 {
        return Err(http_error(response.status()));
    }
    response
        .into_json()
        .map_err(|_| error("parseFailure", "Invalid JSON response"))
}
fn api_mode(context: &ProviderFetchContext) -> Result<(), ProviderErrorPayload> {
    if matches!(
        context.source_mode(),
        ProviderSourceMode::Auto | ProviderSourceMode::Api
    ) {
        Ok(())
    } else {
        Err(error("source", "Provider supports Auto/Api only"))
    }
}
fn cookies(
    context: &ProviderFetchContext,
    domains: &[&str],
    names: &[&str],
) -> Result<String, ProviderErrorPayload> {
    if !matches!(
        context.source_mode(),
        ProviderSourceMode::Auto | ProviderSourceMode::Web
    ) {
        return Err(error("source", "Provider supports Auto/Web only"));
    }
    if context.provider_id == ProviderId::Langdock
        && !matches!(
            context.provider_config.cookie_source,
            Some(
                crate::config::ProviderCookieSource::Manual
                    | crate::config::ProviderCookieSource::Off
            )
        )
    {
        let path = context
            .provider_config
            .extra
            .get("selectedBrowserProfilePath")
            .and_then(Value::as_str)
            .ok_or_else(|| error("missingCredential", "Select a Langdock browser profile"))?;
        let home = dirs::home_dir()
            .ok_or_else(|| error("missingCredential", "Home directory unavailable"))?;
        let discovery =
            crate::browser_cookies::discover(&home, domains, names, context.now.unix_timestamp());
        return discovery
            .sessions
            .into_iter()
            .find(|session| {
                session.provenance.profile == std::path::Path::new(path)
                    && matches!(
                        session.provenance.browser.as_str(),
                        "Chrome" | "Microsoft Edge" | "Safari"
                    )
            })
            .map(|session| session.header)
            .ok_or_else(|| {
                error(
                    "missingCredential",
                    "No Langdock session in selected browser profile",
                )
            });
    }
    let header = crate::browser_cookies::resolve(
        context.provider_config.cookie_source.as_ref(),
        context.provider_config.cookie_header.as_deref(),
        domains,
        names,
        context.now.unix_timestamp(),
    )
    .map_err(|failure| {
        error(
            "missingCredential",
            &format!("Browser session unavailable: {failure:?}"),
        )
    })?;
    for name in names {
        if cookie_value(&header, name).is_none() {
            return Err(error(
                "missingCredential",
                "Required session cookies missing",
            ));
        }
    }
    Ok(header)
}
fn cookie_value<'a>(header: &'a str, name: &str) -> Option<&'a str> {
    header
        .split(';')
        .filter_map(|part| part.trim().split_once('='))
        .find(|(key, value)| *key == name && !value.is_empty())
        .map(|(_, value)| value)
}
fn fetch_langdock(context: &ProviderFetchContext) -> Result<ProviderPayload, ProviderErrorPayload> {
    let cookie = cookies(
        context,
        &["langdock.com", "app.langdock.com"],
        &["auth_token"],
    )?;
    let input = json!({"0":{"json":null,"meta":{"values":["undefined"],"v":1}}}).to_string();
    let url = format!(
        "https://app.langdock.com/api/trpc/usageSettings.getPersonalUsage?batch=1&input={}",
        urlencoding::encode(&input)
    );
    let value = get(
        &url,
        &[
            ("Cookie".into(), cookie),
            ("Accept".into(), "application/json".into()),
            (
                "Referer".into(),
                "https://app.langdock.com/settings/account/usage".into(),
            ),
        ],
        60,
    )?;
    let (primary, secondary) = langdock_windows(&value)?;
    let details = if primary.is_none() && secondary.is_none() {
        json!([{"title":"Usage","rows":[{"label":"Included limits","value":"No included usage limits available"}]}])
    } else {
        json!([])
    };
    snapshot(
        context,
        "web",
        json!({"primary":primary,"secondary":secondary,"details":details,"dataConfidence":"percentOnly"}),
    )
}
fn integer(value: &Value, nonnegative: bool) -> Result<f64, ProviderErrorPayload> {
    value
        .as_f64()
        .filter(|number| {
            number.is_finite()
                && number.fract() == 0.0
                && number.abs() <= 9007199254740991.0
                && (!nonnegative || *number >= 0.0)
        })
        .ok_or_else(|| error("parseFailure", "Expected safe integer amount"))
}
fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}
fn money(value: f64) -> String {
    if value > 0.0 && value < 0.01 {
        "Less than $0.01".into()
    } else {
        format!("${value:.2}")
    }
}
fn lithos_snapshot(me: &Value, billing: &Value) -> Result<Value, ProviderErrorPayload> {
    if !me["user"].is_object() || !me["activeOrganization"].is_object() {
        return Err(error("parseFailure", "Invalid LithosAI identity"));
    }
    let balance = integer(&billing["balanceNanos"], false)? / 1e9;
    let card = billing["hasCard"]
        .as_bool()
        .ok_or_else(|| error("parseFailure", "Invalid payment card flag"))?;
    let hold = billing["onHold"]
        .as_bool()
        .ok_or_else(|| error("parseFailure", "Invalid account status"))?;
    Ok(
        json!({"providerCost":{"used":balance,"limit":0,"currencyCode":"USD","period":"Prepaid credits","updatedAt":"1970-01-01T00:00:00Z"},"details":[{"title":"Billing","rows":[{"label":"Balance","value":money(balance),"usageValue":balance},{"label":"Payment card","value":if card {"Added"}else{"Not added"}},{"label":"Account status","value":if hold {"On hold"}else{"Active"}}]}],"identity":{"providerID":"lithosai","accountEmail":text(&me["user"]["email"]),"accountOrganization":text(&me["activeOrganization"]["name"]),"loginMethod":"Browser session"},"dataConfidence":"exact"}),
    )
}
fn lithos_spend(
    report: &Value,
    start: &str,
    end: &str,
) -> Result<Vec<Value>, ProviderErrorPayload> {
    if report["start"] != start || report["end"] != end {
        return Err(error("parseFailure", "Invalid spend range"));
    }
    let days = report["days"]
        .as_array()
        .ok_or_else(|| error("parseFailure", "Invalid spend days"))?;
    let mut month = 0.0;
    let mut today = 0.0;
    for day in days {
        let date = day["day"]
            .as_str()
            .ok_or_else(|| error("parseFailure", "Invalid spend day"))?;
        if date.len() != 10
            || date < start
            || date > end
            || !date.bytes().enumerate().all(|(index, byte)| {
                if index == 4 || index == 7 {
                    byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            })
        {
            return Err(error("parseFailure", "Invalid spend day"));
        }
        let amount = integer(&day["nanos"], true)?;
        month += amount;
        if date == end {
            today += amount;
        }
    }
    integer(&json!(month), true)?;
    Ok(vec![
        json!({"label":"Today (UTC)","value":money(today/1e9)}),
        json!({"label":"This month (UTC)","value":money(month/1e9)}),
    ])
}
fn fetch_lithos(context: &ProviderFetchContext) -> Result<ProviderPayload, ProviderErrorPayload> {
    if matches!(
        context.provider_config.cookie_source,
        Some(
            crate::config::ProviderCookieSource::Manual | crate::config::ProviderCookieSource::Off
        )
    ) {
        let cookie = cookies(
            context,
            &["console.lithosai.cloud"],
            &["__Host-console_session", "__Host-console_csrf"],
        )?;
        return fetch_lithos_session(context, cookie);
    }
    if !matches!(
        context.source_mode(),
        ProviderSourceMode::Auto | ProviderSourceMode::Web
    ) {
        return Err(error("source", "LithosAI supports Auto/Web only"));
    }
    let home =
        dirs::home_dir().ok_or_else(|| error("missingCredential", "Home directory unavailable"))?;
    let discovery = crate::browser_cookies::discover(
        &home,
        &["console.lithosai.cloud"],
        &["__Host-console_session", "__Host-console_csrf"],
        context.now.unix_timestamp(),
    );
    let mut expired = false;
    for session in discovery.sessions {
        if cookie_value(&session.header, "__Host-console_session").is_none()
            || cookie_value(&session.header, "__Host-console_csrf").is_none()
        {
            continue;
        }
        match fetch_lithos_session(context, session.header) {
            Ok(payload) => return Ok(payload),
            Err(failure) if failure.kind.as_deref() == Some("authenticationExpired") => {
                expired = true
            }
            Err(failure) => return Err(failure),
        }
    }
    Err(error(
        if expired {
            "authenticationExpired"
        } else {
            "missingCredential"
        },
        "Sign in to console.lithosai.cloud or paste fresh cookies",
    ))
}
fn fetch_lithos_session(
    context: &ProviderFetchContext,
    cookie: String,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    let csrf = cookie_value(&cookie, "__Host-console_csrf")
        .ok_or_else(|| error("missingCredential", "Missing CSRF cookie"))?
        .to_owned();
    let mut headers = vec![("Cookie".into(), cookie), ("X-Console-Csrf".into(), csrf)];
    let me = get("https://console.lithosai.cloud/api/me", &headers, 60)?;
    let organization = text(&me["activeOrganization"]["id"])
        .filter(|value| {
            value.len() <= 128
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        })
        .ok_or_else(|| error("parseFailure", "Invalid active organization"))?;
    headers.push(("X-Organization-Id".into(), organization));
    let billing = get("https://console.lithosai.cloud/api/billing", &headers, 60)?;
    let mut usage = lithos_snapshot(&me, &billing)?;
    usage["providerCost"]["updatedAt"] = json!(
        context
            .now
            .format(&time::format_description::well_known::Rfc3339)
            .map_err(|failure| error("parseFailure", &failure.to_string()))?
    );
    let date = context.now.to_offset(time::UtcOffset::UTC).date();
    let end = date.to_string();
    let start = format!("{}-{:02}-01", date.year(), u8::from(date.month()));
    let report = get(
        &format!("https://console.lithosai.cloud/api/billing/spend?start={start}&end={end}"),
        &headers,
        60,
    )
    .and_then(|report| lithos_spend(&report, &start, &end));
    let rows = match report {
        Ok(rows) => rows,
        Err(failure) if failure.kind.as_deref() == Some("authenticationExpired") => {
            return Err(failure);
        }
        Err(_) => vec![json!({"label":"Spend","value":"Unavailable"})],
    };
    if let Some(existing) = usage["details"][0]["rows"].as_array_mut() {
        existing.extend(rows);
    }
    snapshot(context, "web", usage)
}
fn size(value: f64) -> String {
    if value < 1e3 {
        format!("{value} B")
    } else {
        let (unit, scale) = if value >= 1e9 {
            ("GB", 1e9)
        } else if value >= 1e6 {
            ("MB", 1e6)
        } else {
            ("kB", 1e3)
        };
        format!("{:.1} {unit}", value / scale)
    }
}
fn models(value: &Value) -> Result<Vec<(String, f64)>, ProviderErrorPayload> {
    let mut result = value
        .as_object()
        .ok_or_else(|| error("parseFailure", "Invalid model map"))?
        .iter()
        .map(|(name, value)| integer(value, true).map(|amount| (name.clone(), amount)))
        .collect::<Result<Vec<_>, _>>()?;
    result.sort_by(|left, right| right.1.total_cmp(&left.1).then(left.0.cmp(&right.0)));
    Ok(result)
}
fn detail_label(value: &str) -> bool {
    serde_json::from_value::<crate::models::ProviderDetailRow>(
        json!({"label":value,"value":"valid"}),
    )
    .is_ok()
}

fn llmman_snapshot(
    node: &Value,
    authenticated: bool,
    version: Option<&str>,
) -> Result<Value, ProviderErrorPayload> {
    let memory = integer(&node["memory"], true)?;
    let loaded = models(&node["loaded"])?;
    let stored = models(&node["stored"])?;
    let used = loaded.iter().map(|(_, amount)| amount).sum::<f64>();
    let mut summary = vec![
        json!({"label":"Loaded","value":format!("{} · {}",loaded.len(),size(used))}),
        json!({"label":"Stored","value":format!("{} · {}",stored.len(),size(stored.iter().map(|(_,amount)|amount).sum()))}),
    ];
    if let Some(version) = version.filter(|value| detail_label(value)) {
        summary.push(json!({"label":"Version","value":version}));
    }
    let rows = loaded
        .iter()
        .filter(|(name, _)| detail_label(name))
        .take(24)
        .map(|(name, amount)| {
            let mut row = json!({"label":name,"value":size(*amount)});
            if memory > 0.0 {
                row["progress"] = json!({"used":(amount / memory).min(1.0),"total":1.0});
            }
            row
        })
        .collect::<Vec<_>>();
    let mut details = vec![json!({"title":"Daemon","rows":summary})];
    if !rows.is_empty() {
        details.push(json!({"title":"Loaded models","rows":rows}));
    }
    Ok(
        json!({"primary":if memory>0.0{json!({"usedPercent":(used/memory*100.0).clamp(0.0,100.0),"resetDescription":format!("{} of {}",size(used),size(memory))})}else{Value::Null},"details":details,"identity":{"providerID":"llmman","loginMethod":if authenticated{"API key"}else{"Local daemon"}},"dataConfidence":"exact"}),
    )
}
fn llmman_base(raw: &str) -> Result<String, ProviderErrorPayload> {
    let invalid = || {
        error(
            "configuration",
            "Invalid LLMMAN_HOST. Use HTTPS or private-network HTTP without credentials, query or fragment.",
        )
    };
    let scheme = raw.contains("://");
    let input = if scheme {
        raw.to_owned()
    } else {
        format!("http://{raw}")
    };
    let mut parsed = url::Url::parse(&input).map_err(|_| invalid())?;
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(invalid());
    }
    let host = parsed.host_str().ok_or_else(invalid)?.to_owned();
    let private = host == "localhost"
        || host.ends_with(".local")
        || host == "0.0.0.0"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|ip| ip.is_private() || ip.is_loopback() || ip.is_link_local())
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|ip| ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local());
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && private) {
        return Err(invalid());
    }
    if host == "0.0.0.0" {
        parsed.set_host(Some("127.0.0.1")).map_err(|_| invalid())?;
    }
    if !scheme && parsed.port().is_none() {
        parsed.set_port(Some(17434)).map_err(|_| invalid())?;
    }
    let path = parsed
        .path()
        .trim_end_matches('/')
        .trim_end_matches("/v1")
        .to_owned();
    parsed.set_path(&path);
    Ok(parsed.to_string().trim_end_matches('/').to_owned())
}
fn fetch_llmman(context: &ProviderFetchContext) -> Result<ProviderPayload, ProviderErrorPayload> {
    api_mode(context)?;
    let base = llmman_base(
        &setting(context, "LLMMAN_HOST", false).unwrap_or_else(|| "http://127.0.0.1:17434".into()),
    )?;
    let key = setting(context, "LLMMAN_API_KEY", true);
    let headers = key
        .as_ref()
        .map(|key| vec![("Authorization".into(), format!("Bearer {key}"))])
        .unwrap_or_default();
    let node = get(&format!("{base}/llmman/node"), &headers, 5).map_err(|failure| {
        if matches!(
            failure.kind.as_deref(),
            Some("authenticationExpired" | "permissionDenied")
        ) {
            error(
                if key.is_some() {
                    "authenticationExpired"
                } else {
                    "missingCredential"
                },
                "llmman requires a valid API key",
            )
        } else {
            failure
        }
    })?;
    let version = get(&format!("{base}/api/version"), &headers, 5)
        .ok()
        .and_then(|value| text(&value["version"]));
    snapshot(
        context,
        "api",
        llmman_snapshot(&node, key.is_some(), version.as_deref())?,
    )
}
fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|value| value.is_finite())
}
fn contexts(value: &Value) -> Vec<&Value> {
    let mut result = vec![];
    let mut queue = std::collections::VecDeque::from([(value, 0)]);
    while let Some((value, depth)) = queue.pop_front() {
        if let Some(object) = value.as_object() {
            result.push(value);
            if depth < 2 {
                for child in object.values() {
                    if child.is_object() {
                        queue.push_back((child, depth + 1));
                    } else if let Some(array) = child.as_array() {
                        for child in array {
                            if child.is_object() {
                                queue.push_back((child, depth + 1));
                            }
                        }
                    }
                }
            }
        }
    }
    result
}
fn first_number(values: &[&Value], keys: &[&str]) -> Option<f64> {
    values
        .iter()
        .find_map(|value| keys.iter().find_map(|key| number(&value[*key])))
}
fn first_text(values: &[&Value], keys: &[&str]) -> Option<String> {
    values
        .iter()
        .find_map(|value| keys.iter().find_map(|key| text(&value[*key])))
}
fn kilo_date(value: &Value) -> Option<OffsetDateTime> {
    if let Some(value) = number(value) {
        OffsetDateTime::from_unix_timestamp(
            (if value.abs() > 1e10 {
                value / 1000.0
            } else {
                value
            }) as i64,
        )
        .ok()
    } else {
        OffsetDateTime::parse(
            value.as_str()?,
            &time::format_description::well_known::Rfc3339,
        )
        .ok()
    }
}
fn kilo_money(values: &[&Value], cents: &[&str], micro: &[&str], plain: &[&str]) -> Option<f64> {
    first_number(values, cents)
        .map(|value| value / 100.0)
        .or_else(|| first_number(values, micro).map(|value| value / 1e6))
        .or_else(|| first_number(values, plain))
}
fn credit_window(
    used: Option<f64>,
    total: Option<f64>,
    remaining: Option<f64>,
    pass: bool,
    bonus: f64,
    reset: Option<OffsetDateTime>,
) -> Value {
    let Some(total) = total
        .or_else(|| Some(used? + remaining?))
        .map(|value| value.max(0.0))
    else {
        return Value::Null;
    };
    let used = used
        .or_else(|| remaining.map(|remaining| total - remaining))
        .unwrap_or(0.0)
        .max(0.0);
    let detail = if pass {
        format!(
            "${used:.2} / ${:.2}{}",
            (total - bonus).max(0.0),
            if bonus > 0.0 {
                format!(" (+ ${bonus:.2} bonus)")
            } else {
                String::new()
            }
        )
    } else {
        let compact = |value: f64| {
            if value.fract() == 0.0 {
                format!("{value:.0}")
            } else {
                format!("{value:.2}")
            }
        };
        format!("{}/{} credits", compact(used), compact(total))
    };
    json!({"usedPercent":if total>0.0{(used/total*100.0).clamp(0.0,100.0)}else{100.0},"resetDescription":detail,"resetsAt":reset.and_then(|date|date.format(&time::format_description::well_known::Rfc3339).ok())})
}
fn kilo_snapshot(root: &Value) -> Result<Value, ProviderErrorPayload> {
    if !root.is_array()
        && root.get("result").is_none()
        && root.get("error").is_none()
        && !root
            .as_object()
            .is_some_and(|object| object.keys().any(|key| key.parse::<usize>().is_ok()))
    {
        return Err(error("parseFailure", "Unexpected tRPC batch shape"));
    }
    let mut payloads = vec![];
    for index in 0..3 {
        let entry = if root.is_array() {
            root.get(index)
        } else if index == 0 && (root.get("result").is_some() || root.get("error").is_some()) {
            Some(root)
        } else {
            root.get(index.to_string())
        }
        .unwrap_or(&Value::Null);
        if entry.get("error").is_some() && index < 2 {
            let message = entry["error"].to_string().to_lowercase();
            return Err(error(
                if message.contains("unauthorized") || message.contains("forbidden") {
                    "authenticationExpired"
                } else if message.contains("not_found") || message.contains("not found") {
                    "endpointNotFound"
                } else {
                    "parseFailure"
                },
                "Kilo tRPC request failed",
            ));
        }
        payloads.push(
            entry
                .pointer("/result/data/json")
                .or_else(|| entry.pointer("/result/data"))
                .or_else(|| entry.pointer("/result/json"))
                .unwrap_or(&Value::Null),
        );
    }
    let credit = contexts(payloads[0]);
    let pass = contexts(payloads[1]);
    let topup = contexts(payloads[2]);
    let blocks = credit
        .iter()
        .find_map(|value| value["creditBlocks"].as_array());
    let sum = |key: &str| {
        blocks.and_then(|blocks| {
            let values = blocks
                .iter()
                .filter_map(|block| number(&block[key]))
                .collect::<Vec<_>>();
            if values.is_empty() {
                None
            } else {
                Some((values.iter().sum::<f64>() / 1e6).max(0.0))
            }
        })
    };
    let mut total = sum("amount_mUsd");
    let mut remaining = sum("balance_mUsd");
    let mut used = total
        .zip(remaining)
        .map(|(total, remaining)| (total - remaining).max(0.0));
    if total.is_none() && remaining.is_none() {
        let generic = credit
            .iter()
            .find_map(|value| value["blocks"].as_array())
            .map(|blocks| blocks.iter().collect::<Vec<_>>())
            .unwrap_or_default();
        used = first_number(
            &generic,
            &["used", "usedCredits", "consumed", "spent", "creditsUsed"],
        )
        .or_else(|| {
            first_number(
                &credit,
                &["used", "usedCredits", "creditsUsed", "consumed", "spent"],
            )
        });
        total = first_number(
            &generic,
            &["total", "totalCredits", "creditsTotal", "limit"],
        )
        .or_else(|| first_number(&credit, &["total", "totalCredits", "creditsTotal", "limit"]));
        remaining = first_number(
            &generic,
            &["remaining", "remainingCredits", "creditsRemaining"],
        )
        .or_else(|| {
            first_number(
                &credit,
                &["remaining", "remainingCredits", "creditsRemaining"],
            )
        });
        if used.is_none()
            && total.is_none()
            && remaining.is_none()
            && let Some(balance) = first_number(&credit, &["totalBalance_mUsd"])
        {
            total = Some((balance / 1e6).max(0.0));
            remaining = total;
            used = Some(0.0);
        }
    }
    let subscription = payloads[1]
        .get("subscription")
        .filter(|value| value.is_object())
        .or_else(|| {
            if payloads[1].get("subscription") == Some(&Value::Null) {
                None
            } else {
                [
                    "currentPeriodUsageUsd",
                    "currentPeriodBaseCreditsUsd",
                    "currentPeriodBonusCreditsUsd",
                    "tier",
                ]
                .iter()
                .any(|key| payloads[1].get(*key).is_some())
                .then_some(payloads[1])
            }
        });
    let (pass_used, pass_total, pass_remaining, bonus, reset, plan) =
        if let Some(subscription) = subscription {
            let used = number(&subscription["currentPeriodUsageUsd"]).map(|value| value.max(0.0));
            let bonus = number(&subscription["currentPeriodBonusCreditsUsd"])
                .unwrap_or(0.0)
                .max(0.0);
            let total = number(&subscription["currentPeriodBaseCreditsUsd"])
                .map(|value| value.max(0.0) + bonus);
            let reset = ["nextBillingAt", "nextRenewalAt", "renewsAt", "renewAt"]
                .iter()
                .find_map(|key| kilo_date(&subscription[*key]));
            let tier = text(&subscription["tier"]).unwrap_or_else(|| "Kilo Pass".into());
            let plan = match tier.as_str() {
                "tier_19" => "Starter".into(),
                "tier_49" => "Pro".into(),
                "tier_199" => "Expert".into(),
                _ => tier,
            };
            (used, total, None, bonus, reset, Some(plan))
        } else {
            let total = kilo_money(
                &pass,
                &[
                    "amountCents",
                    "totalCents",
                    "planAmountCents",
                    "monthlyAmountCents",
                    "limitCents",
                    "includedCents",
                    "valueCents",
                ],
                &[
                    "amount_mUsd",
                    "total_mUsd",
                    "planAmount_mUsd",
                    "limit_mUsd",
                    "included_mUsd",
                    "value_mUsd",
                ],
                &[
                    "amount",
                    "total",
                    "limit",
                    "included",
                    "value",
                    "creditsTotal",
                    "totalCredits",
                    "planAmount",
                ],
            );
            let used = kilo_money(
                &pass,
                &[
                    "usedCents",
                    "spentCents",
                    "consumedCents",
                    "usedAmountCents",
                    "consumedAmountCents",
                ],
                &[
                    "used_mUsd",
                    "spent_mUsd",
                    "consumed_mUsd",
                    "usedAmount_mUsd",
                ],
                &[
                    "used",
                    "spent",
                    "consumed",
                    "usage",
                    "creditsUsed",
                    "usedAmount",
                    "consumedAmount",
                ],
            );
            let remaining = kilo_money(
                &pass,
                &[
                    "remainingCents",
                    "remainingAmountCents",
                    "availableCents",
                    "leftCents",
                    "balanceCents",
                ],
                &[
                    "remaining_mUsd",
                    "available_mUsd",
                    "left_mUsd",
                    "balance_mUsd",
                ],
                &[
                    "remaining",
                    "available",
                    "left",
                    "balance",
                    "creditsRemaining",
                    "remainingAmount",
                    "availableAmount",
                ],
            );
            let bonus = kilo_money(
                &pass,
                &[
                    "bonusCents",
                    "bonusAmountCents",
                    "includedBonusCents",
                    "bonusRemainingCents",
                ],
                &["bonus_mUsd", "bonusAmount_mUsd"],
                &["bonus", "bonusAmount", "bonusCredits", "includedBonus"],
            )
            .unwrap_or(0.0)
            .max(0.0);
            let reset = pass.iter().find_map(|value| {
                [
                    "resetAt",
                    "resetsAt",
                    "nextResetAt",
                    "renewAt",
                    "renewsAt",
                    "nextRenewalAt",
                    "currentPeriodEnd",
                    "periodEndsAt",
                    "expiresAt",
                    "expiryAt",
                ]
                .iter()
                .find_map(|key| kilo_date(&value[*key]))
            });
            let plan = first_text(
                &pass,
                &[
                    "planName",
                    "tier",
                    "tierName",
                    "passName",
                    "subscriptionName",
                ],
            )
            .or_else(|| {
                [
                    "/plan/name",
                    "/subscription/plan/name",
                    "/subscription/name",
                    "/pass/name",
                    "/state/name",
                    "/state",
                ]
                .iter()
                .find_map(|path| {
                    pass.iter()
                        .find_map(|value| value.pointer(path).and_then(text))
                })
            })
            .or_else(|| {
                first_text(&pass, &["name"]).filter(|name| name.to_lowercase().contains("pass"))
            });
            (used, total, remaining, bonus, reset, plan)
        };
    let boolean = |value: &Value| {
        value
            .as_bool()
            .or_else(|| value.as_f64().map(|value| value != 0.0))
            .or_else(|| match value.as_str()?.trim().to_lowercase().as_str() {
                "true" | "1" | "yes" | "enabled" | "on" => Some(true),
                "false" | "0" | "no" | "disabled" | "off" => Some(false),
                _ => None,
            })
    };
    let enabled = topup
        .iter()
        .find_map(|value| {
            ["enabled", "isEnabled", "active"]
                .iter()
                .find_map(|key| boolean(&value[*key]))
        })
        .or_else(
            || match first_text(&topup, &["status"])?.to_lowercase().as_str() {
                "enabled" | "active" | "on" => Some(true),
                "disabled" | "inactive" | "off" | "none" => Some(false),
                _ => None,
            },
        )
        .or_else(|| {
            credit
                .iter()
                .find_map(|value| boolean(&value["autoTopUpEnabled"]))
        });
    let method = first_text(
        &topup,
        &["paymentMethod", "paymentMethodType", "method", "cardBrand"],
    )
    .or_else(|| {
        kilo_money(
            &topup,
            &["amountCents"],
            &[],
            &["amount", "topUpAmount", "amountUsd"],
        )
        .filter(|value| *value > 0.0)
        .map(|value| {
            if value.fract() == 0.0 {
                format!("${value:.0}")
            } else {
                format!("${value:.2}")
            }
        })
    });
    let mut identity = plan.into_iter().collect::<Vec<_>>();
    if let Some(enabled) = enabled {
        identity.push(format!(
            "Auto top-up: {}",
            if enabled {
                method.unwrap_or_else(|| "enabled".into())
            } else {
                "off".into()
            }
        ));
    }
    Ok(
        json!({"primary":credit_window(used,total,remaining,false,0.0,None),"secondary":credit_window(pass_used,pass_total,pass_remaining,true,bonus,reset),"identity":{"providerID":"kilo","loginMethod":if identity.is_empty(){None}else{Some(identity.join(" · "))}},"details":[],"dataConfidence":"unknown"}),
    )
}
fn kilo_cli_token() -> Result<String, ProviderErrorPayload> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .or_else(dirs::home_dir)
        .ok_or_else(|| error("missingCredential", "Home directory unavailable"))?;
    let content = std::fs::read(home.join(".local/share/kilo/auth.json")).map_err(|failure| {
        error(
            "missingCredential",
            &format!("Kilo CLI session unavailable: {failure}"),
        )
    })?;
    let value: Value = serde_json::from_slice(&content)
        .map_err(|_| error("missingCredential", "Invalid Kilo CLI session"))?;
    text(&value["kilo"]["access"]).ok_or_else(|| error("missingCredential", "Run kilo auth login"))
}
fn fetch_kilo(context: &ProviderFetchContext) -> Result<ProviderPayload, ProviderErrorPayload> {
    if !matches!(
        context.source_mode(),
        ProviderSourceMode::Auto | ProviderSourceMode::Api | ProviderSourceMode::Cli
    ) {
        return Err(error("source", "Kilo supports Auto/Api/Cli only"));
    }
    let input = json!({"0":{"json":null},"1":{"json":null},"2":{"json":null}}).to_string();
    let url = format!(
        "https://app.kilo.ai/api/trpc/user.getCreditBlocks,kiloPass.getState,user.getAutoTopUpPaymentMethod?batch=1&input={}",
        urlencoding::encode(&input)
    );
    let fetch = |key: String, source: &str| {
        let value = get(
            &url,
            &[
                ("Authorization".into(), format!("Bearer {key}")),
                ("Accept".into(), "application/json".into()),
            ],
            15,
        )
        .map_err(|mut failure| {
            if failure.kind.as_deref() == Some("permissionDenied") {
                failure.kind = Some("authenticationExpired".into());
            }
            failure
        })?;
        snapshot(context, source, kilo_snapshot(&value)?)
    };
    if context.source_mode() != ProviderSourceMode::Cli {
        let result = setting(context, "KILO_API_KEY", true)
            .ok_or_else(|| error("missingCredential", "Set KILO_API_KEY"))
            .and_then(|key| fetch(key, "api"));
        match result {
            Ok(value) => return Ok(value),
            Err(failure)
                if context.source_mode() == ProviderSourceMode::Auto
                    && matches!(
                        failure.kind.as_deref(),
                        Some("missingCredential" | "authenticationExpired")
                    ) => {}
            Err(failure) => return Err(failure),
        }
    }
    fetch(kilo_cli_token()?, "cli")
}

#[cfg(test)]
mod batch_fixtures {
    use super::*;
    #[test]
    fn kilo_blocks_pass_bonus_reset_and_errors() {
        let response = json!([{"result":{"data":{"json":{"creditBlocks":[{"amount_mUsd":10000000,"balance_mUsd":7500000}]}}}},{"result":{"data":{"json":{"subscription":{"currentPeriodUsageUsd":12,"currentPeriodBaseCreditsUsd":19,"currentPeriodBonusCreditsUsd":5,"nextBillingAt":"2026-12-01T00:00:00Z","tier":"tier_19"}}}}},{"error":{"message":"optional failure"}}]);
        let usage = kilo_snapshot(&response).expect("snapshot");
        assert_eq!(usage["primary"]["usedPercent"], 25.0);
        assert_eq!(usage["secondary"]["usedPercent"], 50.0);
        assert_eq!(
            usage["secondary"]["resetDescription"],
            "$12.00 / $19.00 (+ $5.00 bonus)"
        );
        assert_eq!(usage["identity"]["loginMethod"], "Starter");
        assert_eq!(usage["secondary"]["resetsAt"], "2026-12-01T00:00:00Z");
        let zero = kilo_snapshot(&json!({"result":{"data":{"json":{"totalBalance_mUsd":0}}}}))
            .expect("explicit zero");
        assert_eq!(zero["primary"]["usedPercent"], 100.0);
        assert!(kilo_snapshot(&json!(null)).is_err());
        assert!(
            kilo_snapshot(&json!([{"error":{"json":{"data":{"code":"UNAUTHORIZED"}}}}])).is_err()
        );
        assert!(kilo_snapshot(&json!([])).expect("empty reference shape")["primary"].is_null());
    }
    #[test]
    fn llmman_memory_models_and_address_policy() {
        let node = json!({"memory":1000,"loaded":{"large":600,"small":200},"stored":{"large":600}});
        let usage = llmman_snapshot(&node, false, Some("1.2.3")).expect("node");
        assert_eq!(usage["primary"]["usedPercent"], 80.0);
        assert_eq!(usage["details"][1]["rows"][0]["label"], "large");
        assert_eq!(usage["identity"]["loginMethod"], "Local daemon");
        assert!(llmman_snapshot(&json!({}), false, None).is_err());
        assert!(
            llmman_snapshot(
                &json!({"memory":2,"loaded":{"bad":-1},"stored":{}}),
                false,
                None
            )
            .is_err()
        );
        assert!(
            llmman_snapshot(&json!({"memory":0,"loaded":{},"stored":{}}), true, None)
                .expect("zero memory")["primary"]
                .is_null()
        );
        assert_eq!(
            llmman_base("localhost/v1").expect("host"),
            "http://localhost:17434"
        );
        assert_eq!(
            llmman_base("0.0.0.0").expect("host"),
            "http://127.0.0.1:17434"
        );
        for host in [
            "http://example.com",
            "https://secret@example.com",
            "https://example.com?token=x",
        ] {
            assert!(llmman_base(host).is_err());
        }
    }
    #[test]
    fn lithos_balance_spend_errors_and_range() {
        let me = json!({"user":{"email":"test@example.com"},"activeOrganization":{"id":"org_1","name":"Team"}});
        let billing = json!({"balanceNanos":2500000,"hasCard":true,"onHold":false});
        let usage = lithos_snapshot(&me, &billing).expect("balance");
        assert_eq!(usage["details"][0]["rows"][0]["value"], "Less than $0.01");
        assert_eq!(usage["identity"]["accountOrganization"], "Team");
        assert!(lithos_snapshot(&me, &json!({"balanceNanos":3})).is_err());
        assert!(
            lithos_snapshot(
                &me,
                &json!({"balanceNanos":1.5,"hasCard":true,"onHold":false})
            )
            .is_err()
        );
        let report = json!({"start":"2026-11-01","end":"2026-11-12","days":[{"day":"2026-11-12","nanos":1000000000},{"day":"2026-11-11","nanos":2000000000}]});
        let rows = lithos_spend(&report, "2026-11-01", "2026-11-12").expect("report");
        assert_eq!(rows[0]["value"], "$1.00");
        assert_eq!(rows[1]["value"], "$3.00");
        assert!(lithos_spend(&report, "2026-10-01", "2026-11-12").is_err());
    }
    #[test]
    fn shared_model_accepts_details() {
        let node = json!({"memory":1000,"loaded":{"model":500},"stored":{}});
        let mut usage = llmman_snapshot(&node, true, None).expect("node");
        usage["updatedAt"] = json!("2026-11-12T00:00:00Z");
        let parsed: crate::models::UsageSnapshot =
            serde_json::from_value(usage).expect("shared details model");
        assert_eq!(parsed.details.len(), 2);
    }
}

#[cfg(test)]
mod integration_fixtures {
    use super::*;
    #[test]
    fn registrations_and_snapshot_contract() {
        assert_eq!(providers().len(), 5);
        for provider in providers() {
            let context = ProviderFetchContext {
                runtime: super::super::ProviderRuntime::App,
                provider_id: provider.id(),
                provider_config: serde_json::from_value(json!({"id":provider.id().to_string()}))
                    .expect("config"),
                source_override: None,
                include_status: false,
                now: OffsetDateTime::UNIX_EPOCH,
                oauth_token_override: None,
            };
            let payload = snapshot(
                &context,
                "api",
                json!({"details":[],"dataConfidence":"exact"}),
            )
            .expect("payload");
            assert_eq!(payload.provider, provider.id().to_string());
        }
    }
    #[test]
    fn transport_error_and_retry_fixture() -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let server = std::thread::spawn(move || -> std::io::Result<()> {
            let (mut stream, _) = listener.accept()?;
            let mut buffer = [0; 2048];
            let count = stream.read(&mut buffer)?;
            let request = String::from_utf8_lossy(&buffer[..count]);
            assert!(request.contains("Authorization: Bearer fixture"));
            stream.write_all(b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 20\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            Ok(())
        });
        let failure = get(
            &format!("http://{address}/fixture"),
            &[("Authorization".into(), "Bearer fixture".into())],
            5,
        )
        .expect_err("rate limit");
        assert_eq!(failure.kind.as_deref(), Some("rateLimited"));
        assert_eq!(failure.retry_after_seconds, Some(10.0));
        server.join().expect("server thread")?;
        Ok(())
    }
    #[test]
    fn invalid_reset_and_disabled_session() {
        let mut value = json!([{"result":{"data":{"json":{"planUsage":{"sessionUsageLimitsEnabled":false,"weeklyUsagePercent":140,"sessionResetsAt":null}}}}}]);
        let (primary, secondary) = langdock_windows(&value).expect("disabled session");
        assert!(primary.is_none());
        assert_eq!(secondary.expect("weekly").used_percent, 140.0);
        value[0]["result"]["data"]["json"]["planUsage"]["sessionResetsAt"] = json!("bad date");
        assert!(langdock_windows(&value).is_err());
    }
}
