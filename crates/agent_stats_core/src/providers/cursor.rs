use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{
    NamedRateWindow, ProviderCostSnapshot, ProviderErrorPayload, ProviderIdentitySnapshot,
    ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use serde::Deserialize;
use time::OffsetDateTime;
use time::macros::format_description;

const USAGE_SUMMARY_ENDPOINT: &str = "https://cursor.com/api/usage-summary";
const USER_INFO_ENDPOINT: &str = "https://cursor.com/api/auth/me";
const REQUEST_USAGE_ENDPOINT: &str = "https://cursor.com/api/usage";

pub struct CursorProvider;

impl Provider for CursorProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Cursor
    }

    fn display_name(&self) -> &'static str {
        "Cursor"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Web => {}
            _ => {
                return Err(provider_error(
                    "Cursor supports Auto/Web source modes only.",
                ));
            }
        }

        let cookie_header = match context.provider_config.cookie_source.as_ref() {
            Some(crate::config::ProviderCookieSource::Off) => return Err(provider_error("Cursor cookie access is disabled.")),
            Some(crate::config::ProviderCookieSource::Manual) => context.provider_config.cookie_header.clone().unwrap_or_default(),
            _ => match &context.provider_config.cookie_header {
                Some(cookie) => cookie.clone(),
                None => match discover_desktop_session(context.now)
                    .or_else(|| if cfg!(target_os = "linux") { discover_agent_session(context.now) } else { None }) {
                    Some(cookie) => cookie,
                    None => crate::browser_cookies::resolve(
                        context.provider_config.cookie_source.as_ref(), None,
                        &["cursor.com", "cursor.sh"], &["WorkosCursorSessionToken"],
                        context.now.unix_timestamp(),
                     ).map_err(|error| match error {
                        crate::browser_cookies::ImportError::Denied => provider_error("Browser session access was denied. Sign in again in Cursor to renew its desktop session, or set a session cookie in Settings."),
                        crate::browser_cookies::ImportError::UnavailableWithoutInteraction => provider_error("Browser session unavailable without interaction. Sign in to Cursor or set a session cookie in Settings."),
                        crate::browser_cookies::ImportError::Absent => provider_error("No signed-in Cursor session found. Sign in to Cursor or set a session cookie in Settings."),
                        other => provider_error(&format!("Cursor browser session import failed ({other:?}).")),
                    })?,
                },
            },
        };

        if cookie_header.trim().is_empty() {
            return Err(provider_error(
                "Cursor cookie header missing. Paste a Cookie header from cursor.com.",
            ));
        }

        let summary = fetch_usage_summary(&cookie_header)?;
        let user_info = fetch_user_info(&cookie_header).ok();

        let unified = summary
            .membership_type
            .as_deref()
            .is_some_and(|value| value.to_lowercase().starts_with("unified_"))
            && summary.limit_type.as_deref() == Some("user");
        let request_usage = user_info
            .as_ref()
            .and_then(|info| info.sub.clone())
            .filter(|_| !unified)
            .and_then(|user_id| fetch_request_usage(&cookie_header, &user_id).ok());

        let mut snapshot = build_snapshot(
            &summary,
            user_info.as_ref(),
            request_usage.as_ref(),
            context.now,
        );
        let team_plan = summary.limit_type.as_deref() == Some("team")
            || summary.membership_type.as_deref().is_some_and(|value| {
                matches!(
                    value.to_lowercase().as_str(),
                    "enterprise" | "business" | "team" | "teams"
                )
            });
        if team_plan
            && let Some(email) = user_info
                .as_ref()
                .and_then(|info| info.email.as_deref())
                .filter(|email| !email.trim().is_empty())
        {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            if let Some((used, limit)) = team_budget(&cookie_header, email, |path, body| {
                if std::time::Instant::now() >= deadline {
                    return None;
                }
                let result = optional_dashboard(&cookie_header, path, Some(body));
                if std::time::Instant::now() >= deadline {
                    None
                } else {
                    result
                }
            }) {
                let resets_at = summary
                    .billing_cycle_end
                    .as_deref()
                    .and_then(parse_timestamp);
                snapshot.primary = Some(RateWindow {
                    next_regen_percent: None,
                    used_percent: clamp_percent(used / limit * 100.0),
                    window_minutes: None,
                    resets_at,
                    reset_description: resets_at.and_then(format_reset_description),
                });
                snapshot.secondary = None;
                snapshot.tertiary = None;
            }
        }
        if unified
            && let Some(status) = optional_dashboard::<UnifiedUsage>(
                &cookie_header,
                "v2/usage-status?scope=user",
                None,
            )
            && let Some(cost) = status.cost(context.now)
        {
            snapshot.provider_cost = Some(cost);
        }
        if let Some(sand) = optional_dashboard::<SandUsage>(
            &cookie_header,
            "get-sand-usage-status",
            Some(serde_json::json!({})),
        ) && let Some(window) = sand.window(context.now)
        {
            if request_usage.is_none()
                && sand.is_unified == Some(true)
                && window
                    .window
                    .resets_at
                    .is_some_and(|reset| reset > context.now)
            {
                snapshot.primary = Some(window.window);
                snapshot.secondary = None;
                snapshot.tertiary = None;
            } else if request_usage.is_none() {
                snapshot.extra_rate_windows = Some(vec![window]);
            }
        }
        let account = user_info.as_ref().and_then(|info| info.email.clone());

        Ok(ProviderPayload {
            provider: ProviderId::Cursor.to_string(),
            account,
            version: None,
            source: "web".to_string(),
            status: None,
            usage: Some(snapshot),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorUsageSummary {
    billing_cycle_end: Option<String>,
    limit_type: Option<String>,
    membership_type: Option<String>,
    individual_usage: Option<CursorIndividualUsage>,
    team_usage: Option<CursorTeamUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorIndividualUsage {
    plan: Option<CursorPlanUsage>,
    on_demand: Option<CursorOnDemandUsage>,
    overall: Option<CursorOnDemandUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorPlanUsage {
    used: Option<i64>,
    limit: Option<i64>,
    auto_percent_used: Option<f64>,
    api_percent_used: Option<f64>,
    total_percent_used: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorTeamUsage {
    pooled: Option<CursorOnDemandUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorOnDemandUsage {
    used: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorUserInfo {
    email: Option<String>,
    sub: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CursorUsageResponse {
    #[serde(rename = "gpt4")]
    gpt4: Option<CursorModelUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CursorModelUsage {
    num_requests_total: Option<i64>,
    num_requests: Option<i64>,
    max_request_usage: Option<i64>,
}

fn fetch_usage_summary(cookie_header: &str) -> Result<CursorUsageSummary, ProviderErrorPayload> {
    let response = ureq::get(USAGE_SUMMARY_ENDPOINT)
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Cookie", cookie_header)
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body, "Cursor API error"));
        }
        Err(error) => {
            return Err(provider_error(&format!("Cursor network error: {error}")));
        }
    };

    if response.status() == 401 || response.status() == 403 {
        return Err(provider_error(
            "Not logged in to Cursor. Provide a valid Cookie header from cursor.com.",
        ));
    }

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Cursor response invalid: {error}")))?;

    serde_json::from_str(&body)
        .map_err(|error| provider_error(&format!("Failed to parse Cursor usage: {error}")))
}

fn fetch_user_info(cookie_header: &str) -> Result<CursorUserInfo, ProviderErrorPayload> {
    let response = ureq::get(USER_INFO_ENDPOINT)
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Cookie", cookie_header)
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body, "Cursor user info error"));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Cursor user info network error: {error}"
            )));
        }
    };

    if response.status() != 200 {
        return Err(provider_error("Failed to fetch Cursor user info."));
    }

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Cursor user info invalid: {error}")))?;

    serde_json::from_str(&body)
        .map_err(|error| provider_error(&format!("Failed to parse Cursor user info: {error}")))
}

