use super::{Provider, ProviderFetchContext};
use crate::config::{ProviderConfig, ProviderSourceMode};
use crate::models::{
    ProviderCostSnapshot, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use crate::token_storage::{SecureTokenStorage, accounts};
use serde_json::Value;
use time::OffsetDateTime;

pub struct SyntheticProvider;

impl Provider for SyntheticProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Synthetic
    }

    fn display_name(&self) -> &'static str {
        "Synthetic"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, crate::models::ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Api => {}
            _ => {
                return Err(crate::models::ProviderErrorPayload {
                    retry_after_seconds: None,
                    code: 1,
                    message: "Synthetic supports API-only access.".to_string(),
                    kind: Some("provider".to_string()),
                });
            }
        }

        let api_key = resolve_token(&context.provider_config)?;

        let snapshot = fetch_usage(&api_key, context.now).map_err(|error| {
            crate::models::ProviderErrorPayload {
                retry_after_seconds: None,
                code: 1,
                message: error,
                kind: Some("provider".to_string()),
            }
        })?;

        let usage_snapshot = snapshot.to_usage_snapshot();

        Ok(ProviderPayload {
            provider: ProviderId::Synthetic.to_string(),
            account: None,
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

struct SyntheticQuotaEntry {
    used_percent: f64,
    window_minutes: Option<i64>,
    resets_at: Option<OffsetDateTime>,
    reset_description: Option<String>,
    cost: Option<(f64, f64)>,
    next_regen_percent: Option<f64>,
    next_regen_amount: Option<f64>,
}

struct SyntheticUsageSnapshot {
    quotas: Vec<Option<SyntheticQuotaEntry>>,
    plan_name: Option<String>,
    updated_at: OffsetDateTime,
}

impl SyntheticUsageSnapshot {
    fn to_usage_snapshot(&self) -> UsageSnapshot {
        let primary = self
            .quotas
            .first()
            .and_then(Option::as_ref)
            .map(rate_window_for);
        let secondary = self
            .quotas
            .get(1)
            .and_then(Option::as_ref)
            .map(rate_window_for);

        let login_method = self
            .plan_name
            .as_ref()
            .map(|plan| plan.trim().to_string())
            .filter(|plan| !plan.is_empty());

        let identity = ProviderIdentitySnapshot {
            provider_id: Some(ProviderId::Synthetic.to_string()),
            account_email: None,
            account_organization: None,
            login_method,
        };

        UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            extra_rate_windows: None,
            primary,
            secondary,
            tertiary: self
                .quotas
                .get(2)
                .and_then(Option::as_ref)
                .map(rate_window_for),
            provider_cost: self.quotas.iter().flatten().find_map(|quota| {
                quota.cost.map(|(used, limit)| ProviderCostSnapshot {
                    next_regen_amount: quota.next_regen_amount,
                    used,
                    limit,
                    currency_code: "USD".to_string(),
                    period: Some("Weekly".to_string()),
                    resets_at: quota.resets_at,
                    updated_at: self.updated_at,
                })
            }),
            updated_at: self.updated_at,
            identity: Some(identity),
        }
    }
}

fn rate_window_for(quota: &SyntheticQuotaEntry) -> RateWindow {
    RateWindow {
        next_regen_percent: quota.next_regen_percent,
        used_percent: quota.used_percent,
        window_minutes: quota.window_minutes,
        resets_at: quota.resets_at,
        reset_description: quota.reset_description.clone(),
    }
}

fn resolve_token(config: &ProviderConfig) -> Result<String, crate::models::ProviderErrorPayload> {
    if let Some(config_token) = &config.api_key {
        let token = config_token.trim();
        if !token.is_empty() {
            return Ok(token.to_string());
        }
    }

    if let Ok(env_token) = std::env::var("SYNTHETIC_API_KEY") {
        let token = env_token.trim();
        if !token.is_empty() {
            return Ok(token.to_string());
        }
    }

    let storage = SecureTokenStorage::default();
    if storage.is_available()
        && let Ok(stored_token) = storage.retrieve(accounts::SYNTHETIC)
    {
        let token = stored_token.trim();
        if !token.is_empty() {
            return Ok(token.to_string());
        }
    }

    Err(crate::models::ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: "Synthetic API key missing. Set in config apiKey, SYNTHETIC_API_KEY env var, or store in secure storage.".to_string(),
        kind: Some("provider".to_string()),
    })
}

