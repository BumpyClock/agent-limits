use super::{Provider, ProviderFetchContext};
use crate::{
    config::{ProviderCookieSource, ProviderSourceMode},
    models::{ProviderErrorPayload, ProviderPayload},
    provider_metadata::ProviderId,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Result<T> = std::result::Result<T, ProviderErrorPayload>;

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::Chatbox,
        ProviderId::Chutes,
        ProviderId::ClaudePlatform,
        ProviderId::ClawRouter,
        ProviderId::Codebuff,
    ]
    .into_iter()
    .map(|id| Arc::new(ApiProvider(id)) as Arc<dyn Provider>)
    .collect()
}
struct ApiProvider(ProviderId);
fn failure(kind: &str, message: impl Into<String>) -> ProviderErrorPayload {
    ProviderErrorPayload {
        code: 1,
        kind: Some(kind.to_owned()),
        message: message.into(),
        retry_after_seconds: None,
    }
}
fn invalid() -> ProviderErrorPayload {
    failure("parse", "Unrecognized provider response")
}
fn number(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|number| number.is_finite())
}
fn integer(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|n| n.fract() == 0.0 && n.abs() <= 9007199254740991.0)
        .ok_or_else(invalid)
}
fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}
fn date(value: &Value) -> Option<OffsetDateTime> {
    text(value)
        .and_then(|s| OffsetDateTime::parse(s, &Rfc3339).ok())
        .or_else(|| {
            let n = number(value)?;
            OffsetDateTime::from_unix_timestamp(
                if n > 10_000_000_000.0 { n / 1000.0 } else { n } as i64
            )
            .ok()
        })
}
fn timestamp(date: Option<OffsetDateTime>) -> Value {
    date.and_then(|d| d.format(&Rfc3339).ok())
        .map_or(Value::Null, Value::String)
}
fn window(used: f64, limit: f64, reset: Option<OffsetDateTime>) -> Value {
    json!({"usedPercent":(used / limit * 100.0).clamp(0.0,100.0),"resetsAt":timestamp(reset)})
}
fn setting(context: &ProviderFetchContext, key: &str, secret: bool) -> Option<String> {
    let config = &context.provider_config;
    let map = if secret {
        &config.plugin_secrets
    } else {
        &config.plugin_settings
    };
    map.as_ref()
        .and_then(|m| m.get(key))
        .cloned()
        .or_else(|| std::env::var(key).ok())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_owned())
}
fn key(context: &ProviderFetchContext, name: &str) -> Result<String> {
    context
        .provider_config
        .api_key
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_owned())
        .or_else(|| setting(context, name, true))
        .ok_or_else(|| failure("missingCredential", format!("Configure {name}")))
}
fn base(raw: Option<String>, fallback: &str) -> Result<String> {
    let raw = raw.unwrap_or_else(|| fallback.to_owned());
    let raw = if raw.contains("://") {
        raw
    } else {
        format!("https://{raw}")
    };
    if !raw.starts_with("https://")
        || raw
            .trim_start_matches("https://")
            .split('/')
            .next()
            .is_none_or(|host| host.is_empty() || host.contains('@'))
    {
        return Err(failure(
            "configuration",
            "Endpoint must use HTTPS without embedded credentials",
        ));
    }
    Ok(raw.trim_end_matches('/').to_owned())
}
fn request(url: &str, header: (&str, &str), body: Option<Value>, timeout: u64) -> Result<Value> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(timeout))
        .redirects(0)
        .build();
    let request = agent
        .request(if body.is_some() { "POST" } else { "GET" }, url)
        .set(header.0, header.1)
        .set("Accept", "application/json")
        .set("Cache-Control", "no-store");
    let response = match body {
        Some(body) => request
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
        None => request.call(),
    };
    match response {
        Ok(response) => {
            let body = response
                .into_string()
                .map_err(|_| failure("network", "Could not read response"))?;
            serde_json::from_str(&body).map_err(|_| invalid())
        }
        Err(ureq::Error::Status(status, response)) => {
            let kind = match status {
                401 => "authenticationExpired",
                403 => "permissionDenied",
                429 => "rateLimited",
                500..=599 => "providerUnavailable",
                _ => "apiFailure",
            };
            let retry = response
                .header("retry-after")
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n >= 0.0);
            Err(ProviderErrorPayload {
                code: i32::from(status),
                kind: Some(kind.to_owned()),
                message: format!("Provider returned HTTP {status}"),
                retry_after_seconds: retry,
            })
        }
        Err(_) => Err(failure("network", "Provider request failed")),
    }
}

