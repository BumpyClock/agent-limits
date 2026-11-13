use super::{Provider, ProviderFetchContext};
use crate::config::{ProviderCookieSource, ProviderSourceMode};
use crate::models::*;
use crate::provider_metadata::ProviderId;
use serde_json::{Value, json};
use std::sync::Arc;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

type Result<T> = std::result::Result<T, ProviderErrorPayload>;
struct Implementation(ProviderId, &'static str, &'static str);
pub(super) fn providers() -> Vec<Arc<dyn Provider>> {
    [
        Implementation(ProviderId::Sofya, "Sofya", "SOFYA_API_KEY"),
        Implementation(ProviderId::Soniox, "Soniox", "SONIOX_ORG_API_KEY"),
        Implementation(ProviderId::Tavily, "Tavily", "TAVILY_API_KEY"),
        Implementation(ProviderId::TinyApi, "TinyApi", ""),
        Implementation(ProviderId::TraeCN, "Trae CN", ""),
    ]
    .into_iter()
    .map(|provider| Arc::new(provider) as Arc<dyn Provider>)
    .collect()
}
fn error(kind: &str, message: impl Into<String>) -> ProviderErrorPayload {
    serde_json::from_value(json!({"code":1,"kind":kind,"message":message.into()}))
        .expect("static error schema")
}
fn malformed() -> ProviderErrorPayload {
    error("parse", "Unrecognized provider response")
}
fn number(value: &Value) -> Result<f64> {
    value
        .as_f64()
        .filter(|number| number.is_finite() && *number >= 0.)
        .ok_or_else(malformed)
}
fn count(value: &Value) -> Result<f64> {
    let number = number(value)?;
    if number.fract() != 0. || number > 9007199254740991. {
        return Err(malformed());
    }
    Ok(number)
}
fn money(value: &Value, signed: bool) -> Result<f64> {
    let text = value.as_str().ok_or_else(malformed)?.trim();
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let mut parts = unsigned.split('.');
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
    if !parts.next().is_some_and(digits)
        || parts.next().is_some_and(|part| !digits(part))
        || parts.next().is_some()
    {
        return Err(malformed());
    }
    text.parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && (signed || *value >= 0.))
        .ok_or_else(malformed)
}
fn window(used: f64, total: f64, reset: Option<OffsetDateTime>) -> Option<RateWindow> {
    (total > 0.).then(|| RateWindow {
        next_regen_percent: None,
        used_percent: (used / total * 100.).min(100.),
        window_minutes: None,
        resets_at: reset,
        reset_description: None,
    })
}
fn request(
    method: &str,
    url: &str,
    headers: &[(&str, String)],
    body: Option<Value>,
) -> Result<Value> {
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(std::time::Duration::from_secs(15))
        .build();
    let mut request = agent.request(method, url).set("Accept", "application/json");
    for (name, value) in headers {
        request = request.set(name, value);
    }
    let response = match body {
        Some(body) => request.send_json(body),
        None => request.call(),
    };
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(_, response)) => response,
        Err(_) => return Err(error("network", "Provider request failed")),
    };
    let status = response.status();
    if status != 200 {
        return Err(error(
            match status {
                401 => "authentication",
                403 => "permission",
                429 => "rateLimit",
                408 | 500..=599 => "unavailable",
                300..=399 => "authentication",
                _ => "api",
            },
            format!("Provider returned HTTP {status}"),
        ));
    }
    response.into_json().map_err(|_| malformed())
}
impl Provider for Implementation {
    fn id(&self) -> ProviderId {
        self.0
    }
    fn display_name(&self) -> &'static str {
        self.1
    }
    fn fetch(&self, context: &ProviderFetchContext) -> Result<ProviderPayload> {
        let web = self.2.is_empty();
        if !matches!(
            (web, context.source_mode()),
            (_, ProviderSourceMode::Auto)
                | (true, ProviderSourceMode::Web)
                | (false, ProviderSourceMode::Api)
        ) {
            return Err(error("source", "Unsupported source mode"));
        }
        if !web {
            let environment = std::env::var(self.2).ok();
            let token = context
                .provider_config
                .api_key
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .or_else(|| {
                    environment
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                })
                .ok_or_else(|| {
                    error(
                        "missingCredential",
                        format!("Set {} in Settings or environment", self.2),
                    )
                })?;
            let headers = [("Authorization", format!("Bearer {}", token.trim()))];
            let (first, second) = match self.0 {
                ProviderId::Sofya => (
                    request("GET", "https://sofya.co/v1/auth/me", &headers, None)?,
                    None,
                ),
                ProviderId::Soniox => (
                    request(
                        "GET",
                        "https://api.soniox.com/v1/organization/balance",
                        &headers,
                        None,
                    )?,
                    Some(request(
                        "GET",
                        "https://api.soniox.com/v1/organization/usage/monthly",
                        &headers,
                        None,
                    )?),
                ),
                ProviderId::Tavily => (
                    request("GET", "https://api.tavily.com/usage", &headers, None)?,
                    None,
                ),
                _ => return Err(malformed()),
            };
            return parse(self.0, &first, second.as_ref(), context.now);
        }
        let domains: &[&str] = if self.0 == ProviderId::TinyApi {
            &["tinyapi.rest"]
        } else {
            &["trae.cn", "api.trae.cn"]
        };
        let config = &context.provider_config;
        let sessions = match config
            .cookie_source
            .as_ref()
            .unwrap_or(&ProviderCookieSource::Auto)
        {
            ProviderCookieSource::Off => {
                return Err(error("missingCredential", "Cookies are disabled"));
            }
            ProviderCookieSource::Manual => vec![
                crate::browser_cookies::resolve(
                    config.cookie_source.as_ref(),
                    config.cookie_header.as_deref(),
                    domains,
                    &[],
                    context.now.unix_timestamp(),
                )
                .map_err(|_| error("missingCredential", "Set a valid manual Cookie header"))?,
            ],
            ProviderCookieSource::Auto => {
                let home = dirs::home_dir()
                    .ok_or_else(|| error("missingCredential", "Home directory unavailable"))?;
                crate::browser_cookies::discover(&home, domains, &[], context.now.unix_timestamp())
                    .sessions
                    .into_iter()
                    .map(|session| session.header)
                    .collect()
            }
        };
        let mut rejected = false;
        for cookie in sessions {
            let result = (|| {
                let mut headers = vec![("Cookie", cookie)];
                let value = if self.0 == ProviderId::TinyApi {
                    request(
                        "GET",
                        "https://tinyapi.rest/api/user/credits",
                        &headers,
                        None,
                    )?
                } else {
                    headers.extend([
                        ("Origin", "https://www.trae.cn".into()),
                        ("Referer", "https://www.trae.cn/".into()),
                    ]);
                    let token = request(
                        "POST",
                        "https://api.trae.cn/cloudide/api/v3/common/GetUserToken",
                        &headers,
                        Some(json!({})),
                    )?;
                    let token = token
                        .pointer("/Result/Token")
                        .and_then(Value::as_str)
                        .filter(|token| !token.trim().is_empty())
                        .ok_or_else(malformed)?;
                    headers.push(("Authorization", format!("Cloud-IDE-JWT {token}")));
                    request(
                        "POST",
                        "https://api.trae.cn/trae/api/v2/pay/user_current_entitlement_list",
                        &headers,
                        Some(json!({"require_usage":true,"full_data":true})),
                    )?
                };
                parse(self.0, &value, None, context.now)
            })();
            match result {
                Err(error)
                    if matches!(error.kind.as_deref(), Some("authentication" | "permission")) =>
                {
                    rejected = true
                }
                other => return other,
            }
        }
        Err(error(
            if rejected {
                "authentication"
            } else {
                "missingCredential"
            },
            "Sign in again or paste a fresh Cookie header",
        ))
    }
}
fn parse(
    id: ProviderId,
    value: &Value,
    second: Option<&Value>,
    now: OffsetDateTime,
) -> Result<ProviderPayload> {
    if !value.is_object() {
        return Err(malformed());
    }
    let mut usage: UsageSnapshot = serde_json::from_value(json!({"updatedAt":now.format(&Rfc3339).map_err(|_|malformed())?,"details":[],"dataConfidence":"exact"})).map_err(|_|malformed())?;
    let mut details = Vec::new();
    let mut balance = None;
    let mut login = None;
    match id {
        ProviderId::Sofya => {
            let mut rows = Vec::new();
            let mut found = false;
            for key in ["credits", "plan_credits", "purchased_credits"] {
                if let Some(value) = value.get(key).filter(|value| !value.is_null()) {
                    let amount = number(value)?;
                    rows.push(json!({"label":match key {"credits"=>"Available credits","plan_credits"=>"Plan credits",_=>"Purchased credits"},"value":format!("{amount}")}));
                    found = true;
                    if key == "credits" {
                        balance = Some(amount);
                    }
                }
            }
            if !found {
                return Err(malformed());
            }
            let free = match value.get("is_free_tier").filter(|value| !value.is_null()) {
                Some(value) => Some(value.as_bool().ok_or_else(malformed)?),
                None => None,
            };
            if let Some(reset) = value
                .get("credits_reset_at")
                .filter(|value| !value.is_null())
            {
                let reset_date =
                    OffsetDateTime::parse(reset.as_str().ok_or_else(malformed)?, &Rfc3339)
                        .map_err(|_| malformed())?;
                if free == Some(true) {
                    rows.push(json!({"label":"Monthly reset","value":reset_date.to_offset(time::UtcOffset::UTC).format(&Rfc3339).map_err(|_|malformed())?.replace("T"," ").replace("Z"," UTC")}));
                }
            }
            details.push(json!({"title":"Account credits","rows":rows}));
            login = Some(
                match free {
                    Some(true) => "Free tier",
                    Some(false) => "Pay as you go",
                    None => "API",
                }
                .into(),
            );
        }
        ProviderId::Soniox => {
            let available = money(&value["available_balance_usd"], true)?;
            let invoice = value["invoice_billing_enabled"]
                .as_bool()
                .ok_or_else(malformed)?;
            let monthly = second.ok_or_else(malformed)?;
            let used = money(&monthly["usage_usd"], false)?;
            let budget = money(&monthly["monthly_budget_usd"], false)?;
            let month = monthly["month"]
                .as_str()
                .filter(|month| month.len() == 7)
                .ok_or_else(malformed)?;
            let start = OffsetDateTime::parse(&format!("{month}-01T00:00:00Z"), &Rfc3339)
                .map_err(|_| malformed())?;
            let (year, month) = if start.month() == time::Month::December {
                (start.year() + 1, time::Month::January)
            } else {
                (start.year(), start.month().next())
            };
            let reset = time::Date::from_calendar_date(year, month, 1)
                .map_err(|_| malformed())?
                .midnight()
                .assume_utc();
            details.push(json!({"title":"Billing","rows":[{"label":if invoice {"Invoice billing"} else {"Prepaid"},"value":"USD"}]}));
            if !invoice {
                details.push(json!({"title":"Balance","rows":[{"label":"Available balance","value":format!("${available:.2}"),"usageValue":available,"usageUnit":"USD"}]}));
            }
            if budget == 0. {
                details.push(
                    json!({"title":"Budget","rows":[{"label":"Monthly budget","value":"$0.00"}]}),
                );
            }
            usage.primary = window(used, budget, Some(reset));
            if let Some(primary) = &mut usage.primary {
                primary.reset_description = Some(format!("${used:.2} / ${budget:.2}"));
            }
            usage.provider_cost = Some(ProviderCostSnapshot {
                next_regen_amount: None,
                used,
                limit: budget,
                currency_code: "USD".into(),
                period: Some("This month".into()),
                resets_at: Some(reset),
                updated_at: now,
            });
        }
        ProviderId::Tavily => {
            let account = &value["account"];
            let key = &value["key"];
            let used = count(&account["plan_usage"])?;
            let total = count(&account["plan_limit"])?;
            details.push(credit_details("Account plan", used, Some(total), false));
            usage.primary = window(used, total, None);
            let key_used = count(&key["usage"])?;
            if key.get("limit") != Some(&Value::Null) {
                usage.secondary = window(key_used, count(&key["limit"])?, None);
            }
            details.push(credit_details(
                "API key",
                key_used,
                if key["limit"].is_null() {
                    None
                } else {
                    Some(count(&key["limit"])?)
                },
                true,
            ));
            if account.get("paygo_usage").is_some() || account.get("paygo_limit").is_some() {
                let paygo = count(&account["paygo_usage"])?;
                details.push(credit_details(
                    "Pay as you go",
                    paygo,
                    if account["paygo_limit"].is_null() {
                        None
                    } else {
                        Some(count(&account["paygo_limit"])?)
                    },
                    false,
                ));
                if account.get("paygo_limit") != Some(&Value::Null) {
                    count(&account["paygo_limit"])?;
                }
            }
            login = Some(
                match account.get("current_plan") {
                    None => "API key",
                    Some(value) => value
                        .as_str()
                        .filter(|plan| !plan.trim().is_empty() && plan.len() <= 120)
                        .ok_or_else(malformed)?
                        .trim(),
                }
                .into(),
            );
        }
        ProviderId::TinyApi => {
            if value["success"] != true {
                return Err(malformed());
            }
            balance = Some(number(&value["data"]["totalAvailable"])?);
            details.push(json!({"title":"Credits","rows":[{"label":"Available credits","value":format!("{:.2} credits",number(&value["data"]["totalAvailable"])?),"usageValue":balance}]}));
            login = Some("Browser session".into());
        }
        ProviderId::TraeCN => {
            if value["code"] == 1001 {
                return Err(error("authentication", "Trae CN session expired"));
            }
            if value["is_credits_billing"] != true {
                return Err(malformed());
            }
            let total = number(&value["usage_summary"]["total_amount"])?;
            let used = number(&value["usage_summary"]["consumed_amount"])?;
            usage.primary = window(used, total, None);
            balance = Some((total - used).max(0.));
            details.push(json!({"title":"Credits","rows":[{"label":"Used","value":format!("{used}")},{"label":"Total","value":format!("{total}")},{"label":"Remaining","value":format!("{}",(total-used).max(0.))}]}));
            login = value["user_entitlement_pack_list"]
                .as_array()
                .and_then(|packs| {
                    packs.iter().find(|pack| {
                        pack["group_type"] == 0
                            && (pack.get("status").is_none() || pack["status"] == 1)
                    })
                })
                .and_then(|pack| pack["display_desc"].as_str())
                .map(str::trim)
                .filter(|plan| !plan.is_empty())
                .map(str::to_owned);
        }
        _ => return Err(malformed()),
    }
    usage.identity = login.map(|login_method| ProviderIdentitySnapshot {
        provider_id: Some(id.to_string()),
        account_email: None,
        account_organization: None,
        login_method: Some(login_method),
    });
    let mut encoded = serde_json::to_value(&usage).map_err(|_| malformed())?;
    encoded["details"] = json!(details);
    encoded["dataConfidence"] = json!("exact");
    usage = serde_json::from_value(encoded).map_err(|_| malformed())?;
    Ok(ProviderPayload {
        provider: id.to_string(),
        account: None,
        version: None,
        source: if matches!(id, ProviderId::TinyApi | ProviderId::TraeCN) {
            "web"
        } else {
            "api"
        }
        .into(),
        status: None,
        usage: Some(usage),
        credits: balance.map(|remaining| CreditsSnapshot {
            codex_credit_limit: None,
            remaining,
            events: vec![],
            updated_at: now,
        }),
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: None,
    })
}

