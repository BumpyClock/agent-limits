use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{ProviderErrorPayload, ProviderPayload};
use crate::provider_metadata::ProviderId;
use base64::Engine;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Result<T> = std::result::Result<T, ProviderErrorPayload>;

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::Moonshot,
        ProviderId::Munito,
        ProviderId::MuseAI,
        ProviderId::Nous,
        ProviderId::OpenDesign,
    ]
    .into_iter()
    .map(|id| {
        Arc::new(ExpansionProvider {
            id,
            action: Mutex::new(if id == ProviderId::MuseAI {
                load_muse_action()
            } else {
                None
            }),
        }) as Arc<dyn Provider>
    })
    .collect()
}

fn muse_action_path() -> Option<std::path::PathBuf> {
    dirs::cache_dir().map(|path| path.join("agent-stats").join("museai-action-id"))
}
fn load_muse_action() -> Option<String> {
    let path = muse_action_path()?;
    match std::fs::read_to_string(path) {
        Ok(action) => valid_action(&action).then_some(action),
        Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => None,
        Err(failure) => {
            log::warn!("Could not read Muse action cache: {failure}");
            None
        }
    }
}
fn valid_action(action: &str) -> bool {
    action.len() >= 40
        && action
            .bytes()
            .all(|value| value.is_ascii_digit() || (b'a'..=b'f').contains(&value))
}
fn save_muse_action(action: &str) {
    let Some(path) = muse_action_path() else {
        return;
    };
    let result = path
        .parent()
        .map(std::fs::create_dir_all)
        .transpose()
        .and_then(|_| std::fs::write(path, action));
    if let Err(failure) = result {
        log::warn!("Could not save Muse action cache: {failure}");
    }
}

struct ExpansionProvider {
    id: ProviderId,
    action: Mutex<Option<String>>,
}

fn error(kind: &str, message: impl Into<String>) -> ProviderErrorPayload {
    ProviderErrorPayload {
        code: 1,
        message: message.into(),
        kind: Some(kind.into()),
        ..Default::default()
    }
}
fn malformed(field: &str) -> ProviderErrorPayload {
    error(
        "parseFailure",
        format!("Invalid provider response: {field}"),
    )
}
fn clean(value: &str) -> Option<String> {
    let value = value.trim();
    let value = if (value.starts_with('"') && value.ends_with('"'))
        || (value.starts_with('\'') && value.ends_with('\''))
    {
        value.get(1..value.len().saturating_sub(1)).unwrap_or("")
    } else {
        value
    };
    (!value.trim().is_empty()).then(|| value.trim().to_owned())
}
fn text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}
fn regex(pattern: &str) -> Result<Regex> {
    Regex::new(pattern).map_err(|e| error("internal", e.to_string()))
}
fn number(value: &Value, field: &str, strings: bool) -> Result<Option<f64>> {
    if value.is_null() {
        return Ok(None);
    }
    let parsed = value.as_f64().or_else(|| {
        if strings {
            value.as_str().and_then(|value| value.trim().parse().ok())
        } else {
            None
        }
    });
    parsed
        .filter(|value| value.is_finite())
        .map(Some)
        .ok_or_else(|| malformed(field))
}
fn required_number(value: &Value, field: &str) -> Result<f64> {
    number(value, field, false)?.ok_or_else(|| malformed(field))
}
fn iso(value: &str) -> Result<String> {
    OffsetDateTime::parse(value, &Rfc3339)
        .map_err(|_| malformed("timestamp"))?
        .format(&Rfc3339)
        .map_err(|_| malformed("timestamp"))
}
fn timestamp(now: OffsetDateTime) -> Result<String> {
    now.format(&Rfc3339).map_err(|_| malformed("clock"))
}
fn seconds(value: &Value) -> Option<String> {
    value
        .as_f64()
        .filter(|value| value.is_finite())
        .and_then(|value| OffsetDateTime::from_unix_timestamp_nanos((value * 1e9) as i128).ok())
        .and_then(|date| date.format(&Rfc3339).ok())
}
fn percent(used: f64, limit: f64) -> f64 {
    (used / limit * 100.0).clamp(0.0, 100.0)
}
fn usd(value: f64) -> String {
    format!("${value:.2}")
}