fn fetch_request_usage(
    cookie_header: &str,
    user_id: &str,
) -> Result<CursorUsageResponse, ProviderErrorPayload> {
    let url = format!(
        "{REQUEST_USAGE_ENDPOINT}?user={}",
        urlencoding::encode(user_id)
    );
    let response = ureq::get(&url)
        .timeout(std::time::Duration::from_secs(30))
        .set("Accept", "application/json")
        .set("Cookie", cookie_header)
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let body = response.into_string().unwrap_or_default();
            return Err(status_error(code, &body, "Cursor request usage error"));
        }
        Err(error) => {
            return Err(provider_error(&format!(
                "Cursor request usage network error: {error}"
            )));
        }
    };

    if response.status() != 200 {
        return Err(provider_error("Failed to fetch Cursor request usage."));
    }

    let body = response
        .into_string()
        .map_err(|error| provider_error(&format!("Cursor request usage invalid: {error}")))?;

    serde_json::from_str(&body)
        .map_err(|error| provider_error(&format!("Failed to parse Cursor request usage: {error}")))
}

fn build_snapshot(
    summary: &CursorUsageSummary,
    user_info: Option<&CursorUserInfo>,
    request_usage: Option<&CursorUsageResponse>,
    now: OffsetDateTime,
) -> UsageSnapshot {
    let plan = summary
        .individual_usage
        .as_ref()
        .and_then(|usage| usage.plan.as_ref());
    let fallback = summary
        .individual_usage
        .as_ref()
        .and_then(|usage| usage.overall.as_ref())
        .or_else(|| {
            summary
                .team_usage
                .as_ref()
                .and_then(|usage| usage.pooled.as_ref())
        });
    let plan_percent = plan
        .and_then(|plan| {
            plan.total_percent_used.or_else(|| {
                match (plan.auto_percent_used, plan.api_percent_used) {
                    (Some(auto), Some(api)) => Some((auto + api) / 2.0),
                    (auto, api) => auto.or(api),
                }
            })
        })
        .or_else(|| {
            plan.and_then(|plan| Some((plan.used?, plan.limit?)))
                .filter(|(_, limit)| *limit > 0)
                .or_else(|| {
                    fallback
                        .and_then(|usage| Some((usage.used?, usage.limit?)))
                        .filter(|(_, limit)| *limit > 0)
                })
                .map(|(used, limit)| used as f64 / limit as f64 * 100.0)
        });

    let on_demand_used = summary
        .individual_usage
        .as_ref()
        .and_then(|usage| usage.on_demand.as_ref())
        .and_then(|on_demand| on_demand.used)
        .map(|used| used as f64 / 100.0);

    let on_demand_limit = summary
        .individual_usage
        .as_ref()
        .and_then(|usage| usage.on_demand.as_ref())
        .and_then(|on_demand| on_demand.limit)
        .map(|value| value as f64 / 100.0);

    let resets_at = summary
        .billing_cycle_end
        .as_ref()
        .and_then(|raw| parse_timestamp(raw));

    let reset_description = resets_at.and_then(format_reset_description);

    let request_percent = request_usage.and_then(|usage| {
        let gpt4 = usage.gpt4.as_ref()?;
        let limit = gpt4.max_request_usage?;
        let used = gpt4.num_requests_total.or(gpt4.num_requests)?;
        if limit > 0 {
            Some((used as f64 / limit as f64) * 100.0)
        } else {
            None
        }
    });

    let primary = request_percent.or(plan_percent).map(|percent| RateWindow {
        next_regen_percent: None,
        used_percent: clamp_percent(percent),
        window_minutes: None,
        resets_at,
        reset_description: reset_description.clone(),
    });

    let secondary = on_demand_used
        .zip(on_demand_limit)
        .and_then(|(used, limit)| {
            if limit > 0.0 {
                Some(RateWindow {
                    next_regen_percent: None,
                    used_percent: clamp_percent((used / limit) * 100.0),
                    window_minutes: None,
                    resets_at,
                    reset_description: reset_description.clone(),
                })
            } else {
                None
            }
        });

    let provider_cost = on_demand_used
        .filter(|used| *used > 0.0 || on_demand_limit.is_some_and(|limit| limit > 0.0))
        .map(|used| ProviderCostSnapshot {
            next_regen_amount: None,
            used,
            limit: on_demand_limit.unwrap_or(0.0),
            currency_code: "USD".to_string(),
            period: Some("monthly".to_string()),
            resets_at,
            updated_at: now,
        });

    let login_method = summary
        .membership_type
        .as_ref()
        .map(|value| format_membership_type(value));

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Cursor.to_string()),
        account_email: user_info.and_then(|info| info.email.clone()),
        account_organization: None,
        login_method,
    };

    UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary,
        secondary,
        tertiary: None,
        provider_cost,
        updated_at: now,
        identity: Some(identity),
    }
}