fn credit_details(title: &str, used: f64, limit: Option<f64>, unlimited: bool) -> Value {
    let mut rows = vec![json!({"label":"Used","value":format!("{used} credits")})];
    if let Some(limit) = limit {
        rows.push(json!({"label":"Limit","value":format!("{limit} credits")}));
        rows.push(json!({"label":"Remaining","value":format!("{} credits",(limit-used).max(0.))}));
    } else if unlimited {
        rows.push(json!({"label":"Limit","value":"Unlimited"}));
    }
    json!({"title":title,"rows":rows})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixtures() {
        let now = OffsetDateTime::UNIX_EPOCH;
        let cases = [
            (
                ProviderId::Sofya,
                json!({"credits":12.5,"is_free_tier":true,"credits_reset_at":"2026-12-01T00:00:00Z"}),
            ),
            (
                ProviderId::Tavily,
                json!({"account":{"plan_usage":25,"plan_limit":100},"key":{"usage":10,"limit":null}}),
            ),
            (
                ProviderId::TinyApi,
                json!({"success":true,"data":{"totalAvailable":2.5}}),
            ),
            (
                ProviderId::TraeCN,
                json!({"is_credits_billing":true,"usage_summary":{"total_amount":10,"consumed_amount":12}}),
            ),
        ];
        for (id, value) in cases {
            assert!(parse(id, &value, None, now).is_ok());
            assert!(parse(id, &json!({}), None, now).is_err());
            assert!(parse(id, &json!([]), None, now).is_err());
        }
        let billing = json!({"available_balance_usd":"-2.50","invoice_billing_enabled":false});
        let month = json!({"usage_usd":"20","monthly_budget_usd":"100","month":"2026-12"});
        let result =
            parse(ProviderId::Soniox, &billing, Some(&month), now).expect("billing fixture");
        assert_eq!(
            result
                .usage
                .expect("usage")
                .primary
                .expect("budget")
                .resets_at
                .expect("reset")
                .year(),
            2027
        );
        assert!(parse(ProviderId::Soniox, &billing, None, now).is_err());
        assert!(
            parse(
                ProviderId::Sofya,
                &json!({"credits":1,"credits_reset_at":"2026-02-30T00:00:00Z"}),
                None,
                now
            )
            .is_err()
        );
        assert!(
            parse(
                ProviderId::TinyApi,
                &json!({"success":false,"data":{"totalAvailable":1}}),
                None,
                now
            )
            .is_err()
        );
        assert_eq!(
            parse(ProviderId::TraeCN, &json!({"code":1001}), None, now)
                .expect_err("expired")
                .kind
                .as_deref(),
            Some("authentication")
        );
        assert!(money(&json!("1e3"), false).is_err());
        assert!(count(&json!(1.5)).is_err());
    }
}