struct Response {
    status: u16,
    body: String,
    location: Option<String>,
    retry_after: Option<String>,
}
trait Transport {
    fn delay(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
    fn get_retry(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response> {
        let first = self.request("GET", url, headers, None);
        let retry = match &first {
            Ok(response) => matches!(response.status, 408 | 429 | 500 | 502 | 503 | 504),
            Err(failure) => failure.kind.as_deref() == Some("networkFailure"),
        };
        if !retry {
            return first;
        }
        let delay = first
            .as_ref()
            .ok()
            .and_then(|response| response.retry_after.as_deref())
            .and_then(|value| value.trim().parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
            .unwrap_or(1.0)
            .min(10.0);
        self.delay(Duration::from_secs_f64(delay));
        self.request("GET", url, headers, None)
    }

    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<Response>;
}
struct Http(ureq::Agent);
impl Http {
    fn new() -> Self {
        Self(
            ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(Duration::from_secs(15))
                .build(),
        )
    }
}
impl Transport for Http {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<Response> {
        let mut request = self.0.request(method, url);
        for (key, value) in headers {
            request = request.set(key, value);
        }
        let response = match body {
            Some(body) => request.send_string(body),
            None => request.call(),
        };
        let response = match response {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(_) => return Err(error("networkFailure", "Provider network request failed.")),
        };
        let status = response.status();
        let location = response.header("location").map(str::to_owned);
        let retry_after = response.header("retry-after").map(str::to_owned);
        let body = response
            .into_string()
            .map_err(|_| error("networkFailure", "Could not read provider response."))?;
        Ok(Response {
            status,
            body,
            location,
            retry_after,
        })
    }
}
fn check(response: &Response, provider: &str) -> Result<()> {
    if response.status == 200 {
        return Ok(());
    }
    let kind = match response.status {
        401 => "authenticationExpired",
        403 => "permissionDenied",
        429 => "rateLimited",
        500..=599 => "providerUnavailable",
        _ => "apiFailure",
    };
    let mut failure = serde_json::to_value(error(
        kind,
        format!("{provider} returned HTTP {}.", response.status),
    ))
    .map_err(|_| malformed("error"))?;
    failure["retryAfterSeconds"] = json!(
        response
            .retry_after
            .as_deref()
            .and_then(|value| value.parse::<f64>().ok())
            .filter(|value| value.is_finite() && *value >= 0.0)
    );
    serde_json::from_value(failure)
        .map_err(|_| malformed("error"))
        .and_then(Err)
}
fn decode(response: &Response) -> Result<Value> {
    serde_json::from_str(&response.body).map_err(|_| malformed("JSON"))
}
fn payload(
    id: ProviderId,
    mut usage: Value,
    now: OffsetDateTime,
    web: bool,
) -> Result<ProviderPayload> {
    if let Some(sections) = usage.get_mut("details").and_then(Value::as_array_mut) {
        for section in sections {
            if let Some(rows) = section.get_mut("rows").and_then(Value::as_array_mut) {
                for row in rows {
                    if let Some(fraction) = row["progress"].as_f64() {
                        row["progress"] = json!({"used":fraction,"total":1.0});
                    }
                }
            }
        }
    }
    usage["updatedAt"] = json!(timestamp(now)?);
    if let Some(cost) = usage
        .get_mut("providerCost")
        .filter(|value| value.is_object())
    {
        cost["updatedAt"] = json!(timestamp(now)?);
    }
    if let Some(identity) = usage.get_mut("identity").filter(|value| value.is_object()) {
        identity["providerID"] = json!(id.to_string());
    }
    serde_json::from_value(
        json!({"provider":id.to_string(), "source":if web {"web"} else {"api"}, "usage":usage}),
    )
    .map_err(|failure| {
        error(
            "parseFailure",
            format!("Shared provider model rejected projection: {failure}"),
        )
    })
}

impl Provider for ExpansionProvider {
    fn id(&self) -> ProviderId {
        self.id
    }
    fn display_name(&self) -> &'static str {
        match self.id {
            ProviderId::Moonshot => "Moonshot / Kimi Open Platform",
            ProviderId::Munito => "Munito",
            ProviderId::MuseAI => "Muse (muse.ai)",
            ProviderId::Nous => "Nous Portal",
            ProviderId::OpenDesign => "OpenDesign",
            _ => unreachable!(),
        }
    }
    fn fetch(&self, context: &ProviderFetchContext) -> Result<ProviderPayload> {
        let web = matches!(self.id, ProviderId::MuseAI | ProviderId::OpenDesign);
        if !matches!(context.source_mode(), ProviderSourceMode::Auto)
            && context.source_mode()
                != if web {
                    ProviderSourceMode::Web
                } else {
                    ProviderSourceMode::Api
                }
        {
            return Err(error("configuration", "Unsupported provider source mode."));
        }
        let transport = Http::new();
        let environment: HashMap<String, String> = std::env::vars().collect();
        let usage = match self.id {
            ProviderId::Moonshot => {
                let (origin, key) = moonshot_credentials(&context.provider_config, &environment)?;
                let bearer = format!("Bearer {key}");
                let response = transport.request(
                    "GET",
                    &format!("{origin}/v1/users/me/balance"),
                    &[("Authorization", &bearer), ("Accept", "application/json")],
                    None,
                )?;
                if response.status != 200 {
                    return Err(error(
                        "apiFailure",
                        format!("Moonshot API error: HTTP {}", response.status),
                    ));
                }
                moonshot(&decode(&response)?, origin.ends_with(".cn"))?
            }
            ProviderId::Munito => {
                let key = context
                    .provider_config
                    .api_key
                    .as_deref()
                    .and_then(clean)
                    .or_else(|| {
                        environment
                            .get("MUNITO_API_KEY")
                            .and_then(|value| clean(value))
                    })
                    .or_else(|| {
                        environment
                            .get("MUNITO_ADMIN_KEY")
                            .and_then(|value| clean(value))
                    })
                    .ok_or_else(|| {
                        error(
                            "missingCredential",
                            "Set a Munito admin API key in Settings or MUNITO_API_KEY.",
                        )
                    })?;
                fetch_munito(&transport, &key)?
            }
            ProviderId::Nous => {
                let credential = nous_credentials(&environment, context.now)?;
                let bearer = format!("Bearer {}", credential.token);
                let response = transport.request(
                    "GET",
                    &format!("{}/api/oauth/account", credential.portal),
                    &[("Authorization", &bearer)],
                    None,
                )?;
                check(&response, "Nous Portal")?;
                nous(&decode(&response)?)?
            }
            ProviderId::MuseAI | ProviderId::OpenDesign => {
                let domain = if self.id == ProviderId::MuseAI {
                    "muse.ai"
                } else {
                    "amr-api.open-design.ai"
                };
                let sessions = cookie_sessions(context, domain)?;
                let mut rejected = false;
                let mut result = None;
                for cookie in sessions {
                    let attempt = if self.id == ProviderId::MuseAI {
                        self.fetch_muse(&transport, &cookie)
                    } else {
                        fetch_opendesign(&transport, &cookie)
                    };
                    match attempt {
                        Ok(usage) => {
                            result = Some(usage);
                            break;
                        }
                        Err(failure)
                            if failure.kind.as_deref() == Some("authenticationExpired") =>
                        {
                            rejected = true
                        }
                        Err(failure) => return Err(failure),
                    }
                }
                result.ok_or_else(|| {
                    error(
                        if rejected {
                            "authenticationExpired"
                        } else {
                            "missingCredential"
                        },
                        format!("Sign in to {domain}, then refresh."),
                    )
                })?
            }
            _ => unreachable!(),
        };
        if self.id == ProviderId::MuseAI {
            match self.action.lock() {
                Ok(action) => {
                    if let Some(action) = action.as_deref() {
                        save_muse_action(action);
                    }
                }
                Err(failure) => log::warn!("Could not save Muse action cache: {failure}"),
            }
        }
        payload(self.id, usage, context.now, web)
    }
}

fn cookie_sessions(context: &ProviderFetchContext, domain: &str) -> Result<Vec<String>> {
    use crate::config::ProviderCookieSource;
    match context
        .provider_config
        .cookie_source
        .as_ref()
        .unwrap_or(&ProviderCookieSource::Auto)
    {
        ProviderCookieSource::Off => Err(error(
            "missingCredential",
            format!("{domain} cookies are disabled."),
        )),
        ProviderCookieSource::Manual => crate::browser_cookies::resolve(
            Some(&ProviderCookieSource::Manual),
            context.provider_config.cookie_header.as_deref(),
            &[domain],
            &[],
            context.now.unix_timestamp(),
        )
        .map(|header| vec![header])
        .map_err(|_| error("missingCredential", "Set a valid manual Cookie header.")),
        ProviderCookieSource::Auto => {
            let home = dirs::home_dir()
                .ok_or_else(|| error("missingCredential", "Home directory unavailable."))?;
            let discovery = crate::browser_cookies::discover(
                &home,
                &[domain],
                &[],
                context.now.unix_timestamp(),
            );
            if discovery.sessions.is_empty() && !discovery.failures.is_empty() {
                return Err(error(
                    "missingCredential",
                    format!(
                        "Could not import {domain} cookies: {:?}. A manual Cookie header is supported.",
                        discovery
                            .failures
                            .iter()
                            .map(|(_, failure)| failure)
                            .collect::<Vec<_>>()
                    ),
                ));
            }
            Ok(discovery
                .sessions
                .into_iter()
                .map(|session| session.header)
                .collect())
        }
    }
}

fn moonshot_credentials(
    config: &crate::config::ProviderConfig,
    environment: &HashMap<String, String>,
) -> Result<(&'static str, String)> {
    let region = |value: Option<&str>| {
        if value
            .and_then(clean)
            .is_some_and(|value| value.eq_ignore_ascii_case("china"))
        {
            "china"
        } else {
            "international"
        }
    };
    let environment_region = region(environment.get("MOONSHOT_REGION").map(String::as_str));
    let selected = config
        .region
        .as_deref()
        .map(|value| region(Some(value)))
        .unwrap_or(environment_region);
    let configured_region = config
        .extra
        .get("apiKeyRegion")
        .and_then(Value::as_str)
        .unwrap_or_else(|| config.region.as_deref().unwrap_or("international"));
    let key = if configured_region == selected {
        config.api_key.as_deref().and_then(clean)
    } else {
        None
    }
    .or_else(|| {
        if environment
            .get("CODEXBAR_MOONSHOT_API_KEY_REGION")
            .and_then(|value| clean(value))
            .is_some_and(|value| value.eq_ignore_ascii_case(selected))
        {
            environment
                .get("CODEXBAR_MOONSHOT_API_KEY")
                .and_then(|value| clean(value))
        } else {
            None
        }
    })
    .or_else(|| {
        if selected == environment_region {
            ["MOONSHOT_API_KEY", "MOONSHOT_KEY"]
                .iter()
                .find_map(|key| environment.get(*key).and_then(|value| clean(value)))
        } else {
            None
        }
    })
    .ok_or_else(|| {
        error(
            "missingCredential",
            "Missing Moonshot API key for the selected region.",
        )
    })?;
    Ok((
        if selected == "china" {
            "https://api.moonshot.cn"
        } else {
            "https://api.moonshot.ai"
        },
        key,
    ))
}
fn moonshot(root: &Value, china: bool) -> Result<Value> {
    let code = root["code"]
        .as_f64()
        .filter(|value| value.fract() == 0.0)
        .ok_or_else(|| malformed("code"))?;
    let scode = root["scode"].as_str().ok_or_else(|| malformed("scode"))?;
    let status = root["status"]
        .as_bool()
        .ok_or_else(|| malformed("status"))?;
    let balance = required_number(&root["data"]["available_balance"], "available_balance")?;
    let cash = required_number(&root["data"]["cash_balance"], "cash_balance")?;
    required_number(&root["data"]["voucher_balance"], "voucher_balance")?;
    if code != 0.0 || !status {
        return Err(error(
            "apiFailure",
            format!("Moonshot API error: code {code}, scode {scode}"),
        ));
    }
    let symbol = if china { "CN¥" } else { "$" };
    let deficit = if cash < 0.0 {
        format!(" · {symbol}{:.2} in deficit", cash.abs())
    } else {
        String::new()
    };
    Ok(json!({"identity":{"loginMethod":format!("Balance: {symbol}{balance:.2}{deficit}")}}))
}

fn fetch_munito(transport: &dyn Transport, key: &str) -> Result<Value> {
    let bearer = format!("Bearer {key}");
    let headers = [("Authorization", bearer.as_str())];
    let response = transport.get_retry("https://api.munito.ai/admin/v1/limits", &headers)?;
    if response.status == 403 {
        return Err(error(
            "permissionDenied",
            "Munito rejected the key: the Admin API needs a key with Read account data permission.",
        ));
    }
    if let Err(mut failure) = check(&response, "Munito") {
        // The transport already consumed the one transient retry allowed by the source.
        failure.retry_after_seconds = None;
        return Err(failure);
    }
    let organization =
        match transport.get_retry("https://api.munito.ai/admin/v1/organization", &headers) {
            Ok(response) if response.status == 200 => serde_json::from_str(&response.body).ok(),
            _ => None,
        };
    munito(&decode(&response)?, organization.as_ref())
}
fn munito(root: &Value, organization: Option<&Value>) -> Result<Value> {
    let periods = root["periods"]
        .as_array()
        .ok_or_else(|| malformed("periods"))?;
    let money = |value: &Value, field: &str| -> Result<Option<f64>> {
        if let Some(value) = value.as_str()
            && !regex(r"^\s*-?\d+(?:\.\d+)?\s*$")?.is_match(value)
        {
            return Err(malformed(field));
        }
        let amount = number(value, field, true)?;
        if amount.is_some_and(|value| value < 0.0) {
            return Err(malformed(field));
        }
        Ok(amount)
    };
    let mut selected = HashMap::new();
    for entry in periods {
        if !entry.is_object() {
            return Err(malformed("period"));
        }
        let Some(kind @ ("day" | "month")) = text(&entry["period"]) else {
            continue;
        };
        let spent = money(&entry["spent_usd"], "spend")?.ok_or_else(|| malformed("spend"))?;
        let limit = money(&entry["limit_usd"], "limit")?;
        let organization_limit = money(&entry["organization_limit_usd"], "organization limit")?;
        let account_limit = money(&entry["account_limit_usd"], "account limit")?;
        let stopped = text(&entry["stopped_until"]).map(iso).transpose()?;
        selected
            .entry(kind)
            .or_insert((spent, limit, organization_limit, account_limit, stopped));
    }
    let mut usage =
        json!({"identity":{"loginMethod":"Admin API key"},"details":[],"dataConfidence":"exact"});
    let mut rows = Vec::new();
    for (kind, label, slot) in [
        ("day", "Today", "primary"),
        ("month", "This month", "secondary"),
    ] {
        let Some((spent, limit, organization_limit, account_limit, stopped)) = selected.get(kind)
        else {
            continue;
        };
        let positive = limit.filter(|limit| *limit > 0.0);
        if let Some(limit) = positive {
            usage[slot] = json!({"usedPercent":percent(*spent,limit)});
            if kind == "day" {
                usage[slot]["windowMinutes"] = json!(1440);
            }
        }
        rows.push(json!({"label":label,"value":positive.map(|limit|format!("{} of {}",usd(*spent),usd(limit))).unwrap_or_else(||usd(*spent)),"progress":positive.map(|limit|(*spent/limit).min(1.0)),"usageValue":spent}));
        for (suffix, amount) in [
            ("organization limit", organization_limit),
            ("account limit", account_limit),
        ] {
            if let Some(amount) = amount.filter(|amount| *amount > 0.0 && Some(*amount) != *limit) {
                rows.push(json!({"label":format!("{label} {suffix}"),"value":usd(amount)}));
            }
        }
        if let Some(stopped) = stopped {
            rows.push(json!({"label":format!("{label} stopped until"),"value":stopped}));
        }
    }
    if let Some(tier) = text(&root["usage_tier"])
        .or_else(|| organization.and_then(|value| text(&value["usage_tier"])))
    {
        rows.push(json!({"label":"Usage tier","value":tier}));
    }
    let mut details = Vec::new();
    if !rows.is_empty() {
        details.push(json!({"title":"Spend limits","rows":rows}));
    }
    if let Some(organization) = organization {
        usage["identity"]["accountOrganization"] = json!(text(&organization["name"]));
        usage["identity"]["accountID"] = json!(text(&organization["id"]));
        let mut rows = Vec::new();
        if let Some(status) = text(&organization["status"]) {
            let mut chars = status.chars();
            let capitalized = chars
                .next()
                .map(|first| first.to_uppercase().to_string() + chars.as_str())
                .unwrap_or_default();
            rows.push(json!({"label":"Status","value":capitalized}));
        }
        if let Some(region) = text(&organization["data_region"]) {
            rows.push(json!({"label":"Data region","value":region}));
        }
        if !rows.is_empty() {
            details.push(json!({"title":"Organization","rows":rows}));
        }
    }
    if let Some((spent, limit, _, _, _)) = selected.get("month").or_else(|| selected.get("day")) {
        usage["providerCost"] = json!({"used":spent,"limit":limit.unwrap_or(0.0),"currencyCode":"USD","period":if selected.contains_key("month") {"This month"} else {"Today"}});
    }
    usage["details"] = json!(details);
    Ok(usage)
}

struct NousCredential {
    token: String,
    portal: String,
}
fn jwt_expiry(token: &str) -> Option<OffsetDateTime> {
    let parts: Vec<_> = token.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(parts.get(1)?.trim_end_matches('='))
        .ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    let seconds = value["exp"].as_f64()?;
    OffsetDateTime::from_unix_timestamp_nanos((seconds * 1e9) as i128).ok()
}
fn portal_origin(raw: &str) -> Option<String> {
    let value = clean(raw)?;
    let value = value.trim_end_matches('/');
    let remainder = value.strip_prefix("https://")?;
    if remainder.is_empty()
        || remainder.contains(['/', '@', '?', '#', '\\'])
        || remainder.chars().any(char::is_whitespace)
    {
        return None;
    }
    Some(value.to_owned())
}
fn nous_portal(environment: &HashMap<String, String>, stored: Option<&str>) -> String {
    for key in ["NOUS_PORTAL_BASE_URL", "HERMES_PORTAL_BASE_URL"] {
        if let Some(origin) = environment.get(key).and_then(|value| portal_origin(value)) {
            return origin;
        }
    }
    if let Some(origin) = stored.and_then(portal_origin) {
        let host = origin
            .trim_start_matches("https://")
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if host == "nousresearch.com" || host.ends_with(".nousresearch.com") {
            return origin;
        }
        log::warn!("Nous ignored an untrusted portal host in the Hermes auth file");
    }
    "https://portal.nousresearch.com".into()
}
fn stored_nous(root: &Value) -> Option<&Value> {
    let valid = |value: &Value| value["access_token"].as_str().and_then(clean).is_some();
    if valid(&root["providers"]["nous"]) {
        return Some(&root["providers"]["nous"]);
    }
    if let Some(pool) = root["credential_pool"]["nous"].as_array() {
        let date = |value: &Value| {
            value
                .as_str()
                .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
                .map(|date| date.unix_timestamp_nanos())
                .unwrap_or(0)
        };
        if let Some(selected) = pool
            .iter()
            .filter(|value| valid(value))
            .max_by_key(|value| {
                let access = if value["expires_at"]
                    .as_str()
                    .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
                    .is_some()
                {
                    date(&value["expires_at"])
                } else {
                    value["access_token"]
                        .as_str()
                        .and_then(jwt_expiry)
                        .map(|date| date.unix_timestamp_nanos())
                        .unwrap_or(0)
                };
                (
                    date(&value["agent_key_expires_at"]),
                    access,
                    std::cmp::Reverse(value["priority"].as_i64().unwrap_or(0)),
                )
            })
        {
            return Some(selected);
        }
    }
    valid(root).then_some(root)
}
fn nous_credentials(
    environment: &HashMap<String, String>,
    now: OffsetDateTime,
) -> Result<NousCredential> {
    let expired = |expiry: Option<OffsetDateTime>| {
        expiry.is_some_and(|expiry| (expiry - now).as_seconds_f64() <= 60.0)
    };
    if let Some(token) = environment
        .get("NOUS_PORTAL_ACCESS_TOKEN")
        .and_then(|value| clean(value))
    {
        if expired(jwt_expiry(&token)) {
            return Err(error(
                "authenticationExpired",
                "Nous environment token expired. Run hermes to refresh your login.",
            ));
        }
        return Ok(NousCredential {
            token,
            portal: nous_portal(environment, None),
        });
    }
    let home = environment
        .get("HOME")
        .and_then(|value| clean(value))
        .map(std::path::PathBuf::from)
        .or_else(dirs::home_dir)
        .ok_or_else(|| error("missingCredential", "Home directory unavailable."))?;
    let root = environment
        .get("HERMES_HOME")
        .and_then(|value| clean(value))
        .map(|value| {
            if value == "~" {
                home.clone()
            } else if let Some(path) = value.strip_prefix("~/") {
                home.join(path)
            } else {
                std::path::PathBuf::from(value)
            }
        })
        .unwrap_or_else(|| home.join(".hermes"));
    let mut saw_file = false;
    let mut saw_expired = false;
    for name in ["auth.json", "shared/nous_auth.json"] {
        let bytes = match std::fs::read(root.join(name)) {
            Ok(bytes) => {
                saw_file = true;
                bytes
            }
            Err(failure) if failure.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                saw_file = true;
                continue;
            }
        };
        let Ok(root) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        let Some(state) = stored_nous(&root) else {
            continue;
        };
        let Some(token) = state["access_token"].as_str().and_then(clean) else {
            continue;
        };
        let expiry = state["expires_at"]
            .as_str()
            .and_then(|value| OffsetDateTime::parse(value, &Rfc3339).ok())
            .or_else(|| jwt_expiry(&token));
        if expired(expiry) {
            saw_expired = true;
            continue;
        }
        return Ok(NousCredential {
            token,
            portal: nous_portal(environment, state["portal_base_url"].as_str()),
        });
    }
    Err(error(
        if saw_expired {
            "authenticationExpired"
        } else {
            "missingCredential"
        },
        if saw_expired {
            "Nous session expired. Run hermes to refresh your login."
        } else if saw_file {
            "Hermes auth file is invalid or unreadable."
        } else {
            "No Nous credential found. Run hermes to sign in."
        },
    ))
}
fn nous(root: &Value) -> Result<Value> {
    if !root.is_object() && !root.is_null() {
        return Err(malformed("account object"));
    }
    if !root["error"].is_null()
        && root["error"] != false
        && root["error"] != ""
        && root["error"] != 0
    {
        return Err(error(
            "apiFailure",
            "Nous account endpoint reported an error.",
        ));
    }
    for name in [
        "subscription",
        "paid_service_access",
        "user",
        "organisation",
    ] {
        if !root[name].is_null() && !root[name].is_object() {
            return Err(malformed(name));
        }
    }
    let subscription = &root["subscription"];
    let access = &root["paid_service_access"];
    let monthly = number(&subscription["monthly_credits"], "monthly_credits", true)?;
    if monthly.is_some_and(|value| value < 0.0) {
        return Err(malformed("monthly_credits"));
    }
    let remaining = match number(
        &subscription["credits_remaining"],
        "credits_remaining",
        true,
    )? {
        Some(value) => Some(value),
        None => number(
            &access["subscription_credits_remaining"],
            "subscription_credits_remaining",
            true,
        )?,
    };
    let rollover = number(&subscription["rollover_credits"], "rollover_credits", true)?;
    let purchased = match number(
        &root["purchased_credits_remaining"],
        "purchased_credits_remaining",
        true,
    )? {
        Some(value) => Some(value),
        None => number(
            &access["purchased_credits_remaining"],
            "purchased_credits_remaining",
            true,
        )?,
    };
    let total = number(
        &access["total_usable_credits"],
        "total_usable_credits",
        true,
    )?;
    if [monthly, remaining, rollover, purchased, total]
        .iter()
        .all(Option::is_none)
    {
        return Err(malformed("no credit amounts"));
    }
    let renewal = if subscription["current_period_end"].is_null() {
        None
    } else {
        Some(iso(subscription["current_period_end"]
            .as_str()
            .ok_or_else(|| malformed("current_period_end"))?)?)
    };
    let mut rows = Vec::new();
    if let Some(remaining) = remaining {
        let grant = monthly
            .filter(|value| *value > 0.0)
            .map(|value| format!(" of {}", usd(value)))
            .unwrap_or_default();
        rows.push(json!({"label":"Subscription credits","value":format!("{}{grant} left",usd(remaining.max(0.0)))}));
    } else if let Some(monthly) = monthly {
        rows.push(json!({"label":"Monthly grant","value":usd(monthly)}));
    }
    if let Some(rollover) = rollover.filter(|value| *value > 0.0) {
        rows.push(json!({"label":"Rollover credits","value":usd(rollover)}));
    }
    if let Some(renewal) = &renewal {
        rows.push(json!({"label":"Renews","value":renewal}));
    }
    let mut details = Vec::new();
    if !rows.is_empty() {
        details.push(json!({"title":"Subscription","rows":rows}));
    }
    let mut rows = Vec::new();
    if let Some(purchased) = purchased {
        rows.push(json!({"label":"Top-up credits","value":usd(purchased)}));
    }
    if let Some(total) = total {
        rows.push(json!({"label":"Total usable","value":usd(total)}));
    }
    if !rows.is_empty() {
        details.push(json!({"title":"Credits","rows":rows}));
    }
    let primary = match (monthly, remaining) {
        (Some(monthly), Some(remaining)) if monthly > 0.0 => {
            json!({"usedPercent":percent((monthly-remaining.max(0.0)).max(0.0),monthly),"resetsAt":renewal})
        }
        _ => Value::Null,
    };
    Ok(
        json!({"primary":primary,"details":details,"subscriptionRenewsAt":renewal,"dataConfidence":"exact","identity":{
            "accountEmail":text(&root["user"]["email"]),"accountOrganization":text(&root["organisation"]["name"]),
            "loginMethod":text(&subscription["plan"]).or_else(||(access["has_active_subscription"] == true).then_some("Subscription"))
        }}),
    )
}

fn fetch_opendesign(transport: &dyn Transport, cookie: &str) -> Result<Value> {
    let origin = "https://amr-api.open-design.ai/api/v1/workspaces";
    let response = transport.request(
        "GET",
        &format!("{origin}/current"),
        &[("Cookie", cookie), ("Accept", "application/json")],
        None,
    )?;
    check(&response, "OpenDesign")?;
    let workspace = decode(&response)?;
    let id = text(&workspace["workspaceId"])
        .filter(|value| {
            value.len() <= 128
                && value
                    .bytes()
                    .all(|value| value.is_ascii_alphanumeric() || value == b'_' || value == b'-')
        })
        .ok_or_else(|| malformed("workspaceId"))?;
    let response = transport.request(
        "GET",
        &format!("{origin}/{id}/billing/coding-plan-usage"),
        &[
            ("Cookie", cookie),
            ("Accept", "application/json"),
            ("X-Vela-Workspace-Id", id),
        ],
        None,
    )?;
    if response.status == 408 {
        return Err(error(
            "providerUnavailable",
            "OpenDesign request timed out.",
        ));
    }
    check(&response, "OpenDesign")?;
    opendesign(&workspace, &decode(&response)?)
}
fn opendesign(workspace: &Value, usage: &Value) -> Result<Value> {
    let id = text(&workspace["workspaceId"]).ok_or_else(|| malformed("workspaceId"))?;
    if usage["workspaceId"].as_str() != Some(id) {
        return Err(malformed("workspaceId mismatch"));
    }
    let eligible = usage["eligible"]
        .as_bool()
        .ok_or_else(|| malformed("eligible"))?;
    let windows = usage["windows"]
        .as_array()
        .ok_or_else(|| malformed("windows"))?;
    let unavailable = || {
        error(
            "providerUnavailable",
            "OpenDesign subscription usage is unavailable for this workspace.",
        )
    };
    if !eligible {
        return Err(unavailable());
    }
    let mut result = json!({"identity":{"accountID":id,"accountOrganization":text(&workspace["workspaceName"]),"loginMethod":text(&usage["tier"]).or_else(||text(&workspace["personalMembershipTier"]))}});
    let credits = |value: &Value| -> Result<f64> {
        if let Some(value) = value.as_str()
            && !regex(r"^\d+(\.\d+)?$")?.is_match(value)
        {
            return Err(malformed("credits"));
        }
        number(value, "credits", true)?
            .filter(|value| *value >= 0.0 && *value <= 9_007_199_254_740_991.0)
            .ok_or_else(|| malformed("credits"))
    };
    for (duration, slot) in [(18000, "primary"), (604800, "secondary")] {
        let matches: Vec<_> = windows
            .iter()
            .filter(|window| window["durationSeconds"].as_f64() == Some(duration as f64))
            .collect();
        if matches.len() > 1 {
            return Err(malformed("duplicate window"));
        }
        let Some(window) = matches.first() else {
            continue;
        };
        let used = credits(&window["usedCredits"])?;
        let limit = credits(&window["limitCredits"])?;
        if limit <= 0.0 {
            return Err(malformed("limitCredits"));
        }
        result[slot] = json!({"usedPercent":percent(used,limit),"windowMinutes":duration/60,"quotaLimit":limit,"quotaUnit":"credits","resetsAt":text(&window["resetsAt"]).and_then(|value|iso(value).ok())});
    }
    if result["primary"].is_null() && result["secondary"].is_null() {
        return Err(unavailable());
    }
    Ok(result)
}

const MUSE_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";
fn muse_signed_out(response: &Response) -> bool {
    matches!(response.status, 401 | 403)
        || response
            .location
            .as_deref()
            .is_some_and(|value| value.starts_with("https://auth.muse.ai/"))
}
fn muse_stale(response: &Response) -> bool {
    response.status == 404
        && response
            .body
            .to_ascii_lowercase()
            .contains("server action not found")
}
fn muse_post(transport: &dyn Transport, cookie: &str, action: &str) -> Result<Response> {
    transport.request(
        "POST",
        "https://muse.ai/",
        &[
            ("Cookie", cookie),
            ("Accept", "text/x-component"),
            ("Next-Action", action),
            ("Origin", "https://muse.ai"),
            ("Sec-Fetch-Site", "same-origin"),
            ("Sec-Fetch-Mode", "cors"),
            ("Sec-Fetch-Dest", "empty"),
            ("User-Agent", MUSE_AGENT),
            ("Content-Type", "application/json"),
        ],
        Some(r#"[{"includeAgreement":true}]"#),
    )
}
fn chunk_paths(text: &str) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    for found in regex(r"static/chunks/[\w~.-]+\.js")?.find_iter(text) {
        let path = format!("/_next/{}", found.as_str());
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    Ok(paths)
}
fn muse_chunk(transport: &dyn Transport, path: &str) -> String {
    match transport.request(
        "GET",
        &format!("https://muse.ai{path}"),
        &[("Accept", "*/*"), ("User-Agent", MUSE_AGENT)],
        None,
    ) {
        Ok(response) if response.status == 200 => response.body,
        _ => String::new(),
    }
}
fn discover_muse(transport: &dyn Transport, cookie: &str) -> Result<String> {
    let page = transport.request(
        "GET",
        "https://muse.ai/",
        &[
            ("Cookie", cookie),
            ("Accept", "text/html"),
            ("User-Agent", MUSE_AGENT),
        ],
        None,
    )?;
    if muse_signed_out(&page) {
        return Err(error("authenticationExpired", "muse.ai session expired."));
    }
    check(&page, "muse.ai")?;
    let paths: Vec<_> = chunk_paths(&page.body)?.into_iter().take(96).collect();
    let mut text = String::new();
    for batch in paths.chunks(8) {
        for path in batch {
            text.push('\n');
            text.push_str(&muse_chunk(transport, path));
        }
        if text.len() > 8 * 1024 * 1024 {
            break;
        }
        let module_pattern = regex(r"\.A\((\d+)\)\.then\(\(\{[^}]*Settings")?;
        let Some(module) = module_pattern
            .captures(&text)
            .and_then(|captures| captures.get(1))
        else {
            continue;
        };
        let loader_pattern = regex(&format!(
            r"[,{{\[]{},\w+=>\{{\w+\.v\(\w+=>Promise\.all\(\[([^\]]*)",
            module.as_str()
        ))?;
        let Some(loader) = loader_pattern
            .captures(&text)
            .and_then(|captures| captures.get(1))
        else {
            continue;
        };
        for path in chunk_paths(loader.as_str())?.into_iter().take(32) {
            let body = muse_chunk(transport, &path);
            if let Some(action) =
                regex(r#""([0-9a-f]{40,})",[^"]{0,200}"fetchSubscriptionAction""#)?
                    .captures(&body)
                    .and_then(|captures| captures.get(1))
            {
                return Ok(action.as_str().into());
            }
        }
        break;
    }
    Err(error(
        "parseFailure",
        "Could not find a working muse.ai subscription action. Refresh to retry.",
    ))
}
impl ExpansionProvider {
    fn fetch_muse(&self, transport: &dyn Transport, cookie: &str) -> Result<Value> {
        let cached = self
            .action
            .lock()
            .map_err(|_| error("internal", "Muse action cache unavailable."))?
            .clone();
        let (response, action) = if let Some(action) = cached {
            let response = muse_post(transport, cookie, &action)?;
            if !muse_stale(&response) {
                (response, action)
            } else {
                *self
                    .action
                    .lock()
                    .map_err(|_| error("internal", "Muse action cache unavailable."))? = None;
                let action = discover_muse(transport, cookie)?;
                (muse_post(transport, cookie, &action)?, action)
            }
        } else {
            let action = discover_muse(transport, cookie)?;
            (muse_post(transport, cookie, &action)?, action)
        };
        if muse_signed_out(&response) {
            return Err(error(
                "authenticationExpired",
                "muse.ai session expired. Sign in and refresh.",
            ));
        }
        if muse_stale(&response) {
            return Err(error(
                "parseFailure",
                "muse.ai subscription action changed. Refresh to retry.",
            ));
        }
        check(&response, "muse.ai")?;
        let result = muse(&response.body)?;
        *self
            .action
            .lock()
            .map_err(|_| error("internal", "Muse action cache unavailable."))? = Some(action);
        Ok(result)
    }
}
fn muse(body: &str) -> Result<Value> {
    let mut subscription = None;
    for line in body.lines() {
        let Some((prefix, value)) = line.split_once(':') else {
            continue;
        };
        if prefix.is_empty() || !prefix.bytes().all(|value| value.is_ascii_hexdigit()) {
            continue;
        }
        if let Ok(row) = serde_json::from_str::<Value>(value)
            && row["success"] == true
        {
            subscription = Some(row["subscription"].clone());
        }
    }
    let subscription = subscription.ok_or_else(|| malformed("muse.ai subscription"))?;
    let used = required_number(&subscription["usage"]["percentUsed"], "percentUsed")?;
    let tokens_left = |label: &Value| -> Result<Option<String>> {
        Ok(label.as_str().and_then(|label| {
            regex(r"\(([^()]+ tokens left)\)")
                .ok()?
                .captures(label)
                .and_then(|captures| captures.get(1))
                .map(|value| value.as_str().into())
        }))
    };
    let mut details = Vec::new();
    if let (Some(balance), Some(total)) = (
        subscription["topupBalance"].as_f64(),
        subscription["topupTotal"].as_f64(),
    ) && total > 0.0
    {
        details.push(json!({"rows":[{"label":subscription["topupRowLabel"].as_str().unwrap_or("Additional tokens"),"value":tokens_left(&subscription["topupRowValueLabel"])? .or_else(||subscription["topupRowValueLabel"].as_str().map(str::to_owned)).unwrap_or_else(||format!("{} left",usd(balance/1e6))),"progress":((total-balance)/total).clamp(0.0,1.0)}]}));
    }
    Ok(
        json!({"primary":{"usedPercent":used.clamp(0.0,100.0),"windowMinutes":10080,"resetsAt":seconds(&subscription["usage"]["resetsAt"]),"resetDescription":tokens_left(&subscription["usageRowValueLabel"])?},"details":details,"subscriptionRenewsAt":seconds(&subscription["agreement"]["currentPeriodEndTime"]),"identity":{"loginMethod":subscription["tier"]["name"].as_str().or_else(||subscription["usageRowLabel"].as_str())},"dataConfidence":"percentOnly"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    type RecordedRequest = (String, String, Vec<(String, String)>, Option<String>);
    struct Fixture {
        responses: Mutex<VecDeque<Response>>,
        requests: Mutex<Vec<RecordedRequest>>,
    }
    impl Fixture {
        fn new(responses: Vec<(u16, Value)>) -> Self {
            Self {
                responses: Mutex::new(
                    responses
                        .into_iter()
                        .map(|(status, body)| Response {
                            status,
                            body: body.to_string(),
                            location: None,
                            retry_after: Some("0".into()),
                        })
                        .collect(),
                ),
                requests: Mutex::new(Vec::new()),
            }
        }
    }
    impl Transport for Fixture {
        fn delay(&self, _: Duration) {}
        fn request(
            &self,
            method: &str,
            url: &str,
            headers: &[(&str, &str)],
            body: Option<&str>,
        ) -> Result<Response> {
            self.requests
                .lock()
                .map_err(|_| malformed("test mutex"))?
                .push((
                    method.into(),
                    url.into(),
                    headers
                        .iter()
                        .map(|(key, value)| (key.to_string(), value.to_string()))
                        .collect(),
                    body.map(str::to_owned),
                ));
            self.responses
                .lock()
                .map_err(|_| malformed("test mutex"))?
                .pop_front()
                .ok_or_else(|| malformed("unexpected request"))
        }
    }
    fn valid_moonshot() -> Value {
        json!({"code":0,"scode":"OK","status":true,"data":{"available_balance":12.5,"cash_balance":-2.0,"voucher_balance":14.5}})
    }
    #[test]
    fn moonshot_credentials_are_region_bound() -> Result<()> {
        let mut config: crate::config::ProviderConfig =
            serde_json::from_value(json!({"id":"moonshot","region":"china","extra":{}}))
                .map_err(|_| malformed("fixture config"))?;
        let env = HashMap::from([("MOONSHOT_API_KEY".into(), "international-key".into())]);
        assert!(moonshot_credentials(&config, &env).is_err());
        config.api_key = Some("china-key".into());
        config.extra.insert("apiKeyRegion".into(), json!("china"));
        assert_eq!(moonshot_credentials(&config, &env)?.1, "china-key");
        config
            .extra
            .insert("apiKeyRegion".into(), json!("international"));
        assert!(moonshot_credentials(&config, &env).is_err());
        config.region = None;
        config.api_key = None;
        assert_eq!(moonshot_credentials(&config, &env)?.1, "international-key");
        Ok(())
    }
    #[test]
    fn moonshot_balances_and_required_fields() -> Result<()> {
        let source = valid_moonshot();
        assert_eq!(
            moonshot(&source, false)?["identity"]["loginMethod"],
            "Balance: $12.50 · $2.00 in deficit"
        );
        assert!(
            moonshot(&source, true)?["identity"]["loginMethod"]
                .as_str()
                .is_some_and(|value| value.contains("CN¥"))
        );
        assert!(moonshot(&json!({}), false).is_err());
        for field in ["available_balance", "cash_balance", "voucher_balance"] {
            let mut invalid = source.clone();
            invalid["data"][field] = json!("1");
            assert!(moonshot(&invalid, false).is_err());
        }
        let mut failed = source;
        failed["code"] = json!(9);
        assert_eq!(
            moonshot(&failed, false)
                .err()
                .and_then(|failure| failure.kind)
                .as_deref(),
            Some("apiFailure")
        );
        Ok(())
    }
    #[test]
    fn munito_periods_optional_org_and_details() -> Result<()> {
        let source = json!({"periods":[{"period":"day","spent_usd":"2.50","limit_usd":10,"organization_limit_usd":20,"stopped_until":"2026-01-01T00:00:00Z"},{"period":"month","spent_usd":30,"limit_usd":100}]});
        let usage = munito(
            &source,
            Some(&json!({"id":"org-1","name":"Lab","status":"active"})),
        )?;
        assert_eq!(usage["primary"]["usedPercent"], 25.0);
        assert_eq!(usage["secondary"]["usedPercent"], 30.0);
        assert_eq!(usage["providerCost"]["used"], 30.0);
        assert_eq!(
            usage["details"][0]["rows"][2]["value"],
            "2026-01-01T00:00:00Z"
        );
        let converted = payload(ProviderId::Munito, usage, OffsetDateTime::UNIX_EPOCH, false)?;
        assert!(converted.usage.is_some());
        let transport = Fixture::new(vec![(429, json!({})), (200, source), (403, json!({}))]);
        assert_eq!(
            fetch_munito(&transport, "test-only")?["primary"]["usedPercent"],
            25.0
        );
        assert_eq!(
            transport
                .requests
                .lock()
                .map_err(|_| malformed("mutex"))?
                .len(),
            3
        );
        let empty = munito(&json!({"periods":[]}), None)?;
        assert!(empty["primary"].is_null());
        assert!(empty["providerCost"].is_null());
        for invalid in [
            json!({}),
            json!({"periods":[null]}),
            json!({"periods":[{"period":"day","spent_usd":-1}]}),
            json!({"periods":[{"period":"day","spent_usd":"1e2"}]}),
            json!({"periods":[{"period":"day","spent_usd":1,"stopped_until":"tomorrow"}]}),
        ] {
            assert!(munito(&invalid, None).is_err());
        }
        Ok(())
    }
    #[test]
    fn nous_credit_fallbacks_and_reset() -> Result<()> {
        let usage = nous(
            &json!({"subscription":{"monthly_credits":"100","current_period_end":"2026-02-01T00:00:00Z","plan":"Pro"},"paid_service_access":{"subscription_credits_remaining":"25","purchased_credits_remaining":12,"total_usable_credits":37},"user":{"email":"a@example.test"}}),
        )?;
        assert_eq!(usage["primary"]["usedPercent"], 75.0);
        assert_eq!(usage["primary"]["resetsAt"], "2026-02-01T00:00:00Z");
        assert_eq!(usage["details"][1]["rows"][0]["value"], "$12.00");
        payload(ProviderId::Nous, usage, OffsetDateTime::UNIX_EPOCH, false)?;
        for invalid in [
            json!({}),
            json!({"subscription":{"monthly_credits":-1}}),
            json!({"subscription":{"monthly_credits":"no"}}),
            json!({"subscription":{"monthly_credits":1,"current_period_end":1}}),
            json!({"error":"denied"}),
        ] {
            assert!(nous(&invalid).is_err());
        }
        assert!(nous(&json!({"purchased_credits_remaining":10}))?["primary"].is_null());
        assert_eq!(
            nous(&json!({"subscription":{"monthly_credits":100,"credits_remaining":-2}}))?["primary"]
                ["usedPercent"],
            100.0
        );
        Ok(())
    }
    #[test]
    fn nous_environment_expiry_and_host_trust() -> Result<()> {
        let token = |expiry| {
            format!(
                "e30.{}.signature",
                base64::engine::general_purpose::URL_SAFE_NO_PAD
                    .encode(json!({"exp":expiry}).to_string())
            )
        };
        let mut env = HashMap::from([
            ("NOUS_PORTAL_ACCESS_TOKEN".into(), token(60)),
            ("HERMES_HOME".into(), "/nonexistent-fixture-root".into()),
        ]);
        assert!(nous_credentials(&env, OffsetDateTime::UNIX_EPOCH).is_err());
        env.insert("NOUS_PORTAL_ACCESS_TOKEN".into(), token(61));
        assert!(nous_credentials(&env, OffsetDateTime::UNIX_EPOCH).is_ok());
        assert_eq!(
            nous_portal(&env, Some("https://evil.test")),
            "https://portal.nousresearch.com"
        );
        assert_eq!(
            nous_portal(&env, Some("https://preview.nousresearch.com")),
            "https://preview.nousresearch.com"
        );
        env.insert(
            "NOUS_PORTAL_BASE_URL".into(),
            "https://operator.test/".into(),
        );
        assert_eq!(nous_portal(&env, None), "https://operator.test");
        for invalid in [
            "http://portal.nousresearch.com",
            "https://a:b@host",
            "https://host/path",
            "https://host?x",
        ] {
            assert!(portal_origin(invalid).is_none());
        }
        let root = json!({"credential_pool":{"nous":[{"access_token":"older","expires_at":"2026-01-01T00:00:00Z"},{"access_token":"newer","expires_at":"2027-01-01T00:00:00Z"}]}});
        assert_eq!(
            stored_nous(&root).map(|value| &value["access_token"]),
            Some(&json!("newer"))
        );
        Ok(())
    }
    #[test]
    fn nous_auth_files_are_profile_scoped() -> Result<()> {
        let directory = tempfile::tempdir().map_err(|_| malformed("fixture directory"))?;
        let root = directory.path();
        std::fs::create_dir(root.join("shared")).map_err(|_| malformed("fixture directory"))?;
        let environment =
            HashMap::from([("HERMES_HOME".into(), root.to_string_lossy().into_owned())]);
        assert!(nous_credentials(&environment, OffsetDateTime::UNIX_EPOCH).is_err());
        std::fs::write(root.join("auth.json"), "broken JSON")
            .map_err(|_| malformed("fixture write"))?;
        assert!(nous_credentials(&environment, OffsetDateTime::UNIX_EPOCH).is_err());
        std::fs::write(
            root.join("shared/nous_auth.json"),
            json!({"access_token":"shared","portal_base_url":"https://portal.nousresearch.com"})
                .to_string(),
        )
        .map_err(|_| malformed("fixture write"))?;
        assert_eq!(
            nous_credentials(&environment, OffsetDateTime::UNIX_EPOCH)?.token,
            "shared"
        );
        std::fs::write(root.join("auth.json"),json!({"providers":{"nous":{"access_token":"profile","expires_at":"1970-01-01T00:01:01Z"}}}).to_string()).map_err(|_|malformed("fixture write"))?;
        assert_eq!(
            nous_credentials(&environment, OffsetDateTime::UNIX_EPOCH)?.token,
            "profile"
        );
        assert_eq!(
            nous_credentials(
                &environment,
                OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(1)
            )?
            .token,
            "shared"
        );
        Ok(())
    }
    #[test]
    fn opendesign_windows_identity_and_errors() -> Result<()> {
        let workspace =
            json!({"workspaceId":"work-1","workspaceName":"Studio","personalMembershipTier":"Pro"});
        let usage = json!({"workspaceId":"work-1","eligible":true,"windows":[{"durationSeconds":18000,"usedCredits":"20","limitCredits":"80","resetsAt":"bad"},{"durationSeconds":604800,"usedCredits":50,"limitCredits":100,"resetsAt":"2026-01-01T00:00:00Z"}]});
        let output = opendesign(&workspace, &usage)?;
        assert_eq!(output["primary"]["usedPercent"], 25.0);
        assert!(output["primary"]["resetsAt"].is_null());
        assert_eq!(output["secondary"]["windowMinutes"], 10080);
        assert_eq!(output["secondary"]["quotaUnit"], "credits");
        let fixture = Fixture::new(vec![(200, workspace.clone()), (200, usage.clone())]);
        assert_eq!(
            fetch_opendesign(&fixture, "session=test")?["primary"]["usedPercent"],
            25.0
        );
        let requests = fixture.requests.lock().map_err(|_| malformed("mutex"))?;
        assert!(requests.get(1).is_some_and(|request| {
            request
                .2
                .contains(&("X-Vela-Workspace-Id".into(), "work-1".into()))
        }));
        for changed in [
            json!({"workspaceId":"other","eligible":true,"windows":[]}),
            json!({"workspaceId":"work-1","eligible":false,"windows":[]}),
            json!({"workspaceId":"work-1","eligible":true,"windows":[]}),
        ] {
            assert!(opendesign(&workspace, &changed).is_err());
        }
        let mut duplicate = usage.clone();
        duplicate["windows"] = json!([usage["windows"][0], usage["windows"][0]]);
        assert!(opendesign(&workspace, &duplicate).is_err());
        let mut zero = usage;
        zero["windows"][0]["limitCredits"] = json!(0);
        assert!(opendesign(&workspace, &zero).is_err());
        Ok(())
    }
    #[test]
    fn muse_flight_topups_and_resets() -> Result<()> {
        let body = format!(
            "0:{{}}\n1:{}",
            json!({"success":true,"subscription":{"usage":{"percentUsed":103,"resetsAt":1767225600},"usageRowValueLabel":"3% used (2.8B tokens left)","topupBalance":2_000_000,"topupTotal":10_000_000,"agreement":{"currentPeriodEndTime":1769904000},"tier":{"name":"Pro"}}})
        );
        let usage = muse(&body)?;
        assert_eq!(usage["primary"]["usedPercent"], 100.0);
        assert_eq!(usage["primary"]["resetsAt"], "2026-01-01T00:00:00Z");
        assert_eq!(usage["primary"]["resetDescription"], "2.8B tokens left");
        assert_eq!(usage["details"][0]["rows"][0]["value"], "$2.00 left");
        assert_eq!(usage["details"][0]["rows"][0]["progress"], 0.8);
        payload(ProviderId::MuseAI, usage, OffsetDateTime::UNIX_EPOCH, true)?;
        for invalid in [
            "",
            "1:{broken",
            "1:{\"success\":true}",
            "1:{\"success\":false}",
        ] {
            assert!(muse(invalid).is_err());
        }
        Ok(())
    }
    #[test]
    fn muse_discovery_cache_and_stale_action() -> Result<()> {
        let action = "a".repeat(40);
        let fixture = Fixture::new(vec![]);
        let response = |body: String| Response {
            status: 200,
            body,
            location: None,
            retry_after: None,
        };
        let flight = "1:{\"success\":true,\"subscription\":{\"usage\":{\"percentUsed\":5}}}";
        fixture.responses.lock().map_err(|_|malformed("mutex"))?.extend([
            response("static/chunks/app.js".into()),
            response(".A(123).then(({preloadSettings ,123,e=>{e.v(e=>Promise.all([\"static/chunks/settings.js\"]".into()),
            response(format!("\"{action}\",x,\"fetchSubscriptionAction\"")),
            response(flight.into()),response(flight.into()),
        ]);
        let provider = ExpansionProvider {
            id: ProviderId::MuseAI,
            action: Mutex::new(None),
        };
        assert_eq!(
            provider.fetch_muse(&fixture, "cookie=test")?["primary"]["usedPercent"],
            5.0
        );
        assert_eq!(
            provider.fetch_muse(&fixture, "cookie=test")?["primary"]["usedPercent"],
            5.0
        );
        assert_eq!(
            fixture
                .requests
                .lock()
                .map_err(|_| malformed("mutex"))?
                .len(),
            5
        );
        assert!(muse_stale(&Response {
            status: 404,
            body: "Server Action Not Found".into(),
            location: None,
            retry_after: None
        }));
        assert!(muse_signed_out(&Response {
            status: 302,
            body: String::new(),
            location: Some("https://auth.muse.ai/sign-in".into()),
            retry_after: None
        }));
        Ok(())
    }
    #[test]
    fn statuses_are_not_zero_usage() {
        for (status, kind) in [
            (401, "authenticationExpired"),
            (403, "permissionDenied"),
            (429, "rateLimited"),
            (503, "providerUnavailable"),
            (400, "apiFailure"),
        ] {
            let response = Response {
                status,
                body: "{}".into(),
                location: None,
                retry_after: Some("5".into()),
            };
            assert_eq!(
                check(&response, "fixture")
                    .err()
                    .and_then(|failure| failure.kind)
                    .as_deref(),
                Some(kind)
            );
        }
        assert!(
            decode(&Response {
                status: 200,
                body: "not JSON".into(),
                location: None,
                retry_after: None
            })
            .is_err()
        );
    }
}
