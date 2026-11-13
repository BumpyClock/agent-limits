use super::{Provider, ProviderFetchContext};
use crate::{
    config::ProviderSourceMode,
    models::{ProviderErrorPayload, ProviderPayload},
    provider_metadata::ProviderId,
};
use bigdecimal::{BigDecimal, ToPrimitive};
use serde_json::{Value, json};
use std::{str::FromStr, sync::Arc, time::Duration};

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::Abliteration,
        ProviderId::Aerostack,
        ProviderId::AiAnd,
        ProviderId::AtlasCloud,
        ProviderId::AzureOpenAI,
    ]
    .into_iter()
    .map(|id| Arc::new(ApiProvider(id)) as Arc<dyn Provider>)
    .collect()
}
struct ApiProvider(ProviderId);
fn error(kind: &str, message: impl Into<String>) -> ProviderErrorPayload {
    ProviderErrorPayload {
        code: 1,
        kind: Some(kind.into()),
        message: message.into(),
        retry_after_seconds: None,
    }
}
fn invalid() -> ProviderErrorPayload {
    error("parse", "Unrecognized provider response")
}
fn clean(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
fn setting(value: Option<&str>, key: &str) -> Option<String> {
    clean(value).or_else(|| clean(std::env::var(key).ok().as_deref()))
}
struct Request {
    url: String,
    body: Option<Value>,
    azure: bool,
}
struct Response {
    status: u16,
    body: String,
    retry: Option<String>,
}
fn send(request: &Request, token: &str) -> Result<Response, ProviderErrorPayload> {
    let method = if request.body.is_some() {
        "POST"
    } else {
        "GET"
    };
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(if request.azure { 20 } else { 15 }))
        .build();
    let call = agent
        .request(method, &request.url)
        .set("Accept", "application/json");
    let call = if request.azure {
        call.set("api-key", token)
    } else {
        call.set("Authorization", &format!("Bearer {token}"))
    };
    let result = match &request.body {
        Some(body) => call
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
        None => call.call(),
    };
    let response = match result {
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
        body,
        retry,
    })
}
fn decode(id: ProviderId, response: Response) -> Result<Value, ProviderErrorPayload> {
    let success = if matches!(id, ProviderId::AiAnd | ProviderId::AzureOpenAI) {
        (200..300).contains(&response.status)
    } else {
        response.status == 200
    };
    if !success {
        let kind = match response.status {
            401 => "authentication",
            403 if id == ProviderId::Abliteration => "authentication",
            403 => "permission",
            429 => "rateLimit",
            500..=599 => "unavailable",
            _ => "api",
        };
        let mut failure = error(kind, format!("{id} returned HTTP {}", response.status));
        if id == ProviderId::AtlasCloud && response.status == 429 {
            failure.retry_after_seconds = Some(
                response
                    .retry
                    .as_deref()
                    .and_then(|s| s.trim().parse::<f64>().ok())
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .unwrap_or(1.0)
                    .min(10.0),
            );
        }
        if id == ProviderId::AiAnd && response.status == 402 {
            failure.message =
                "ai& reports the organization is out of credits. Top up at console.aiand.com."
                    .into();
        }
        if id == ProviderId::AzureOpenAI {
            failure.message.push_str(&format!(
                ": {}",
                response
                    .body
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(240)
                    .collect::<String>()
            ));
        }
        return Err(failure);
    }
    serde_json::from_str(&response.body).map_err(|_| invalid())
}
fn row(label: &str, value: String) -> Value {
    json!({"label":label,"value":value})
}
fn window(used: f64, limit: f64) -> Value {
    json!({"usedPercent":(used/limit*100.0).clamp(0.0,100.0)})
}
fn number(value: &Value) -> Result<f64, ProviderErrorPayload> {
    value
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or_else(invalid)
}
fn optional_string(value: &Value) -> Result<Option<&str>, ProviderErrorPayload> {
    if value.is_null() {
        Ok(None)
    } else {
        value.as_str().map(Some).ok_or_else(invalid)
    }
}
fn parse(id: ProviderId, value: &Value) -> Result<Value, ProviderErrorPayload> {
    match id {
        ProviderId::Abliteration => {
            let total = number(&value["data"]["total_credits"])?;
            let used = number(&value["data"]["total_usage"])?;
            let mut primary = if total > 0.0 {
                window(used, total)
            } else {
                Value::Null
            };
            if total > 0.0 {
                primary["resetDescription"] = json!(format!("${used:.2} / ${total:.2}"));
            }
            Ok(
                json!({"primary":primary,"details":[{"title":"Credits","rows":[row("Balance",format!("${:.2}",(total-used).max(0.0))),row("Credits used",format!("${used:.2}")),row("Credits",format!("${total:.2}"))]}]}),
            )
        }
        ProviderId::Aerostack => {
            let tokens = value["usage"]["ai_tokens"]
                .as_object()
                .ok_or_else(invalid)?;
            let counter = |name| -> Result<Option<f64>, ProviderErrorPayload> {
                match tokens.get(name).filter(|v| !v.is_null()) {
                    None => Ok(None),
                    Some(v) => {
                        let n = number(v)?;
                        if n.fract() != 0.0 || n > 9007199254740991.0 {
                            return Err(invalid());
                        }
                        Ok(Some(n))
                    }
                }
            };
            let used = counter("used")?;
            let limit = counter("limit")?;
            if used.is_none() && limit.is_none() {
                return Err(invalid());
            }
            let mut rows = Vec::new();
            if let Some(n) = used {
                rows.push(row("Tokens used", format!("{n:.0}")));
            }
            if let Some(n) = limit {
                rows.push(row("Allowance", format!("{n:.0}")));
            }
            if let (Some(u), Some(l)) = (used, limit) {
                rows.push(row("Remaining", format!("{:.0}", (l - u).max(0.0))));
                if u > l {
                    rows.push(row("Above allowance", format!("{:.0}", u - l)));
                }
            }
            if let Some(period) = optional_string(&value["period"])? {
                if !regex::Regex::new(r"^\d{4}-(0[1-9]|1[0-2])$")
                    .map_err(|_| invalid())?
                    .is_match(period)
                {
                    return Err(invalid());
                }
                rows.push(row("Period", period.into()));
            }
            let tier = optional_string(&value["tier"])?;
            if tier.is_some_and(|s| s.encode_utf16().count() > 120) {
                return Err(invalid());
            }
            Ok(
                json!({"primary":match (used,limit) {(Some(u),Some(l)) if l>0.0 => window(u,l),_=>Value::Null},"details":[{"title":"Monthly AI tokens","rows":rows}],"identity":{"loginMethod":clean(tier)}}),
            )
        }
        ProviderId::AtlasCloud => {
            let raw = value["available"]["value"].as_str().ok_or_else(invalid)?;
            if value["object"] != "balance"
                || value["scope"] != "account"
                || value["available"]["currency"] != "usd"
                || !regex::Regex::new(r"^-?\d+(?:\.\d+)?$")
                    .map_err(|_| invalid())?
                    .is_match(raw)
            {
                return Err(invalid());
            }
            let balance = raw.parse::<f64>().map_err(|_| invalid())?;
            if !balance.is_finite() {
                return Err(invalid());
            }
            Ok(
                json!({"details":[{"title":"Account balance","rows":[row("Available balance",format!("${balance:.2}"))]}],"identity":{"loginMethod":"API"}}),
            )
        }
        _ => Err(invalid()),
    }
}
fn aiand(
    mut fetch: impl FnMut(&Request) -> Result<Value, ProviderErrorPayload>,
) -> Result<Value, ProviderErrorPayload> {
    let mut total = BigDecimal::from(0);
    let mut currency: Option<String> = None;
    let mut cursors: Option<(String, String)> = None;
    let mut complete = false;
    let decimal = regex::Regex::new(r"^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE]([+-]?\d+))?$")
        .map_err(|_| invalid())?;
    for _ in 0..10 {
        let mut url = "https://api.aiand.com/logs?range=30days&limit=100".to_owned();
        if let Some((after, identifier)) = &cursors {
            url.push_str(&format!(
                "&after={}&after_id={}",
                urlencoding::encode(after),
                urlencoding::encode(identifier)
            ));
        }
        let value = fetch(&Request {
            url,
            body: None,
            azure: false,
        })?;
        let rows = value["data"].as_array().ok_or_else(invalid)?;
        let more = match &value["has_more"] {
            Value::Null => false,
            Value::Bool(b) => *b,
            _ => return Err(invalid()),
        };
        let after = optional_string(&value["next_after"])?;
        let identifier = optional_string(&value["next_after_id"])?;
        for row in rows {
            if !row.is_object() {
                return Err(invalid());
            }
            let raw = optional_string(&row["cost"])?;
            let code = optional_string(&row["currency"])?;
            let (Some(raw), Some(code)) = (raw, code) else {
                continue;
            };
            let code = code.trim().to_uppercase();
            if code.is_empty() {
                continue;
            }
            let Some(captures) = decimal.captures(raw.trim()) else {
                continue;
            };
            let exponent = match captures.get(1) {
                Some(e) => match e.as_str().parse::<i64>() {
                    Ok(e) => e,
                    Err(_) => continue,
                },
                None => 0,
            };
            if !(-128..=127).contains(&exponent) {
                continue;
            }
            let mantissa = raw.trim().split(['e', 'E']).next().ok_or_else(invalid)?;
            let fraction = mantissa
                .split_once('.')
                .map(|(_, s)| s.trim_end_matches('0').len())
                .unwrap_or(0);
            if fraction as i64 - exponent > 128 {
                continue;
            }
            let cost = BigDecimal::from_str(raw.trim()).map_err(|_| invalid())?;
            let selected = currency.get_or_insert(code.clone());
            if *selected == code {
                total += cost;
            }
        }
        if !more {
            complete = true;
            break;
        }
        cursors = after
            .zip(identifier)
            .map(|(a, b)| (a.to_owned(), b.to_owned()));
        if cursors.is_none() {
            break;
        }
    }
    let cost = if let Some(currency) = currency {
        let used = total
            .to_f64()
            .filter(|n| n.is_finite())
            .ok_or_else(invalid)?;
        json!({"used":used,"limit":0,"currencyCode":currency,"period":if complete {"Last 30 days"} else {"Last 30 days (partial)"}})
    } else {
        Value::Null
    };
    Ok(json!({"providerCost":cost,"dataConfidence":if complete {"exact"} else {"estimated"}}))
}
fn azure_request(
    endpoint: &str,
    deployment: &str,
    version: &str,
) -> Result<Request, ProviderErrorPayload> {
    let parsed = endpoint.to_owned();
    let authority = endpoint
        .strip_prefix("https://")
        .and_then(|s| s.split('/').next())
        .ok_or_else(|| error("configuration", "Azure endpoint must use HTTPS"))?;
    if authority.is_empty()
        || authority.contains(['@', '%', '?', '#', '\\'])
        || endpoint.contains(['?', '#', '\\'])
    {
        return Err(error("configuration", "Invalid Azure endpoint"));
    }
    let v1 = version.eq_ignore_ascii_case("v1");
    let expected = if v1 {
        vec!["openai", "v1"]
    } else {
        vec!["openai"]
    };
    let mut base = parsed.trim_end_matches('/').to_owned();
    let path = endpoint
        .strip_prefix("https://")
        .and_then(|s| s.split_once('/'))
        .map(|(_, p)| {
            p.trim_matches('/')
                .split('/')
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let shared = (0..=path.len().min(expected.len()))
        .rev()
        .find(|n| {
            path.iter()
                .skip(path.len() - n)
                .map(String::as_str)
                .eq(expected.iter().take(*n).copied())
        })
        .unwrap_or(0);
    for segment in expected.iter().skip(shared) {
        base.push('/');
        base.push_str(segment);
    }
    let body = if v1 {
        base.push_str("/chat/completions");
        json!({"messages":[{"role":"user","content":"ping"}],"model":deployment,"max_completion_tokens":64})
    } else {
        base.push_str(&format!(
            "/deployments/{}/chat/completions?api-version={}",
            urlencoding::encode(deployment),
            urlencoding::encode(version)
        ));
        json!({"messages":[{"role":"user","content":"ping"}],"max_tokens":1})
    };
    Ok(Request {
        url: base,
        body: Some(body),
        azure: true,
    })
}
impl Provider for ApiProvider {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::Abliteration => "abliteration.ai",
            ProviderId::Aerostack => "Aerostack",
            ProviderId::AiAnd => "ai&",
            ProviderId::AtlasCloud => "Atlas Cloud",
            _ => "Azure OpenAI",
        }
    }
    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        if !matches!(
            context.source_mode(),
            ProviderSourceMode::Auto | ProviderSourceMode::Api
        ) {
            return Err(error(
                "configuration",
                "Only auto/api sources are supported",
            ));
        }
        let key = match self.0 {
            ProviderId::Abliteration => "ABLITERATION_API_KEY",
            ProviderId::Aerostack => "AEROSTACK_TOKEN",
            ProviderId::AiAnd => "AIAND_API_KEY",
            ProviderId::AtlasCloud => "ATLASCLOUD_API_KEY",
            _ => "AZURE_OPENAI_API_KEY",
        };
        let config = &context.provider_config;
        let token = setting(config.api_key.as_deref(), key).ok_or_else(|| {
            error(
                "missingCredential",
                format!("Set {key} or configure an API key"),
            )
        })?;
        let mut fetch = |request: &Request| decode(self.0, send(request, &token)?);
        let mut usage = match self.0 {
            ProviderId::AiAnd => aiand(&mut fetch)?,
            ProviderId::AzureOpenAI => {
                let endpoint = setting(config.enterprise_host.as_deref(), "AZURE_OPENAI_ENDPOINT")
                    .ok_or_else(|| error("configuration", "Missing Azure endpoint"))?;
                let deployment = setting(
                    config.workspace_id.as_deref(),
                    "AZURE_OPENAI_DEPLOYMENT_NAME",
                )
                .ok_or_else(|| error("configuration", "Missing Azure deployment"))?;
                let version = setting(
                    config
                        .extra
                        .get("azureOpenAIAPIVersion")
                        .and_then(Value::as_str),
                    "AZURE_OPENAI_API_VERSION",
                )
                .unwrap_or_else(|| "2024-10-21".into());
                let response = fetch(&azure_request(&endpoint, &deployment, &version)?)?;
                if !response.is_object() {
                    return Err(invalid());
                }
                let model = clean(optional_string(&response["model"])?);
                let detail = format!(
                    "Deployment: {deployment}{}",
                    model.map(|m| format!(" · Model: {m}")).unwrap_or_default()
                );
                json!({"primary":{"usedPercent":0,"resetDescription":detail},"identity":{"accountOrganization":endpoint.strip_prefix("https://").and_then(|s|s.split('/').next()),"loginMethod":format!("Deployment: {deployment}")}})
            }
            id => {
                let url = match id {
                    ProviderId::Abliteration => "https://api.abliteration.ai/v1/credits",
                    ProviderId::Aerostack => "https://api.aerostack.dev/api/billing/usage",
                    _ => "https://api.atlascloud.ai/public/v1/balance",
                };
                parse(
                    id,
                    &fetch(&Request {
                        url: url.into(),
                        body: None,
                        azure: false,
                    })?,
                )?
            }
        };
        let now = serde_json::to_value(
            context
                .now
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|_| invalid())?,
        )
        .map_err(|_| invalid())?;
        usage["updatedAt"] = now.clone();
        if usage.get("details").is_none() {
            usage["details"] = json!([]);
        }
        if usage.get("dataConfidence").is_none() {
            usage["dataConfidence"] = json!("exact");
        }
        if usage["identity"].is_object() {
            usage["identity"]["providerID"] = json!(self.0.to_string());
        }
        if usage["providerCost"].is_object() {
            usage["providerCost"]["updatedAt"] = now;
        }
        serde_json::from_value(json!({"provider":self.0.to_string(),"source":if self.0==ProviderId::AzureOpenAI {"deployment"} else {"api"},"usage":usage})).map_err(|e|error("parse",format!("Snapshot model mismatch: {e}")))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshots_fit_shared_models_and_preserve_no_reset() {
        for (id, response) in [
            (
                ProviderId::Abliteration,
                json!({"data":{"total_credits":10,"total_usage":3}}),
            ),
            (
                ProviderId::Aerostack,
                json!({"usage":{"ai_tokens":{"used":3,"limit":10}}}),
            ),
            (
                ProviderId::AtlasCloud,
                json!({"object":"balance","scope":"account","available":{"currency":"usd","value":"5"}}),
            ),
        ] {
            let mut usage = parse(id, &response).expect("valid fixture");
            usage["updatedAt"] = json!("2026-12-31T23:59:59Z");
            usage["dataConfidence"] = json!("exact");
            let snapshot: crate::models::UsageSnapshot =
                serde_json::from_value(usage).expect("shared model");
            assert!(!snapshot.details.is_empty());
            assert!(
                snapshot
                    .primary
                    .and_then(|window| window.resets_at)
                    .is_none()
            );
        }
    }
    #[test]
    fn pagination_cap_and_cursor_encoding() {
        let mut count = 0;
        let value=aiand(|request| {
            count+=1;
            if count>1 {assert!(request.url.ends_with("&after=a%20b&after_id=x%2Fy"));}
            Ok(json!({"data":[{"cost":"1","currency":"USD"}],"has_more":true,"next_after":"a b","next_after_id":"x/y"}))
        }).expect("bounded pagination");
        assert_eq!(count, 10);
        assert_eq!(value["providerCost"]["used"], 10.0);
        assert_eq!(value["dataConfidence"], "estimated");
    }
    #[test]
    fn all_provider_http_failures_are_errors() {
        for id in [
            ProviderId::Abliteration,
            ProviderId::Aerostack,
            ProviderId::AiAnd,
            ProviderId::AtlasCloud,
            ProviderId::AzureOpenAI,
        ] {
            for status in [401, 403, 429, 500] {
                assert!(
                    decode(
                        id,
                        Response {
                            status,
                            body: "error".into(),
                            retry: None
                        }
                    )
                    .is_err()
                );
            }
            assert!(
                decode(
                    id,
                    Response {
                        status: 200,
                        body: "not json".into(),
                        retry: None
                    }
                )
                .is_err()
            );
        }
        assert_eq!(
            setting(Some(" config "), "UNUSED_EXPANSION_FIXTURE_KEY"),
            Some("config".into())
        );
        assert_eq!(setting(None, "UNUSED_EXPANSION_FIXTURE_KEY"), None);
        assert_eq!(providers().len(), 5);
    }
    #[test]
    fn balances_and_missing() {
        assert_eq!(
            parse(
                ProviderId::Abliteration,
                &json!({"data":{"total_credits":100,"total_usage":125}})
            )
            .expect("valid")["primary"]["usedPercent"],
            100.0
        );
        assert!(
            parse(
                ProviderId::Abliteration,
                &json!({"data":{"total_credits":0,"total_usage":0}})
            )
            .expect("zero")["primary"]
                .is_null()
        );
        for id in [
            ProviderId::Abliteration,
            ProviderId::Aerostack,
            ProviderId::AtlasCloud,
        ] {
            assert!(parse(id, &json!({})).is_err());
        }
        let atlas=parse(ProviderId::AtlasCloud,&json!({"object":"balance","scope":"account","available":{"currency":"usd","value":"-2.50"}})).expect("negative balance");
        assert!(atlas.get("primary").is_none());
        assert_eq!(atlas["details"][0]["rows"][0]["value"], "$-2.50");
    }
    #[test]
    fn partial_tokens_and_no_reset() {
        let value = parse(
            ProviderId::Aerostack,
            &json!({"usage":{"ai_tokens":{"used":3}},"period":"2026-12","tier":" Pro "}),
        )
        .expect("partial");
        assert!(value["primary"].is_null());
        assert_eq!(value["identity"]["loginMethod"], "Pro");
        assert!(
            parse(
                ProviderId::Aerostack,
                &json!({"usage":{"ai_tokens":{"used":1.2}}})
            )
            .is_err()
        );
        assert!(
            parse(
                ProviderId::Aerostack,
                &json!({"usage":{"ai_tokens":{"used":1}},"period":"2026-13"})
            )
            .is_err()
        );
    }
    #[test]
    fn pagination_decimal_and_empty() {
        let value=aiand(|_|Ok(json!({"data":[{"cost":"0.1","currency":"usd"},{"cost":"0.2","currency":"USD"},{"cost":"999","currency":"EUR"}],"has_more":true}))).expect("partial");
        assert_eq!(value["providerCost"]["used"], 0.3);
        assert_eq!(value["dataConfidence"], "estimated");
        assert!(aiand(|_| Ok(json!({"data":[]}))).expect("empty")["providerCost"].is_null());
        assert!(aiand(|_| Ok(json!({"data":[{"cost":1}]}))).is_err());
    }
    #[test]
    fn status_errors_and_azure_requests() {
        let failure = decode(
            ProviderId::AtlasCloud,
            Response {
                status: 429,
                body: String::new(),
                retry: Some("99".into()),
            },
        )
        .expect_err("rate limit");
        assert_eq!(failure.retry_after_seconds, Some(10.0));
        assert!(
            decode(
                ProviderId::Abliteration,
                Response {
                    status: 200,
                    body: "{".into(),
                    retry: None
                }
            )
            .is_err()
        );
        let request = azure_request("https://example.com/openai", "my deployment", "2024-10-21")
            .expect("dated");
        assert!(request.url.contains("/openai/deployments/my%20deployment/"));
        let request =
            azure_request("https://example.com/openai/v1/", "deployment", "v1").expect("v1");
        assert_eq!(
            request.url,
            "https://example.com/openai/v1/chat/completions"
        );
        assert_eq!(request.body.expect("body")["max_completion_tokens"], 64);
        assert!(azure_request("http://example.com", "test", "v1").is_err());
    }
}