fn discover_desktop_session(now: OffsetDateTime) -> Option<String> {
    let home = dirs::home_dir()?;
    let root = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"))
    };
    let database = root.join("Cursor/User/globalStorage/state.vscdb");
    desktop_session_from_database(&database, now)
}

fn desktop_session_from_database(
    database: &std::path::Path,
    now: OffsetDateTime,
) -> Option<String> {
    if !database.is_file() {
        return None;
    }
    let token = crate::browser_cookies::with_sqlite_snapshot(database, |connection| {
        use rusqlite::OptionalExtension;
        connection
            .query_row(
                "SELECT value FROM ItemTable WHERE key = 'cursorAuth/accessToken' LIMIT 1;",
                [],
                |row| {
                    let value = row.get_ref(0)?;
                    let bytes = match value {
                        rusqlite::types::ValueRef::Text(bytes)
                        | rusqlite::types::ValueRef::Blob(bytes) => bytes,
                        _ => return Ok(None),
                    };
                    let token = if bytes.len() % 2 == 0
                        && bytes
                            .as_chunks::<2>()
                            .0
                            .iter()
                            .all(|pair| pair[0] > 0 && pair[0] < 128 && pair[1] == 0)
                    {
                        String::from_utf16(
                            &bytes
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                                .collect::<Vec<_>>(),
                        )
                        .ok()
                    } else {
                        String::from_utf8(bytes.to_vec()).ok()
                    };
                    Ok(token)
                },
            )
            .optional()
            .map(Option::flatten)
            .map_err(|_| crate::browser_cookies::ImportError::Database)
    })
    .ok()??;
    if token.trim().starts_with("cursor-safe-storage:") {
        log::debug!("Cursor desktop credentials require safe-storage decryption");
        return None;
    }
    let data = serde_json::to_vec(&serde_json::json!({"accessToken": token.trim()})).ok()?;
    agent_session(&data, now)
}

