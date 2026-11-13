use super::{Provider, ProviderFetchContext};
use crate::{
    config::ProviderSourceMode,
    models::{ProviderErrorPayload, ProviderPayload},
    provider_metadata::ProviderId,
};
use serde_json::{Value, json};
use std::{collections::HashSet, sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Result<T> = std::result::Result<T, ProviderErrorPayload>;
fn error(kind: &str, message: impl Into<String>) -> ProviderErrorPayload {
    ProviderErrorPayload {
        code: 1,
        message: message.into(),
        kind: Some(kind.into()),
        retry_after_seconds: None,
    }
}
fn parse(message: impl Into<String>) -> ProviderErrorPayload {
    error("parse", message)
}
fn number(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| parse("Expected finite number"))
}
fn text(value: &Value) -> Result<&str> {
    value.as_str().ok_or_else(|| parse("Expected string"))
}
fn clean(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
fn setting(cx: &ProviderFetchContext, key: &str, configured: Option<&str>) -> Option<String> {
    clean(configured)
        .or_else(|| {
            clean(
                cx.provider_config
                    .plugin_secrets
                    .as_ref()
                    .and_then(|m| m.get(key))
                    .map(String::as_str),
            )
        })
        .or_else(|| {
            clean(
                cx.provider_config
                    .plugin_settings
                    .as_ref()
                    .and_then(|m| m.get(key))
                    .map(String::as_str),
            )
        })
        .or_else(|| std::env::var(key).ok().and_then(|s| clean(Some(&s))))
}
fn row(label: &str, value: impl Into<String>) -> Value {
    json!({"label":label,"value":value.into()})
}
fn section(title: &str, rows: Vec<Value>) -> Value {
    json!({"title":title,"rows":rows})
}
fn decimal(value: f64) -> String {
    format!("{value:.2}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}
fn usd(value: f64) -> String {
    if value < 0.0 {
        format!("-${:.2}", -value)
    } else {
        format!("${value:.2}")
    }
}
fn iso(date: OffsetDateTime) -> Result<String> {
    date.format(&Rfc3339).map_err(|e| parse(e.to_string()))
}
fn date(value: &Value) -> Option<OffsetDateTime> {
    value
        .as_str()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
}
fn percent(used: f64, total: f64) -> f64 {
    if total > 0.0 {
        used / total * 100.0
    } else {
        0.0
    }
}
fn window(
    percent: f64,
    reset: Option<OffsetDateTime>,
    description: Option<String>,
) -> Result<Value> {
    Ok(
        json!({"usedPercent":percent,"resetsAt":reset.map(iso).transpose()?,"resetDescription":description}),
    )
}

struct Response {
    status: u16,
    retry: Option<String>,
    body: String,
}
trait Transport {
    fn send(
        &self,
        url: &str,
        token: Option<&str>,
        body: Option<Value>,
        warp: bool,
    ) -> Result<Response>;
}
struct Http;
impl Transport for Http {
    fn send(
        &self,
        url: &str,
        token: Option<&str>,
        body: Option<Value>,
        warp: bool,
    ) -> Result<Response> {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(if token.is_none() { 5 } else { 15 }))
            .redirects(0)
            .build();
        let mut request = agent
            .request(if body.is_some() { "POST" } else { "GET" }, url)
            .set("Accept", "application/json");
        if let Some(token) = token {
            request = request.set("Authorization", &format!("Bearer {token}"));
        }
        if warp {
            request = request
                .set("User-Agent", "Warp/1.0")
                .set("x-warp-client-id", "warp-app")
                .set("x-warp-os-category", "macOS")
                .set("x-warp-os-name", "macOS")
                .set("x-warp-os-version", &os_version()?);
        }
        let response = match body {
            Some(body) => request.send_json(body),
            None => request.call(),
        };
        let response = match response {
            Ok(r) | Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(error("network", e.to_string())),
        };
        let status = response.status();
        let retry = response.header("retry-after").map(str::to_owned);
        let body = response
            .into_string()
            .map_err(|e| error("network", e.to_string()))?;
        Ok(Response {
            status,
            retry,
            body,
        })
    }
}
fn os_version() -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .map_err(|e| error("platform", e.to_string()))?;
        if !output.status.success() {
            return Err(error("platform", "Cannot determine macOS version"));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(std::env::consts::OS.to_owned())
    }
}
fn read(
    transport: &dyn Transport,
    url: &str,
    token: Option<&str>,
    body: Option<Value>,
    warp: bool,
) -> Result<Value> {
    let response = transport.send(url, token, body, warp)?;
    if response.status != 200 {
        let kind = match response.status {
            401 => "authenticationExpired",
            403 => "permissionDenied",
            429 => "rateLimited",
            500..=599 => "providerUnavailable",
            _ => "api",
        };
        let mut error = error(
            kind,
            format!(
                "HTTP {}: {}",
                response.status,
                response.body.chars().take(200).collect::<String>()
            ),
        );
        error.code = i32::from(response.status);
        if response.status == 429 {
            error.retry_after_seconds = Some(
                response
                    .retry
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .unwrap_or(1.0)
                    .min(10.0),
            );
        }
        return Err(error);
    }
    serde_json::from_str(&response.body).map_err(|e| parse(e.to_string()))
}
struct ApiProvider(ProviderId);
pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::Tripo,
        ProviderId::V0,
        ProviderId::Vercel,
        ProviderId::Warp,
        ProviderId::Wayfinder,
    ]
    .into_iter()
    .map(|id| Arc::new(ApiProvider(id)) as Arc<dyn Provider>)
    .collect()
}
impl Provider for ApiProvider {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::Tripo => "Tripo",
            ProviderId::V0 => "v0",
            ProviderId::Vercel => "Vercel AI Gateway",
            ProviderId::Warp => "Warp",
            _ => "Wayfinder",
        }
    }
    fn fetch(&self, cx: &ProviderFetchContext) -> Result<ProviderPayload> {
        self.fetch_with(cx, &Http)
    }
}
impl ApiProvider {
    fn fetch_with(
        &self,
        cx: &ProviderFetchContext,
        transport: &dyn Transport,
    ) -> Result<ProviderPayload> {
        if !matches!(
            cx.source_mode(),
            ProviderSourceMode::Auto | ProviderSourceMode::Api
        ) {
            return Err(error("source", "Only auto and api sources are supported"));
        }
        let id = match self.0 {
            ProviderId::Tripo => "tripo",
            ProviderId::V0 => "v0",
            ProviderId::Vercel => "vercel",
            ProviderId::Warp => "warp",
            _ => "wayfinder",
        };
        let mut usage = if self.0 == ProviderId::Wayfinder {
            wayfinder(cx, transport)?
        } else {
            let budget = if self.0 == ProviderId::Vercel {
                setting(cx, "VERCEL_ACCESS_TOKEN", None)
            } else {
                None
            };
            if let Some(token) = budget {
                vercel_budget(cx, transport, &token)?
            } else {
                let key = match self.0 {
                    ProviderId::Tripo => "TRIPO_API_KEY",
                    ProviderId::V0 => "V0_API_KEY",
                    ProviderId::Vercel => "AI_GATEWAY_API_KEY",
                    _ => "WARP_API_KEY",
                };
                let token = setting(cx, key, cx.provider_config.api_key.as_deref())
                    .or_else(|| {
                        if self.0 == ProviderId::Warp {
                            setting(cx, "WARP_TOKEN", None)
                        } else {
                            None
                        }
                    })
                    .ok_or_else(|| error("missingCredential", format!("Set {key}")))?;
                match self.0 {
                    ProviderId::Tripo => tripo(read(
                        transport,
                        "https://openapi.tripo3d.ai/v3/account/balance",
                        Some(&token),
                        None,
                        false,
                    )?)?,
                    ProviderId::V0 => v0(cx, transport, &token)?,
                    ProviderId::Vercel => vercel(read(
                        transport,
                        "https://ai-gateway.vercel.sh/v1/credits",
                        Some(&token),
                        None,
                        false,
                    )?)?,
                    _ => warp(read(
                        transport,
                        "https://app.warp.dev/graphql/v2?op=GetRequestLimitInfo",
                        Some(&token),
                        Some(warp_query()?),
                        true,
                    )?)?,
                }
            }
        };
        usage["updatedAt"] = json!(iso(cx.now)?);
        usage["dataConfidence"] = json!("exact");
        if usage["identity"].is_null() {
            usage["identity"] = json!({});
        }
        usage["identity"]["providerID"] = json!(id);
        serde_json::from_value(json!({"provider":id,"source":"api","usage":usage}))
            .map_err(|e| parse(format!("Shared model conversion: {e}")))
    }
}
fn tripo(body: Value) -> Result<Value> {
    let code = body["code"]
        .as_i64()
        .ok_or_else(|| parse("Missing Tripo code"))?;
    if code != 0 {
        return Err(error("api", "Tripo request failed"));
    }
    let balance = number(&body["data"]["balance"])?;
    let reserved = number(&body["data"]["frozen"])?;
    if balance < 0.0 || reserved < 0.0 {
        return Err(parse("Negative Tripo credits"));
    }
    Ok(
        json!({"details":[section("Credits",vec![row("Balance",decimal(balance)),row("Reserved",decimal(reserved))])]}),
    )
}
fn vercel(body: Value) -> Result<Value> {
    let money = |value: &Value| -> Result<f64> {
        let value = text(value)?;
        let pattern = regex::Regex::new(r"^-?\d+(?:\.\d+)?$").map_err(|e| parse(e.to_string()))?;
        if !pattern.is_match(value) {
            return Err(parse("Invalid decimal money"));
        }
        value
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite())
            .ok_or_else(|| parse("Invalid money"))
    };
    let balance = money(&body["balance"])?;
    let spent = money(&body["total_used"])?;
    if spent < 0.0 {
        return Err(parse("Negative spend"));
    }
    Ok(
        json!({"details":[section("Team credits",vec![row("Available balance",usd(balance)),row("Lifetime spend",usd(spent))])],"identity":{"loginMethod":"API"}}),
    )
}
fn reset(value: &Value) -> Result<Option<OffsetDateTime>> {
    if value.is_null() {
        return Ok(None);
    }
    let value = number(value)?;
    if value <= 0.0 {
        return Ok(None);
    }
    OffsetDateTime::from_unix_timestamp_nanos(
        (value * if value >= 1e12 { 1e6 } else { 1e9 }) as i128,
    )
    .map(Some)
    .map_err(|e| parse(e.to_string()))
}
fn quota(value: &Value) -> Result<(Value, Value)> {
    let limit = number(&value["limit"])?;
    if limit < 0.0 {
        return Err(parse("Negative limit"));
    }
    let remaining = if value["remaining"].is_null() {
        None
    } else {
        Some(number(&value["remaining"])?)
    };
    let reset = reset(&value["reset"])?;
    let window = remaining
        .map(|remaining| window(percent((limit - remaining).max(0.0), limit), reset, None))
        .transpose()?
        .unwrap_or(Value::Null);
    let mut detail = row(
        "",
        remaining
            .map(decimal)
            .unwrap_or_else(|| "Unavailable".into()),
    );
    detail["secondaryValue"] = json!(format!(
        "{} {}",
        if remaining.is_some() { "of" } else { "limit" },
        decimal(limit)
    ));
    Ok((window, detail))
}
fn v0(cx: &ProviderFetchContext, transport: &dyn Transport, token: &str) -> Result<Value> {
    let scope = setting(cx, "V0_SCOPE", cx.provider_config.workspace_id.as_deref());
    let query = scope
        .as_ref()
        .map(|s| format!("?scope={}", urlencoding::encode(s)))
        .unwrap_or_default();
    let billing = read(
        transport,
        &format!("https://api.v0.dev/v1/user/billing{query}"),
        Some(token),
        None,
        false,
    )?;
    let kind = text(&billing["billingType"])?;
    let data = &billing["data"];
    let mut rows = Vec::new();
    let (primary, mut billing_row) = match kind {
        "legacy" => quota(data)?,
        "token" => {
            if !data["billingCycle"].is_object() {
                return Err(parse("Missing billingCycle"));
            }
            let total = number(&data["balance"]["total"])?;
            let remaining = number(&data["balance"]["remaining"])?;
            let quota = quota(
                &json!({"limit":total,"remaining":remaining,"reset":data["billingCycle"]["end"]}),
            )?;
            if !data["onDemand"].is_null() {
                rows.push(row(
                    "On-demand balance",
                    decimal(number(&data["onDemand"]["balance"])?),
                ));
            }
            quota
        }
        _ => return Err(parse("Unknown billingType")),
    };
    billing_row["label"] = json!("Billing remaining");
    rows.insert(0, billing_row);
    let rate = read(
        transport,
        &format!("https://api.v0.dev/v1/rate-limits{query}"),
        Some(token),
        None,
        false,
    )?;
    let (secondary, mut rate_row) = quota(&rate)?;
    rate_row["label"] = json!("Rate-limit remaining");
    rows.push(rate_row);
    rows.push(row("Billing type", kind));
    if let Some(scope) = scope {
        rows.push(row("Scope", scope.chars().take(120).collect::<String>()));
    }
    Ok(
        json!({"primary":primary,"secondary":secondary,"details":[section("v0 API",rows)],"identity":{"loginMethod":"API key"}}),
    )
}
fn vercel_budget(
    cx: &ProviderFetchContext,
    transport: &dyn Transport,
    token: &str,
) -> Result<Value> {
    let team = setting(
        cx,
        "VERCEL_TEAM_ID",
        cx.provider_config.workspace_id.as_deref(),
    )
    .ok_or_else(|| error("missingCredential", "Set Vercel Team ID"))?;
    if team.is_empty()
        || team.len() > 128
        || !team
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(error("permissionDenied", "Invalid Vercel Team ID"));
    }
    let user = read(
        transport,
        "https://api.vercel.com/v2/user",
        Some(token),
        None,
        false,
    )?;
    let user = &user["user"];
    let user_id = text(&user["id"])?;
    if user_id.is_empty() {
        return Err(parse("Empty user ID"));
    }
    let mut matches = Vec::new();
    let mut cursors = HashSet::new();
    let mut cursor = None;
    for page in 0..20 {
        let suffix = cursor
            .as_ref()
            .map(|s: &String| format!("&cursor={}", urlencoding::encode(s)))
            .unwrap_or_default();
        let body = read(
            transport,
            &format!(
                "https://api.vercel.com/ai-gateway/budgets/list?teamId={}&scopeType=user&limit=200{suffix}",
                urlencoding::encode(&team)
            ),
            Some(token),
            None,
            false,
        )?;
        for budget in body["budgets"]
            .as_array()
            .ok_or_else(|| parse("Missing budgets"))?
        {
            if budget["scopeType"] != "user"
                || !(budget["scopeId"] == user_id || budget["scopeId"] == format!("usr_{user_id}"))
            {
                continue;
            }
            let active = budget["active"]
                .as_bool()
                .ok_or_else(|| parse("Missing active"))?;
            let archived = budget["archived"]
                .as_bool()
                .ok_or_else(|| parse("Missing archived"))?;
            if budget.get("source").is_some() && budget["source"] != "default" {
                return Err(parse("Unknown budget source"));
            }
            if active && !archived {
                matches.push(budget.clone());
            }
        }
        if body["nextCursor"].is_null() {
            break;
        }
        let next = text(&body["nextCursor"])?;
        if next.is_empty() || !cursors.insert(next.to_owned()) || page == 19 {
            return Err(parse("Invalid budget pagination"));
        }
        cursor = Some(next.to_owned());
    }
    if matches.iter().any(|b| b.get("source").is_none()) {
        matches.retain(|b| b.get("source").is_none());
    }
    if matches.len() > 1 {
        return Err(parse("Multiple effective budgets"));
    }
    let identity = json!({"accountEmail":user["email"].as_str(),"accountOrganization":team,"loginMethod":"Access token","accountID":user_id});
    let Some(budget) = matches.first() else {
        return Ok(
            json!({"identity":identity,"details":[section("Personal budget",vec![row("No personal budget configured","—")])]}),
        );
    };
    let limit = number(&budget["limitAmount"])?;
    let spent = number(&budget["currentSpend"])?;
    if limit <= 0.0 || spent < 0.0 {
        return Err(parse("Invalid budget amounts"));
    }
    let (start, end) = budget_period(text(&budget["refreshPeriod"])?, cx.now)?;
    let mut primary = window(
        spent / limit * 100.0,
        end,
        Some(format!("{} / {}", usd(spent), usd(limit))),
    )?;
    primary["windowMinutes"] = json!(
        start
            .zip(end)
            .map(|(start, end)| (end - start).whole_minutes())
    );
    Ok(
        json!({"primary":primary,"identity":identity,"details":[section("Personal budget",vec![row("Spend",usd(spent)),row("Limit",usd(limit)),row("Remaining",usd((limit-spent).max(0.0)))])]}),
    )
}
fn budget_period(
    period: &str,
    now: OffsetDateTime,
) -> Result<(Option<OffsetDateTime>, Option<OffsetDateTime>)> {
    let midnight = now
        .to_offset(time::UtcOffset::UTC)
        .date()
        .midnight()
        .assume_utc();
    let (start, end) = match period {
        "none" => return Ok((None, None)),
        "daily" => (midnight, midnight + time::Duration::days(1)),
        "weekly" => {
            let start = midnight
                - time::Duration::days(i64::from(midnight.weekday().number_days_from_monday()));
            (start, start + time::Duration::days(7))
        }
        "monthly" => {
            let start = midnight.replace_day(1).map_err(|e| parse(e.to_string()))?;
            let end = (start + time::Duration::days(32))
                .replace_day(1)
                .map_err(|e| parse(e.to_string()))?;
            (start, end)
        }
        _ => return Err(parse("Unknown refreshPeriod")),
    };
    Ok((Some(start), Some(end)))
}
fn warp_query() -> Result<Value> {
    Ok(
        json!({"operationName":"GetRequestLimitInfo","query":"query GetRequestLimitInfo($requestContext: RequestContext!) { user(requestContext: $requestContext) { __typename ... on UserOutput { user { requestLimitInfo { isUnlimited nextRefreshTime requestLimit requestsUsedSinceLastRefresh } bonusGrants { requestCreditsGranted requestCreditsRemaining expiration } workspaces { bonusGrantsInfo { grants { requestCreditsGranted requestCreditsRemaining expiration } } } } } } }","variables":{"requestContext":{"clientContext":{},"osContext":{"category":"macOS","name":"macOS","version":os_version()?}}}}),
    )
}
fn integer(value: &Value) -> i64 {
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|n| n as i64))
        .or_else(|| value.as_bool().map(i64::from))
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))
        .unwrap_or(0)
}
fn warp(body: Value) -> Result<Value> {
    if body["errors"].as_array().is_some_and(|a| !a.is_empty()) {
        return Err(error(
            "api",
            format!("Warp GraphQL errors: {}", body["errors"]),
        ));
    }
    let user = &body["data"]["user"]["user"];
    let info = &user["requestLimitInfo"];
    if !info.is_object() {
        return Err(parse("Missing requestLimitInfo"));
    }
    let unlimited = info["isUnlimited"].as_bool().unwrap_or_else(|| {
        info["isUnlimited"].as_f64().is_some_and(|n| n != 0.0)
            || info["isUnlimited"]
                .as_str()
                .is_some_and(|s| matches!(s.trim().to_lowercase().as_str(), "true" | "1" | "yes"))
    });
    let limit = integer(&info["requestLimit"]);
    let used = integer(&info["requestsUsedSinceLastRefresh"]);
    let primary = window(
        if unlimited {
            0.0
        } else {
            percent(used as f64, limit as f64).clamp(0.0, 100.0)
        },
        if unlimited {
            None
        } else {
            date(&info["nextRefreshTime"])
        },
        Some(if unlimited {
            "Unlimited".into()
        } else {
            format!("{used}/{limit} credits")
        }),
    )?;
    let mut grants: Vec<&Value> = user["bonusGrants"]
        .as_array()
        .into_iter()
        .flatten()
        .collect();
    for workspace in user["workspaces"].as_array().into_iter().flatten() {
        grants.extend(
            workspace["bonusGrantsInfo"]["grants"]
                .as_array()
                .into_iter()
                .flatten(),
        );
    }
    let mut total = 0i64;
    let mut remaining = 0i64;
    let mut expiring = Vec::new();
    for grant in grants {
        let granted = integer(&grant["requestCreditsGranted"]);
        let available = integer(&grant["requestCreditsRemaining"]);
        total = total
            .checked_add(granted)
            .ok_or_else(|| parse("Bonus overflow"))?;
        remaining = remaining
            .checked_add(available)
            .ok_or_else(|| parse("Bonus overflow"))?;
        if available > 0
            && let Some(date) = date(&grant["expiration"])
        {
            expiring.push((date, available));
        }
    }
    let detail = if let Some(earliest) = expiring.iter().map(|(date, _)| *date).min() {
        let amount: i128 = expiring
            .iter()
            .filter(|(date, _)| date.unix_timestamp() == earliest.unix_timestamp())
            .map(|(_, amount)| i128::from(*amount))
            .sum();
        Some(format!("{amount} credits expires on {}", iso(earliest)?))
    } else {
        None
    };
    let secondary = if total > 0 || remaining > 0 {
        window(
            if total > 0 {
                ((total as f64 - remaining as f64) / total as f64 * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            },
            None,
            detail,
        )?
    } else {
        Value::Null
    };
    Ok(json!({"primary":primary,"secondary":secondary,"details":[]}))
}
fn wayfinder(cx: &ProviderFetchContext, transport: &dyn Transport) -> Result<Value> {
    let base = setting(
        cx,
        "WAYFINDER_GATEWAY_URL",
        cx.provider_config.enterprise_host.as_deref(),
    )
    .unwrap_or_else(|| "http://127.0.0.1:8088".into());
    let valid =
        regex::Regex::new(r"^https?://([^/?#]+)([^?#]*)").map_err(|e| parse(e.to_string()))?;
    let parts = valid
        .captures(&base)
        .ok_or_else(|| error("configuration", "Invalid Wayfinder URL"))?;
    let authority = parts.get(1).ok_or_else(|| parse("Missing host"))?.as_str();
    if authority.contains('@')
        || authority.is_empty()
        || (base.starts_with("http:")
            && !(authority == "localhost"
                || authority.starts_with("localhost:")
                || authority == "127.0.0.1"
                || authority.starts_with("127.0.0.1:")
                || authority == "[::1]"
                || authority.starts_with("[::1]:")))
    {
        return Err(error(
            "configuration",
            "Wayfinder requires HTTPS or loopback HTTP without credentials",
        ));
    }
    let base = parts
        .get(0)
        .ok_or_else(|| parse("Invalid URL"))?
        .as_str()
        .trim_end_matches('/');
    let health = read(transport, &format!("{base}/healthz"), None, None, false)?;
    let models = read(
        transport,
        &format!("{base}/router/models"),
        None,
        None,
        false,
    )?;
    let savings = read(
        transport,
        &format!("{base}/v1/savings?period=30d"),
        None,
        None,
        false,
    )?;
    let metrics = transport
        .send(&format!("{base}/metrics"), None, None, false)
        .ok()
        .filter(|r| (200..300).contains(&r.status))
        .map(|r| r.body);
    wayfinder_snapshot(health, models, savings, metrics.as_deref())
}
fn wayfinder_snapshot(
    health: Value,
    models: Value,
    savings: Value,
    metrics: Option<&str>,
) -> Result<Value> {
    let status = text(&health["status"])?;
    let offline = health["offline"]
        .as_bool()
        .ok_or_else(|| parse("Missing offline"))?;
    let dry = models["dry_run"]
        .as_bool()
        .ok_or_else(|| parse("Missing dry_run"))?;
    let models = models["models"]
        .as_array()
        .ok_or_else(|| parse("Missing models"))?;
    for model in models {
        text(&model["name"])?;
    }
    let missing = if health["missing_keys"].is_null() {
        Vec::new()
    } else {
        health["missing_keys"]
            .as_array()
            .ok_or_else(|| parse("Invalid missing_keys"))?
            .iter()
            .map(text)
            .collect::<Result<Vec<_>>>()?
    };
    let requests = savings["requests"]
        .as_i64()
        .ok_or_else(|| parse("Missing requests"))?;
    savings["tokens"]
        .as_i64()
        .ok_or_else(|| parse("Missing tokens"))?;
    for key in ["realized", "baseline"] {
        number(&savings[key])?;
    }
    let saved = number(&savings["saved"])?;
    let pct = number(&savings["saved_pct"])?;
    let priced = savings["priced"]
        .as_bool()
        .ok_or_else(|| parse("Missing priced"))?;
    let mut routes = Vec::new();
    for (name, bucket) in savings["by_route"]
        .as_object()
        .ok_or_else(|| parse("Missing by_route"))?
    {
        let count = bucket["requests"]
            .as_i64()
            .ok_or_else(|| parse("Missing route requests"))?;
        bucket["tokens"]
            .as_i64()
            .ok_or_else(|| parse("Missing route tokens"))?;
        number(&bucket["saved"])?;
        routes.push((name, count));
    }
    routes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let label = format!(
        "{} model{}",
        models.len(),
        if models.len() == 1 { "" } else { "s" }
    );
    let summary = format!(
        "{status} · {label}{}{}",
        if offline { " · offline" } else { "" },
        if dry { " · dry run" } else { "" }
    );
    let mut rows = vec![row("Gateway", summary)];
    if requests > 0 && !routes.is_empty() {
        rows.push(row(
            "Routed",
            routes
                .iter()
                .take(5)
                .map(|(name, count)| format!("{name}: {count}"))
                .collect::<Vec<_>>()
                .join(" · "),
        ));
    }
    if requests > 0 && saved > 0.0 {
        rows.push(row(
            "Saved",
            format!(
                "{}{}% vs highest-cost route",
                if priced {
                    format!(
                        "{} · ",
                        if saved < 0.01 {
                            "<$0.01".into()
                        } else {
                            usd(saved)
                        }
                    )
                } else {
                    String::new()
                },
                decimal(pct)
            ),
        ));
    }
    if let Some(latency) = metrics.and_then(latency) {
        rows.push(row("Avg decision", format!("{latency:.1} ms")));
    }
    let login = if offline {
        "Offline mode".into()
    } else if dry {
        "Dry run".into()
    } else if status == "degraded" {
        if missing.is_empty() {
            "Degraded".into()
        } else {
            format!(
                "Degraded — {} key{} missing",
                missing.len(),
                if missing.len() == 1 { "" } else { "s" }
            )
        }
    } else {
        "Local gateway".into()
    };
    Ok(
        json!({"details":[section("Usage",rows)],"identity":{"accountOrganization":format!("{label} · local gateway"),"loginMethod":login}}),
    )
}
fn latency(metrics: &str) -> Option<f64> {
    let mut sum = None;
    let mut count = None;
    for line in metrics.lines() {
        for (suffix, slot) in [("sum", &mut sum), ("count", &mut count)] {
            let name = format!("wayfinder_router_decision_latency_seconds_{suffix}");
            if let Some(rest) = line.strip_prefix(&name)
                && (rest.starts_with(' ') || rest.starts_with('{'))
            {
                *slot = rest
                    .split(' ')
                    .rfind(|s| !s.is_empty())
                    .and_then(|s| s.parse::<f64>().ok());
            }
        }
    }
    sum.zip(count)
        .filter(|(sum, count)| sum.is_finite() && count.is_finite() && *count > 0.0)
        .map(|(sum, count)| sum / count * 1000.0)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn balance_fixtures() {
        assert_eq!(
            tripo(json!({"code":0,"data":{"balance":12,"frozen":3}})).expect("valid")["details"][0]
                ["rows"][0]["value"],
            "12"
        );
        for body in [
            json!({}),
            json!({"code":1}),
            json!({"code":0,"data":{"balance":12}}),
            json!({"code":0,"data":{"balance":"12","frozen":0}}),
        ] {
            assert!(tripo(body).is_err());
        }
        assert_eq!(
            vercel(json!({"balance":"-1.25","total_used":"5.00"})).expect("overdraft")["details"]
                [0]["rows"][0]["value"],
            "-$1.25"
        );
        for body in [
            json!({}),
            json!({"balance":1,"total_used":"0"}),
            json!({"balance":"1e2","total_used":"0"}),
            json!({"balance":"1","total_used":"-1"}),
        ] {
            assert!(vercel(body).is_err());
        }
    }
    #[test]
    fn quota_missing_and_resets() {
        assert!(quota(&json!({"limit":100})).expect("unknown").0.is_null());
        assert_eq!(
            quota(&json!({"limit":100,"remaining":75}))
                .expect("quota")
                .0["usedPercent"],
            25.0
        );
        assert!(quota(&json!({"limit":-1})).is_err());
        assert!(quota(&json!({"limit":10,"remaining":"1"})).is_err());
        assert_eq!(
            reset(&json!(1700000000)).expect("seconds"),
            reset(&json!(1700000000000i64)).expect("milliseconds")
        );
        assert!(reset(&json!(0)).expect("absent").is_none());
        let now = OffsetDateTime::parse("2026-12-31T23:59:59Z", &Rfc3339).expect("date");
        assert_eq!(
            budget_period("monthly", now)
                .expect("month")
                .1
                .map(|d| d.year()),
            Some(2027)
        );
        assert_eq!(
            budget_period("weekly", now)
                .expect("week")
                .1
                .map(|d| d.weekday()),
            Some(time::Weekday::Monday)
        );
        assert_eq!(budget_period("none", now).expect("none"), (None, None));
        assert!(budget_period("invalid", now).is_err());
    }
    #[test]
    fn warp_aggregation_and_errors() {
        let body = json!({"data":{"user":{"user":{"requestLimitInfo":{"requestLimit":"100","requestsUsedSinceLastRefresh":25,"nextRefreshTime":"2026-12-01T00:00:00Z"},"bonusGrants":[{"requestCreditsGranted":10,"requestCreditsRemaining":5}],"workspaces":[{"bonusGrantsInfo":{"grants":[{"requestCreditsGranted":10,"requestCreditsRemaining":0}]}}]}}}});
        let parsed = warp(body).expect("warp");
        assert_eq!(parsed["primary"]["usedPercent"], 25.0);
        assert_eq!(parsed["secondary"]["usedPercent"], 75.0);
        assert!(warp(json!({})).is_err());
        assert!(warp(json!({"errors":[{"message":"Denied"}]})).is_err());
        let unlimited =
            warp(json!({"data":{"user":{"user":{"requestLimitInfo":{"isUnlimited":"yes"}}}}}))
                .expect("unlimited");
        assert_eq!(unlimited["primary"]["resetDescription"], "Unlimited");
        assert!(unlimited["primary"]["resetsAt"].is_null());
    }
    #[test]
    fn wayfinder_unpriced_and_missing() {
        let health = json!({"status":"ok","offline":false});
        let models = json!({"models":[{"name":"local"}],"dry_run":false});
        let savings = json!({"priced":false,"requests":1,"tokens":10,"realized":1,"baseline":2,"saved":1,"saved_pct":50,"by_route":{"local":{"requests":1,"tokens":10,"saved":1}}});
        let result =
            wayfinder_snapshot(health.clone(), models.clone(), savings, None).expect("savings");
        assert!(result["primary"].is_null());
        assert_eq!(
            result["details"][0]["rows"][2]["value"],
            "50% vs highest-cost route"
        );
        assert!(wayfinder_snapshot(health, models, json!({}), None).is_err());
        assert_eq!(
            latency(
                "wayfinder_router_decision_latency_seconds_sum 0.2\nwayfinder_router_decision_latency_seconds_count 2"
            ),
            Some(100.0)
        );
        assert_eq!(
            latency(
                "wayfinder_router_decision_latency_seconds_sum 0.2\nwayfinder_router_decision_latency_seconds_count 0"
            ),
            None
        );
    }
    struct Fixed(u16, &'static str);
    impl Transport for Fixed {
        fn send(&self, _: &str, _: Option<&str>, _: Option<Value>, _: bool) -> Result<Response> {
            Ok(Response {
                status: self.0,
                retry: Some("30".into()),
                body: self.1.into(),
            })
        }
    }
    #[test]
    fn http_and_malformed_fixtures() {
        for (status, kind) in [
            (401, "authenticationExpired"),
            (403, "permissionDenied"),
            (429, "rateLimited"),
            (503, "providerUnavailable"),
        ] {
            let result =
                read(&Fixed(status, "denied"), "offline", None, None, false).expect_err("error");
            assert_eq!(result.kind.as_deref(), Some(kind));
            if status == 429 {
                assert_eq!(result.retry_after_seconds, Some(10.0));
            }
        }
        assert!(read(&Fixed(200, "not JSON"), "offline", None, None, false).is_err());
    }
}