fn fetch_usage(api_key: &str, now: OffsetDateTime) -> Result<SyntheticUsageSnapshot, String> {
    let response = ureq::get("https://api.synthetic.new/v2/quotas")
        .timeout(std::time::Duration::from_secs(30))
        .set("Authorization", &format!("Bearer {api_key}"))
        .set("Accept", "application/json")
        .call();

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, _response)) => {
            if code == 401 || code == 403 {
                return Err("Invalid Synthetic API credentials".to_string());
            }
            return Err(format!("Synthetic API error (HTTP {code})"));
        }
        Err(error) => return Err(format!("Synthetic network error: {error}")),
    };

    let value: Value = response
        .into_json()
        .map_err(|error| format!("Failed to parse Synthetic JSON: {error}"))?;

    parse_snapshot(value, now)
}

fn parse_snapshot(value: Value, now: OffsetDateTime) -> Result<SyntheticUsageSnapshot, String> {
    let root = match value {
        Value::Object(map) => Value::Object(map),
        Value::Array(array) => {
            let mut map = serde_json::Map::new();
            map.insert("quotas".to_string(), Value::Array(array));
            Value::Object(map)
        }
        _ => Value::Object(serde_json::Map::new()),
    };

    let plan_name = plan_name_from(&root);
    let named = |key: &str| {
        root.get(key)
            .filter(|value| is_quota_payload(value))
            .or_else(|| {
                root.get("data")
                    .and_then(|data| data.get(key))
                    .filter(|value| is_quota_payload(value))
            })
    };
    let weekly_plan = named("planWeeklyLimit");
    let search = root
        .pointer("/search/hourly")
        .filter(|value| is_quota_payload(value))
        .or_else(|| {
            root.pointer("/data/search/hourly")
                .filter(|value| is_quota_payload(value))
        });
    let slots = [
        if weekly_plan.is_some() {
            None
        } else {
            named("rollingFiveHourLimit")
        },
        weekly_plan.or_else(|| named("weeklyTokenLimit")),
        search,
    ];
    let quotas = if slots.iter().any(Option::is_some) {
        slots
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                value.and_then(|value| parse_quota(value, index == 1 && weekly_plan.is_some()))
            })
            .collect::<Vec<_>>()
    } else {
        quota_objects_from(&root)
            .iter()
            .filter_map(|value| parse_quota(value, false))
            .map(Some)
            .collect()
    };

    if !quotas.iter().any(Option::is_some) {
        return Err("Missing Synthetic quota data".to_string());
    }

    Ok(SyntheticUsageSnapshot {
        quotas,
        plan_name,
        updated_at: now,
    })
}

fn plan_name_from(root: &Value) -> Option<String> {
    first_string(
        root,
        &[
            "plan",
            "planName",
            "plan_name",
            "subscription",
            "subscriptionPlan",
            "tier",
            "package",
            "packageName",
        ],
    )
    .or_else(|| {
        root.get("data").and_then(|data| {
            first_string(
                data,
                &[
                    "plan",
                    "planName",
                    "plan_name",
                    "subscription",
                    "subscriptionPlan",
                    "tier",
                    "package",
                    "packageName",
                ],
            )
        })
    })
}

fn quota_objects_from(root: &Value) -> Vec<Value> {
    let data = root.get("data");
    let candidates = [
        root.get("quotas"),
        root.get("quota"),
        root.get("limits"),
        root.get("usage"),
        root.get("entries"),
        root.get("subscription"),
        root.get("data"),
        data.and_then(|data| data.get("quotas")),
        data.and_then(|data| data.get("quota")),
        data.and_then(|data| data.get("limits")),
        data.and_then(|data| data.get("usage")),
        data.and_then(|data| data.get("entries")),
        data.and_then(|data| data.get("subscription")),
    ];

    for candidate in candidates.into_iter().flatten() {
        let mut quotas = Vec::new();
        collect_quotas(candidate, &mut quotas);
        if !quotas.is_empty() {
            return quotas;
        }
    }
    Vec::new()
}