fn discover_agent_session(now: OffsetDateTime) -> Option<String> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| dirs::home_dir().map(|home| home.join(".config")))?;
    let data = match std::fs::read(config.join("cursor/auth.json")) {
        Ok(data) => data,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::debug!("Cursor agent auth file unavailable");
            }
            return None;
        }
    };
    agent_session(&data, now)
}

fn agent_session(data: &[u8], now: OffsetDateTime) -> Option<String> {
    use base64::Engine;
    let auth: serde_json::Value = serde_json::from_slice(data).ok()?;
    let token = auth.get("accessToken")?.as_str()?.trim();
    let payload = token.split('.').nth(1)?;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: serde_json::Value = serde_json::from_slice(&payload).ok()?;
    if claims.get("exp")?.as_f64()? <= now.unix_timestamp() as f64 + 60.0 {
        return None;
    }
    let user = claims
        .get("sub")?
        .as_str()?
        .split('|')
        .rfind(|part| !part.is_empty())?;
    if !user
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
    {
        return None;
    }
    Some(format!("WorkosCursorSessionToken={user}%3A%3A{token}"))
}

fn team_budget(
    cookie: &str,
    email: &str,
    mut fetch: impl FnMut(&str, serde_json::Value) -> Option<serde_json::Value>,
) -> Option<(f64, f64)> {
    let teams = fetch("teams", serde_json::json!({}))?;
    let teams = teams.get("teams")?.as_array()?;
    let ids: Option<Vec<i64>> = teams
        .iter()
        .map(|team| team.get("id")?.as_i64().filter(|id| *id > 0))
        .collect();
    let ids = ids?;
    let unique: std::collections::HashSet<_> = ids.iter().collect();
    if unique.len() != ids.len() {
        return None;
    }
    let mut selected = None;
    for name in ["portal-selected-team-id", "team_id"] {
        let values: Vec<_> = cookie
            .split(';')
            .filter_map(|part| part.trim().split_once('='))
            .filter(|(key, _)| *key == name)
            .collect();
        if !values.is_empty() {
            if values.len() != 1 {
                return None;
            }
            selected = values.first()?.1.parse::<i64>().ok();
            if !selected.is_some_and(|id| ids.contains(&id)) {
                return None;
            }
            break;
        }
    }
    let selected = selected.or_else(|| {
        if ids.len() == 1 {
            ids.first().copied()
        } else {
            None
        }
    })?;
    let mut expected_pages = None;
    let mut budget = None;
    for page in 1..=20 {
        let spend = fetch(
            "get-team-spend",
            serde_json::json!({"teamId":selected,"page":page,"pageSize":50,"sortBy":"name","sortDirection":"asc"}),
        )?;
        let pages = spend.get("totalPages")?.as_i64()?;
        let members = spend.get("teamMemberSpend")?.as_array()?;
        if !(1..=20).contains(&pages)
            || expected_pages.is_some_and(|expected| expected != pages)
            || members.is_empty()
            || members.len() > 50
            || (page != pages && members.len() != 50)
        {
            return None;
        }
        expected_pages = Some(pages);
        for member in members {
            if member
                .get("email")
                .and_then(|email| email.as_str())
                .is_some_and(|value| value.trim().eq_ignore_ascii_case(email.trim()))
            {
                if budget.is_some() {
                    return None;
                }
                let used = member.get("overallSpendCents")?.as_f64()?;
                let limit = member
                    .get("effectivePerUserLimitDollars")
                    .filter(|value| !value.is_null())
                    .or_else(|| member.get("monthlyLimitDollars"))?
                    .as_f64()?;
                if !used.is_finite() || used < 0.0 || !limit.is_finite() || limit <= 0.0 {
                    return None;
                }
                budget = Some((used / 100.0, limit));
            }
        }
        if page == pages {
            return budget;
        }
    }
    None
}

