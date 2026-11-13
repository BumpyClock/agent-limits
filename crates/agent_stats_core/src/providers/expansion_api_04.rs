use super::{Provider, ProviderFetchContext};
use crate::{
    config::ProviderSourceMode,
    models::{ProviderErrorPayload, ProviderPayload},
    provider_metadata::ProviderId,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Result<T> = std::result::Result<T, ProviderErrorPayload>;

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::Fal,
        ProviderId::Fireworks,
        ProviderId::Flora,
        ProviderId::FutureAGI,
        ProviderId::GitKraken,
    ]
    .into_iter()
    .map(|id| Arc::new(ApiProvider(id)) as Arc<dyn Provider>)
    .collect()
}
struct ApiProvider(ProviderId);
fn failure(kind: &str, message: impl Into<String>) -> ProviderErrorPayload {
    ProviderErrorPayload {
        code: 1,
        kind: Some(kind.into()),
        message: message.into(),
        retry_after_seconds: None,
    }
}
fn malformed() -> ProviderErrorPayload {
    failure("parse-failure", "Unrecognized provider response")
}
fn setting(context: &ProviderFetchContext, key: &str) -> Option<String> {
    context
        .provider_config
        .plugin_settings
        .as_ref()
        .and_then(|values| values.get(key))
        .cloned()
        .or_else(|| {
            context
                .provider_config
                .plugin_secrets
                .as_ref()
                .and_then(|values| values.get(key))
                .cloned()
        })
        .filter(|value| !value.trim().is_empty())
        .or_else(|| std::env::var(key).ok())
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}
fn required(value: Option<String>, key: &str) -> Result<String> {
    value.ok_or_else(|| {
        failure(
            "missing-credential",
            format!("Set {key} in Settings or environment"),
        )
    })
}
fn number(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|number| number.is_finite())
        .ok_or_else(malformed)
}
fn amount(value: &Value) -> Result<f64> {
    let value = number(value)?;
    if !(0.0..=9007199254740991.0).contains(&value) {
        return Err(malformed());
    }
    Ok(value)
}
fn date(value: &Value) -> Result<OffsetDateTime> {
    let text = value.as_str().ok_or_else(malformed)?;
    let text = if text.len() == 10 {
        format!("{text}T00:00:00Z")
    } else {
        text.into()
    };
    OffsetDateTime::parse(&text, &Rfc3339).map_err(|_| malformed())
}
fn row(label: &str, value: impl Into<String>, secondary: Option<&str>) -> Value {
    json!({"label":label,"value":value.into(),"secondaryValue":secondary})
}
fn money(value: f64, currency: &str) -> String {
    format!("{currency} {value:.2}")
}
fn currency(value: &Value) -> &str {
    value
        .as_str()
        .filter(|text| text.len() == 3 && text.bytes().all(|byte| byte.is_ascii_uppercase()))
        .unwrap_or("USD")
}
fn window(used: f64, limit: f64, minutes: Option<i64>, reset: Option<OffsetDateTime>) -> Value {
    if limit <= 0.0 {
        return Value::Null;
    }
    json!({"usedPercent":(used/limit*100.0).clamp(0.0,100.0),"windowMinutes":minutes,"resetsAt":reset.and_then(|date| date.format(&Rfc3339).ok()),"resetDescription":null})
}
fn http(url: &str, headers: &[(String, String)], fireworks: bool) -> Result<(u16, Value)> {
    let mut request = ureq::get(url).timeout(Duration::from_secs(15));
    for (key, value) in headers {
        request = request.set(key, value);
    }
    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(error) => return Err(failure("provider-unavailable", error.to_string())),
    };
    let status = response.status();
    if fireworks && status == 404 {
        return Ok((status, Value::Null));
    }
    if status != 200 {
        let kind = match status {
            401 => "authentication-expired",
            403 if fireworks => "authentication-expired",
            403 => "permission-denied",
            429 => "rate-limited",
            500..=599 if !fireworks => "provider-unavailable",
            _ => "api-failure",
        };
        let mut error = failure(kind, format!("Provider returned HTTP {status}"));
        if status == 429 && !fireworks {
            error.retry_after_seconds = Some(
                response
                    .header("retry-after")
                    .and_then(|value| value.parse::<f64>().ok())
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or(1.0)
                    .min(10.0),
            );
        }
        return Err(error);
    }
    let body = response
        .into_string()
        .map_err(|error| failure("parse-failure", error.to_string()))?;
    Ok((
        status,
        serde_json::from_str(&body).map_err(|_| malformed())?,
    ))
}
impl Provider for ApiProvider {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::Fal => "fal",
            ProviderId::Fireworks => "Fireworks",
            ProviderId::Flora => "FLORA",
            ProviderId::FutureAGI => "Future AGI",
            _ => "GitKraken AI",
        }
    }
    fn fetch(&self, context: &ProviderFetchContext) -> Result<ProviderPayload> {
        if !matches!(
            context.source_mode(),
            ProviderSourceMode::Auto | ProviderSourceMode::Api
        ) {
            return Err(failure("provider", "Only Auto/Api sources supported"));
        }
        let key_name = match self.0 {
            ProviderId::Fal => "FAL_KEY",
            ProviderId::Fireworks => "FIREWORKS_API_KEY",
            ProviderId::Flora => "FLORA_API_KEY",
            ProviderId::FutureAGI => "FI_API_KEY",
            _ => "GITKRAKEN_API_TOKEN",
        };
        let token = required(
            context
                .provider_config
                .api_key
                .clone()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    if self.0 == ProviderId::Fireworks {
                        setting(context, "CODEXBAR_FIREWORKS_API_KEY")
                    } else {
                        None
                    }
                })
                .or_else(|| setting(context, key_name))
                .or_else(|| {
                    if self.0 == ProviderId::Fireworks {
                        setting(context, "FIREWORKS_KEY")
                    } else {
                        None
                    }
                }),
            key_name,
        )?;
        let token = token.trim();
        let mut headers = vec![("Accept".into(), "application/json".into())];
        headers.push(if self.0 == ProviderId::FutureAGI {
            ("X-Api-Key".into(), token.into())
        } else {
            (
                "Authorization".into(),
                format!(
                    "{} {token}",
                    if self.0 == ProviderId::Fal {
                        "Key"
                    } else {
                        "Bearer"
                    }
                ),
            )
        });
        let url = match self.0 {
            ProviderId::Fal => "https://api.fal.ai/v1/account/billing?expand=credits".into(),
            ProviderId::Fireworks => return fireworks(context, &headers),
            ProviderId::Flora => {
                let workspace = required(
                    context
                        .provider_config
                        .workspace_id
                        .clone()
                        .or_else(|| setting(context, "FLORA_WORKSPACE_ID")),
                    "FLORA_WORKSPACE_ID",
                )?;
                if !workspace.strip_prefix("ws_").is_some_and(|suffix| {
                    !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
                }) {
                    return Err(failure("missing-credential", "Invalid FLORA workspace ID"));
                }
                let now = context.now.to_offset(time::UtcOffset::UTC);
                format!(
                    "https://app.flora.ai/api/v1/workspaces/{workspace}/usage?start_date={:04}-{:02}-01&end_date={:04}-{:02}-{:02}",
                    now.year(),
                    u8::from(now.month()),
                    now.year(),
                    u8::from(now.month()),
                    now.day()
                )
            }
            ProviderId::FutureAGI => {
                headers.push((
                    "X-Secret-Key".into(),
                    required(setting(context, "FI_SECRET_KEY"), "FI_SECRET_KEY")?,
                ));
                "https://api.futureagi.com/usage/v2/usage-overview/".into()
            }
            _ => {
                if token.len() > 16384 || !token.bytes().all(|byte| (33..=126).contains(&byte)) {
                    return Err(failure("authentication-expired", "Invalid GitKraken token"));
                }
                headers.extend([
                    ("Client-Name".into(), "CodexBar".into()),
                    ("User-Agent".into(), "CodexBar".into()),
                    (
                        "Client-Version".into(),
                        setting(context, "CLIENT_VERSION").unwrap_or("0.0.0".into()),
                    ),
                ]);
                if let Some(organization) = context
                    .provider_config
                    .workspace_id
                    .clone()
                    .or_else(|| setting(context, "GITKRAKEN_ORG_ID"))
                {
                    if organization.len() > 256
                        || !organization.bytes().all(|byte| (33..=126).contains(&byte))
                    {
                        return Err(failure("permission-denied", "Invalid organization ID"));
                    }
                    headers.push(("gk-org-id".into(), organization));
                }
                "https://api.gitkraken.dev/v1/ai-tasks/usage".into()
            }
        };
        let (_, body) = http(&url, &headers, false)?;
        payload(self.0, context.now, parse(self.0, &body)?, "api".into())
    }
}
fn payload(
    id: ProviderId,
    now: OffsetDateTime,
    mut usage: Value,
    source: String,
) -> Result<ProviderPayload> {
    usage["updatedAt"] = json!(now.format(&Rfc3339).map_err(|_| malformed())?);
    usage["dataConfidence"] = json!("exact");
    if usage["providerCost"].is_object() {
        usage["providerCost"]["updatedAt"] = usage["updatedAt"].clone();
    }
    usage["identity"]["providerID"] = json!(id.to_string());
    serde_json::from_value(json!({"provider":id.to_string(),"source":source,"usage":usage}))
        .map_err(|error| failure("parse-failure", format!("Shared model conversion: {error}")))
}
fn parse(id: ProviderId, body: &Value) -> Result<Value> {
    let mut usage = json!({"identity":{},"details":[]});
    match id {
        ProviderId::Fal => {
            let credits = body
                .get("credits")
                .filter(|value| value.is_object())
                .ok_or_else(|| {
                    failure("provider-unavailable", "fal did not return credit balance")
                })?;
            let balance = if let Some(text) = credits["current_balance"].as_str() {
                let text = text.trim();
                let digits = text.strip_prefix('-').unwrap_or(text);
                let mut parts = digits.split('.');
                if !parts.next().is_some_and(|part| {
                    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                }) || parts.next().is_some_and(|part| {
                    part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit())
                }) || parts.next().is_some()
                {
                    return Err(malformed());
                }
                text.parse::<f64>().map_err(|_| malformed())?
            } else {
                number(&credits["current_balance"])?
            };
            if !balance.is_finite() {
                return Err(malformed());
            }
            usage["details"] = json!([{"title":"Account balance","rows":[row("Credit balance",money(balance,currency(&credits["currency"])),None)]}]);
            usage["identity"] = json!({"loginMethod":"API key","accountOrganization":body["username"].as_str().map(str::trim).filter(|text|!text.is_empty())});
        }
        ProviderId::Flora => {
            let code = currency(&body["currency"]);
            let balance = number(&body["available_cost"])?;
            let scope = body["balance_scope"].as_str();
            let mut rows = vec![row(
                "Available",
                money(balance, code),
                match scope {
                    Some("workspace") => Some("Workspace pool"),
                    Some("caller") => Some("Your allowance"),
                    _ => None,
                },
            )];
            if scope == Some("caller")
                && let Ok(limit) = number(&body["member_limit"]["limit_cost"])
            {
                rows.push(row(
                    "Member limit",
                    money(limit, code),
                    match body["member_limit"]["period"].as_str() {
                        Some("month") => Some("Monthly"),
                        Some("all_time") => Some("All time"),
                        _ => None,
                    },
                ));
            }
            let spend = &body["spend"];
            match spend["status"].as_str() {
                Some("available") => {
                    rows.push(row(
                        "Spent this month",
                        money(number(&spend["total_cost"])?, code),
                        None,
                    ));
                    if let Some(runs) = spend["classified_runs"].as_u64() {
                        rows.push(row("Runs this month", runs.to_string(), None));
                    }
                }
                Some("unavailable") => rows.push(row(
                    "Spent this month",
                    "Unavailable",
                    Some(match spend["reason"].as_str() {
                        Some("entitlement_missing") => "Plan has no usage reporting",
                        Some("permission_missing") => "Needs billing permission",
                        Some("summary_unavailable") => "Totals not computed; try again",
                        _ => "Not reported",
                    }),
                )),
                _ => {}
            }
            usage["details"] = json!([{"title":"Workspace balance","rows":rows}]);
            usage["identity"]["loginMethod"] = json!("API key");
        }
        ProviderId::FutureAGI => {
            if body["status"] != true {
                return Err(malformed());
            }
            let data = &body["result"];
            let start = date(&data["billing_period_start"])?;
            let end = date(&data["billing_period_end"])?;
            let dimensions = data["dimensions"].as_array().ok_or_else(malformed)?;
            if end <= start || dimensions.is_empty() || dimensions.len() > 16 {
                return Err(malformed());
            }
            let mut keys = BTreeSet::new();
            let mut rows = vec![];
            for meter in dimensions {
                let key = meter["key"].as_str().ok_or_else(malformed)?;
                if !keys.insert(key) {
                    return Err(malformed());
                }
                let label = meter["display_name"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(malformed)?;
                let unit = meter["display_unit"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(malformed)?;
                let used = amount(&meter["current_usage"])?;
                let limit = amount(&meter["free_allowance"])?;
                let mut rate = window(
                    used,
                    limit,
                    Some(((end - start).as_seconds_f64() / 60.0).round() as i64),
                    Some(end),
                );
                if rate.is_object() {
                    rate["quotaLimit"] = json!(limit);
                    rate["quotaUnit"] = json!(unit);
                }
                match key {
                    "ai_credits" => usage["primary"] = rate,
                    "gateway_requests" => usage["secondary"] = rate,
                    _ => {}
                }
                rows.push(row(label, format!("{used} / {limit} {unit}"), None));
            }
            usage["details"] = json!([{"title":"Used / free allowance","rows":rows},{"title":"Billing period","rows":[row("Estimated usage cost",money(amount(&data["total_estimated_cost"])?,"USD"),None)]}]);
            usage["identity"]["loginMethod"] = json!(data["plan_display_name"].as_str());
        }
        ProviderId::GitKraken => {
            if !body["error"].is_null() {
                return Err(malformed());
            }
            let data = &body["data"];
            let personal = quota(data).ok_or_else(malformed)?;
            if !data["resetsOn"]
                .as_str()
                .is_some_and(|text| text.contains('T'))
            {
                return Err(malformed());
            }
            let reset = date(&data["resetsOn"])?;
            let pool = quota(&data["organization"]);
            let describe = |(used, limit): (f64, f64)| {
                if limit <= 0.0 {
                    format!(
                        "{used} credits used · {}",
                        if limit == -1.0 {
                            "Unlimited"
                        } else {
                            "No allowance"
                        }
                    )
                } else {
                    format!("{used} / {limit} credits used")
                }
            };
            let mut rows = vec![row("Personal", describe(personal), None)];
            usage["primary"] = window(personal.0, personal.1, Some(10080), Some(reset));
            if let Some(pool) = pool {
                rows.push(row("Shared pool", describe(pool), None));
                usage["secondary"] = window(pool.0, pool.1, Some(10080), Some(reset));
                if let Ok(shared) = number(&data["sharedUsed"])
                    && shared >= 0.0
                    && shared <= pool.0
                {
                    rows.push(row("Your shared usage", format!("{shared} credits"), None));
                    rows.push(row(
                        "Rest of organization",
                        format!("{} credits", pool.0 - shared),
                        None,
                    ));
                }
            }
            if personal.1 <= 0.0 && pool.is_none_or(|pool| pool.1 <= 0.0) {
                rows.push(row(
                    "Reset",
                    reset.format(&Rfc3339).map_err(|_| malformed())?,
                    None,
                ));
            }
            usage["details"] = json!([{"title":"Weekly usage","rows":rows}]);
            usage["identity"]["loginMethod"] = json!("API");
        }
        _ => return Err(malformed()),
    }
    Ok(usage)
}
fn quota(value: &Value) -> Option<(f64, f64)> {
    let used = number(&value["used"]).ok()?;
    let limit = number(&value["limit"]).ok()?;
    if used < 0.0
        || (limit < 0.0 && limit != -1.0)
        || (limit > 0.0 && !(used / limit * 100.0).is_finite())
    {
        None
    } else {
        Some((used, limit))
    }
}
fn valid_slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value != "."
        && value != ".."
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}
fn fireworks(
    context: &ProviderFetchContext,
    headers: &[(String, String)],
) -> Result<ProviderPayload> {
    let configured = context
        .provider_config
        .extra
        .get("accountSlug")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or_else(|| setting(context, "CODEXBAR_FIREWORKS_ACCOUNT_SLUG"))
        .or_else(|| setting(context, "ACCOUNT_SLUG"))
        .or_else(|| setting(context, "FIREWORKS_ACCOUNT_SLUG"))
        .unwrap_or_default();
    if !configured.is_empty() && !valid_slug(&configured) {
        return Err(failure("api-failure", "Invalid Fireworks account slug"));
    }
    let accounts = || -> Result<Vec<String>> {
        let mut accounts = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let mut token = String::new();
        for _ in 0..100 {
            let url = format!(
                "https://api.fireworks.ai/v1/accounts{}",
                if token.is_empty() {
                    String::new()
                } else {
                    format!("?pageToken={}", urlencoding::encode(&token))
                }
            );
            let (status, body) = http(&url, headers, true)?;
            if status != 200 {
                return Err(failure("api-failure", "Accounts not found"));
            }
            if !body.is_object() {
                return Err(malformed());
            }
            if !body["accounts"].is_null() {
                for account in body["accounts"].as_array().ok_or_else(malformed)? {
                    if !account.is_object() {
                        return Err(malformed());
                    }
                    for key in ["accountId", "id", "name"] {
                        if !account[key].is_null() && !account[key].is_string() {
                            return Err(malformed());
                        }
                    }
                    if let Some(name) = ["accountId", "id", "name"].iter().find_map(|key| {
                        account[*key]
                            .as_str()
                            .filter(|text| !text.trim().is_empty())
                    }) && let Some(slug) = name.trim().split('/').rfind(|part| !part.is_empty())
                        && valid_slug(slug)
                    {
                        accounts.insert(slug.to_owned());
                    }
                }
            }
            token = match &body["nextPageToken"] {
                Value::Null => String::new(),
                Value::String(text) => text.trim().into(),
                _ => return Err(malformed()),
            };
            if token.is_empty() {
                return Ok(accounts.into_iter().collect());
            }
            if !seen.insert(token.clone()) {
                return Err(malformed());
            }
        }
        Err(failure(
            "parse-failure",
            "Accounts pagination exceeded 100 pages",
        ))
    };
    let choose = |values: Vec<String>| -> Result<String> {
        if values.len() != 1 {
            return Err(failure(
                "api-failure",
                format!(
                    "Expected one Fireworks account; configure account slug. Found {}",
                    values.join(", ")
                ),
            ));
        }
        values.into_iter().next().ok_or_else(malformed)
    };
    let mut slug = if configured.is_empty() {
        choose(accounts()?)?
    } else {
        configured.clone()
    };
    let summary = |slug: &str| -> Result<Option<Value>> {
        let end = context.now.replace_nanosecond(0).map_err(|_| malformed())?;
        let start = end - time::Duration::days(30);
        let url = format!(
            "https://api.fireworks.ai/v1/accounts/{slug}/billing/summary?startTime={}&endTime={}",
            urlencoding::encode(&start.format(&Rfc3339).map_err(|_| malformed())?),
            urlencoding::encode(&end.format(&Rfc3339).map_err(|_| malformed())?)
        );
        let (status, body) = http(&url, headers, true)?;
        if status == 404 {
            return Ok(None);
        }
        Ok(Some(parse_fireworks(&body)?))
    };
    let mut usage = summary(&slug)?;
    if usage.is_none() && !configured.is_empty() {
        slug = choose(accounts()?)?;
        usage = summary(&slug)?;
    } else if usage
        .as_ref()
        .is_some_and(|value| value["providerCost"].is_null())
        && !configured.is_empty()
        && !accounts()?.contains(&slug)
    {
        return Err(failure("api-failure", "Configured account not found"));
    }
    payload(
        ProviderId::Fireworks,
        context.now,
        usage.ok_or_else(|| failure("api-failure", "Fireworks billing API returned HTTP 404"))?,
        format!(
            "api · {slug}{}",
            if slug != configured {
                " (auto-discovered)"
            } else {
                ""
            }
        ),
    )
}
fn parse_fireworks(body: &Value) -> Result<Value> {
    use bigdecimal::{BigDecimal, ToPrimitive};
    use std::str::FromStr;
    if !body.is_object() {
        return Err(malformed());
    }
    let mut total = BigDecimal::from(0);
    let mut currency: Option<String> = None;
    if !body["lineItems"].is_null() {
        for item in body["lineItems"].as_array().ok_or_else(malformed)? {
            if !item.is_object() {
                return Err(malformed());
            }
            let cost = &item["totalCost"];
            if cost.is_null() {
                continue;
            }
            if !cost.is_object()
                || (!cost["units"].is_null() && !cost["units"].is_string())
                || (!cost["nanos"].is_null() && cost["nanos"].as_i64().is_none())
                || (!cost["currencyCode"].is_null() && !cost["currencyCode"].is_string())
            {
                return Err(malformed());
            }
            let (Some(units), Some(nanos), Some(code)) = (
                cost["units"].as_str(),
                cost["nanos"].as_i64(),
                cost["currencyCode"].as_str(),
            ) else {
                continue;
            };
            if nanos.unsigned_abs() > 9007199254740991 {
                return Err(malformed());
            }
            if units.trim().is_empty() || code.trim().is_empty() {
                continue;
            }
            let Ok(units) = BigDecimal::from_str(units.trim()) else {
                continue;
            };
            let code = code.trim();
            if currency.is_none() {
                currency = Some(code.into());
            }
            if currency.as_deref() == Some(code) {
                total += units + BigDecimal::new(nanos.into(), 9);
            }
        }
    }
    let mut usage = json!({"identity":{},"details":[]});
    if let Some(code) = currency {
        let used = total
            .to_f64()
            .filter(|value| value.is_finite())
            .ok_or_else(malformed)?;
        usage["providerCost"] = json!({"used":used,"limit":0.0,"currencyCode":code,"period":"Last 30 days","updatedAt":"1970-01-01T00:00:00Z"});
    }
    Ok(usage)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn balances() {
        let valid =
            json!({"credits":{"current_balance":"-1.25","currency":"EUR"},"username":" owner "});
        assert!(parse(ProviderId::Fal, &valid).is_ok());
        assert!(parse(ProviderId::Fal, &json!({})).is_err());
        assert!(
            parse(
                ProviderId::Fal,
                &json!({"credits":{"current_balance":"1e2"}})
            )
            .is_err()
        );
        assert!(parse(ProviderId::Flora,&json!({"available_cost":20,"spend":{"status":"unavailable","reason":"permission_missing"}})).is_ok());
        assert!(parse(ProviderId::Flora, &json!({"available_cost":"20"})).is_err());
    }
    #[test]
    fn gitkraken_reset() {
        let body = json!({"data":{"used":25,"limit":100,"resetsOn":"2026-12-01T00:00:00Z","organization":{"used":50,"limit":200},"sharedUsed":20}});
        let usage = parse(ProviderId::GitKraken, &body).expect("valid");
        assert_eq!(usage["primary"]["usedPercent"].as_f64(), Some(25.0));
        assert_eq!(usage["secondary"]["usedPercent"].as_f64(), Some(25.0));
        assert!(
            parse(
                ProviderId::GitKraken,
                &json!({"error":"denied","data":body["data"]})
            )
            .is_err()
        );
        assert!(
            parse(
                ProviderId::GitKraken,
                &json!({"data":{"used":0,"limit":1,"resetsOn":"bad"}})
            )
            .is_err()
        );
    }
    #[test]
    fn future_reset() {
        let body = json!({"status":true,"result":{"billing_period_start":"2026-11-01","billing_period_end":"2026-12-01","dimensions":[{"key":"ai_credits","display_name":"Credits","display_unit":"credits","current_usage":10,"free_allowance":20}],"total_estimated_cost":1}});
        let usage = parse(ProviderId::FutureAGI, &body).expect("valid");
        assert_eq!(usage["primary"]["usedPercent"].as_f64(), Some(50.0));
        assert_eq!(usage["primary"]["windowMinutes"], 43200);
        assert!(parse(ProviderId::FutureAGI, &json!({"status":false})).is_err());
    }
    #[test]
    fn fireworks_money() {
        let body = json!({"lineItems":[{"totalCost":{"units":"1","nanos":250000000,"currencyCode":"USD"}},{"totalCost":{"units":"2","nanos":500000000,"currencyCode":"USD"}}]});
        assert_eq!(
            parse_fireworks(&body).expect("valid")["providerCost"]["used"],
            3.75
        );
        assert!(parse_fireworks(&json!({"lineItems":"bad"})).is_err());
        assert!(parse_fireworks(&json!({})).expect("empty")["providerCost"].is_null());
    }
}