fn collect_quotas(candidate: &Value, quotas: &mut Vec<Value>) {
    match candidate {
        Value::Array(values) => {
            for value in values {
                collect_quotas(value, quotas);
            }
        }
        Value::Object(object) => {
            if is_quota_payload(candidate) {
                quotas.push(candidate.clone());
            } else {
                let mut keys: Vec<_> = object.keys().collect();
                keys.sort();
                for key in keys {
                    if let Some(value) = object.get(key) {
                        collect_quotas(value, quotas);
                    }
                }
            }
        }
        _ => {}
    }
}

fn parse_quota(payload: &Value, percentage_points: bool) -> Option<SyntheticQuotaEntry> {
    let _label = first_string(
        payload,
        &["name", "label", "type", "period", "scope", "title", "id"],
    );

    let normalize = |value| {
        if percentage_points {
            value
        } else {
            normalized_percent(value)
        }
    };
    let percent_used = normalize(first_f64(
        payload,
        &[
            "percentUsed",
            "usedPercent",
            "usagePercent",
            "usage_percent",
            "used_percent",
            "percent_used",
            "percent",
        ],
    ));

    let percent_remaining = normalize(first_f64(
        payload,
        &[
            "percentRemaining",
            "remainingPercent",
            "remaining_percent",
            "percent_remaining",
        ],
    ));

    let mut used_percent = percent_used;
    if used_percent.is_none()
        && let Some(remaining) = percent_remaining
    {
        used_percent = Some(100.0 - remaining);
    }

    if used_percent.is_none() {
        let mut limit = first_f64(
            payload,
            &[
                "limit",
                "messageLimit",
                "message_limit",
                "messages",
                "maxRequests",
                "max_requests",
                "requestLimit",
                "request_limit",
                "quota",
                "max",
                "total",
                "capacity",
                "allowance",
            ],
        );
        let mut used = first_f64(
            payload,
            &[
                "used",
                "usedMessages",
                "used_messages",
                "messagesUsed",
                "messages_used",
                "usage",
                "requests",
                "requestCount",
                "request_count",
                "consumed",
                "spent",
            ],
        );
        let remaining = first_f64(payload, &["remaining", "left", "available", "balance"]);

        if limit.is_none()
            && let (Some(used_value), Some(remaining_value)) = (used, remaining)
        {
            limit = Some(used_value + remaining_value);
        }
        if used.is_none()
            && let (Some(limit_value), Some(remaining_value)) = (limit, remaining)
        {
            used = Some(limit_value - remaining_value);
        }
        if let (Some(limit_value), Some(used_value)) = (limit, used)
            && limit_value > 0.0
        {
            used_percent = Some((used_value / limit_value) * 100.0);
        }
    }

    let used_percent = used_percent?;
    let used_percent = used_percent.clamp(0.0, 100.0);

    let window_minutes = window_minutes(payload);
    let resets_at = first_date(
        payload,
        &[
            "resetAt",
            "reset_at",
            "resetsAt",
            "resets_at",
            "renewAt",
            "renew_at",
            "renewsAt",
            "renews_at",
            "nextTickAt",
            "next_tick_at",
            "nextRegenAt",
            "next_regen_at",
            "periodEnd",
            "period_end",
            "expiresAt",
            "expires_at",
            "endAt",
            "end_at",
        ],
    );

    let reset_description = if resets_at.is_none() {
        window_description(window_minutes)
    } else {
        None
    };

    let cost = first_currency(payload, &["maxCredits", "max_credits"]).map(|limit| {
        let used = first_currency(payload, &["usedCredits", "used_credits"])
            .or_else(|| {
                first_currency(payload, &["remainingCredits", "remaining_credits"])
                    .map(|remaining| (limit - remaining).max(0.0))
            })
            .unwrap_or(used_percent * limit / 100.0);
        (used, limit)
    });

    let next_regen_percent = first_f64(payload, &["nextRegenPercent", "next_regen_percent"])
        .or_else(|| {
            normalized_percent(first_f64(
                payload,
                &[
                    "tickPercent",
                    "tick_percent",
                    "nextTickPercent",
                    "next_tick_percent",
                ],
            ))
        })
        .map(|value| value.clamp(0.0, 100.0));
    let next_regen_amount = first_currency(payload, &["nextRegenCredits", "next_regen_credits"]);
    Some(SyntheticQuotaEntry {
        next_regen_percent,
        next_regen_amount,
        used_percent,
        window_minutes,
        resets_at,
        reset_description,
        cost,
    })
}

