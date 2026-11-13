use super::{Provider, ProviderFetchContext};
use crate::{
    config::{ProviderCookieSource, ProviderSourceMode},
    models::{ProviderErrorPayload, ProviderPayload},
    provider_metadata::ProviderId,
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::Parallel,
        ProviderId::Pi,
        ProviderId::Poe,
        ProviderId::SailResearch,
        ProviderId::SiliconFlow,
    ]
    .into_iter()
    .map(|id| Arc::new(ApiProvider(id)) as Arc<dyn Provider>)
    .collect()
}
struct ApiProvider(ProviderId);
fn error(kind: &str, message: impl Into<String>) -> ProviderErrorPayload {
    ProviderErrorPayload {
        code: 1,
        message: message.into(),
        kind: Some(kind.into()),
        retry_after_seconds: None,
    }
}
fn parse_error() -> ProviderErrorPayload {
    error("parseFailure", "Unrecognized provider response.")
}
fn numeric(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| {
            value.as_str().and_then(|s| {
                if s.trim().is_empty() {
                    Some(0.0)
                } else {
                    s.trim().parse().ok()
                }
            })
        })
        .filter(|n| n.is_finite())
}
fn required(value: &Value) -> Result<f64, ProviderErrorPayload> {
    value
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(parse_error)
}
fn row(label: &str, value: impl Into<String>) -> Value {
    json!({"label":label,"value":value.into()})
}
fn money(value: f64, currency: &str) -> String {
    format!("{} {:.2}", currency, value)
}
fn compact(value: f64) -> String {
    if value >= 1000.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}