fn optional_dashboard<T: serde::de::DeserializeOwned>(
    cookie: &str,
    path: &str,
    body: Option<serde_json::Value>,
) -> Option<T> {
    let url = format!("https://cursor.com/api/dashboard/{path}");
    let request = if body.is_some() {
        ureq::post(&url)
    } else {
        ureq::get(&url)
    }
    .timeout(std::time::Duration::from_secs(5))
    .set("Cookie", cookie)
    .set("Accept", "application/json")
    .set("Origin", "https://cursor.com")
    .set("Referer", "https://cursor.com/dashboard");
    let response = match body {
        Some(body) => request
            .set("Content-Type", "application/json")
            .send_string(&body.to_string()),
        None => request.call(),
    };
    match response
        .ok()
        .and_then(|response| response.into_json::<T>().ok())
    {
        Some(value) => Some(value),
        None => {
            log::debug!("Optional Cursor dashboard lookup unavailable");
            None
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnifiedUsage {
    availability: String,
    monthly_usage: Option<MonthlyUsage>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MonthlyUsage {
    used_cents: f64,
    limit_cents: f64,
    period_start: String,
    resets_at: String,
}
impl UnifiedUsage {
    fn cost(&self, now: OffsetDateTime) -> Option<ProviderCostSnapshot> {
        let usage = self.monthly_usage.as_ref()?;
        let reset = parse_timestamp(&usage.resets_at)?;
        if self.availability != "available"
            || parse_timestamp(&usage.period_start)? > now
            || now >= reset
            || !usage.used_cents.is_finite()
            || usage.used_cents < 0.0
            || !usage.limit_cents.is_finite()
            || usage.limit_cents < 0.0
        {
            return None;
        }
        Some(ProviderCostSnapshot {
            next_regen_amount: None,
            used: usage.used_cents / 100.0,
            limit: usage.limit_cents / 100.0,
            currency_code: "USD".into(),
            period: Some("monthly".into()),
            resets_at: Some(reset),
            updated_at: now,
        })
    }
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SandUsage {
    next_reset_timestamp_utc: Option<String>,
    usage_percent: Option<f64>,
    has_non_zero_included_limit: Option<bool>,
    included_limit_zero: Option<bool>,
    sand_trial_expires_at: Option<String>,
    is_unified: Option<bool>,
}
impl SandUsage {
    fn window(&self, now: OffsetDateTime) -> Option<NamedRateWindow> {
        let has_limit = self
            .included_limit_zero
            .map(|zero| !zero)
            .or(self.has_non_zero_included_limit)
            == Some(true);
        let trial = !has_limit
            && self
                .sand_trial_expires_at
                .as_deref()
                .and_then(parse_timestamp)
                .is_some_and(|expiry| expiry > now);
        if !has_limit && !trial {
            return None;
        }
        let resets_at = if trial {
            None
        } else {
            self.next_reset_timestamp_utc
                .as_deref()
                .and_then(parse_timestamp)
        };
        Some(NamedRateWindow {
            id: "cursor-grok-bot".into(),
            title: "Grok Bot".into(),
            usage_known: true,
            window: RateWindow {
                next_regen_percent: None,
                used_percent: clamp_percent(self.usage_percent?),
                window_minutes: resets_at.map(|_| 10080),
                resets_at,
                reset_description: resets_at.and_then(format_reset_description),
            },
        })
    }
}

fn parse_timestamp(raw: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339).ok()
}

fn format_reset_description(date: OffsetDateTime) -> Option<String> {
    let format = format_description!(
        "[month repr:short] [day] at [hour repr:12]:[minute][period case:upper]"
    );
    date.format(&format)
        .ok()
        .map(|value| format!("Resets {value}"))
}

fn format_membership_type(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "enterprise" => "Cursor Enterprise".to_string(),
        "pro" => "Cursor Pro".to_string(),
        "hobby" => "Cursor Hobby".to_string(),
        "team" => "Cursor Team".to_string(),
        other => {
            let mut chars = other.chars();
            let Some(first) = chars.next() else {
                return "Cursor".to_string();
            };
            let mut label = String::from("Cursor ");
            label.push_str(&first.to_uppercase().to_string());
            label.push_str(chars.as_str());
            label
        }
    }
}

fn clamp_percent(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        0.0
    }
}

fn status_error(code: u16, _body: &str, prefix: &str) -> ProviderErrorPayload {
    if code == 401 || code == 403 {
        return provider_error(
            "Not logged in to Cursor. Provide a valid Cookie header from cursor.com.",
        );
    }

    provider_error(&format!("{prefix} (HTTP {code})"))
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
    #[test]
    fn desktop_sqlite_credentials_are_read_without_replacing_expired_tokens() {
        use base64::Engine;
        let directory = tempfile::tempdir().expect("temporary directory");
        let database = directory.path().join("state.vscdb");
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(r#"{"sub":"auth|desktop_user","exp":120}"#);
        let token = format!("header.{payload}.signature");
        let connection = rusqlite::Connection::open(&database).expect("fixture database");
        connection
            .execute_batch("CREATE TABLE ItemTable (key TEXT, value TEXT);")
            .expect("schema");
        connection
            .execute(
                "INSERT INTO ItemTable VALUES ('cursorAuth/accessToken', ?1)",
                [&token],
            )
            .expect("fixture token");
        assert_eq!(
            desktop_session_from_database(&database, OffsetDateTime::UNIX_EPOCH),
            Some(format!(
                "WorkosCursorSessionToken=desktop_user%3A%3A{token}"
            ))
        );
        assert!(
            desktop_session_from_database(
                &database,
                OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(61)
            )
            .is_none()
        );
    }

    use super::*;

    #[test]
    fn optional_billing_and_trial_windows() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let status: UnifiedUsage = serde_json::from_value(serde_json::json!({"availability":"available","monthlyUsage":{"usedCents":125,"limitCents":500,"periodStart":"1970-01-01T00:00:00Z","resetsAt":"1970-02-01T00:00:00Z"}})).expect("fixture");
        assert_eq!(status.cost(now).expect("current billing").used, 1.25);
        assert!(
            status
                .cost(parse_timestamp("1970-02-01T00:00:00Z").expect("date"))
                .is_none()
        );
        let sand: SandUsage = serde_json::from_value(serde_json::json!({"usagePercent":25,"includedLimitZero":true,"hasNonZeroIncludedLimit":true,"sandTrialExpiresAt":"1970-02-01T00:00:00Z","nextResetTimestampUtc":"1970-01-08T00:00:00Z"})).expect("fixture");
        let window = sand.window(now).expect("trial");
        assert_eq!(window.window.used_percent, 25.0);
        assert_eq!(window.window.resets_at, None);
    }

    #[test]
    fn verified_member_budget_and_unlimited_override() {
        for (effective, expected) in [(100, Some((25.0, 100.0))), (0, None)] {
            let budget = team_budget("team_id=7", "ME@example.com", |path, _| {
                Some(if path == "teams" {
                    serde_json::json!({"teams":[{"id":7}]})
                } else {
                    serde_json::json!({"totalPages":1,"teamMemberSpend":[{"email":"me@example.com","overallSpendCents":2500,"effectivePerUserLimitDollars":effective,"monthlyLimitDollars":200}]})
                })
            });
            assert_eq!(budget, expected);
        }
        assert!(
            team_budget("team_id=9", "me@example.com", |_, _| Some(
                serde_json::json!({"teams":[{"id":7}]})
            ))
            .is_none()
        );
    }

    #[test]
    fn local_session_rejects_expired_and_invalid_identity() {
        use base64::Engine;
        for (subject, expires, valid) in [
            ("auth|user_1", 120, true),
            ("auth|user_1", 60, false),
            ("auth|bad;id", 120, false),
        ] {
            let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::json!({"sub":subject,"exp":expires}).to_string());
            let fixture = serde_json::json!({"accessToken":format!("header.{payload}.signature")})
                .to_string();
            assert_eq!(
                agent_session(fixture.as_bytes(), OffsetDateTime::UNIX_EPOCH).is_some(),
                valid
            );
        }
    }

    #[test]
    fn summary_percentage_and_enterprise_fallbacks() {
        for (fixture, expected) in [
            (
                r#"{"individualUsage":{"plan":{"used":100,"limit":200,"breakdown":{"total":100},"totalPercentUsed":0.36}}}"#,
                0.36,
            ),
            (
                r#"{"individualUsage":{"plan":{"used":100,"limit":200,"breakdown":{"total":100}}}}"#,
                50.0,
            ),
            (
                r#"{"individualUsage":{"overall":{"used":250,"limit":1000}}}"#,
                25.0,
            ),
            (
                r#"{"teamUsage":{"pooled":{"used":750,"limit":1000}}}"#,
                75.0,
            ),
            (
                r#"{"individualUsage":{"plan":{"autoPercentUsed":20,"apiPercentUsed":40}}}"#,
                30.0,
            ),
        ] {
            let summary = serde_json::from_str(fixture).expect("fixture");
            let snapshot = build_snapshot(&summary, None, None, OffsetDateTime::UNIX_EPOCH);
            assert_eq!(snapshot.primary.expect("primary").used_percent, expected);
        }
    }
}

#[cfg(test)]
mod provider_data_state_tests {
    use super::*;

    #[test]
    fn missing_summary_counters_are_not_known_zero() {
        for fixture in [
            r#"{}"#,
            r#"{"individualUsage":{"plan":{"limit":100},"onDemand":{"limit":100}}}"#,
        ] {
            let summary = serde_json::from_str(fixture).expect("summary fixture");
            let usage = build_snapshot(&summary, None, None, OffsetDateTime::UNIX_EPOCH);
            assert!(usage.primary.is_none());
            assert!(usage.secondary.is_none());
            assert!(usage.provider_cost.is_none());
        }
    }

    #[test]
    fn explicit_zero_counters_remain_known_zero() {
        let summary = serde_json::from_str(r#"{"individualUsage":{"plan":{"limit":100,"used":0},"onDemand":{"limit":100,"used":0}}}"#).expect("summary fixture");
        let usage = build_snapshot(&summary, None, None, OffsetDateTime::UNIX_EPOCH);
        assert_eq!(usage.primary.expect("plan").used_percent, 0.0);
        assert_eq!(usage.secondary.expect("on demand").used_percent, 0.0);
        assert_eq!(usage.provider_cost.expect("cost").used, 0.0);
    }
}