fn first_currency(payload: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| {
        let value = payload.get(*key)?;
        match value {
            Value::String(text) => {
                let cleaned = text.trim().replace(['$', ','], "");
                if cleaned.trim().is_empty() {
                    Some(0.0)
                } else {
                    cleaned
                        .trim()
                        .parse::<f64>()
                        .ok()
                        .filter(|value| value.is_finite())
                }
            }
            _ => f64_value(value),
        }
    })
}

fn is_quota_payload(payload: &Value) -> bool {
    let keys: [&[&str]; 5] = [
        &[
            "limit",
            "messageLimit",
            "message_limit",
            "messages",
            "maxRequests",
            "max_requests",
            "requestLimit",
            "request_limit",
            "quota",
            "max",
            "total",
            "capacity",
            "allowance",
        ],
        &[
            "used",
            "usedMessages",
            "used_messages",
            "messagesUsed",
            "messages_used",
            "usage",
            "requests",
            "requestCount",
            "request_count",
            "consumed",
            "spent",
        ],
        &["remaining", "left", "available", "balance"],
        &[
            "percentUsed",
            "usedPercent",
            "usagePercent",
            "usage_percent",
            "used_percent",
            "percent_used",
            "percent",
        ],
        &[
            "percentRemaining",
            "remainingPercent",
            "remaining_percent",
            "percent_remaining",
        ],
    ];

    keys.iter().any(|set| first_f64(payload, set).is_some())
}

fn window_minutes(payload: &Value) -> Option<i64> {
    if let Some(minutes) = first_f64(
        payload,
        &[
            "windowMinutes",
            "window_minutes",
            "periodMinutes",
            "period_minutes",
        ],
    ) {
        return Some(minutes.round() as i64);
    }
    if let Some(hours) = first_f64(
        payload,
        &["windowHours", "window_hours", "periodHours", "period_hours"],
    ) {
        return Some((hours * 60.0).round() as i64);
    }
    if let Some(days) = first_f64(
        payload,
        &["windowDays", "window_days", "periodDays", "period_days"],
    ) {
        return Some((days * 24.0 * 60.0).round() as i64);
    }
    if let Some(seconds) = first_f64(
        payload,
        &[
            "windowSeconds",
            "window_seconds",
            "periodSeconds",
            "period_seconds",
        ],
    ) {
        return Some((seconds / 60.0).round() as i64);
    }
    let text = first_string(
        payload,
        &[
            "window",
            "windowLabel",
            "window_label",
            "period",
            "periodLabel",
            "period_label",
        ],
    )?;
    let text: String = text
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let pattern =
        regex::Regex::new(r"^([0-9]*\.?[0-9]+)(minutes?|mins?|m|hours?|hrs?|hr|h|days?|d)$")
            .ok()?;
    let captures = pattern.captures(&text)?;
    let amount = captures.get(1)?.as_str().parse::<f64>().ok()?;
    let multiplier = match captures.get(2)?.as_str() {
        "m" | "min" | "mins" | "minute" | "minutes" => 1.0,
        "h" | "hr" | "hrs" | "hour" | "hours" => 60.0,
        _ => 1440.0,
    };
    Some((amount * multiplier).round() as i64)
}

