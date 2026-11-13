use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use std::fs;
use std::path::PathBuf;
use time::{Duration, OffsetDateTime};

const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const MONITORING_ENDPOINT: &str = "https://monitoring.googleapis.com/v3/projects";
const USAGE_WINDOW_SECONDS: i64 = 24 * 60 * 60;

pub struct VertexAIProvider;

impl Provider for VertexAIProvider {
    fn id(&self) -> ProviderId {
        ProviderId::VertexAI
    }

    fn display_name(&self) -> &'static str {
        "Vertex AI"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Api => {}
            _ => {
                return Err(provider_error(
                    "Vertex AI supports Auto/Api source modes only.",
                ));
            }
        }

        let mut credentials = load_credentials()?;
        if credentials.needs_refresh(context.now) {
            credentials = refresh_credentials(&credentials, context.now)?;
        }

        let project_id = credentials
            .project_id
            .clone()
            .ok_or_else(|| provider_error("No Google Cloud project configured."))?;

        let usage_percent = fetch_quota_usage(&credentials.access_token, &project_id, context.now)?;

        let primary = RateWindow {
            next_regen_percent: None,
            used_percent: usage_percent,
            window_minutes: None,
            resets_at: None,
            reset_description: None,
        };

        let identity = ProviderIdentitySnapshot {
            provider_id: Some(ProviderId::VertexAI.to_string()),
            account_email: credentials.email.clone(),
            account_organization: None,
            login_method: Some(project_id.clone()),
        };

        let usage_snapshot = UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            extra_rate_windows: None,
            primary: Some(primary),
            secondary: None,
            tertiary: None,
            provider_cost: None,
            updated_at: context.now,
            identity: Some(identity),
        };

        Ok(ProviderPayload {
            provider: ProviderId::VertexAI.to_string(),
            account: credentials.email,
            version: None,
            source: "api".to_string(),
            status: None,
            usage: Some(usage_snapshot),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

#[derive(Clone)]
struct VertexCredentials {
    access_token: String,
    refresh_token: String,
    client_id: String,
    client_secret: String,
    project_id: Option<String>,
    email: Option<String>,
    expiry_date: Option<OffsetDateTime>,
}

impl VertexCredentials {
    fn needs_refresh(&self, now: OffsetDateTime) -> bool {
        match self.expiry_date {
            Some(expiry) => now + Duration::minutes(5) >= expiry,
            None => true,
        }
    }
}

fn load_credentials() -> Result<VertexCredentials, ProviderErrorPayload> {
    let path = credentials_path()?;
    let data = fs::read(&path).map_err(|_| {
        provider_error("gcloud credentials not found. Run `gcloud auth application-default login`.")
    })?;
    let json: serde_json::Value = serde_json::from_slice(&data)
        .map_err(|_| provider_error("Invalid gcloud credentials JSON."))?;
    if let Some((email, project_id)) = service_account_metadata(&json) {
        let output = std::process::Command::new("gcloud")
            .args(["auth", "application-default", "print-access-token"])
            .env("GOOGLE_APPLICATION_CREDENTIALS", &path)
            .output()
            .map_err(|_| {
                provider_error("Could not run gcloud to obtain a service-account access token.")
            })?;
        if !output.status.success() {
            return Err(provider_error(
                "gcloud could not obtain a service-account access token.",
            ));
        }
        let token = String::from_utf8(output.stdout)
            .map_err(|_| provider_error("Invalid gcloud access token response."))?;
        let token = token.trim();
        if token.is_empty() {
            return Err(provider_error("gcloud returned no access token."));
        }
        return Ok(VertexCredentials {
            access_token: token.to_owned(),
            refresh_token: String::new(),
            client_id: String::new(),
            client_secret: String::new(),
            project_id: project_id.or_else(load_project_id),
            email: Some(email),
            expiry_date: Some(OffsetDateTime::now_utc() + Duration::minutes(50)),
        });
    }
    parse_credentials(&data)
}

fn service_account_metadata(json: &serde_json::Value) -> Option<(String, Option<String>)> {
    let email = json.get("client_email")?.as_str()?.trim();
    let private_key = json.get("private_key")?.as_str()?.trim();
    if email.is_empty() || private_key.is_empty() {
        return None;
    }
    let project = json
        .get("project_id")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    Some((email.to_owned(), project))
}

fn credentials_path() -> Result<PathBuf, ProviderErrorPayload> {
    resolve_credentials_path(
        std::env::var("GOOGLE_APPLICATION_CREDENTIALS")
            .ok()
            .as_deref(),
        std::env::var("CLOUDSDK_CONFIG").ok().as_deref(),
        dirs::home_dir(),
    )
}

fn resolve_credentials_path(
    explicit: Option<&str>,
    config: Option<&str>,
    home: Option<PathBuf>,
) -> Result<PathBuf, ProviderErrorPayload> {
    if let Some(path) = explicit.map(str::trim).filter(|path| !path.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    if let Some(directory) = config
        .map(str::trim)
        .filter(|directory| !directory.is_empty())
    {
        return Ok(PathBuf::from(directory).join("application_default_credentials.json"));
    }
    let home = home.ok_or_else(|| provider_error("Could not resolve home directory."))?;
    Ok(home.join(".config/gcloud/application_default_credentials.json"))
}

fn project_config_path() -> Result<PathBuf, ProviderErrorPayload> {
    if let Ok(config_dir) = std::env::var("CLOUDSDK_CONFIG") {
        let trimmed = config_dir.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed)
                .join("configurations")
                .join("config_default"));
        }
    }

    let home =
        dirs::home_dir().ok_or_else(|| provider_error("Could not resolve home directory."))?;
    Ok(home
        .join(".config")
        .join("gcloud")
        .join("configurations")
        .join("config_default"))
}

