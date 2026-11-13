use super::{Provider, ProviderFetchContext};
use crate::{
    config::ProviderSourceMode,
    models::{ProviderErrorPayload, ProviderPayload},
    provider_metadata::ProviderId,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Result<T> = std::result::Result<T, ProviderErrorPayload>;

pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        ProviderId::CodeRabbit,
        ProviderId::Cosmic,
        ProviderId::Deepgram,
        ProviderId::DevPass,
        ProviderId::Exa,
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
fn malformed() -> ProviderErrorPayload {
    error("parse", "Unrecognized provider usage response")
}
fn setting(configured: Option<&str>, key: &str) -> Option<String> {
    configured
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .or_else(|| std::env::var(key).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}
fn required(configured: Option<&str>, key: &str) -> Result<String> {
    setting(configured, key).ok_or_else(|| error("missingCredential", format!("Configure {key}")))
}
fn row(label: &str, value: impl ToString) -> Value {
    json!({"label":label,"value":value.to_string()})
}
fn section(title: &str, rows: Vec<Value>) -> Value {
    json!({"title":title,"rows":rows})
}
fn window(used: f64, limit: f64) -> Value {
    if limit > 0.0 {
        json!({"usedPercent":(used/limit*100.0).clamp(0.0,100.0)})
    } else {
        Value::Null
    }
}
fn date(value: &Value) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(value.as_str().ok_or_else(malformed)?, &Rfc3339).map_err(|_| malformed())
}
fn get(url: &str, header: &str, credential: &str, cosmic: bool) -> Result<Value> {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(30))
        .redirects(0)
        .build();
    let mut request = agent
        .get(url)
        .set(header, credential)
        .set("Accept", "application/json");
    if cosmic {
        request = request.set("Origin", "https://app.cosmicjs.com");
    }
    let response = match request.call() {
        Ok(response) => response,
        Err(ureq::Error::Status(status, response)) => {
            return Err(http_error(status, response.header("retry-after")));
        }
        Err(cause) => return Err(error("network", cause.to_string())),
    };
    if response.status() != 200 {
        return Err(http_error(response.status(), None));
    }
    let body = response
        .into_string()
        .map_err(|cause| error("network", cause.to_string()))?;
    serde_json::from_str(&body).map_err(|_| malformed())
}
fn http_error(status: u16, retry: Option<&str>) -> ProviderErrorPayload {
    let kind = match status {
        401 => "authenticationExpired",
        403 => "permissionDenied",
        429 => "rateLimited",
        500..=599 => "providerUnavailable",
        _ => "apiFailure",
    };
    let mut result = error(kind, format!("Provider returned HTTP {status}"));
    if status == 429 {
        result.retry_after_seconds = Some(
            retry
                .and_then(|s| s.parse::<f64>().ok())
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(1.0)
                .min(10.0),
        );
    }
    result
}
impl Provider for ApiProvider {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        match self.0 {
            ProviderId::CodeRabbit => "CodeRabbit",
            ProviderId::Cosmic => "Cosmic AI",
            ProviderId::Deepgram => "Deepgram",
            ProviderId::DevPass => "DevPass",
            _ => "Exa",
        }
    }
    fn fetch(&self, context: &ProviderFetchContext) -> Result<ProviderPayload> {
        let cli = self.0 == ProviderId::CodeRabbit;
        if !matches!(context.source_mode(), ProviderSourceMode::Auto)
            && !(cli && context.source_mode() == ProviderSourceMode::Cli)
            && !(!cli && context.source_mode() == ProviderSourceMode::Api)
        {
            return Err(error("source", "Unsupported source mode"));
        }
        let config = &context.provider_config;
        let mut usage = if cli {
            coderabbit()?
        } else {
            let key_name = match self.0 {
                ProviderId::Cosmic => "COSMIC_TOKEN",
                ProviderId::Deepgram => "DEEPGRAM_API_KEY",
                ProviderId::DevPass => "DEVPASS_API_KEY",
                _ => "EXA_SERVICE_KEY",
            };
            let token = required(config.api_key.as_deref(), key_name)?;
            match self.0 {
                ProviderId::Cosmic => {
                    let project = required(config.workspace_id.as_deref(), "COSMIC_PROJECT_ID")?;
                    cosmic(&get(
                        &format!(
                            "https://dapi.cosmicjs.com/v3/projects/usage?project_id={}",
                            urlencoding::encode(&project)
                        ),
                        "Authorization",
                        &format!("Bearer {token}"),
                        true,
                    )?)?
                }
                ProviderId::DevPass => devpass(&get(
                    "https://api.llmgateway.io/v1/key",
                    "Authorization",
                    &format!("Bearer {token}"),
                    false,
                )?)?,
                ProviderId::Deepgram => deepgram(context, &token)?,
                _ => {
                    let scope = required(config.workspace_id.as_deref(), "EXA_API_KEY_ID")?;
                    if scope == "." || scope == ".." {
                        return Err(error("missingCredential", "Invalid Exa API key ID"));
                    }
                    let end = context
                        .now
                        .to_offset(time::UtcOffset::UTC)
                        .replace_nanosecond(0)
                        .map_err(|_| malformed())?;
                    let start = end
                        .date()
                        .replace_day(1)
                        .map_err(|_| malformed())?
                        .midnight()
                        .assume_utc();
                    let start_text = start.format(&Rfc3339).map_err(|_| malformed())?;
                    let end_text = end.format(&Rfc3339).map_err(|_| malformed())?;
                    let url = format!(
                        "https://admin-api.exa.ai/team-management/api-keys/{}/usage?start_date={}&end_date={}",
                        urlencoding::encode(&scope),
                        urlencoding::encode(&start_text),
                        urlencoding::encode(&end_text)
                    );
                    exa(&get(&url, "x-api-key", &token, false)?, start, end)?
                }
            }
        };
        usage["updatedAt"] = json!(context.now.format(&Rfc3339).map_err(|_| malformed())?);
        if usage.get("identity").is_some() {
            usage["identity"]["providerID"] = json!(self.0.to_string());
        }
        serde_json::from_value(
            json!({"provider":self.0.to_string(),"source":if cli{"cli"}else{"api"},"usage":usage}),
        )
        .map_err(|cause| error("model", cause.to_string()))
    }
}
fn count(value: &Value) -> Result<Option<f64>> {
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_f64()
        .filter(|n| *n >= 0.0 && *n <= 9007199254740991.0 && n.fract() == 0.0)
        .map(Some)
        .ok_or_else(malformed)
}
fn allowance(value: &Value) -> Result<Option<f64>> {
    if let Some(text) = value.as_str() {
        let text = text.trim().to_ascii_lowercase();
        let (number, multiplier) = if let Some(n) = text.strip_suffix('k') {
            (n, 1000.0)
        } else if let Some(n) = text.strip_suffix('m') {
            (n, 1000000.0)
        } else {
            (text.as_str(), 1.0)
        };
        let pattern = regex::Regex::new(r"^\d+(?:\.\d+)?\s*$").map_err(|_| malformed())?;
        if !pattern.is_match(number) {
            return Ok(None);
        }
        return count(&json!(
            number.trim().parse::<f64>().map_err(|_| malformed())? * multiplier
        ));
    }
    count(value)
}
fn cosmic(body: &Value) -> Result<Value> {
    let mut details = Vec::new();
    let mut windows = Vec::new();
    for (title, used_key, limit_key) in [
        ("Input tokens", "input_tokens", "max_input"),
        ("Output tokens", "output_tokens", "max_output"),
    ] {
        let used = count(&body["usage"]["ai"][used_key])?;
        let raw = &body["plan_info"]["ai_tokens"][limit_key];
        let limit = allowance(raw)?;
        let mut rows = Vec::new();
        if let Some(used) = used {
            rows.push(row("Used", used));
        }
        if let Some(limit) = limit {
            rows.push(row("Allowance", limit));
        } else if let Some(text) = raw.as_str().filter(|s| !s.trim().is_empty()) {
            rows.push(row(
                "Allowance",
                if text.trim().eq_ignore_ascii_case("unlimited") {
                    "Unlimited"
                } else {
                    "Not reported"
                },
            ));
        }
        if let (Some(used), Some(limit)) = (used, limit) {
            rows.push(row("Remaining", (limit - used).max(0.0)));
            if used > limit {
                rows.push(row("Above allowance", used - limit));
            }
        }
        windows.push(match (used, limit) {
            (Some(used), Some(limit)) => window(used, limit),
            _ => Value::Null,
        });
        if !rows.is_empty() {
            details.push(section(title, rows));
        }
    }
    if details.is_empty() {
        return Err(malformed());
    }
    Ok(
        json!({"primary":windows.first(),"secondary":windows.get(1),"details":details,"dataConfidence":"exact"}),
    )
}
fn money(data: &Value, key: &str) -> Result<f64> {
    let text = data[key].as_str().ok_or_else(malformed)?;
    let pattern = regex::Regex::new(r"^\d+(?:\.\d+)?$").map_err(|_| malformed())?;
    if !pattern.is_match(text) {
        return Err(malformed());
    }
    text.parse::<f64>()
        .ok()
        .filter(|n| n.is_finite())
        .ok_or_else(malformed)
}
fn devpass(body: &Value) -> Result<Value> {
    let data = &body["data"];
    let plan = data["devPlan"].as_str().ok_or_else(malformed)?;
    if !["none", "lite", "pro", "max"].contains(&plan) {
        return Err(malformed());
    }
    let mut rows = vec![row(
        "All-time key usage",
        format!("${:.2}", money(data, "usage")?),
    )];
    if data.get("limit") != Some(&Value::Null) {
        rows.push(row(
            "Key spending limit",
            format!("${:.2}", money(data, "limit")?),
        ));
    }
    let key_details = section("API key (all time)", rows);
    if plan == "none" {
        return Ok(
            json!({"details":[key_details],"identity":{"loginMethod":"Pay as you go"},"dataConfidence":"exact"}),
        );
    }
    let used = money(data, "devPlanCreditsUsed")?;
    let limit = money(data, "devPlanCreditsLimit")?;
    let remaining = money(data, "devPlanCreditsRemaining")?;
    let weekly = money(data, "devPlanPremiumCreditsUsed")?;
    let weekly_limit = money(data, "devPlanPremiumWeeklyLimit")?;
    let reset = data
        .get("devPlanPremiumWeekResetsAt")
        .ok_or_else(malformed)?;
    if !reset.is_null() {
        date(reset)?;
    }
    let mut secondary = window(weekly, weekly_limit);
    if !secondary.is_null() {
        secondary["windowMinutes"] = json!(10080);
        secondary["resetsAt"] = reset.clone();
    }
    let title = match plan {
        "lite" => "Lite",
        "pro" => "Pro",
        _ => "Max",
    };
    Ok(
        json!({"primary":window(used,limit),"secondary":secondary,"details":[section("DevPass credits",vec![row("Cycle used",format!("${used:.2} / ${limit:.2}")),row("Cycle remaining",format!("${remaining:.2}")),row("Premium weekly",format!("${weekly:.2} / ${weekly_limit:.2}"))]),key_details],"identity":{"loginMethod":format!("DevPass {title}")},"dataConfidence":"exact"}),
    )
}
fn exa(body: &Value, start: OffsetDateTime, end: OffsetDateTime) -> Result<Value> {
    let spend = body["total_cost_usd"]
        .as_f64()
        .filter(|n| n.is_finite() && *n >= 0.0)
        .ok_or_else(malformed)?;
    if date(&body["period"]["start"])? != start || date(&body["period"]["end"])? != end {
        return Err(malformed());
    }
    Ok(
        json!({"details":[section("API key this month (UTC)",vec![row("Spend",format!("${spend:.2}"))])],"identity":{"loginMethod":"Service key"},"dataConfidence":"exact"}),
    )
}
fn optional_text(value: &Value) -> Result<Option<&str>> {
    if value.is_null() {
        Ok(None)
    } else {
        value.as_str().map(Some).ok_or_else(malformed)
    }
}
fn deepgram(context: &ProviderFetchContext, token: &str) -> Result<Value> {
    let raw =
        setting(None, "DEEPGRAM_API_URL").unwrap_or_else(|| "https://api.deepgram.com/v1".into());
    let base = if raw.contains("://") {
        raw
    } else {
        format!("https://{raw}")
    };
    if !base.starts_with("https://") {
        return Err(error("configuration", "DEEPGRAM_API_URL must use HTTPS"));
    }
    let base = base.trim_end_matches('/');
    let auth = format!("Token {token}");
    let projects = if let Some(project) = setting(
        context.provider_config.workspace_id.as_deref(),
        "DEEPGRAM_PROJECT_ID",
    ) {
        vec![json!({"project_id":project})]
    } else {
        get(&format!("{base}/projects"), "Authorization", &auth, false)?["projects"]
            .as_array()
            .ok_or_else(malformed)?
            .clone()
    };
    if projects.is_empty() {
        return Err(error("apiFailure", "No Deepgram projects returned"));
    }
    let mut responses = Vec::new();
    for project in &projects {
        let id = project["project_id"].as_str().ok_or_else(malformed)?;
        optional_text(&project["name"])?;
        responses.push(get(
            &format!(
                "{base}/projects/{}/usage/breakdown",
                urlencoding::encode(id)
            ),
            "Authorization",
            &auth,
            false,
        )?);
    }
    deepgram_usage(&projects, &responses)
}
fn deepgram_usage(projects: &[Value], responses: &[Value]) -> Result<Value> {
    let fields = [
        "hours",
        "total_hours",
        "agent_hours",
        "tokens_in",
        "tokens_out",
        "tts_characters",
        "requests",
    ];
    let mut totals = [0.0; 7];
    let mut start: Option<String> = None;
    let mut end: Option<String> = None;
    for body in responses {
        if let Some(text) = optional_text(&body["start"])?
            && start.as_deref().is_none_or(|old| text < old)
        {
            start = Some(text.into());
        }
        if let Some(text) = optional_text(&body["end"])?
            && end.as_deref().is_none_or(|old| text > old)
        {
            end = Some(text.into());
        }
        let resolution = &body["resolution"];
        if !resolution.is_null() {
            if !resolution.is_object() {
                return Err(malformed());
            }
            optional_text(&resolution["units"])?;
            number(&resolution["amount"], true)?;
        }
        for entry in body["results"].as_array().ok_or_else(malformed)? {
            if !entry.is_object() {
                return Err(malformed());
            }
            for (index, field) in fields.iter().enumerate() {
                totals[index] += number(&entry[*field], index >= 3)?;
            }
        }
    }
    let [hours, billable, agent, input, output, tts, requests] = totals;
    let mut rows = vec![row("Requests", format!("{requests:.0}"))];
    if hours != 0.0 || billable != 0.0 {
        rows.push(json!({"label":"Audio","value":format!("{hours} hours"),"secondaryValue":format!("{billable} billable hours")}));
    }
    if agent != 0.0 {
        rows.push(row("Agent hours", agent));
    }
    if input != 0.0 || output != 0.0 {
        rows.push(row("Tokens", input + output));
    }
    if tts != 0.0 {
        rows.push(row("TTS characters", tts));
    }
    if let (Some(start), Some(end)) = (start, end) {
        rows.push(row("Period", format!("{start} to {end}")));
    }
    let identity = if projects.len() > 1 {
        format!("{} projects", projects.len())
    } else {
        let project = projects.first().ok_or_else(malformed)?;
        format!(
            "Project: {}",
            project["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| project["project_id"].as_str())
                .ok_or_else(malformed)?
        )
    };
    Ok(json!({"details":[section("Usage summary",rows)],"identity":{"loginMethod":identity}}))
}
fn number(value: &Value, integer: bool) -> Result<f64> {
    if value.is_null() {
        return Ok(0.0);
    }
    value
        .as_f64()
        .filter(|n| n.is_finite() && (!integer || n.fract() == 0.0))
        .ok_or_else(malformed)
}
fn coderabbit() -> Result<Value> {
    use std::{
        io::{Read, Seek, SeekFrom},
        process::{Command, Stdio},
        time::Instant,
    };
    let executable = setting(None, "CODERABBIT_CLI_PATH")
        .or_else(|| {
            which::which("coderabbit")
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .or_else(|| {
            let mut paths = vec![
                "/opt/homebrew/bin/coderabbit".to_owned(),
                "/usr/local/bin/coderabbit".to_owned(),
            ];
            if let Some(home) = dirs::home_dir() {
                paths.insert(
                    0,
                    home.join(".local/bin/coderabbit")
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            paths
                .into_iter()
                .find(|p| std::path::Path::new(p).is_file())
        })
        .ok_or_else(|| error("missingCredential", "CodeRabbit CLI not found"))?;
    let mut output = tempfile::tempfile().map_err(|cause| error("cli", cause.to_string()))?;
    let mut child = Command::new(executable)
        .arg("usage")
        .env("CODERABBIT_CLI_DISABLE_AUTO_UPDATE", "true")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(
            output
                .try_clone()
                .map_err(|cause| error("cli", cause.to_string()))?,
        )
        .stderr(
            output
                .try_clone()
                .map_err(|cause| error("cli", cause.to_string()))?,
        )
        .spawn()
        .map_err(|cause| error("cli", cause.to_string()))?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|cause| error("cli", cause.to_string()))?
        {
            break status;
        }
        if started.elapsed() > Duration::from_secs(15)
            || output
                .metadata()
                .map_err(|cause| error("cli", cause.to_string()))?
                .len()
                > 128 * 1024
        {
            child
                .kill()
                .map_err(|cause| error("cli", cause.to_string()))?;
            child
                .wait()
                .map_err(|cause| error("cli", cause.to_string()))?;
            return Err(error("cli", "CodeRabbit exceeded timeout or output limit"));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    output
        .seek(SeekFrom::Start(0))
        .map_err(|cause| error("cli", cause.to_string()))?;
    let mut bytes = Vec::new();
    output
        .take(128 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|cause| error("cli", cause.to_string()))?;
    if bytes.len() > 128 * 1024 {
        return Err(error("cli", "CodeRabbit output limit exceeded"));
    }
    let text = String::from_utf8_lossy(&bytes);
    if !status.success() {
        return Err(if signed_out(&text) {
            error("authenticationExpired", "Run coderabbit auth login")
        } else {
            error("cli", format!("CodeRabbit exited with {status}"))
        });
    }
    coderabbit_usage(&text)
}
fn signed_out(text: &str) -> bool {
    let text = text.to_lowercase();
    [
        "not authenticated",
        "please log in",
        "auth login",
        "authentication required",
        "unauthorized",
        "no session found",
    ]
    .iter()
    .any(|marker| text.contains(marker))
}
fn coderabbit_usage(text: &str) -> Result<Value> {
    let ansi = regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]").map_err(|_| malformed())?;
    let clean = ansi.replace_all(text, "");
    let mut fields = std::collections::HashMap::new();
    for line in clean.lines() {
        if let Some((label, value)) = line.split_once(':')
            && !value.trim().is_empty()
        {
            fields
                .entry(label.trim().to_lowercase())
                .or_insert(value.trim());
        }
    }
    let reviews = fields
        .get("your reviews")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| *n >= 0);
    if reviews.is_none()
        && !fields.contains_key("usage billing")
        && !fields.contains_key("period resets")
    {
        return Err(if signed_out(&clean) {
            error("authenticationExpired", "Run coderabbit auth login")
        } else {
            malformed()
        });
    }
    let mut rows = Vec::new();
    if let Some(reviews) = reviews {
        rows.push(row("Reviews", reviews));
    }
    for (key, label) in [
        ("usage billing", "Usage billing"),
        ("period resets", "Period resets"),
    ] {
        if let Some(text) = fields.get(key) {
            rows.push(row(label, text));
        }
    }
    Ok(
        json!({"details":[section("Billing",rows)],"identity":{"accountOrganization":fields.get("organization"),"loginMethod":fields.get("plan"),"accountID":fields.get("user")}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cosmic_counts_and_unlimited() -> Result<()> {
        let value = cosmic(
            &json!({"usage":{"ai":{"input_tokens":1200}},"plan_info":{"ai_tokens":{"max_input":"1k","max_output":"Unlimited"}}}),
        )?;
        assert_eq!(value["primary"]["usedPercent"], 100.0);
        assert!(value["secondary"].is_null());
        assert!(cosmic(&json!({})).is_err());
        assert!(count(&json!(-1)).is_err());
        assert!(count(&json!(0.5)).is_err());
        Ok(())
    }
    #[test]
    fn devpass_reset_and_money() -> Result<()> {
        let mut body = json!({"data":{"devPlan":"pro","usage":"1.25","limit":null,"devPlanCreditsUsed":"25","devPlanCreditsLimit":"100","devPlanCreditsRemaining":"80","devPlanPremiumCreditsUsed":"2","devPlanPremiumWeeklyLimit":"10","devPlanPremiumWeekResetsAt":"2026-11-15T00:00:00Z"}});
        let value = devpass(&body)?;
        assert_eq!(value["primary"]["usedPercent"], 25.0);
        assert_eq!(value["secondary"]["windowMinutes"], 10080);
        body["data"]["devPlanPremiumWeekResetsAt"] = json!("bad");
        assert!(devpass(&body).is_err());
        body["data"]["devPlan"] = json!("none");
        assert!(devpass(&body)?.get("primary").is_none());
        body["data"]["usage"] = json!(1);
        assert!(devpass(&body).is_err());
        Ok(())
    }
    #[test]
    fn deepgram_missing_and_malformed() -> Result<()> {
        let projects = vec![json!({"project_id":"one"})];
        let value = deepgram_usage(
            &projects,
            &[json!({"results":[{}, {"requests":2,"hours":1.5}]})],
        )?;
        assert_eq!(value["details"][0]["rows"][0]["value"], "2");
        assert!(deepgram_usage(&projects, &[json!({"results":[{"requests":0.5}]})]).is_err());
        assert!(deepgram_usage(&projects, &[json!({})]).is_err());
        Ok(())
    }
    #[test]
    fn exa_period_and_missing() -> Result<()> {
        let start = date(&json!("2026-11-01T00:00:00Z"))?;
        let end = date(&json!("2026-11-12T01:02:03Z"))?;
        let mut body = json!({"total_cost_usd":12.3,"period":{"start":"2026-11-01T00:00:00Z","end":"2026-11-12T01:02:03Z"}});
        assert!(exa(&body, start, end).is_ok());
        body["period"]["end"] = json!("2026-11-12T01:02:04Z");
        assert!(exa(&body, start, end).is_err());
        assert!(exa(&json!({}), start, end).is_err());
        Ok(())
    }
    #[test]
    fn cli_labels_and_errors() -> Result<()> {
        let value = coderabbit_usage(
            "\x1b[31mYour reviews: 12\x1b[0m\nYour reviews: 30\nPeriod resets: Tomorrow\nUser: person",
        )?;
        assert_eq!(value["details"][0]["rows"][0]["value"], "12");
        assert_eq!(value["identity"]["accountID"], "person");
        assert!(coderabbit_usage("Please log in").is_err());
        assert!(coderabbit_usage("Your reviews: -1").is_err());
        Ok(())
    }
    #[test]
    fn http_classification() {
        for (status, kind) in [
            (401, "authenticationExpired"),
            (403, "permissionDenied"),
            (429, "rateLimited"),
            (500, "providerUnavailable"),
            (404, "apiFailure"),
        ] {
            assert_eq!(http_error(status, None).kind.as_deref(), Some(kind));
        }
        assert_eq!(http_error(429, Some("100")).retry_after_seconds, Some(10.0));
    }
}