fn window_description(minutes: Option<i64>) -> Option<String> {
    let minutes = minutes?;
    if minutes <= 0 {
        return None;
    }
    let day_minutes = 24 * 60;
    if minutes % day_minutes == 0 {
        let days = minutes / day_minutes;
        return Some(format!(
            "{days} day{} window",
            if days == 1 { "" } else { "s" }
        ));
    }
    if minutes % 60 == 0 {
        let hours = minutes / 60;
        return Some(format!(
            "{hours} hour{} window",
            if hours == 1 { "" } else { "s" }
        ));
    }
    Some(format!(
        "{minutes} minute{} window",
        if minutes == 1 { "" } else { "s" }
    ))
}

fn normalized_percent(value: Option<f64>) -> Option<f64> {
    let value = value?;
    if value <= 1.0 {
        return Some(value * 100.0);
    }
    Some(value)
}

fn first_string(payload: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = payload.get(*key)
            && let Some(value) = string_value(value)
        {
            return Some(value);
        }
    }
    None
}

fn first_f64(payload: &Value, keys: &[&str]) -> Option<f64> {
    for key in keys {
        if let Some(value) = payload.get(*key)
            && let Some(value) = f64_value(value)
        {
            return Some(value);
        }
    }
    None
}

fn first_date(payload: &Value, keys: &[&str]) -> Option<OffsetDateTime> {
    for key in keys {
        if let Some(value) = payload.get(*key)
            && let Some(date) = date_value(value)
        {
            return Some(date);
        }
    }
    None
}

fn string_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        _ => None,
    }
}

fn f64_value(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite()),
        _ => None,
    }
}

