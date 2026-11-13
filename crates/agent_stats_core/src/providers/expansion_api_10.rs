use super::{Provider, ProviderFetchContext};
use crate::config::{ProviderCookieSource, ProviderSourceMode};
use crate::models::{ProviderErrorPayload, ProviderPayload};
use crate::provider_metadata::ProviderId;
use bigdecimal::{BigDecimal, ToPrimitive};
use serde_json::{Value, json};
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Result<T> = std::result::Result<T, ProviderErrorPayload>;

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::WorkBuddy,
        ProviderId::XAI,
        ProviderId::XAPI,
        ProviderId::XKiro,
        ProviderId::ZenMux,
    ]
    .into_iter()
    .map(|id| Arc::new(ApiProvider(id)) as Arc<dyn Provider>)
    .collect()
}
struct ApiProvider(ProviderId);
impl Provider for ApiProvider {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::WorkBuddy => "WorkBuddy",
            ProviderId::XAI => "xAI",
            ProviderId::XAPI => "X API",
            ProviderId::XKiro => "xKiro",
            _ => "ZenMux",
        }
    }
    fn fetch(&self, context: &ProviderFetchContext) -> Result<ProviderPayload> {
        let web = matches!(self.0, ProviderId::WorkBuddy | ProviderId::XAPI);
        if !matches!(context.source_mode(), ProviderSourceMode::Auto)
            && context.source_mode()
                != if web {
                    ProviderSourceMode::Web
                } else {
                    ProviderSourceMode::Api
                }
        {
            return Err(error("provider", "Unsupported source mode"));
        }
        let mut usage = if web {
            let sessions = sessions(context, self.0)?;
            let mut last = error("missingCredential", "No browser session cookies found");
            let mut result = None;
            for cookie in sessions {
                let mut http = Http {
                    headers: vec![("Cookie".into(), cookie.clone())],
                    timeout: 30.0,
                };
                let fetched = if self.0 == ProviderId::XAPI {
                    let csrf = cookie_value(&cookie, "ct0");
                    if cookie_value(&cookie, "auth_token").is_none() || csrf.is_none() {
                        continue;
                    }
                    if let Some(csrf) = csrf {
                        http.headers.push(("X-CSRF-Token".into(), csrf));
                    }
                    xapi(&mut http)
                } else {
                    workbuddy(&mut http, context)
                };
                match fetched {
                    Ok(value) => {
                        result = Some(value);
                        break;
                    }
                    Err(failure) if failure.kind.as_deref() == Some("authenticationExpired") => {
                        last = failure
                    }
                    Err(failure) => return Err(failure),
                }
            }
            result.ok_or(last)?
        } else {
            let key = match self.0 {
                ProviderId::XAI => "XAI_MANAGEMENT_API_KEY",
                ProviderId::XKiro => "XKIRO_API_KEY",
                _ => "ZENMUX_MANAGEMENT_API_KEY",
            };
            let credential = clean(context.provider_config.api_key.as_deref())
                .or_else(|| {
                    std::env::var(key)
                        .ok()
                        .and_then(|value| clean(Some(&value)))
                })
                .ok_or_else(|| error("missingCredential", &format!("Set {key} or apiKey")))?;
            let mut http = Http {
                headers: vec![("Authorization".into(), format!("Bearer {credential}"))],
                timeout: 35.0,
            };
            match self.0 {
                ProviderId::XKiro => {
                    let response = http.request("GET", "https://api.xkiro.com/v1/usage", None)?;
                    check(&response, false)?;
                    if response.status != 200 {
                        return Err(error("apiFailure", "xKiro requires HTTP 200"));
                    }
                    xkiro(&response.body, context.now)?
                }
                ProviderId::XAI => xai(&mut http, context)?,
                _ => zenmux(&mut http, context)?,
            }
        };
        usage["updatedAt"] = json!(timestamp(context.now)?);
        let payload = json!({"provider":self.0.to_string(),"source":if web {"web"} else {"api"},"usage":usage});
        serde_json::from_value(payload)
            .map_err(|failure| error("parseFailure", &format!("Shared model mapping: {failure}")))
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
fn invalid() -> ProviderErrorPayload {
    error("parseFailure", "Unrecognized provider response")
}
fn clean(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}
fn number(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(invalid)
}
fn timestamp(value: OffsetDateTime) -> Result<String> {
    value.format(&Rfc3339).map_err(|_| invalid())
}
fn row(label: &str, value: impl ToString) -> Value {
    json!({"label":label,"value":value.to_string()})
}
fn section(title: &str, rows: Vec<Value>) -> Value {
    json!({"title":title,"rows":rows})
}
fn base() -> Value {
    json!({"details":[],"dataConfidence":"exact"})
}
fn window(
    percent: f64,
    minutes: Option<i64>,
    reset: Option<String>,
    description: Option<String>,
) -> Value {
    json!({"usedPercent":percent.clamp(0.0,100.0),"windowMinutes":minutes,"resetsAt":reset,"resetDescription":description})
}
fn cookie_value(header: &str, name: &str) -> Option<String> {
    header.split(';').find_map(|part| {
        part.trim()
            .split_once('=')
            .filter(|(key, _)| *key == name)
            .map(|(_, value)| value.to_owned())
    })
}
fn sessions(context: &ProviderFetchContext, id: ProviderId) -> Result<Vec<String>> {
    let config = &context.provider_config;
    let default_source = if clean(config.cookie_header.as_deref()).is_some() {
        ProviderCookieSource::Manual
    } else {
        ProviderCookieSource::Auto
    };
    let domains: &[&str] = if id == ProviderId::WorkBuddy {
        &["workbuddy.cn", "www.workbuddy.cn"]
    } else {
        &["x.com", "console.x.com"]
    };
    match config.cookie_source.as_ref().unwrap_or(&default_source) {
        ProviderCookieSource::Off => Err(error("missingCredential", "Cookies disabled")),
        ProviderCookieSource::Manual => crate::browser_cookies::resolve(
            Some(&ProviderCookieSource::Manual),
            config.cookie_header.as_deref(),
            domains,
            &[],
            context.now.unix_timestamp(),
        )
        .map(|header| vec![header])
        .map_err(|_| error("missingCredential", "Invalid manual Cookie header")),
        ProviderCookieSource::Auto => {
            if id == ProviderId::WorkBuddy {
                return Err(error(
                    "missingCredential",
                    "WorkBuddy automatic import requires request-URL cookie selection. Use a manual billing Cookie header and User-Agent.",
                ));
            }
            let home =
                dirs::home_dir().ok_or_else(|| error("missingCredential", "No home directory"))?;
            let discovered = crate::browser_cookies::discover(
                &home,
                domains,
                &["auth_token", "ct0"],
                context.now.unix_timestamp(),
            );
            if discovered.sessions.is_empty() && !discovered.failures.is_empty() {
                return Err(error(
                    "missingCredential",
                    "Browser cookie import failed; use a manual Cookie header",
                ));
            }
            Ok(discovered
                .sessions
                .into_iter()
                .filter(|session| {
                    id != ProviderId::WorkBuddy || session.provenance.browser == "Chrome"
                })
                .map(|session| session.header)
                .collect())
        }
    }
}
struct Response {
    status: u16,
    body: Value,
    retry: Option<String>,
}
trait Transport {
    fn request(&mut self, method: &str, url: &str, body: Option<Value>) -> Result<Response>;
}
struct Http {
    headers: Vec<(String, String)>,
    timeout: f64,
}
impl Transport for Http {
    fn request(&mut self, method: &str, url: &str, body: Option<Value>) -> Result<Response> {
        let agent = ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(Duration::from_secs_f64(self.timeout))
            .build();
        let mut request = agent.request(method, url).set("Accept", "application/json");
        for (name, value) in &self.headers {
            request = request.set(name, value);
        }
        let result = match body {
            Some(body) => request.send_json(body),
            None => request.call(),
        };
        let response = match result {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(failure) => return Err(error("transport", &failure.to_string())),
        };
        let status = response.status();
        let retry = response.header("retry-after").map(str::to_owned);
        let text = response
            .into_string()
            .map_err(|failure| error("transport", &failure.to_string()))?;
        Ok(Response {
            status,
            retry,
            body: serde_json::from_str(&text).unwrap_or(Value::Null),
        })
    }
}
fn check(response: &Response, forbidden_auth: bool) -> Result<()> {
    if (200..300).contains(&response.status) {
        return Ok(());
    }
    let kind = match response.status {
        401 => "authenticationExpired",
        403 if forbidden_auth => "authenticationExpired",
        403 => "permissionDenied",
        429 => "rateLimited",
        500.. => "providerUnavailable",
        _ => "apiFailure",
    };
    let mut failure = error(kind, &format!("Provider returned HTTP {}", response.status));
    if response.status == 429 {
        failure.retry_after_seconds = Some(
            response
                .retry
                .as_deref()
                .and_then(|value| value.parse::<f64>().ok())
                .filter(|value| value.is_finite() && *value >= 0.0)
                .unwrap_or(1.0)
                .min(10.0),
        );
    }
    Err(failure)
}
fn xkiro(root: &Value, now: OffsetDateTime) -> Result<Value> {
    if root["object"] != "usage" || !root["free_tokens"].is_object() {
        return Err(invalid());
    }
    let free = &root["free_tokens"];
    let counter = |key: &str| -> Result<Option<f64>> {
        if free[key].is_null() {
            return Ok(None);
        }
        let value = number(&free[key])?;
        if value < 0.0 || value.fract() != 0.0 || value > 9_007_199_254_740_991.0 {
            return Err(invalid());
        }
        Ok(Some(value))
    };
    let used = counter("used_today")?;
    let limit = counter("limit_per_day")?;
    let remaining = counter("remaining")?;
    if used.is_none()
        && limit.is_none()
        && remaining.is_none()
        && free.get("limit_per_day") != Some(&Value::Null)
    {
        return Err(invalid());
    }
    let mut rows = Vec::new();
    for (label, value) in [
        ("Tokens used today", used),
        ("Daily allowance", limit),
        ("Tokens remaining", remaining),
    ] {
        if let Some(value) = value {
            rows.push(row(label, value));
        }
    }
    if free.get("limit_per_day") == Some(&Value::Null) {
        rows.push(row("Daily allowance", "No cap reported"));
    }
    rows.push(row("Daily reset", "00:00 UTC"));
    let mut usage = base();
    usage["details"] = json!([section("Free tokens", rows)]);
    if let (Some(used), Some(limit)) = (used, limit) {
        let reset = now
            .to_offset(time::UtcOffset::UTC)
            .date()
            .next_day()
            .ok_or_else(invalid)?
            .midnight()
            .assume_utc();
        usage["primary"] = window(
            if limit == 0.0 {
                100.0
            } else {
                used / limit * 100.0
            },
            Some(1440),
            Some(timestamp(reset)?),
            None,
        );
    }
    usage["identity"] = json!({"accountEmail":clean(root["user"]["email"].as_str()),"loginMethod":if root.get("plan")==Some(&Value::Null) {Some("Pay as you go".into())}else{clean(root["plan"].as_str())}});
    Ok(usage)
}
fn xapi(http: &mut impl Transport) -> Result<Value> {
    fn get(http: &mut impl Transport, path: &str) -> Result<Value> {
        let response = http.request("GET", &format!("https://console.x.com{path}"), None)?;
        if response.status == 400
            && response.body["errors"]
                .as_array()
                .is_some_and(|errors| errors.iter().any(|value| value["code"] == 215))
        {
            return Err(error("authenticationExpired", "X API session expired"));
        }
        check(&response, false)?;
        if response.status != 200 {
            return Err(invalid());
        }
        Ok(response.body)
    }
    let me = get(http, "/api/me")?;
    let account = match &me["account"]["id"] {
        Value::String(value) => value.clone(),
        value => {
            let number = number(value)?;
            if number < 0.0 || number.fract() != 0.0 || number > 9_007_199_254_740_991.0 {
                return Err(invalid());
            }
            format!("{number:.0}")
        }
    };
    if account.is_empty()
        || account.len() > 128
        || !account
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    {
        return Err(invalid());
    }
    let credits = get(http, &format!("/api/accounts/{account}/credits"))?;
    let paid = number(&credits["credits"]["balance"])?;
    let free = if credits.get("freeCredits").is_none() {
        0.0
    } else {
        number(&credits["freeCredits"]["balance"])?
    };
    let balance = paid + free;
    if !balance.is_finite() {
        return Err(invalid());
    }
    let mut usage = base();
    usage["details"] = json!([section(
        "Credits",
        vec![
            json!({"label":"Balance","value":format!("${balance:.2}"),"usageValue":balance}),
            row("Purchased credits", format!("${paid:.2}")),
            row("Free credits", format!("${free:.2}"))
        ]
    )]);
    usage["identity"] = json!({"loginMethod":"Browser session"});
    // Balance is a detail, not fabricated usage or a quota limit.
    Ok(usage)
}
fn iso_date(value: &Value) -> Result<Option<String>> {
    if value.is_null() {
        return Ok(None);
    }
    let text = value.as_str().ok_or_else(invalid)?;
    Ok(OffsetDateTime::parse(text, &Rfc3339)
        .ok()
        .and_then(|date| date.format(&Rfc3339).ok()))
}
fn zenmux(http: &mut impl Transport, context: &ProviderFetchContext) -> Result<Value> {
    fn get(http: &mut impl Transport, path: &str) -> Result<Value> {
        let response = http.request(
            "GET",
            &format!("https://zenmux.ai/api/v1/management/{path}"),
            None,
        )?;
        check(&response, true)?;
        if response.body["success"] != true || response.body["data"].is_null() {
            return Err(invalid());
        }
        Ok(response.body["data"].clone())
    }
    let data = get(http, "subscription/detail")?;
    let mut usage = zenmux_subscription(&data)?;
    if context.provider_config.extras_enabled == Some(true) {
        match get(http, "payg/balance") {
            Ok(balance) => {
                if balance["currency"]
                    .as_str()
                    .is_some_and(|currency| currency.trim().eq_ignore_ascii_case("USD"))
                    && let Ok(amount) = number(&balance["total_credits"])
                {
                    usage["details"].as_array_mut().ok_or_else(invalid)?.push(section(
                            "ZenMux PAYG balance",
                            vec![
                                json!({"label":"Balance","value":format!("${amount:.2}"),"usageValue":amount})
                            ]
                        ));
                }
            }
            Err(failure) if failure.kind.as_deref() == Some("authenticationExpired") => {
                return Err(failure);
            }
            Err(failure) => log::debug!("Optional ZenMux balance unavailable: {}", failure.message),
        }
    }
    Ok(usage)
}
fn zenmux_subscription(data: &Value) -> Result<Value> {
    let title = |text: &str| {
        text.to_lowercase()
            .split_whitespace()
            .map(|word| {
                let mut chars = word.chars();
                match chars.next() {
                    Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                    None => String::new(),
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let tier = data["plan"]["tier"].as_str().ok_or_else(invalid)?.trim();
    let status = data["account_status"].as_str().ok_or_else(invalid)?.trim();
    let mut plan = if tier.is_empty() {
        String::new()
    } else {
        format!("{} plan", title(tier))
    };
    if !status.is_empty() && !status.eq_ignore_ascii_case("healthy") {
        if !plan.is_empty() {
            plan.push_str(" · ")
        }
        plan.push_str(&title(status));
    }
    let mut usage = base();
    for (key, source, minutes) in [
        ("primary", "quota_5_hour", 300),
        ("secondary", "quota_7_day", 10080),
    ] {
        let quota = &data[source];
        let percent = number(&quota["usage_percentage"])?;
        let maximum = number(&quota["max_flows"])?;
        let used = number(&quota["used_flows"])?;
        number(&quota["remaining_flows"])?;
        let amount = |value: f64| {
            if value.fract() == 0.0 {
                format!("{value:.0}")
            } else {
                format!("{value:.2}")
            }
        };
        usage[key] = window(
            percent * 100.0,
            Some(minutes),
            iso_date(&quota["resets_at"])?,
            Some(format!("{} / {} flows", amount(used), amount(maximum))),
        );
    }
    usage["subscriptionExpiresAt"] = json!(iso_date(&data["plan"]["expires_at"])?);
    if let Some(expiry) = iso_date(&data["plan"]["expires_at"])? {
        usage["details"] = json!([section("Subscription", vec![row("Expires", expiry)])]);
    }
    usage["identity"] = json!({"loginMethod":clean(Some(&plan))});
    Ok(usage)
}
fn decimal(value: &Value, signed: bool) -> Result<f64> {
    if let Some(text) = value.as_str() {
        let text = text.trim();
        let digits = if signed {
            text.strip_prefix('-').unwrap_or(text)
        } else {
            text
        };
        let mut parts = digits.split('.');
        let whole = parts.next().unwrap_or("");
        let fraction = parts.next();
        if whole.is_empty()
            || !whole.bytes().all(|byte| byte.is_ascii_digit())
            || fraction.is_some_and(|part| {
                part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit())
            })
            || parts.next().is_some()
        {
            return Err(invalid());
        }
        text.parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .ok_or_else(invalid)
    } else if !signed {
        let value = number(value)?;
        if value < 0.0 {
            Err(invalid())
        } else {
            Ok(value)
        }
    } else {
        Err(invalid())
    }
}
fn xai(http: &mut impl Transport, context: &ProviderFetchContext) -> Result<Value> {
    let team = clean(context.provider_config.workspace_id.as_deref())
        .or_else(|| {
            std::env::var("XAI_TEAM_ID")
                .ok()
                .and_then(|value| clean(Some(&value)))
        })
        .ok_or_else(|| error("missingCredential", "Missing xAI team ID"))?;
    if team.contains('/') || team == "." || team == ".." {
        return Err(error("missingCredential", "Invalid xAI team ID"));
    }
    let root = format!(
        "https://management-api.x.ai/v1/billing/teams/{}",
        urlencoding::encode(&team)
    );
    let response = http.request("GET", &format!("{root}/prepaid/balance"), None)?;
    check(&response, true)?;
    let balance = -decimal(&response.body["total"]["val"], true)? / 100.0;
    let mut rows = vec![row("Prepaid balance", format!("${balance:.2}"))];
    match http.request("GET", &format!("{root}/postpaid/invoice/preview"), None) {
        Ok(preview) if (200..300).contains(&preview.status) => {
            if let Some(text) = preview.body["coreInvoice"]["amountAfterVat"].as_str()
                && !text.contains('.')
                && !text.trim().is_empty()
                && let Ok(cents) = decimal(&json!(text), true)
                && cents.abs() <= 9_007_199_254_740_991.0
            {
                rows.push(row(
                    "Live remaining (est.)",
                    format!("${:.2}", balance - cents / 100.0),
                ));
            }
        }
        Ok(_) => {}
        Err(failure) => log::debug!("Optional xAI invoice unavailable: {}", failure.message),
    }
    let now = context.now.to_offset(time::UtcOffset::UTC);
    let start = (now - time::Duration::days(29))
        .date()
        .midnight()
        .assume_utc();
    let format = time::format_description::parse("[year]-[month]-[day] [hour]:[minute]:[second]")
        .map_err(|_| invalid())?;
    let body = json!({"analyticsRequest":{"timeRange":{"startTime":start.format(&format).map_err(|_|invalid())?,"endTime":now.format(&format).map_err(|_|invalid())?,"timezone":"Etc/GMT"},"timeUnit":"TIME_UNIT_DAY","values":[{"name":"usd","aggregation":"AGGREGATION_SUM"}],"groupBy":[],"filters":[]}});
    let mut usage = base();
    let mut chart = None;
    match http.request("POST", &format!("{root}/usage"), Some(body)) {
        Ok(response) if response.status == 401 || response.status == 403 => {
            return Err(error(
                "authenticationExpired",
                "xAI rejected the Management API key",
            ));
        }
        Ok(response) if (200..300).contains(&response.status) => {
            if let Ok(points) = xai_history(&response.body) {
                let total = points
                    .iter()
                    .filter_map(|point| point["value"].as_f64())
                    .sum::<f64>();
                let partial = response.body["limitReached"] == true;
                rows.push(row(
                    if partial {
                        "Last 30 days (partial)"
                    } else {
                        "Last 30 days"
                    },
                    format!("${total:.2}"),
                ));
                chart =
                    Some(json!({"kind":"bars","title":"Daily spend","unit":"USD","points":points}));
                if partial {
                    usage["dataConfidence"] = json!("estimated");
                }
            }
        }
        Ok(_) => {}
        Err(failure) => log::debug!("Optional xAI analytics unavailable: {}", failure.message),
    }
    let mut details = section("Billing summary", rows);
    if let Some(chart) = chart {
        details["chart"] = chart;
    }
    usage["details"] = json!([details]);
    usage["identity"] = json!({"loginMethod":"Management API"});
    Ok(usage)
}
fn xai_history(root: &Value) -> Result<Vec<Value>> {
    let mut totals = std::collections::BTreeMap::<String, f64>::new();
    for series in root["timeSeries"].as_array().ok_or_else(invalid)? {
        for point in series["dataPoints"].as_array().ok_or_else(invalid)? {
            let date =
                OffsetDateTime::parse(point["timestamp"].as_str().ok_or_else(invalid)?, &Rfc3339)
                    .map_err(|_| invalid())?
                    .to_offset(time::UtcOffset::UTC)
                    .date()
                    .to_string();
            let value = number(
                point["values"]
                    .as_array()
                    .and_then(|values| values.first())
                    .ok_or_else(invalid)?,
            )?;
            if value < 0.0 {
                return Err(invalid());
            }
            let total = totals.entry(date).or_default();
            *total += value;
            if !total.is_finite() {
                return Err(invalid());
            }
        }
    }
    Ok(totals
        .into_iter()
        .map(|(label, value)| json!({"label":label,"value":value}))
        .collect())
}
const PAID: &[&str] = &[
    "TCACA_code_002_AkiJS3ZHF5",
    "TCACA_code_005_maRGyrHhw1",
    "TCACA_code_003_FAnt7lcmRT",
    "TCACA_code_023_4xbGhMrE6q",
    "TCACA_code_026_BaESVICNoi",
    "TCACA_code_027_0FCGVA6vSa",
    "TCACA_code_009_0XmEQc2xOf",
    "TCACA_code_038_OhvqZtiPKr",
    "TCACA_code_036_lupO5WgNdG",
];
const FREE: &[&str] = &[
    "TCACA_code_001_PqouKr6QWV",
    "TCACA_code_008_cfWoLwvjU4",
    "TCACA_code_035_ArVxJcGDsm",
    "TCACA_code_006_DbXS0lrypC",
    "TCACA_code_039_KRcQj7wUat",
    "TCACA_code_040_mi9rCYg46x",
    "TCACA_code_007_nzdH5h4Nl0",
    "TCACA_code_028_NtpWi0jzXs",
    "TCACA_code_037_WxOD3MpI2o",
    "TCACA_code_029_6wCGEWquYy",
    "TCACA_code_030_BjSt89qTvr",
];
const BENEFIT: &str = "TCACA_code_007_nzdH5h4Nl0";
fn workbuddy_post(http: &mut impl Transport, path: &str, body: Value) -> Result<Value> {
    let response = http.request(
        "POST",
        &format!("https://www.workbuddy.cn/billing/meter/{path}"),
        Some(body),
    )?;
    check(&response, false)?;
    if response.status != 200 || response.body["code"] != 0 {
        return Err(error(
            "apiFailure",
            "WorkBuddy billing API rejected request",
        ));
    }
    if !response.body["data"].is_object() {
        return Err(invalid());
    }
    Ok(response.body["data"].clone())
}
fn cycle_end(value: &Value) -> Option<OffsetDateTime> {
    let text = value.as_str()?;
    if text.len() != 19 {
        return None;
    }
    let date = text.replace(' ', "T") + "+08:00";
    OffsetDateTime::parse(&date, &Rfc3339)
        .ok()?
        .checked_add(time::Duration::seconds(1))
}
fn workbuddy(http: &mut Http, context: &ProviderFetchContext) -> Result<Value> {
    let setting = |key: &str| {
        context
            .provider_config
            .plugin_settings
            .as_ref()
            .and_then(|settings| settings.get(key))
            .cloned()
    };
    http.headers
        .push(("Origin".into(), "https://www.workbuddy.cn".into()));
    http.headers.push((
        "Referer".into(),
        "https://www.workbuddy.cn/profile/plans-usage".into(),
    ));
    http.timeout = setting("webTimeoutSeconds")
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(15.0)
        .round()
        .clamp(1.0, 30.0);
    let manual = context.provider_config.cookie_source == Some(ProviderCookieSource::Manual)
        || (context.provider_config.cookie_source.is_none()
            && clean(context.provider_config.cookie_header.as_deref()).is_some());
    let override_agent = if manual {
        setting("manualUserAgent").or_else(|| {
            context
                .provider_config
                .extra
                .get("workBuddyUserAgent")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    } else {
        None
    };
    if override_agent
        .as_ref()
        .is_some_and(|agent| !agent.bytes().all(|byte| (32..=126).contains(&byte)))
    {
        return Err(error(
            "missingCredential",
            "Paste a single ASCII User-Agent header value",
        ));
    }
    let mut agents = Vec::new();
    if let Some(agent) = clean(override_agent.as_deref()) {
        agents.push(Some(agent));
    } else if let Some(major) = setting("chromeMajorVersion")
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|major| *major > 1)
    {
        for version in [major, major - 1] {
            agents.push(Some(format!("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{version}.0.0.0 Safari/537.36")));
        }
    } else {
        agents.push(None);
    }
    let mut summary = None;
    for agent in agents {
        http.headers.retain(|(key, _)| key != "User-Agent");
        if let Some(agent) = agent {
            http.headers.push(("User-Agent".into(), agent));
        }
        match workbuddy_post(http, "get-user-resource-summary", json!({})) {
            Ok(value) => {
                summary = Some(value);
                break;
            }
            Err(failure) if failure.kind.as_deref() == Some("authenticationExpired") => {}
            Err(failure) => return Err(failure),
        }
    }
    let summary =
        summary.ok_or_else(|| error("authenticationExpired", "WorkBuddy session expired"))?;
    let (mut usage, wants_rewards) = workbuddy_summary(&summary)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut paid_reset = None;
    let mut free_reset = None;
    let mut reward_expiry = None;
    for (path, codes, free) in [
        ("get-user-resource-paid-packages", PAID, false),
        ("get-user-resource-free-packages", FREE, true),
    ] {
        let budget = deadline
            .saturating_duration_since(Instant::now())
            .as_secs_f64();
        if budget < 1.0 {
            break;
        }
        http.timeout = http.timeout.min(budget);
        match workbuddy_post(
            http,
            path,
            json!({"PageNumber":1,"PageSize":100,"PackageCodes":codes,"Status":[0,3]}),
        ) {
            Ok(page) => {
                if let Some(accounts) = page["Accounts"].as_array() {
                    for account in accounts {
                        if account["CapacityUnit"] != "credits" {
                            continue;
                        }
                        if let Some(end) =
                            cycle_end(&account["CycleEndTime"]).filter(|end| *end > context.now)
                        {
                            let target = if free && account["PackageCode"] == BENEFIT {
                                if decimal(&account["CycleCapacityRemain"], false)
                                    .is_ok_and(|left| left > 0.0)
                                {
                                    &mut reward_expiry
                                } else {
                                    continue;
                                }
                            } else if free {
                                &mut free_reset
                            } else {
                                &mut paid_reset
                            };
                            if target.is_none_or(|existing| end < existing) {
                                *target = Some(end);
                            }
                        }
                    }
                }
            }
            Err(failure) => log::debug!(
                "Optional WorkBuddy listing unavailable: {}",
                failure.message
            ),
        }
        if !free && paid_reset.is_some() && !wants_rewards {
            break;
        }
    }
    if usage.get("primary").is_some() {
        usage["primary"]["resetsAt"] = json!(paid_reset.or(free_reset).map(timestamp).transpose()?);
    }
    if wants_rewards && let Some(expiry) = reward_expiry {
        let label = format!("{} {}", expiry.month(), expiry.day());
        let details = usage["details"].as_array_mut().ok_or_else(invalid)?;
        if details.is_empty() {
            details.push(section("Credits", vec![]));
        }
        details
            .first_mut()
            .and_then(|section| section["rows"].as_array_mut())
            .ok_or_else(invalid)?
            .push(row("Reward expiry", label));
    }
    Ok(usage)
}
fn exact_amount(value: &Value) -> Result<BigDecimal> {
    decimal(value, false)?;
    let raw = match value.as_str() {
        Some(text) => text.trim().to_owned(),
        None => value.to_string(),
    };
    BigDecimal::from_str(&raw).map_err(|_| invalid())
}
fn workbuddy_summary(summary: &Value) -> Result<(Value, bool)> {
    let mut total = BigDecimal::from(0);
    let mut remaining = BigDecimal::from(0);
    let mut frozen = BigDecimal::from(0);
    for package in summary["Packages"].as_array().ok_or_else(invalid)? {
        if !package.is_object() {
            return Err(invalid());
        }
        if package["CapacityUnit"] != "credits" {
            continue;
        }
        total += exact_amount(&package["CycleTotalCapacity"])?;
        remaining += exact_amount(&package["CycleRemainCapacity"])?;
        if let Some(value) = package.get("CycleFrozenCapacity") {
            frozen += exact_amount(value)?;
        }
    }
    let total = total.to_f64().ok_or_else(invalid)?;
    let remaining = remaining.to_f64().ok_or_else(invalid)?;
    let frozen = frozen.to_f64().ok_or_else(invalid)?;
    if !total.is_finite() || !remaining.is_finite() || !frozen.is_finite() {
        return Err(invalid());
    }
    let mut reward_total = BigDecimal::from(0);
    let mut reward_remaining = BigDecimal::from(0);
    if let Some(groups) = summary["CreditGroups"].as_array() {
        for group in groups {
            if group["Kind"] == "benefit"
                && group["CapacityUnit"] == "credits"
                && let (Ok(total), Ok(remaining)) = (
                    exact_amount(&group["CycleTotalCapacity"]),
                    exact_amount(&group["CycleRemainCapacity"]),
                )
            {
                reward_total += total;
                reward_remaining += remaining;
            }
        }
    }
    let reward_total = reward_total.to_f64().ok_or_else(invalid)?;
    let reward_remaining = reward_remaining.to_f64().ok_or_else(invalid)?;
    let mut usage = base();
    let mut rows = Vec::new();
    if frozen > 0.0 {
        rows.push(row("Reserved", frozen));
    }
    if total > 0.0 {
        usage["primary"] = window(
            (total - remaining).max(0.0) / total * 100.0,
            None,
            None,
            Some(format!("{remaining} / {total} credits left")),
        );
    } else {
        rows.insert(0, row("Total", total));
        rows.insert(0, row("Left", remaining));
    }
    if !rows.is_empty() {
        usage["details"] = json!([section("Credits", rows)]);
    }
    if reward_total > 0.0 {
        usage["extraRateWindows"] = json!([{"id":"rewards","title":"Rewards","window":window((reward_total-reward_remaining).max(0.0)/reward_total*100.0,None,None,Some(format!("{reward_remaining} / {reward_total} credits left")))}]);
    }
    usage["identity"] = json!({"loginMethod":clean(summary["SubscriptionPackageName"].as_str())});
    Ok((usage, reward_total > 0.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    struct Fixture(VecDeque<(&'static str, &'static str, u16, Value)>);
    impl Transport for Fixture {
        fn request(&mut self, method: &str, url: &str, _body: Option<Value>) -> Result<Response> {
            let (expected_method, expected_url, status, body) =
                self.0.pop_front().expect("unexpected request");
            assert_eq!(method, expected_method);
            assert_eq!(url, expected_url);
            Ok(Response {
                status,
                body,
                retry: None,
            })
        }
    }
    #[test]
    fn xkiro_valid_missing_malformed_and_reset() {
        let value=xkiro(&json!({"object":"usage","free_tokens":{"used_today":25,"limit_per_day":100,"remaining":75},"plan":null,"user":{"email":" a@b "}}),OffsetDateTime::UNIX_EPOCH).expect("fixture");
        assert_eq!(value["primary"]["usedPercent"], 25.0);
        assert_eq!(value["primary"]["resetsAt"], "1970-01-02T00:00:00Z");
        assert_eq!(value["identity"]["loginMethod"], "Pay as you go");
        for free in [
            json!({}),
            json!({"used_today":-1}),
            json!({"used_today":1.5}),
            json!({"used_today":"1"}),
        ] {
            assert!(
                xkiro(
                    &json!({"object":"usage","free_tokens":free}),
                    OffsetDateTime::UNIX_EPOCH
                )
                .is_err()
            );
        }
        let uncapped = xkiro(
            &json!({"object":"usage","free_tokens":{"limit_per_day":null}}),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("uncapped");
        assert!(uncapped.get("primary").is_none());
        let zero = xkiro(
            &json!({"object":"usage","free_tokens":{"used_today":0,"limit_per_day":0}}),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("zero cap");
        assert_eq!(zero["primary"]["usedPercent"], 100.0);
    }
    #[test]
    fn xapi_balance_and_expired_session() {
        let mut http = Fixture(VecDeque::from([
            (
                "GET",
                "https://console.x.com/api/me",
                200,
                json!({"account":{"id":42}}),
            ),
            (
                "GET",
                "https://console.x.com/api/accounts/42/credits",
                200,
                json!({"credits":{"balance":12.5},"freeCredits":{"balance":2.0}}),
            ),
        ]));
        let usage = xapi(&mut http).expect("fixture");
        assert_eq!(usage["details"][0]["rows"][0]["usageValue"], 14.5);
        assert!(usage.get("primary").is_none());
        let mut http = Fixture(VecDeque::from([(
            "GET",
            "https://console.x.com/api/me",
            400,
            json!({"errors":[{"code":215}]}),
        )]));
        assert_eq!(
            xapi(&mut http).expect_err("expired").kind.as_deref(),
            Some("authenticationExpired")
        );
        let mut http = Fixture(VecDeque::from([(
            "GET",
            "https://console.x.com/api/me",
            200,
            json!({"account":{"id":"../bad"}}),
        )]));
        assert!(xapi(&mut http).is_err());
    }
    #[test]
    fn workbuddy_amounts_rewards_and_inclusive_reset() {
        let (usage,rewards)=workbuddy_summary(&json!({"Packages":[{"CapacityUnit":"credits","CycleTotalCapacity":"100","CycleRemainCapacity":"75","CycleFrozenCapacity":"5"}],"CreditGroups":[{"Kind":"benefit","CapacityUnit":"credits","CycleTotalCapacity":"20","CycleRemainCapacity":"8"}],"SubscriptionPackageName":"Pro"})).expect("fixture");
        assert_eq!(usage["primary"]["usedPercent"], 25.0);
        assert!(rewards);
        assert_eq!(usage["extraRateWindows"][0]["window"]["usedPercent"], 60.0);
        assert_eq!(
            timestamp(cycle_end(&json!("2026-11-30 23:59:59")).expect("cycle")).expect("date"),
            "2026-12-01T00:00:00+08:00"
        );
        assert!(workbuddy_summary(&json!({})).is_err());
        assert!(decimal(&json!("1e3"), false).is_err());
        assert!(decimal(&json!(-1), false).is_err());
        let (zero, _) = workbuddy_summary(&json!({"Packages":[]})).expect("empty packages");
        assert!(zero.get("primary").is_none());
        assert_eq!(zero["details"][0]["rows"][0]["label"], "Left");
    }
    #[test]
    fn xai_history_distinguishes_empty_and_invalid() {
        assert!(
            xai_history(&json!({"timeSeries":[]}))
                .expect("empty history")
                .is_empty()
        );
        assert!(xai_history(&json!({})).is_err());
        let points=xai_history(&json!({"timeSeries":[{"dataPoints":[{"timestamp":"2026-11-12T00:00:00Z","values":[1.25]},{"timestamp":"2026-11-12T04:00:00Z","values":[2.5]}]}]})).expect("history");
        assert_eq!(points[0]["value"], 3.75);
        assert_eq!(
            -decimal(&json!("-1234"), true).expect("cents") / 100.0,
            12.34
        );
        assert!(decimal(&json!(1234), true).is_err());
    }
    #[test]
    fn dates_and_http_errors_are_not_usage() {
        assert!(
            iso_date(&json!("bad date"))
                .expect("invalid date omitted")
                .is_none()
        );
        assert!(iso_date(&json!(1234)).is_err());
        for (status, kind) in [
            (401, "authenticationExpired"),
            (403, "permissionDenied"),
            (429, "rateLimited"),
            (500, "providerUnavailable"),
        ] {
            let failure = check(
                &Response {
                    status,
                    body: Value::Null,
                    retry: Some("60".into()),
                },
                false,
            )
            .expect_err("HTTP error");
            assert_eq!(failure.kind.as_deref(), Some(kind));
            if status == 429 {
                assert_eq!(failure.retry_after_seconds, Some(10.0));
            }
        }
    }
    #[test]
    fn zenmux_windows_identity_dates_and_missing_fields() {
        let quota = json!({"usage_percentage":0.25,"max_flows":100,"used_flows":25,"remaining_flows":75,"resets_at":"2026-11-13T00:00:00Z"});
        let mut data = json!({"plan":{"tier":"PRO","expires_at":"2026-12-01T00:00:00Z"},"account_status":"past due","quota_5_hour":quota,"quota_7_day":quota});
        let usage = zenmux_subscription(&data).expect("subscription");
        assert_eq!(usage["primary"]["usedPercent"], 25.0);
        assert_eq!(usage["secondary"]["windowMinutes"], 10080);
        assert_eq!(usage["identity"]["loginMethod"], "Pro plan · Past Due");
        data["quota_5_hour"]["resets_at"] = json!("invalid");
        assert!(zenmux_subscription(&data).expect("omit date")["primary"]["resetsAt"].is_null());
        data["quota_5_hour"]["used_flows"] = Value::Null;
        assert!(zenmux_subscription(&data).is_err());
        assert!(zenmux_subscription(&json!({})).is_err());
    }
    #[test]
    fn expanded_models_preserve_detail_results() {
        let mut usage = xkiro(
            &json!({"object":"usage","free_tokens":{"limit_per_day":null},"plan":null}),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("fixture");
        usage["updatedAt"] = json!("1970-01-01T00:00:00Z");
        let decoded: crate::models::UsageSnapshot =
            serde_json::from_value(usage).expect("model mapping");
        assert_eq!(decoded.details.len(), 1);
        assert_eq!(
            decoded.data_confidence,
            crate::models::UsageDataConfidence::Exact
        );
    }
}