fn parse_credentials(data: &[u8]) -> Result<VertexCredentials, ProviderErrorPayload> {
    let json: serde_json::Value = serde_json::from_slice(data).map_err(|error| {
        provider_error(&format!("Failed to decode gcloud credentials: {error}"))
    })?;

    if json.get("client_email").is_some() && json.get("private_key").is_some() {
        return Err(provider_error(
            "Service account credentials not yet supported. Use `gcloud auth application-default login`.",
        ));
    }

    let client_id = json
        .get("client_id")
        .and_then(|value| value.as_str())
        .ok_or_else(|| provider_error("gcloud credentials missing client ID."))?
        .to_string();
    let client_secret = json
        .get("client_secret")
        .and_then(|value| value.as_str())
        .ok_or_else(|| provider_error("gcloud credentials missing client secret."))?
        .to_string();

    let refresh_token = json
        .get("refresh_token")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| provider_error("gcloud credentials contain no refresh token."))?
        .to_string();

    let access_token = json
        .get("access_token")
        .and_then(|value| value.as_str())
        .unwrap_or("")
        .to_string();

    let expiry_date = json
        .get("token_expiry")
        .and_then(|value| value.as_str())
        .and_then(|raw| {
            OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok()
        });

    let project_id = load_project_id();
    let email = json
        .get("id_token")
        .and_then(|value| value.as_str())
        .and_then(extract_email_from_id_token);

    Ok(VertexCredentials {
        access_token,
        refresh_token,
        client_id,
        client_secret,
        project_id,
        email,
        expiry_date,
    })
}

fn load_project_id() -> Option<String> {
    if let Ok(value) = std::env::var("GOOGLE_CLOUD_PROJECT")
        && !value.trim().is_empty()
    {
        return Some(value.trim().to_string());
    }
    if let Ok(value) = std::env::var("GCLOUD_PROJECT")
        && !value.trim().is_empty()
    {
        return Some(value.trim().to_string());
    }
    if let Ok(value) = std::env::var("CLOUDSDK_CORE_PROJECT")
        && !value.trim().is_empty()
    {
        return Some(value.trim().to_string());
    }

    let path = project_config_path().ok()?;
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("project") {
            let parts: Vec<&str> = trimmed.split('=').collect();
            if parts.len() >= 2 {
                return Some(parts[1].trim().to_string());
            }
        }
    }
    None
}

fn extract_email_from_id_token(token: &str) -> Option<String> {
    let mut parts = token.split('.');
    let _ = parts.next()?;
    let payload = parts.next()?;

    let payload_data = URL_SAFE_NO_PAD.decode(payload.as_bytes()).ok()?;
    let json: serde_json::Value = serde_json::from_slice(&payload_data).ok()?;
    json.get("email")
        .and_then(|value| value.as_str())
        .map(|value| value.to_string())
}