impl Provider for ApiProvider {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::Chatbox => "Chatbox AI",
            ProviderId::Chutes => "Chutes",
            ProviderId::ClaudePlatform => "Claude Platform",
            ProviderId::ClawRouter => "ClawRouter",
            _ => "Codebuff",
        }
    }
    fn fetch(&self, context: &ProviderFetchContext) -> Result<ProviderPayload> {
        let web = self.0 == ProviderId::ClaudePlatform;
        if !matches!(context.source_mode(), ProviderSourceMode::Auto)
            && context.source_mode()
                != if web {
                    ProviderSourceMode::Web
                } else {
                    ProviderSourceMode::Api
                }
        {
            return Err(failure("configuration", "Unsupported source mode"));
        }
        let mut usage = match self.0 {
            ProviderId::Chatbox => {
                let token = key(context, "CHATBOX_LICENSE_KEY")?;
                if token.len() > 4096 || token.chars().any(|c| c.is_whitespace() || c.is_control())
                {
                    return Err(failure(
                        "authenticationExpired",
                        "Invalid Chatbox license key",
                    ));
                }
                chatbox(
                    &request(
                        "https://api.chatboxai.app/api/license/detail/realtime",
                        ("Authorization", &token),
                        None,
                        15,
                    )?,
                    context.now,
                )?
            }
            ProviderId::Chutes => fetch_chutes(context)?,
            ProviderId::ClaudePlatform => fetch_platform(context)?,
            ProviderId::ClawRouter => {
                let token = format!("Bearer {}", key(context, "CLAWROUTER_API_KEY")?);
                let mut endpoint = base(
                    context
                        .provider_config
                        .enterprise_host
                        .clone()
                        .or_else(|| setting(context, "CLAWROUTER_BASE_URL", false)),
                    "https://clawrouter.openclaw.ai",
                )?;
                if !endpoint.ends_with("/v1") {
                    endpoint.push_str("/v1");
                }
                clawrouter(&request(
                    &format!("{endpoint}/usage"),
                    ("Authorization", &token),
                    None,
                    15,
                )?)?
            }
            ProviderId::Codebuff => fetch_codebuff(context)?,
            _ => unreachable!("factory contains only supported providers"),
        };
        usage["updatedAt"] = timestamp(Some(context.now));
        if usage["providerCost"].is_object() {
            usage["providerCost"]["updatedAt"] = timestamp(Some(context.now));
        }
        if usage.get("details").is_none() {
            usage["details"] = json!([]);
        }
        if usage.get("dataConfidence").is_none() {
            usage["dataConfidence"] = json!("exact");
        }
        serde_json::from_value(json!({"provider":self.0.to_string(),"source":if web {"web"} else {"api"},"usage":usage}))
            .map_err(|error| failure("model",format!("Shared result schema mismatch: {error}")))
    }
}
fn pool(value: &Value, used: &str, limit: &str) -> Result<Option<(f64, f64)>> {
    let read = |v: &Value| -> Result<Option<f64>> {
        if v.is_null() {
            Ok(None)
        } else {
            let n = integer(v)?;
            if n < 0.0 { Err(invalid()) } else { Ok(Some(n)) }
        }
    };
    Ok(read(&value[used])?.zip(read(&value[limit])?))
}
fn chatbox(value: &Value, now: OffsetDateTime) -> Result<Value> {
    if !value["error"].is_null() && value["error"] != false {
        return Err(invalid());
    }
    let data = &value["data"];
    if !data.is_object() {
        return Err(invalid());
    }
    let mut plan = None;
    let mut rewards = None;
    if !data["unified_token_usage_details"].is_null() {
        let details = data["unified_token_usage_details"]
            .as_array()
            .ok_or_else(invalid)?;
        if details.len() > 100 {
            return Err(invalid());
        }
        for item in details {
            let kind = item["type"].as_str().ok_or_else(invalid)?;
            let amounts = pool(item, "token_usage", "token_limit")?;
            if kind == "plan" {
                if plan.is_some() {
                    return Err(invalid());
                }
                plan = amounts;
            } else if date(&item["expires_at"]).is_none_or(|d| d > now)
                && let Some((used, limit)) = amounts
            {
                let (old_used, old_limit) = rewards.unwrap_or((0.0, 0.0));
                if old_used + used > 9007199254740991.0 || old_limit + limit > 9007199254740991.0 {
                    return Err(invalid());
                }
                rewards = Some((old_used + used, old_limit + limit));
            }
        }
    }
    let total = pool(data, "unified_token_usage", "unified_token_limit")?;
    if !data["aggregated_reward_details"].is_null() {
        if !data["aggregated_reward_details"].is_object() {
            return Err(invalid());
        }
        rewards = pool(
            &data["aggregated_reward_details"],
            "token_usage",
            "token_limit",
        )?;
    }
    let expansion = pool(data, "expansion_pack_usage", "expansion_pack_limit")?;
    let images = pool(data, "image_used_count", "image_total_quota")?;
    if [plan, total, rewards, expansion, images]
        .iter()
        .all(Option::is_none)
    {
        return Err(invalid());
    }
    let expires = date(&data["token_expire_time"]).or_else(|| date(&data["expires_at"]));
    let active =
        text(&data["status"]).is_none_or(|s| s == "active") && expires.is_none_or(|d| d > now);
    let reset = date(&data["token_next_refresh_time"])
        .filter(|d| *d > now && expires.is_none_or(|e| *d < e));
    let mut rows = Vec::new();
    for (label, amounts) in [
        (
            if plan.is_some() { "Plan" } else { "Quota" },
            plan.or(total),
        ),
        ("Credits", rewards),
        ("Top-up credits", expansion),
        ("Image Generation", images),
    ] {
        if let Some((used, limit)) = amounts
            && (used != 0.0 || limit != 0.0)
        {
            rows.push(json!({"label":label,"value":format!("{} / {}",(limit-used).max(0.0),limit),"usageValue":used}));
        }
    }
    if let Some(expires) = expires {
        rows.push(json!({"label":"Subscription expiry","value":format!("{} (UTC)",expires)}));
    }
    if rows.is_empty() {
        rows.push(json!({"label":"Quota","value":"0 / 0","usageValue":0}));
    }
    Ok(
        json!({"primary":plan.filter(|(_,limit)| active && *limit>0.0).map(|(u,l)|window(u,l,reset)),"secondary":expansion.filter(|(_,l)|*l>0.0).map(|(u,l)|window(u,l,None)),"identity":{"loginMethod":text(&data["name"])},"subscriptionExpiresAt":timestamp(expires),"details":[{"title":"Remaining","rows":rows}]}),
    )
}
fn clawrouter(value: &Value) -> Result<Value> {
    let budget = &value["budget"];
    let summary = &value["usage"]["summary"];
    let configured = budget["configured"].as_bool().ok_or_else(invalid)?;
    let ledger = budget["ledger"].as_str().ok_or_else(invalid)?;
    let providers = value["usage"]["providers"].as_array().ok_or_else(invalid)?;
    for field in [
        "requestCount",
        "successCount",
        "errorCount",
        "inputTokens",
        "outputTokens",
        "totalTokens",
        "actualCostMicros",
    ] {
        integer(&summary[field])?;
    }
    let mut provider_rows = Vec::new();
    let mut points = Vec::new();
    let mut ordered = providers.iter().collect::<Vec<_>>();
    ordered.sort_by(|a, b| {
        number(&b["actualCostMicros"])
            .partial_cmp(&number(&a["actualCostMicros"]))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                number(&b["requestCount"])
                    .partial_cmp(&number(&a["requestCount"]))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| text(&a["provider"]).cmp(&text(&b["provider"])))
    });
    for provider in ordered {
        let name = provider["provider"].as_str().ok_or_else(invalid)?;
        for field in [
            "requestCount",
            "successCount",
            "errorCount",
            "totalTokens",
            "actualCostMicros",
        ] {
            integer(&provider[field])?;
        }
        points.push(json!({"label":if name.trim().is_empty(){"Unknown"}else{name.trim()},"value":integer(&provider["actualCostMicros"])?/1e6}));
        provider_rows.push(json!({"label":name,"value":format!("{} requests",provider["requestCount"]),"secondaryValue":format!("${:.6} · {} tokens",integer(&provider["actualCostMicros"])?/1e6,provider["totalTokens"])}));
    }
    provider_rows.truncate(20);
    if points.len() > 119 {
        let other = points
            .iter()
            .skip(119)
            .filter_map(|p| number(&p["value"]))
            .sum::<f64>();
        points.truncate(119);
        points.push(json!({"label":"Other","value":other}));
    }
    let micros = |field: &str| -> Result<Option<f64>> {
        if budget[field].is_null() {
            Ok(None)
        } else {
            Ok(Some(integer(&budget[field])? / 1e6))
        }
    };
    let limit = micros("limitMicros")?;
    let spent = micros("spentMicros")?;
    let remaining = micros("remainingMicros")?;
    let reset = text(&budget["windowKey"]).and_then(|s| {
        let suffix = s.get(s.len().checked_sub(7)?..)?;
        let (year, month) = suffix.split_once('-')?;
        let year = year.parse::<i32>().ok()?;
        let month = month.parse::<u8>().ok()?;
        let (year, month) = if month == 12 {
            (year + 1, 1)
        } else {
            (year, month + 1)
        };
        OffsetDateTime::parse(&format!("{year:04}-{month:02}-01T00:00:00Z"), &Rfc3339).ok()
    });
    let mut rows = vec![
        json!({"label":"Requests","value":summary["requestCount"].to_string(),"secondaryValue":format!("{} succeeded · {} failed",summary["successCount"],summary["errorCount"])}),
        json!({"label":"Tokens","value":summary["totalTokens"].to_string(),"secondaryValue":format!("{} input · {} output",summary["inputTokens"],summary["outputTokens"])}),
        json!({"label":"Actual cost","value":format!("${:.6}",integer(&summary["actualCostMicros"])?/1e6)}),
        json!({"label":"Budget ledger","value":ledger}),
    ];
    if let Some((used, limit)) = spent.zip(limit) {
        rows.push(json!({"label":"Monthly budget","value":format!("${used:.6} / ${limit:.2}"),"secondaryValue":remaining.map(|n|format!("${n:.6} remaining"))}));
    }
    Ok(
        json!({"primary":spent.zip(limit).filter(|(_,l)|*l>0.0).map(|(u,l)|window(u,l,reset)),"providerCost":spent.zip(limit).map(|(used,limit)|json!({"used":used,"limit":limit,"currencyCode":"USD","period":"This month","resetsAt":timestamp(reset)})),"identity":{"accountOrganization":format!("{} routed providers",providers.len()),"loginMethod":if configured{"Managed monthly budget"}else{"Unmetered"}},"details":[{"title":"Usage","rows":rows},{"title":"Routed providers","rows":provider_rows,"chart":{"kind":"bars","title":"Provider cost","unit":"USD","points":points}}]}),
    )
}
fn fetch_codebuff(context: &ProviderFetchContext) -> Result<Value> {
    let configured = setting(context, "CODEBUFF_API_KEY", true)
        .or_else(|| context.provider_config.api_key.clone())
        .filter(|s| !s.trim().is_empty());
    let auth_file = configured.is_none();
    let token = match configured {
        Some(token) => token,
        None => {
            let path = dirs::home_dir()
                .ok_or_else(|| failure("missingCredential", "Home directory unavailable"))?
                .join(".config/manicode/credentials.json");
            let contents = std::fs::read(path).map_err(|_| {
                failure(
                    "missingCredential",
                    "Set CODEBUFF_API_KEY or run codebuff login",
                )
            })?;
            let credentials: Value = serde_json::from_slice(&contents)
                .map_err(|_| failure("missingCredential", "Invalid Codebuff credentials file"))?;
            text(&credentials["default"]["authToken"])
                .or_else(|| text(&credentials["authToken"]))
                .ok_or_else(|| failure("missingCredential", "Codebuff auth token missing"))?
                .to_owned()
        }
    };
    let endpoint = base(
        setting(context, "CODEBUFF_API_URL", false),
        "https://www.codebuff.com",
    )?;
    let authorization = format!("Bearer {}", token.trim());
    let subscription = if auth_file {
        let (sender, receiver) = std::sync::mpsc::channel();
        let endpoint = endpoint.clone();
        let authorization = authorization.clone();
        std::thread::spawn(move || {
            let result = request(
                &format!("{endpoint}/api/user/subscription"),
                ("Authorization", &authorization),
                None,
                15,
            );
            if sender.send(result).is_err() {
                log::debug!("Codebuff subscription grace expired");
            }
        });
        Some(receiver)
    } else {
        None
    };
    let usage = request(
        &format!("{endpoint}/api/v1/usage"),
        ("Authorization", &authorization),
        Some(json!({"fingerprintId":"codexbar-usage"})),
        15,
    )?;
    let subscription = subscription
        .and_then(|receiver| receiver.recv_timeout(Duration::from_secs(2)).ok())
        .and_then(|result| match result {
            Ok(value) => Some(value),
            Err(error) => {
                log::debug!(
                    "Optional Codebuff subscription unavailable: {}",
                    error.message
                );
                None
            }
        })
        .unwrap_or(Value::Null);
    codebuff(&usage, &subscription)
}
fn codebuff(usage: &Value, subscription: &Value) -> Result<Value> {
    if !usage.is_object() || (!subscription.is_null() && !subscription.is_object()) {
        return Err(invalid());
    }
    let used = number(&usage["usage"]).or_else(|| number(&usage["used"]));
    let total = number(&usage["quota"]).or_else(|| number(&usage["limit"]));
    let remaining = number(&usage["remainingBalance"]).or_else(|| number(&usage["remaining"]));
    let total = total.or_else(|| used.zip(remaining).map(|(u, r)| u + r));
    let reset = date(&usage["next_quota_reset"]);
    let primary = match total {
        Some(total) if total > 0.0 => Some(window(
            used.or_else(|| remaining.map(|r| total - r))
                .unwrap_or(0.0)
                .max(0.0),
            total,
            reset,
        )),
        _ if used.is_some() || remaining.is_some() => Some(window(1.0, 1.0, reset)),
        _ => None,
    };
    let rate = &subscription["rateLimit"];
    let weekly = number(&rate["weeklyLimit"])
        .or_else(|| number(&rate["limit"]))
        .filter(|l| *l > 0.0)
        .map(|limit| {
            let mut w = window(
                number(&rate["weeklyUsed"])
                    .or_else(|| number(&rate["used"]))
                    .unwrap_or(0.0)
                    .max(0.0),
                limit,
                date(&rate["weeklyResetsAt"]),
            );
            w["windowMinutes"] = json!(10080);
            w
        });
    let plan = &subscription["subscription"];
    let tier = [
        &plan["displayName"],
        &subscription["displayName"],
        &plan["tier"],
        &subscription["tier"],
        &plan["scheduledTier"],
    ]
    .into_iter()
    .find_map(text);
    let mut identity = Vec::new();
    if let Some(tier) = tier {
        identity.push(tier.to_owned());
    }
    if let Some(remaining) = remaining {
        identity.push(format!("{remaining} remaining"));
    }
    if usage["autoTopupEnabled"]
        .as_bool()
        .or_else(|| usage["auto_topup_enabled"].as_bool())
        == Some(true)
    {
        identity.push("auto top-up".into());
    }
    Ok(
        json!({"primary":primary,"secondary":weekly,"identity":{"accountEmail":text(&subscription["email"]).or_else(||text(&subscription["user"]["email"])),"loginMethod":if identity.is_empty(){None}else{Some(identity.join(" · "))}}}),
    )
}
fn normalized<'a>(value: &'a Value, keys: &[&str]) -> &'a Value {
    for key in keys {
        if let Some((_, v)) = value.as_object().and_then(|o| {
            o.iter().find(|(name, _)| {
                name.chars()
                    .filter(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_lowercase()
                    == *key
            })
        }) {
            return v;
        }
    }
    &Value::Null
}
fn chutes_quota(value: &Value) -> Option<Value> {
    let read = |keys: &[&str]| {
        let value = normalized(value, keys);
        number(value)
            .or_else(|| {
                value
                    .as_str()?
                    .replace([',', '$', '%'], "")
                    .parse::<f64>()
                    .ok()
            })
            .filter(|n| n.is_finite())
    };
    let limit = read(&[
        "limit",
        "cap",
        "max",
        "maximum",
        "quota",
        "quotalimit",
        "monthlycap",
        "monthlylimit",
        "requestlimit",
        "tokenlimit",
        "hardlimit",
        "total",
    ]);
    let used = read(&[
        "used",
        "usage",
        "usedamount",
        "consumed",
        "consumedamount",
        "current",
        "currentusage",
        "requests",
        "requestcount",
        "tokens",
        "tokenusage",
        "monthlyusage",
    ]);
    let remaining = read(&[
        "remaining",
        "available",
        "balance",
        "left",
        "remainingamount",
        "availableamount",
    ]);
    let total = limit.or_else(|| used.zip(remaining).map(|(u, r)| u + r));
    let consumed = used.or_else(|| total.zip(remaining).map(|(t, r)| t - r));
    let normalize = |n: f64| if n.abs() < 1.0 { n * 100.0 } else { n }.clamp(0.0, 100.0);
    let percent = read(&[
        "percentused",
        "usagepercent",
        "usedpercent",
        "utilization",
        "utilizationpercent",
    ])
    .map(normalize)
    .or_else(|| read(&["percentremaining", "remainingpercent"]).map(|n| 100.0 - normalize(n)))
    .or_else(|| {
        consumed
            .zip(total)
            .filter(|(_, t)| *t > 0.0)
            .map(|(u, t)| u / t * 100.0)
    })?;
    let minutes = read(&["windowminutes", "periodminutes", "durationminutes"])
        .or_else(|| read(&["windowhours", "periodhours", "durationhours"]).map(|n| n * 60.0))
        .or_else(|| read(&["windowdays", "perioddays", "durationdays"]).map(|n| n * 1440.0))
        .or_else(|| read(&["windowseconds", "periodseconds", "durationseconds"]).map(|n| n / 60.0));
    let unit = text(normalized(
        value,
        &["unit", "units", "currency", "quotaunit"],
    ))
    .unwrap_or("credits");
    Some(
        json!({"usedPercent":percent.clamp(0.0,100.0),"windowMinutes":minutes.filter(|n|*n>0.0).map(|n|n.round() as i64),"resetsAt":timestamp(date(normalized(value,&["resetat","resetsat","resettime","nextresetat","renewsat","renewalat","periodend","currentperiodend","expiresat","windowend","endtime"]))),"resetDescription":limit.zip(consumed).filter(|(l,_)|*l>0.0).map(|(l,u)|format!("{u}/{l} {unit}"))}),
    )
}
fn chutes(value: &Value) -> Result<Value> {
    if !value.is_object() && !value.is_array() {
        return Err(invalid());
    }
    fn collect(value: &Value, label: &str, windows: &mut Vec<(String, Value)>) {
        if let Some(window) = chutes_quota(value) {
            let label = text(normalized(
                value,
                &[
                    "label",
                    "name",
                    "title",
                    "type",
                    "quotatype",
                    "period",
                    "window",
                    "windowname",
                    "chuteid",
                ],
            ))
            .unwrap_or(label)
            .to_lowercase();
            if !windows.iter().any(|(l, w)| *l == label && *w == window) {
                windows.push((label, window));
            }
        }
        match value {
            Value::Array(items) => {
                for item in items {
                    collect(item, label, windows)
                }
            }
            Value::Object(items) => {
                for (key, item) in items {
                    if item.is_object() || item.is_array() {
                        collect(item, key, windows)
                    }
                }
            }
            _ => {}
        }
    }
    let mut windows = Vec::new();
    collect(value, "", &mut windows);
    let rolling = windows.iter().position(|(label, w)| {
        label.contains("rolling")
            || label.contains("4h")
            || label.contains("fourhour")
            || w["windowMinutes"] == 240
    });
    let monthly = windows.iter().position(|(label, w)| {
        label.contains("month")
            || label.contains("subscription")
            || label.contains("billing")
            || w["windowMinutes"].as_i64().is_some_and(|n| n >= 40320)
    });
    let mut fallback = windows
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != rolling && Some(*index) != monthly)
        .map(|(_, (_, w))| w.clone());
    let mut primary = rolling.map(|i| windows[i].1.clone()).or_else(|| {
        if monthly.is_none() {
            fallback.next()
        } else {
            None
        }
    });
    let mut secondary = monthly
        .map(|i| windows[i].1.clone())
        .or_else(|| fallback.next());
    if rolling.is_some()
        && let Some(w) = primary.as_mut()
        && w["windowMinutes"].is_null()
    {
        w["windowMinutes"] = json!(240);
    }
    if monthly.is_some()
        && let Some(w) = secondary.as_mut()
        && w["windowMinutes"].is_null()
    {
        w["windowMinutes"] = json!(43200);
    }
    let data = if value["data"].is_object() {
        &value["data"]
    } else if value["result"].is_object() {
        &value["result"]
    } else {
        value
    };
    let plan = [value, data, &data["subscription"]]
        .into_iter()
        .find_map(|v| {
            text(normalized(
                v,
                &[
                    "planname",
                    "plan",
                    "tier",
                    "subscriptionplan",
                    "subscriptiontier",
                ],
            ))
        });
    Ok(
        json!({"primary":primary,"secondary":secondary,"identity":{"loginMethod":plan.or(if windows.is_empty(){Some("No usage data")}else{None})}}),
    )
}
fn fetch_chutes(context: &ProviderFetchContext) -> Result<Value> {
    let authorization = format!("Bearer {}", key(context, "CHUTES_API_KEY")?);
    let endpoint = base(
        setting(context, "CHUTES_API_URL", false).or_else(|| setting(context, "BASE_URL", false)),
        "https://api.chutes.ai",
    )?;
    let get = |path: &str| {
        request(
            &format!("{endpoint}/users/me/{path}"),
            ("Authorization", &authorization),
            None,
            15,
        )
    };
    let mut snapshot = chutes(&get("subscription_usage")?)?;
    if snapshot["primary"].is_null() || snapshot["secondary"].is_null() {
        match get("quotas") {
            Ok(mut quotas) => {
                let list = if quotas.is_array() {
                    quotas.as_array_mut()
                } else if quotas["quotas"].is_array() {
                    quotas["quotas"].as_array_mut()
                } else if quotas["data"].is_array() {
                    quotas["data"].as_array_mut()
                } else {
                    quotas["data"]["quotas"].as_array_mut()
                };
                if let Some(list) = list {
                    for item in list {
                        let id = text(&item["chute_id"])
                            .or_else(|| text(&item["chuteId"]))
                            .or_else(|| text(&item["id"]))
                            .map(str::to_owned);
                        if let Some(id) = id {
                            match get(&format!("quota_usage/{}", urlencoding::encode(&id))) {
                                Ok(usage) => {
                                    let usage = if usage["data"].is_object() {
                                        &usage["data"]
                                    } else if usage["result"].is_object() {
                                        &usage["result"]
                                    } else {
                                        &usage
                                    };
                                    if let (Some(target), Some(source)) =
                                        (item.as_object_mut(), usage.as_object())
                                    {
                                        target.extend(source.clone());
                                    }
                                }
                                Err(e) if e.code == 401 || e.code == 403 => return Err(e),
                                Err(e) => {
                                    log::debug!("Optional Chutes quota unavailable: {}", e.message)
                                }
                            }
                        }
                    }
                }
                let fallback = chutes(&quotas)?;
                for lane in ["primary", "secondary"] {
                    if snapshot[lane].is_null() {
                        snapshot[lane] = fallback[lane].clone();
                    }
                }
            }
            Err(e) if e.code == 401 || e.code == 403 => return Err(e),
            Err(e) => log::debug!("Optional Chutes quotas unavailable: {}", e.message),
        }
    }
    Ok(snapshot)
}
fn fetch_platform(context: &ProviderFetchContext) -> Result<Value> {
    let config = &context.provider_config;
    let sessions = match config
        .cookie_source
        .as_ref()
        .unwrap_or(&ProviderCookieSource::Auto)
    {
        ProviderCookieSource::Off => {
            return Err(failure(
                "missingCredential",
                "Claude Platform cookies are disabled",
            ));
        }
        ProviderCookieSource::Manual => vec![
            crate::browser_cookies::resolve(
                config.cookie_source.as_ref(),
                config.cookie_header.as_deref(),
                &["platform.claude.com"],
                &["sessionKey"],
                context.now.unix_timestamp(),
            )
            .map_err(|_| {
                failure(
                    "missingCredential",
                    "Paste a platform.claude.com Cookie header containing sessionKey",
                )
            })?,
        ],
        ProviderCookieSource::Auto => crate::browser_cookies::discover(
            &dirs::home_dir()
                .ok_or_else(|| failure("missingCredential", "Home directory unavailable"))?,
            &["platform.claude.com"],
            &["sessionKey"],
            context.now.unix_timestamp(),
        )
        .sessions
        .into_iter()
        .map(|session| session.header)
        .collect(),
    };
    let mut rejected = false;
    for cookie in sessions {
        if !cookie
            .split(';')
            .any(|part| part.trim().starts_with("sessionKey="))
        {
            continue;
        }
        let get = |path: &str| {
            request(
                &format!("https://platform.claude.com{path}"),
                ("Cookie", &cookie),
                None,
                60,
            )
        };
        let organizations = match get("/api/organizations") {
            Ok(value) => value,
            Err(error) if error.code == 401 || error.code == 403 => {
                rejected = true;
                continue;
            }
            Err(error) => return Err(error),
        };
        let organizations = organizations.as_array().ok_or_else(invalid)?;
        let mut expired = false;
        for organization in organizations {
            if !organization.is_object() {
                return Err(invalid());
            }
            if !organization["capabilities"]
                .as_array()
                .is_some_and(|items| items.iter().any(|item| item == "api"))
            {
                continue;
            }
            let id = text(&organization["uuid"])
                .filter(|s| {
                    s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
                .ok_or_else(invalid)?;
            let credits = match get(&format!("/api/organizations/{id}/prepaid/credits")) {
                Ok(value) => value,
                Err(error) if error.code == 403 => continue,
                Err(error) if error.code == 401 => {
                    expired = true;
                    break;
                }
                Err(error) => return Err(error),
            };
            let mut snapshot = platform(&credits, context.now)?;
            snapshot["identity"] = json!({"accountOrganization":text(&organization["name"]),"loginMethod":"Console session"});
            let spend = match get(&format!("/api/organizations/{id}/current_spend")) {
                Ok(value) => integer(&value["amount"]).ok().filter(|n| *n >= 0.0),
                Err(error) => {
                    log::debug!("Optional Console spend unavailable: {}", error.message);
                    None
                }
            };
            let exponent = credits["balance"]["credits"]["exponent"]
                .as_i64()
                .unwrap_or(2) as i32;
            let currency = text(&credits["currency"]).unwrap_or("USD");
            snapshot["details"].as_array_mut().ok_or_else(invalid)?.push(json!({"title":"Billing","rows":[{"label":if spend.is_some(){"This month (UTC)"}else{"Spend"},"value":spend.map(|n|format!("{} {:.2}",currency,n/10f64.powi(exponent))).unwrap_or_else(||"Unavailable".into())}]}));
            return Ok(snapshot);
        }
        if expired {
            rejected = true;
            continue;
        }
        return Err(failure(
            "permissionDenied",
            "No readable Claude Console API organization billing",
        ));
    }
    Err(failure(
        if rejected {
            "authenticationExpired"
        } else {
            "missingCredential"
        },
        "Sign in at platform.claude.com or paste a fresh Cookie header",
    ))
}
fn platform(credits: &Value, now: OffsetDateTime) -> Result<Value> {
    if !credits.is_object() {
        return Err(invalid());
    }
    let currency = text(&credits["currency"]).unwrap_or("USD");
    if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(invalid());
    }
    let exponent = if credits["balance"]["credits"]["exponent"].is_null() {
        2.0
    } else {
        integer(&credits["balance"]["credits"]["exponent"])?
    };
    if !(0.0..=4.0).contains(&exponent) {
        return Err(invalid());
    }
    let scale = 10f64.powf(exponent);
    let balance = integer(&credits["amount"])? / scale;
    let mut grants = Vec::new();
    for (field, purchased) in [("promo_tranches", false), ("tranches", true)] {
        if credits[field].is_null() {
            continue;
        }
        for grant in credits[field].as_array().ok_or_else(invalid)? {
            let granted = integer(&grant["granted_amount_minor_units"])?;
            let remaining = integer(&grant["remaining_amount_minor_units"])?.max(0.0);
            let expires = date(&grant["expires_at"]);
            if granted <= 0.0 || expires.is_some_and(|d| d <= now) {
                continue;
            }
            grants.push((grant, granted, remaining, expires, purchased));
        }
    }
    grants.sort_by_key(|g| {
        g.3.unwrap_or(OffsetDateTime::UNIX_EPOCH + time::Duration::days(1000000))
    });
    let subscription = grants
        .iter()
        .position(|g| g.0["program_id"] == "subscription_api_credit" && g.2 > 0.0);
    let purchased = grants
        .iter()
        .position(|g| g.4 && g.2 > 0.0)
        .or_else(|| grants.iter().position(|g| g.4));
    let amounts = |grant: &(&Value, f64, f64, Option<OffsetDateTime>, bool)| {
        format!(
            "{currency} {:.2} of {currency} {:.2} left",
            grant.2 / scale,
            grant.1 / scale
        )
    };
    let lane = |index: Option<usize>| {
        index.map(|index| {
            let grant = &grants[index];
            let mut lane = window(grant.1 - grant.2, grant.1, None);
            lane["resetDescription"] = json!(format!(
                "{}{}",
                amounts(grant),
                grant
                    .3
                    .map(|date| format!(" · Expires {} (UTC)", date.date()))
                    .unwrap_or_default()
            ));
            lane
        })
    };
    let rows=grants.iter().enumerate().filter(|(index,_)|Some(*index)!=subscription && Some(*index)!=purchased).map(|(_,grant)|json!({"label":text(&grant.0["name"]).unwrap_or(if grant.4{"Purchased credit"}else{"API credit"}),"value":amounts(grant),"secondaryValue":grant.3.map(|date|format!("Expires {} (UTC)",date.date())),"progress":{"used":grant.1-grant.2.min(grant.1),"total":grant.1}})).collect::<Vec<_>>();
    Ok(
        json!({"primary":lane(subscription),"secondary":lane(purchased),"details":[{"title":"Prepaid credits","rows":[{"label":"Balance","value":format!("{currency} {balance:.2}")}]},{"title":"Other credit grants","rows":rows}]}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chatbox_pools_and_reset() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let value = json!({"data":{"name":"Pro","unified_token_usage_details":[{"type":"plan","token_usage":25,"token_limit":100}],"token_next_refresh_time":"2026-12-01T00:00:00Z","token_expire_time":"2027-01-01T00:00:00Z"}});
        let result = chatbox(&value, now).expect("valid fixture");
        assert_eq!(result["primary"]["usedPercent"], 25.0);
        assert!(result["primary"]["resetsAt"].is_string());
        assert!(chatbox(&json!({"data":{}}), now).is_err());
        assert!(chatbox(&json!({"data":{"unified_token_usage":"1"}}), now).is_err());
        assert!(chatbox(&json!({"error":"denied","data":{}}), now).is_err());
    }
    #[test]
    fn codebuff_unknown_total_and_weekly_reset() {
        let result=codebuff(&json!({"remaining":10}),&json!({"rateLimit":{"weeklyLimit":100,"weeklyUsed":20,"weeklyResetsAt":"2026-12-01T00:00:00Z"}})).expect("fixture");
        assert_eq!(result["primary"]["usedPercent"], 100.0);
        assert_eq!(result["secondary"]["usedPercent"], 20.0);
        assert!(codebuff(&json!([]), &Value::Null).is_err());
        assert!(
            codebuff(&json!({}), &Value::Null).expect("empty source response")["primary"].is_null()
        );
    }
    #[test]
    fn platform_currency_grants_and_expiry() {
        let value = json!({"amount":1500,"currency":"USD","promo_tranches":[{"program_id":"subscription_api_credit","granted_amount_minor_units":1000,"remaining_amount_minor_units":500,"expires_at":"2027-01-01T00:00:00Z"}]});
        let result = platform(&value, OffsetDateTime::UNIX_EPOCH).expect("fixture");
        assert_eq!(result["primary"]["usedPercent"], 50.0);
        assert!(result["primary"]["resetsAt"].is_null());
        assert!(platform(&json!({"amount":"1500"}), OffsetDateTime::UNIX_EPOCH).is_err());
        assert!(platform(&json!({}), OffsetDateTime::UNIX_EPOCH).is_err());
    }
    #[test]
    fn chutes_lanes_and_malformed() {
        let result=chutes(&json!({"rolling":{"used":25,"limit":100,"reset_at":"2026-12-01T00:00:00Z"},"monthly":{"percent_used":0.5}})).expect("fixture");
        assert_eq!(result["primary"]["usedPercent"], 25.0);
        assert_eq!(result["secondary"]["usedPercent"], 50.0);
        assert!(chutes(&json!(false)).is_err());
        assert!(chutes(&json!({})).expect("empty")["primary"].is_null());
    }
    #[test]
    fn clawrouter_micros_and_year_rollover() {
        let value = json!({"budget":{"configured":true,"ledger":"monthly","limitMicros":10000000,"spentMicros":2500000,"remainingMicros":7500000,"windowKey":"budget-2026-12"},"usage":{"summary":{"requestCount":1,"successCount":1,"errorCount":0,"inputTokens":2,"outputTokens":3,"totalTokens":5,"actualCostMicros":2500000},"providers":[]}});
        let result = clawrouter(&value).expect("fixture");
        assert_eq!(result["primary"]["usedPercent"], 25.0);
        assert_eq!(result["primary"]["resetsAt"], "2027-01-01T00:00:00Z");
        assert!(clawrouter(&json!({})).is_err());
    }
    #[test]
    fn shared_model_and_error_roundtrip() {
        let mut value=platform(&json!({"amount":100,"promo_tranches":[{"name":"Grant","granted_amount_minor_units":100,"remaining_amount_minor_units":20}]}),OffsetDateTime::UNIX_EPOCH).expect("fixture");
        value["updatedAt"] = timestamp(Some(OffsetDateTime::UNIX_EPOCH));
        value["dataConfidence"] = json!("exact");
        let result: crate::models::UsageSnapshot =
            serde_json::from_value(value).expect("shared model conversion");
        assert_eq!(result.details.len(), 2);
        assert_eq!(providers().len(), 5);
        assert_eq!(failure("parse", "invalid").kind.as_deref(), Some("parse"));
    }
    #[test]
    fn http_errors_and_json_failures_use_offline_fixture() {
        for (status, body, kind) in [
            (401, "{}", "authenticationExpired"),
            (403, "{}", "permissionDenied"),
            (429, "{}", "rateLimited"),
            (503, "{}", "providerUnavailable"),
            (200, "bad json", "parse"),
        ] {
            use std::io::{Read, Write};
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("fixture listener");
            let address = listener.local_addr().expect("address");
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().expect("connection");
                socket
                    .set_read_timeout(Some(std::time::Duration::from_secs(2)))
                    .expect("request timeout");
                let mut request_header = Vec::new();
                while !request_header.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    socket.read_exact(&mut byte).expect("request header");
                    request_header.push(byte[0]);
                    assert!(request_header.len() <= 4096, "fixture header too large");
                }
                write!(socket,"HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nRetry-After: 2\r\nConnection: close\r\n\r\n{body}",body.len()).expect("response");
            });
            let result = request(
                &format!("http://{address}"),
                ("Authorization", "fixture"),
                None,
                2,
            )
            .expect_err("fixture error");
            assert_eq!(result.kind.as_deref(), Some(kind));
            server.join().expect("fixture completed");
        }
    }
}