fn date_value(value: &Value) -> Option<OffsetDateTime> {
    if let Some(number) = f64_value(value) {
        if number > 1_000_000_000_000.0 {
            return OffsetDateTime::from_unix_timestamp((number / 1000.0) as i64).ok();
        }
        if number > 1_000_000_000.0 {
            return OffsetDateTime::from_unix_timestamp(number as i64).ok();
        }
    }
    if let Value::String(text) = value {
        let trimmed = text.trim();
        if let Ok(number) = trimmed.parse::<f64>() {
            return date_value(&Value::Number(serde_json::Number::from_f64(number)?));
        }
        if let Ok(parsed) =
            OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339)
        {
            return Some(parsed);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn regeneration_fixture_reaches_usage_and_cost() {
        let usage = parse_snapshot(json!({"planWeeklyLimit": {"percentUsed": 40, "maxCredits": 200, "nextRegenPercent": 0.5, "nextRegenCredits": "$12.50"}}), OffsetDateTime::UNIX_EPOCH).expect("fixture").to_usage_snapshot();
        assert_eq!(
            usage.secondary.expect("weekly").next_regen_percent,
            Some(0.5)
        );
        assert_eq!(
            usage.provider_cost.expect("cost").next_regen_amount,
            Some(12.5)
        );
        let usage = parse_snapshot(
            json!({"quotas": [{"percentUsed": 40, "tickPercent": 0.25}]}),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("fixture")
        .to_usage_snapshot();
        assert_eq!(usage.primary.expect("quota").next_regen_percent, Some(25.0));
    }

    use super::*;
    use serde_json::json;

    #[test]
    fn nested_quotas_are_sorted_and_text_windows_are_parsed() {
        let usage = parse_snapshot(
            json!({"quotas": {
                "z": [{"percentUsed": 0.25, "period": "2 days"}],
                "a": {"nested": [{"percentRemaining": 0.75, "window": " 1.5 HRS "}]}
            }}),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("nested fixture")
        .to_usage_snapshot();
        let primary = usage.primary.expect("first sorted quota");
        assert_eq!(primary.used_percent, 25.0);
        assert_eq!(primary.window_minutes, Some(90));
        assert_eq!(
            primary.reset_description.as_deref(),
            Some("90 minutes window")
        );
        assert_eq!(
            usage.secondary.expect("second quota").window_minutes,
            Some(2880)
        );
    }

    #[test]
    fn weekly_credit_cost_uses_explicit_remaining_then_percentage() {
        for (extra, expected) in [
            (
                json!({"usedCredits": "$1,234.50", "remainingCredits": 9}),
                1234.5,
            ),
            (json!({"remaining_credits": "$1,500"}), 500.0),
            (json!({}), 1000.0),
            (json!({"remainingCredits": 3000}), 0.0),
        ] {
            let mut quota = json!({"percentUsed": 50, "max_credits": "$2,000", "nextRegenAt": "2026-11-12T12:00:00Z"});
            quota
                .as_object_mut()
                .expect("object")
                .extend(extra.as_object().expect("object").clone());
            let usage = parse_snapshot(
                json!({"planWeeklyLimit": quota}),
                OffsetDateTime::UNIX_EPOCH,
            )
            .expect("credit fixture")
            .to_usage_snapshot();
            let cost = usage.provider_cost.expect("weekly cost");
            assert_eq!(cost.used, expected);
            assert_eq!(cost.limit, 2000.0);
            assert_eq!(cost.currency_code, "USD");
            assert_eq!(cost.period.as_deref(), Some("Weekly"));
            assert_eq!(cost.resets_at, usage.secondary.expect("weekly").resets_at);
            assert_eq!(cost.updated_at, OffsetDateTime::UNIX_EPOCH);
        }
    }

    #[test]
    fn weekly_plan_preserves_slots_and_percentage_points() {
        for wrapped in [false, true] {
            let fixture = json!({
                "subscription": {"limit": 500, "requests": 0},
                "rollingFiveHourLimit": {"percentUsed": 0.5},
                "planWeeklyLimit": {"percentRemaining": 0.5, "nextRegenAt": "2026-11-12T12:00:00Z"},
                "search": {"hourly": {"limit": 250, "requests": 5}}
            });
            let fixture = if wrapped {
                json!({"data": fixture})
            } else {
                fixture
            };
            let usage = parse_snapshot(fixture, OffsetDateTime::UNIX_EPOCH)
                .expect("weekly fixture")
                .to_usage_snapshot();
            assert!(usage.primary.is_none());
            let weekly = usage.secondary.expect("weekly slot");
            assert_eq!(weekly.used_percent, 99.5);
            assert!(weekly.resets_at.is_some());
            assert_eq!(usage.tertiary.expect("search slot").used_percent, 2.0);
        }
    }

    #[test]
    fn search_does_not_revive_retired_subscription() {
        let usage = parse_snapshot(
            json!({
                "subscription": {"limit": 500, "requests": 10},
                "search": {"hourly": {"limit": 250, "requests": 5}}
            }),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("search fixture")
        .to_usage_snapshot();
        assert!(usage.primary.is_none());
        assert!(usage.secondary.is_none());
        assert_eq!(usage.tertiary.expect("search").used_percent, 2.0);
    }

    #[test]
    fn legacy_subscription_and_fractional_rolling_remain_supported() {
        let usage = parse_snapshot(
            json!({"subscription": {"limit": 500, "requests": 10}}),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("legacy fixture")
        .to_usage_snapshot();
        assert_eq!(usage.primary.expect("subscription").used_percent, 2.0);
        let usage = parse_snapshot(
            json!({
                "rollingFiveHourLimit": {"percentUsed": 0.5},
                "weeklyTokenLimit": {"messageLimit": 100, "usedMessages": 25}
            }),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("rolling fixture")
        .to_usage_snapshot();
        assert_eq!(usage.primary.expect("rolling").used_percent, 50.0);
        assert_eq!(usage.secondary.expect("weekly").used_percent, 25.0);
    }
}

#[cfg(test)]
mod credential_precedence_tests {
    use super::*;

    #[test]
    fn explicit_account_overrides_environment() {
        if std::env::var_os("AGENT_LIMITS_CREDENTIAL_FIXTURE").is_some() {
            assert_eq!(
                resolve_token(
                    &serde_json::from_value::<ProviderConfig>(
                        serde_json::json!({"id": "synthetic", "apiKey": "selected-account"})
                    )
                    .expect("config fixture")
                )
                .expect("selected credential"),
                "selected-account"
            );
            return;
        }
        let status = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "providers::synthetic::credential_precedence_tests::explicit_account_overrides_environment"])
            .env("AGENT_LIMITS_CREDENTIAL_FIXTURE", "1")
            .env("SYNTHETIC_API_KEY", "other-account")
            .status()
            .expect("run isolated credential fixture");
        assert!(status.success());
    }
}