fn refresh_credentials(
    credentials: &VertexCredentials,
    now: OffsetDateTime,
) -> Result<VertexCredentials, ProviderErrorPayload> {
    if credentials.refresh_token.is_empty() {
        return Err(provider_error("No refresh token available."));
    }

    let body = format!(
        "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
        urlencoding::encode(&credentials.client_id),
        urlencoding::encode(&credentials.client_secret),
        urlencoding::encode(&credentials.refresh_token)
    );

    let response = ureq::post(TOKEN_ENDPOINT)
        .timeout(std::time::Duration::from_secs(30))
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_string(&body);

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            if code == 400 || code == 401 {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&body)
                    && let Some(error_code) = value.get("error").and_then(|value| value.as_str())
                {
                    if error_code.eq_ignore_ascii_case("invalid_grant") {
                        return Err(provider_error(
                            "Refresh token expired. Run `gcloud auth application-default login` again.",
                        ));
                    }
                    if error_code.eq_ignore_ascii_case("unauthorized_client") {
                        return Err(provider_error(
                            "Refresh token was revoked. Run `gcloud auth application-default login` again.",
                        ));
                    }
                }
                return Err(provider_error("Refresh token expired."));
            }
            return Err(provider_error(&format!(
                "Invalid refresh response (HTTP {code}): {body}"
            )));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Network error during token refresh: {error}"
            )));
        }
    };

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Invalid refresh response: {error}")))?;

    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|_| provider_error("Invalid refresh response."))?;

    let access_token = json
        .get("access_token")
        .and_then(|value| value.as_str())
        .unwrap_or(&credentials.access_token)
        .to_string();
    let expires_in = json
        .get("expires_in")
        .and_then(|value| value.as_f64())
        .unwrap_or(3600.0);
    let expiry_date = now + Duration::seconds_f64(expires_in);
    let email = json
        .get("id_token")
        .and_then(|value| value.as_str())
        .and_then(extract_email_from_id_token)
        .or_else(|| credentials.email.clone());

    Ok(VertexCredentials {
        access_token,
        refresh_token: credentials.refresh_token.clone(),
        client_id: credentials.client_id.clone(),
        client_secret: credentials.client_secret.clone(),
        project_id: credentials.project_id.clone(),
        email,
        expiry_date: Some(expiry_date),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MonitoringTimeSeriesResponse {
    time_series: Option<Vec<MonitoringTimeSeries>>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MonitoringTimeSeries {
    metric: MonitoringMetric,
    resource: MonitoringResource,
    points: Vec<MonitoringPoint>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MonitoringMetric {
    labels: Option<std::collections::HashMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MonitoringResource {
    labels: Option<std::collections::HashMap<String, String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MonitoringPoint {
    value: MonitoringValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MonitoringValue {
    double_value: Option<f64>,
    int64_value: Option<String>,
}

#[derive(Hash, PartialEq, Eq)]
struct QuotaKey {
    quota_metric: String,
    limit_name: String,
    location: String,
}

fn fetch_quota_usage(
    access_token: &str,
    project_id: &str,
    now: OffsetDateTime,
) -> Result<f64, ProviderErrorPayload> {
    let usage_filter = "metric.type=\"serviceruntime.googleapis.com/quota/allocation/usage\" AND resource.type=\"consumer_quota\" AND resource.label.service=\"aiplatform.googleapis.com\"";
    let limit_filter = "metric.type=\"serviceruntime.googleapis.com/quota/limit\" AND resource.type=\"consumer_quota\" AND resource.label.service=\"aiplatform.googleapis.com\"";

    let usage_series = fetch_time_series(access_token, project_id, usage_filter, now)?;
    let limit_series = fetch_time_series(access_token, project_id, limit_filter, now)?;

    quota_usage(&usage_series, &limit_series)
}

fn quota_usage(
    usage_series: &[MonitoringTimeSeries],
    limit_series: &[MonitoringTimeSeries],
) -> Result<f64, ProviderErrorPayload> {
    let usage_by_key = aggregate_series(usage_series);
    let limit_by_key = aggregate_series(limit_series);

    if usage_by_key.is_empty() || limit_by_key.is_empty() {
        return Err(provider_error(
            "No Vertex AI usage data found for the current project.",
        ));
    }

    let mut max_percent: Option<f64> = None;
    let mut matched = 0;
    for (key, usage) in &usage_by_key {
        let exact = limit_by_key.get(key).filter(|limit| **limit > 0.0);
        let limit = exact.or_else(|| {
            if !key.limit_name.is_empty() {
                return None;
            }
            let mut candidates = limit_by_key.iter().filter(|(candidate, limit)| {
                **limit > 0.0
                    && candidate.quota_metric == key.quota_metric
                    && candidate.location == key.location
            });
            let (_, limit) = candidates.next()?;
            candidates.next().is_none().then_some(limit)
        });
        if let Some(limit) = limit {
            let percent = (usage / limit) * 100.0;
            max_percent = Some(max_percent.map_or(percent, |current| current.max(percent)));
            matched += 1;
        }
    }

    if matched == 0 {
        return Err(provider_error(
            "No Vertex AI usage data found for the current project.",
        ));
    }

    Ok(max_percent.unwrap_or(0.0))
}

fn fetch_time_series(
    access_token: &str,
    project_id: &str,
    filter: &str,
    now: OffsetDateTime,
) -> Result<Vec<MonitoringTimeSeries>, ProviderErrorPayload> {
    let start = now - Duration::seconds(USAGE_WINDOW_SECONDS);
    let start_str = start
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| provider_error(&format!("Failed to format date: {error}")))?;
    let end_str = now
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(|error| provider_error(&format!("Failed to format date: {error}")))?;

    collect_time_series(|page_token| {
        let url = format!("{MONITORING_ENDPOINT}/{project_id}/timeSeries");
        let mut request = ureq::get(&url)
            .timeout(std::time::Duration::from_secs(30))
            .set("Authorization", &format!("Bearer {access_token}"))
            .query("filter", filter)
            .query("interval.startTime", &start_str)
            .query("interval.endTime", &end_str)
            .query("aggregation.alignmentPeriod", "3600s")
            .query("aggregation.perSeriesAligner", "ALIGN_MAX")
            .query("view", "FULL");

        if let Some(token) = page_token {
            request = request.query("pageToken", token);
        }

        let response = request.call();
        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(code, response)) => {
                let body = response.into_string().unwrap_or_default();
                if code == 401 {
                    return Err(provider_error(
                        "Vertex AI request unauthorized. Run `gcloud auth application-default login`.",
                    ));
                }
                if code == 403 {
                    return Err(provider_error(
                        "Access forbidden. Check your IAM permissions for Cloud Monitoring.",
                    ));
                }
                return Err(provider_error(&format!(
                    "Vertex AI response was invalid: HTTP {code}: {body}"
                )));
            }
            Err(error) => {
                return Err(provider_error(&format!("Vertex AI network error: {error}")));
            }
        };

        let body = response
            .into_string()
            .map_err(|error| provider_error(&format!("Vertex AI response invalid: {error}")))?;

        serde_json::from_str(&body)
            .map_err(|error| provider_error(&format!("Vertex AI response invalid: {error}")))
    })
}

fn collect_time_series(
    mut fetch_page: impl FnMut(
        Option<&str>,
    ) -> Result<MonitoringTimeSeriesResponse, ProviderErrorPayload>,
) -> Result<Vec<MonitoringTimeSeries>, ProviderErrorPayload> {
    let mut page_token: Option<String> = None;
    let mut all_series = Vec::new();
    let mut seen_tokens = std::collections::HashSet::new();
    loop {
        let decoded = fetch_page(page_token.as_deref())?;
        if let Some(series) = decoded.time_series {
            all_series.extend(series);
        }

        page_token = decoded.next_page_token.filter(|token| !token.is_empty());
        match page_token.as_ref() {
            None => break,
            Some(token) if !seen_tokens.insert(token.clone()) => {
                return Err(provider_error(
                    "Monitoring pagination repeated a page token",
                ));
            }
            Some(_) if seen_tokens.len() >= 100 => {
                return Err(provider_error("Monitoring page limit exceeded"));
            }
            Some(_) => {}
        }
    }

    Ok(all_series)
}

fn aggregate_series(series: &[MonitoringTimeSeries]) -> std::collections::HashMap<QuotaKey, f64> {
    let mut buckets = std::collections::HashMap::new();
    for entry in series {
        let key = match quota_key(entry) {
            Some(key) => key,
            None => continue,
        };
        let value = match max_point_value(&entry.points) {
            Some(value) => value,
            None => continue,
        };
        let entry_value = buckets.entry(key).or_insert(0.0);
        if value > *entry_value {
            *entry_value = value;
        }
    }
    buckets
}

fn quota_key(series: &MonitoringTimeSeries) -> Option<QuotaKey> {
    let metric_labels = series.metric.labels.as_ref();
    let resource_labels = series.resource.labels.as_ref();

    let quota_metric = metric_labels
        .and_then(|labels| labels.get("quota_metric"))
        .cloned()
        .or_else(|| {
            resource_labels
                .and_then(|labels| labels.get("quota_id"))
                .cloned()
        })?;

    if quota_metric.is_empty() {
        return None;
    }

    let limit_name = metric_labels
        .and_then(|labels| labels.get("limit_name"))
        .cloned()
        .unwrap_or_default();

    let location = resource_labels
        .and_then(|labels| labels.get("location"))
        .cloned()
        .unwrap_or_else(|| "global".to_string());

    Some(QuotaKey {
        quota_metric,
        limit_name,
        location,
    })
}

fn max_point_value(points: &[MonitoringPoint]) -> Option<f64> {
    points
        .iter()
        .filter_map(point_value)
        .max_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal))
}

fn point_value(point: &MonitoringPoint) -> Option<f64> {
    if let Some(value) = point.value.double_value {
        return Some(value);
    }
    if let Some(raw) = point.value.int64_value.as_ref() {
        return raw.parse::<f64>().ok();
    }
    None
}

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some("provider".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_credentials_win_without_requiring_home() {
        let path =
            resolve_credentials_path(Some(" /fixture/account.json "), Some("/fixture/sdk"), None)
                .expect("explicit credentials");
        assert_eq!(path, PathBuf::from("/fixture/account.json"));
        let path = resolve_credentials_path(Some(" "), Some(" /fixture/sdk "), None)
            .expect("SDK credentials");
        assert_eq!(
            path,
            PathBuf::from("/fixture/sdk/application_default_credentials.json")
        );
        let path = resolve_credentials_path(None, None, Some(PathBuf::from("/fixture/home")))
            .expect("home credentials");
        assert_eq!(
            path,
            PathBuf::from("/fixture/home/.config/gcloud/application_default_credentials.json")
        );
        assert!(resolve_credentials_path(None, None, None).is_err());
    }

    fn series(name: Option<&str>, value: &str) -> MonitoringTimeSeries {
        let mut labels = serde_json::json!({"quota_metric":"requests"});
        if let Some(name) = name {
            labels["limit_name"] = serde_json::json!(name);
        }
        serde_json::from_value(serde_json::json!({"metric":{"labels":labels},"resource":{"labels":{"location":"global"}},"points":[{"value":{"int64Value":value}}]})).expect("fixture")
    }

    #[test]
    fn unnamed_usage_matches_only_unambiguous_limit_and_preserves_overage() {
        assert_eq!(
            quota_usage(&[series(None, "150")], &[series(Some("daily"), "100")]).expect("usage"),
            150.0
        );
        assert!(
            quota_usage(
                &[series(None, "50")],
                &[series(Some("daily"), "100"), series(Some("weekly"), "200")]
            )
            .is_err()
        );
        assert!(
            quota_usage(
                &[series(Some("other"), "50")],
                &[series(Some("daily"), "100")]
            )
            .is_err()
        );
        assert_eq!(
            quota_usage(
                &[series(Some("daily"), "25")],
                &[series(Some("daily"), "100")]
            )
            .expect("exact"),
            25.0
        );
    }
}

#[cfg(test)]
mod service_account_tests {
    use super::*;
    #[test]
    fn service_account_metadata_requires_nonempty_key_and_email() {
        let value = serde_json::json!({"client_email":" service@example.test ","private_key":"fixture-not-a-key","project_id":" project "});
        assert_eq!(
            service_account_metadata(&value),
            Some(("service@example.test".into(), Some("project".into())))
        );
        assert!(
            service_account_metadata(
                &serde_json::json!({"client_email":"service@example.test","private_key":" "})
            )
            .is_none()
        );
    }
}

#[cfg(test)]
mod provider_data_state_tests {
    use super::*;

    fn page(token: &str) -> MonitoringTimeSeriesResponse {
        serde_json::from_value(serde_json::json!({"timeSeries":[{"metric":{},"resource":{},"points":[]}],"nextPageToken":token})).expect("page fixture")
    }

    #[test]
    fn repeated_page_token_is_an_error_not_partial_success() {
        let mut pages = 0;
        let result = collect_time_series(|_| {
            pages += 1;
            Ok(page("repeated"))
        });
        assert!(result.is_err());
        assert_eq!(pages, 2);
    }

    #[test]
    fn multi_page_series_are_returned_only_after_terminal_page() {
        let mut tokens = Vec::new();
        let series = collect_time_series(|token| {
            tokens.push(token.map(str::to_owned));
            Ok(page(if token.is_none() { "next" } else { "" }))
        })
        .expect("complete pages");
        assert_eq!(tokens, vec![None, Some("next".into())]);
        assert_eq!(series.len(), 2);
    }

    #[test]
    fn page_limit_and_later_page_errors_remain_errors() {
        let mut pages = 0;
        assert!(
            collect_time_series(|_| {
                pages += 1;
                Ok(page(&pages.to_string()))
            })
            .is_err()
        );
        assert_eq!(pages, 100);
        assert!(
            collect_time_series(|token| if token.is_none() {
                Ok(page("next"))
            } else {
                Err(provider_error("fixture transport failure"))
            })
            .is_err()
        );
    }
}