struct Response {
    status: u16,
    content_type: String,
    retry: Option<String>,
    body: String,
}
fn request(url: &str, credential: &str, cookie: bool) -> Result<Response, ProviderErrorPayload> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(30))
        .build();
    let response = if cookie {
        agent
            .post(url)
            .set("Cookie", credential)
            .set("Origin", "https://platform.parallel.ai")
            .send_json(json!({}))
    } else {
        agent
            .get(url)
            .set("Authorization", &format!("Bearer {credential}"))
            .set("Accept", "application/json")
            .call()
    };
    let response = match response {
        Ok(r) | Err(ureq::Error::Status(_, r)) => r,
        Err(_) => {
            return Err(error(
                "providerUnavailable",
                "Provider network request failed.",
            ));
        }
    };
    Ok(Response {
        status: response.status(),
        content_type: response.header("content-type").unwrap_or("").into(),
        retry: response.header("retry-after").map(str::to_owned),
        body: response.into_string().map_err(|_| parse_error())?,
    })
}
fn check(response: &Response, id: ProviderId) -> Result<Value, ProviderErrorPayload> {
    let status = response.status;
    let kind = match status {
        401 => Some("authenticationExpired"),
        403 if id == ProviderId::SailResearch => Some("permissionDenied"),
        403 => Some("authenticationExpired"),
        429 => Some("rateLimited"),
        410 if id == ProviderId::SiliconFlow => Some("providerUnavailable"),
        408 if id == ProviderId::Parallel => Some("providerUnavailable"),
        500..=599 => Some("providerUnavailable"),
        200 => None,
        201..=299 if id == ProviderId::Poe => None,
        _ => Some("apiFailure"),
    };
    if let Some(kind) = kind {
        let mut failure = error(kind, format!("Provider returned HTTP {status}."));
        if status == 429 && matches!(id, ProviderId::Parallel | ProviderId::SailResearch) {
            failure.retry_after_seconds = Some(
                response
                    .retry
                    .as_deref()
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .unwrap_or(1.0)
                    .min(10.0),
            );
        }
        return Err(failure);
    }
    serde_json::from_str(&response.body).map_err(|_| parse_error())
}
fn origin(raw: &str) -> Result<&'static str, ProviderErrorPayload> {
    let raw = raw.trim().trim_end_matches('/');
    let raw = raw.strip_suffix("/v1").unwrap_or(raw);
    if raw.eq_ignore_ascii_case("https://api.siliconflow.cn") {
        Ok("https://api.siliconflow.cn")
    } else if raw.eq_ignore_ascii_case("https://api.siliconflow.com") {
        Ok("https://api.siliconflow.com")
    } else {
        Err(error(
            "apiFailure",
            "SiliconFlow API origin must be https://api.siliconflow.cn or https://api.siliconflow.com.",
        ))
    }
}
fn details(id: ProviderId, data: &Value, currency: &str) -> Result<Value, ProviderErrorPayload> {
    let (title, rows) = match id {
        ProviderId::Parallel => {
            if data["kind"] != "ok" {
                return Err(parse_error());
            }
            let mut rows = vec![row(
                "Balance",
                money(required(&data["data"]["balance"])? / 100.0, "USD"),
            )];
            if let Some(amount) = data["data"]["pendingDebitBalanceCents"]
                .as_f64()
                .filter(|n| n.is_finite() && *n != 0.0)
            {
                rows.push(row("Pending debit", money(amount / 100.0, "USD")));
            }
            ("Account balance", rows)
        }
        ProviderId::SailResearch => {
            if data["object"] != "usage.summary" {
                return Err(parse_error());
            }
            for field in ["available", "has_metronome_customer", "balance_unavailable"] {
                if !data[field].is_boolean() {
                    return Err(parse_error());
                }
            }
            if data["available"] == false {
                return Err(error(
                    "providerUnavailable",
                    "Sail Research billing data is unavailable.",
                ));
            }
            if data["has_metronome_customer"] == false {
                return Err(error(
                    "apiFailure",
                    "Sail Research organization has no billing account.",
                ));
            }
            let spend = required(&data["period_spend"])? / 100.0;
            if spend < 0.0 {
                return Err(parse_error());
            }
            let label = match data["effective_range"].as_str() {
                Some("1h") => "Last hour spend",
                Some("6h") => "Last 6 hours spend",
                Some("24h") => "Last 24 hours spend",
                Some("7d") => "Last 7 days spend",
                Some("30d") => "Last 30 days spend",
                Some("period") => "Billing-period spend",
                _ => return Err(parse_error()),
            };
            (
                "Organization billing",
                vec![
                    row(
                        "Credit balance",
                        if data["balance_unavailable"] == true {
                            "Unavailable".into()
                        } else {
                            money(required(&data["balance"])? / 100.0, "USD")
                        },
                    ),
                    row(label, money(spend, "USD")),
                ],
            )
        }
        ProviderId::SiliconFlow => {
            match data["code"].as_i64() {
                Some(20092) => {
                    return Err(error(
                        "providerUnavailable",
                        "SiliconFlow refused the balance query.",
                    ));
                }
                Some(30014) => {
                    return Err(error(
                        "authenticationExpired",
                        "Check your API key in Settings.",
                    ));
                }
                Some(20000) if data["status"] == true => (),
                _ => return Err(parse_error()),
            }
            let decimal = regex::Regex::new(r"^-?(?:\d+|\d+\.\d+)$").map_err(|_| parse_error())?;
            let mut rows = Vec::new();
            for (key, label) in [
                ("totalBalance", "Balance"),
                ("chargeBalance", "Purchased"),
                ("balance", "Bonus"),
            ] {
                let value = &data["data"][key];
                if key != "totalBalance" && value.is_null() {
                    continue;
                }
                if let Some(s) = value.as_str()
                    && !decimal.is_match(s)
                {
                    return Err(parse_error());
                }
                rows.push(row(
                    label,
                    money(numeric(value).ok_or_else(parse_error)?, currency),
                ));
            }
            if !data["data"]["status"].is_null() {
                let status = data["data"]["status"].as_str().ok_or_else(parse_error)?;
                if status.is_empty()
                    || status.len() > 32
                    || !status
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                {
                    return Err(parse_error());
                }
                if status != "normal" {
                    rows.push(row("Status", status));
                }
            }
            ("Balance", rows)
        }
        _ => return Err(parse_error()),
    };
    Ok(json!({"title":title,"rows":rows}))
}
#[derive(Clone)]
struct Entry {
    date: OffsetDateTime,
    points: f64,
    cost: Option<f64>,
    model: String,
    usage_type: String,
}
fn entry_date(value: &Value) -> Option<OffsetDateTime> {
    if value.as_str().is_some_and(|s| s.trim().is_empty()) {
        return None;
    }
    if let Some(n) = numeric(value) {
        let seconds = if n > 100000000000000.0 {
            n / 1000000.0
        } else if n > 1000000000000.0 {
            n / 1000.0
        } else {
            n
        };
        return OffsetDateTime::from_unix_timestamp_nanos((seconds * 1e9) as i128).ok();
    }
    value
        .as_str()
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
}
fn optional_number(value: &Value) -> Result<Option<f64>, ProviderErrorPayload> {
    if value.is_null() {
        Ok(None)
    } else {
        numeric(value).map(Some).ok_or_else(parse_error)
    }
}
fn alias<'a>(value: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter()
        .map(|key| &value[*key])
        .find(|v| !v.is_null())
        .unwrap_or(&Value::Null)
}
fn history_page(
    data: &Value,
    entries: &mut Vec<Entry>,
    now: OffsetDateTime,
) -> Result<Option<String>, ProviderErrorPayload> {
    if !data.is_object() {
        return Err(parse_error());
    }
    let rows = ["data", "items", "results"]
        .iter()
        .find_map(|key| data[*key].as_array());
    if let Some(rows) = rows {
        for value in rows {
            let Some(date) =
                entry_date(alias(value, &["creation_time", "timestamp", "created_at"]))
            else {
                continue;
            };
            if date < now - time::Duration::days(30) {
                continue;
            }
            let text = |key: &str| {
                value[key]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("unknown")
                    .to_owned()
            };
            entries.push(Entry {
                date,
                points: optional_number(alias(value, &["cost_points", "points", "point_cost"]))?
                    .unwrap_or(0.0)
                    .max(0.0),
                cost: optional_number(alias(value, &["cost_usd", "usd"]))?,
                model: text("bot_name"),
                usage_type: text("usage_type"),
            });
        }
        if rows
            .last()
            .and_then(|v| entry_date(alias(v, &["creation_time", "timestamp", "created_at"])))
            .is_some_and(|d| d < now - time::Duration::days(30))
        {
            return Ok(None);
        }
    }
    Ok(data["next_cursor"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if data["has_more"] == true {
                rows.and_then(|r| r.last())
                    .and_then(|r| r["query_id"].as_str())
            } else {
                None
            }
        })
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty()))
}
fn poe_details(balance: Option<f64>, entries: &[Entry], now: OffsetDateTime) -> Value {
    let mut rows = Vec::new();
    if let Some(balance) = balance {
        rows.push(row(
            "Current balance",
            format!("{} points", compact(balance)),
        ));
    }
    let mut days = BTreeMap::<String, f64>::new();
    let mut models = BTreeMap::<String, f64>::new();
    let mut types = BTreeMap::<String, f64>::new();
    for entry in entries {
        *days.entry(entry.date.date().to_string()).or_default() += entry.points;
        *models.entry(entry.model.clone()).or_default() += entry.points;
        *types.entry(entry.usage_type.clone()).or_default() += entry.points;
    }
    if !entries.is_empty() {
        for (label, subset) in [
            (
                "Today",
                entries
                    .iter()
                    .filter(|e| e.date.date() == now.date())
                    .collect::<Vec<_>>(),
            ),
            (
                "Last 7 days",
                entries
                    .iter()
                    .filter(|e| e.date >= now - time::Duration::days(7))
                    .collect(),
            ),
            ("Last 30 days", entries.iter().collect()),
        ] {
            let points: f64 = subset.iter().map(|e| e.points).sum();
            let mut secondary = format!("{} requests", subset.len());
            if subset.iter().any(|e| e.cost.is_some()) {
                secondary.push_str(&format!(
                    " · ${:.2}",
                    subset
                        .iter()
                        .filter_map(|e| e.cost)
                        .map(|c| c.max(0.0))
                        .sum::<f64>()
                ));
            }
            rows.push(json!({"label":label,"value":format!("{} points", compact(points)),"secondaryValue":secondary}));
        }
        let ranked = |map: BTreeMap<String, f64>| {
            let mut values: Vec<_> = map.into_iter().collect();
            values.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            values
        };
        if let Some((model, points)) = ranked(models).first() {
            rows.push(json!({"label":"Top model","value":model,"secondaryValue":format!("{} points",compact(*points))}));
        }
        rows.push(row(
            "Usage mix",
            ranked(types)
                .iter()
                .take(2)
                .map(|(name, points)| format!("{name}: {} points", compact(*points)))
                .collect::<Vec<_>>()
                .join(" · "),
        ));
        let mut recent = entries.to_vec();
        recent.sort_by_key(|e| std::cmp::Reverse(e.date));
        for (index, entry) in recent.iter().take(3).enumerate() {
            let stamp = format!(
                "{:02}-{:02} {:02}:{:02}",
                entry.date.month() as u8,
                entry.date.day(),
                entry.date.hour(),
                entry.date.minute()
            );
            rows.push(json!({"label":if index == 0 { "Recent activity".to_owned() } else { stamp.clone() },"value":if index == 0 { format!("{stamp} · {}",entry.model) } else { entry.model.clone() },"secondaryValue":format!("{} points",compact(entry.points))}));
        }
    }
    let mut section = json!({"title":"Points","rows":rows});
    if !days.is_empty() {
        section["chart"] = json!({"kind":"bars","title":"Daily points","unit":"points","points":days.into_iter().map(|(label,value)| json!({"label":label,"value":value})).collect::<Vec<_>>()});
    }
    section
}
impl Provider for ApiProvider {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::Parallel => "Parallel",
            ProviderId::Pi => "Pi",
            ProviderId::Poe => "Poe",
            ProviderId::SailResearch => "Sail Research",
            _ => "SiliconFlow",
        }
    }
    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let id = self.0;
        let mode = context.source_mode();
        let allowed = mode == ProviderSourceMode::Auto
            || if id == ProviderId::Parallel {
                mode == ProviderSourceMode::Web
            } else if id == ProviderId::Pi {
                false
            } else {
                mode == ProviderSourceMode::Api
            };
        if !allowed {
            return Err(error("apiFailure", "Unsupported provider source mode."));
        }
        let mut sections = Vec::new();
        let mut identity = json!({});
        if id == ProviderId::Parallel {
            let config = &context.provider_config;
            if config.cookie_source == Some(ProviderCookieSource::Off) {
                return Err(error("missingCredential", "Parallel cookies are disabled."));
            }
            let headers = if config.cookie_source == Some(ProviderCookieSource::Manual) {
                vec![
                    crate::browser_cookies::resolve(
                        config.cookie_source.as_ref(),
                        config.cookie_header.as_deref(),
                        &["platform.parallel.ai"],
                        &[],
                        context.now.unix_timestamp(),
                    )
                    .map_err(|_| error("missingCredential", "Missing Parallel Cookie header."))?,
                ]
            } else {
                let home = dirs::home_dir()
                    .ok_or_else(|| error("missingCredential", "Home directory unavailable."))?;
                let discovery = crate::browser_cookies::discover(
                    &home,
                    &["platform.parallel.ai"],
                    &[],
                    context.now.unix_timestamp(),
                );
                for (_, failure) in discovery.failures {
                    log::debug!("Parallel browser import failed: {failure:?}");
                }
                discovery.sessions.into_iter().map(|s| s.header).collect()
            };
            let mut rejected = false;
            let mut selected = None;
            for header in headers {
                let response = request(
                    "https://platform.parallel.ai/api/rpc/billing/payments/refresh-balance",
                    &header,
                    true,
                )?;
                if matches!(response.status, 401 | 403 | 300..=399)
                    || (response.status == 200
                        && response.content_type.to_lowercase().contains("text/html"))
                {
                    rejected = true;
                    continue;
                }
                selected = Some(check(&response, id)?);
                break;
            }
            let data = selected.ok_or_else(|| {
                if rejected {
                    error(
                        "authenticationExpired",
                        "Parallel session expired. Sign in again or paste a fresh Cookie header.",
                    )
                } else {
                    error("missingCredential", "No Parallel browser session found.")
                }
            })?;
            sections.push(details(id, &data, "USD")?);
            identity["loginMethod"] = json!("Browser session");
        } else if id != ProviderId::Pi {
            let environment = match id {
                ProviderId::Poe => "POE_API_KEY",
                ProviderId::SailResearch => "SAIL_API_KEY",
                _ => "SILICONFLOW_API_KEY",
            };
            let clean = |s: &str| {
                let s = s.trim().trim_matches(['\'', '"']).trim();
                if s.is_empty() {
                    None
                } else {
                    Some(s.to_owned())
                }
            };
            let config = &context.provider_config;
            let credential = config
                .api_key
                .as_deref()
                .and_then(clean)
                .or_else(|| std::env::var(environment).ok().as_deref().and_then(clean))
                .ok_or_else(|| {
                    error(
                        "missingCredential",
                        format!("Set an API key in Settings or {environment}."),
                    )
                })?;
            let configured_origin = config
                .enterprise_host
                .clone()
                .or_else(|| std::env::var("SILICONFLOW_BASE_URL").ok())
                .filter(|s| !s.trim().is_empty());
            let base = if id == ProviderId::SiliconFlow {
                origin(
                    configured_origin
                        .as_deref()
                        .unwrap_or("https://api.siliconflow.cn"),
                )?
            } else {
                ""
            };
            let endpoint = match id {
                ProviderId::Poe => "https://api.poe.com/usage/current_balance".into(),
                ProviderId::SailResearch => {
                    "https://api.sailresearch.com/v2/usage/summary?range=30d".into()
                }
                _ => format!("{base}/v1/user/info"),
            };
            let data = check(&request(&endpoint, &credential, false)?, id)?;
            if id == ProviderId::Poe {
                if !data.is_object() {
                    return Err(parse_error());
                }
                let balance = optional_number(&data["current_point_balance"])?;
                let mut entries = Vec::new();
                let mut cursor: Option<String> = None;
                for _ in 0..5 {
                    let url = format!(
                        "https://api.poe.com/usage/points_history?limit=100{}",
                        cursor
                            .as_ref()
                            .map(|c| format!("&starting_after={}", urlencoding::encode(c)))
                            .unwrap_or_default()
                    );
                    let page = request(&url, &credential, false)
                        .and_then(|r| check(&r, id))
                        .and_then(|data| history_page(&data, &mut entries, context.now));
                    match page {
                        Ok(Some(next)) => cursor = Some(next),
                        Ok(None) => break,
                        Err(_) => {
                            log::debug!(
                                "Poe optional history unavailable; preserving collected entries."
                            );
                            break;
                        }
                    }
                }
                sections.push(poe_details(balance, &entries, context.now));
                if let Some(balance) = balance {
                    identity["loginMethod"] =
                        json!(format!("Balance: {} points", compact(balance)));
                }
            } else {
                sections.push(details(
                    id,
                    &data,
                    if base.ends_with(".com") { "USD" } else { "CNY" },
                )?);
                if id == ProviderId::SailResearch {
                    identity["loginMethod"] = json!("API key");
                }
            }
        }
        let provider = match id {
            ProviderId::Parallel => "parallel",
            ProviderId::Pi => "pi",
            ProviderId::Poe => "poe",
            ProviderId::SailResearch => "sailresearch",
            _ => "siliconflow",
        };
        let updated = context.now.format(&Rfc3339).map_err(|_| parse_error())?;
        serde_json::from_value(json!({"provider":provider,"source":if id == ProviderId::Pi { "local" } else if id == ProviderId::Parallel { "web" } else { "api" }, "usage":{"updatedAt":updated,"identity":identity,"details":sections,"dataConfidence":if id == ProviderId::Pi { "estimated" } else if id == ProviderId::Poe { "unknown" } else { "exact" }}})).map_err(|e| error("parseFailure",format!("Shared payload mapping failed: {e}")))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn balances_and_missing_fields() -> Result<(), ProviderErrorPayload> {
        let parallel = details(
            ProviderId::Parallel,
            &json!({"kind":"ok","data":{"balance":1234,"pendingDebitBalanceCents":50}}),
            "USD",
        )?;
        assert_eq!(parallel["rows"][0]["value"], "USD 12.34");
        assert_eq!(parallel["rows"].as_array().map(Vec::len), Some(2));
        assert!(
            details(
                ProviderId::Parallel,
                &json!({"kind":"ok","data":{"balance":"1234"}}),
                "USD"
            )
            .is_err()
        );
        let sail = json!({"object":"usage.summary","available":true,"has_metronome_customer":true,"balance_unavailable":true,"period_spend":120,"effective_range":"30d"});
        assert_eq!(
            details(ProviderId::SailResearch, &sail, "USD")?["rows"][0]["value"],
            "Unavailable"
        );
        assert!(details(ProviderId::SailResearch, &json!({}), "USD").is_err());
        for currency in ["USD", "CNY"] {
            let section = details(
                ProviderId::SiliconFlow,
                &json!({"code":20000,"status":true,"data":{"totalBalance":"12.50","balance":2,"status":"normal"}}),
                currency,
            )?;
            assert_eq!(section["rows"][0]["value"], format!("{currency} 12.50"));
        }
        assert!(
            details(
                ProviderId::SiliconFlow,
                &json!({"code":20000,"status":true,"data":{"totalBalance":" 12"}}),
                "USD"
            )
            .is_err()
        );
        assert!(details(ProviderId::SiliconFlow, &json!({"code":30014}), "USD").is_err());
        assert!(parallel.get("resetsAt").is_none());
        assert!(origin("https://evil.test").is_err());
        assert_eq!(
            origin("https://api.siliconflow.com/v1/")?,
            "https://api.siliconflow.com"
        );
        Ok(())
    }
    #[test]
    fn history_cutoffs_missing_balance_and_partial_failure() -> Result<(), ProviderErrorPayload> {
        let now = OffsetDateTime::from_unix_timestamp(1800000000).map_err(|_| parse_error())?;
        let mut entries = Vec::new();
        history_page(
            &json!({"data":[{"timestamp":1797408000,"points":"3","bot_name":"a"},{"timestamp":1797407999,"points":99},{"timestamp":1800000000,"points":2,"cost_usd":0.25}],"next_cursor":"next"}),
            &mut entries,
            now,
        )?;
        assert_eq!(entries.len(), 2);
        assert!(
            history_page(
                &json!({"data":[{"timestamp":1800000000,"points":"bad"}]}),
                &mut entries,
                now
            )
            .is_err()
        );
        assert_eq!(entries.len(), 2);
        let section = poe_details(None, &entries, now);
        assert_eq!(section["rows"][0]["label"], "Today");
        assert_eq!(section["rows"][2]["value"], "5 points");
        assert_eq!(optional_number(&Value::Null)?, None);
        assert!(optional_number(&json!(false)).is_err());
        assert_eq!(entry_date(&json!(1800000000000000_i64)), Some(now));
        Ok(())
    }
    #[test]
    fn http_errors_and_retry() {
        let response = Response {
            status: 429,
            content_type: String::new(),
            retry: Some("50".into()),
            body: String::new(),
        };
        assert_eq!(
            check(&response, ProviderId::Parallel)
                .err()
                .and_then(|e| e.retry_after_seconds),
            Some(10.0)
        );
        let malformed = Response {
            status: 200,
            content_type: String::new(),
            retry: None,
            body: "not JSON".into(),
        };
        assert!(check(&malformed, ProviderId::Poe).is_err());
        assert_eq!(providers().len(), 5);
    }
    #[test]
    fn detail_model_mapping_preserves_balance_and_confidence()
    -> Result<(), Box<dyn std::error::Error>> {
        let section = details(
            ProviderId::Parallel,
            &json!({"kind":"ok","data":{"balance":1200}}),
            "USD",
        )
        .map_err(|e| e.message)?;
        let payload: ProviderPayload = serde_json::from_value(
            json!({"provider":"parallel","source":"web","usage":{"updatedAt":"2026-01-01T00:00:00Z","details":[section],"dataConfidence":"exact"}}),
        )?;
        let value = serde_json::to_value(payload)?;
        assert_eq!(
            value["usage"]["details"][0]["rows"][0]["value"],
            "USD 12.00"
        );
        assert_eq!(value["usage"]["dataConfidence"], "exact");
        assert!(value["usage"]["primary"].is_null());
        let pi: ProviderPayload = serde_json::from_value(
            json!({"provider":"pi","source":"local","usage":{"updatedAt":"2026-01-01T00:00:00Z","details":[],"dataConfidence":"estimated"}}),
        )?;
        assert_eq!(
            serde_json::to_value(pi)?["usage"]["dataConfidence"],
            "estimated"
        );
        Ok(())
    }
}
