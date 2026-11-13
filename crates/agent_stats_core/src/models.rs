use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use uuid::Uuid;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RateWindow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_regen_percent: Option<f64>,
    pub used_percent: f64,
    pub window_minutes: Option<i64>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub resets_at: Option<OffsetDateTime>,
    pub reset_description: Option<String>,
}

impl RateWindow {
    pub fn remaining_percent(&self) -> f64 {
        let remaining = 100.0 - self.used_percent;
        if remaining.is_nan() {
            0.0
        } else {
            remaining.clamp(0.0, 100.0)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderIdentitySnapshot {
    #[serde(rename = "providerID")]
    pub provider_id: Option<String>,
    pub account_email: Option<String>,
    pub account_organization: Option<String>,
    pub login_method: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCostSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_regen_amount: Option<f64>,
    pub used: f64,
    pub limit: f64,
    pub currency_code: String,
    pub period: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub resets_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UsageSnapshot {
    #[serde(
        default,
        rename = "codexResetCredits",
        skip_serializing_if = "Option::is_none"
    )]
    pub reset_credits: Option<LimitResetCreditsSnapshot>,
    #[serde(default, deserialize_with = "decode_details")]
    pub details: Vec<ProviderDetailSection>,
    #[serde(default, deserialize_with = "decode_confidence")]
    pub data_confidence: UsageDataConfidence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_rate_windows: Option<Vec<NamedRateWindow>>,
    pub primary: Option<RateWindow>,
    pub secondary: Option<RateWindow>,
    pub tertiary: Option<RateWindow>,
    pub provider_cost: Option<ProviderCostSnapshot>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub identity: Option<ProviderIdentitySnapshot>,
}

impl UsageSnapshot {
    pub fn new(updated_at: OffsetDateTime) -> Self {
        Self {
            reset_credits: None,
            details: Vec::new(),
            data_confidence: UsageDataConfidence::default(),
            extra_rate_windows: None,
            primary: None,
            secondary: None,
            tertiary: None,
            provider_cost: None,
            updated_at,
            identity: None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AccountInfo {
    pub email: Option<String>,
    pub plan: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LimitResetCreditsSnapshot {
    pub credits: Vec<LimitResetCredit>,
    /// Server-reported count when captured. Use `available_credits(now)` for current availability.
    pub available_count: u64,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl LimitResetCreditsSnapshot {
    pub fn available_credits(&self, now: OffsetDateTime) -> Vec<&LimitResetCredit> {
        let mut credits: Vec<_> = self
            .credits
            .iter()
            .filter(|credit| {
                credit.status == LimitResetCreditStatus::Available
                    && credit.expires_at.is_none_or(|expiry| expiry > now)
            })
            .collect();
        credits.sort_by_key(|credit| (credit.expires_at.is_none(), credit.expires_at));
        credits
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LimitResetCredit {
    pub status: LimitResetCreditStatus,
    #[serde(default, alias = "expires_at", with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LimitResetCreditStatus {
    Available,
    Redeeming,
    Redeemed,
    Expired,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CreditEvent {
    pub id: Uuid,
    #[serde(with = "time::serde::rfc3339")]
    pub date: OffsetDateTime,
    pub service: String,
    pub credits_used: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CreditsSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_credit_limit: Option<CodexCreditLimitSnapshot>,
    pub remaining: f64,
    pub events: Vec<CreditEvent>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OpenAIDashboardSnapshot {
    pub signed_in_email: Option<String>,
    pub code_review_remaining_percent: Option<f64>,
    pub credit_events: Vec<CreditEvent>,
    pub daily_breakdown: Vec<OpenAIDashboardDailyBreakdown>,
    pub usage_breakdown: Vec<OpenAIDashboardDailyBreakdown>,
    #[serde(rename = "creditsPurchaseURL")]
    pub credits_purchase_url: Option<String>,
    pub primary_limit: Option<RateWindow>,
    pub secondary_limit: Option<RateWindow>,
    pub credits_remaining: Option<f64>,
    pub account_plan: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OpenAIDashboardDailyBreakdown {
    pub day: String,
    pub services: Vec<OpenAIDashboardServiceUsage>,
    pub total_credits_used: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OpenAIDashboardServiceUsage {
    pub service: String,
    pub credits_used: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityPlanInfoSummary {
    pub plan_name: Option<String>,
    pub plan_display_name: Option<String>,
    pub display_name: Option<String>,
    pub product_name: Option<String>,
    pub plan_short_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderStatusPayload {
    pub indicator: ProviderStatusIndicator,
    pub description: Option<String>,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub updated_at: Option<OffsetDateTime>,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderStatusIndicator {
    None,
    Minor,
    Major,
    Critical,
    Maintenance,
    Unknown,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderErrorPayload {
    #[serde(default)]
    pub retry_after_seconds: Option<f64>,
    pub code: i32,
    pub message: String,
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPayload {
    pub provider: String,
    pub account: Option<String>,
    pub version: Option<String>,
    pub source: String,
    pub status: Option<ProviderStatusPayload>,
    pub usage: Option<UsageSnapshot>,
    pub credits: Option<CreditsSnapshot>,
    pub antigravity_plan_info: Option<AntigravityPlanInfoSummary>,
    pub openai_dashboard: Option<OpenAIDashboardSnapshot>,
    pub error: Option<ProviderErrorPayload>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NamedRateWindow {
    pub id: String,
    pub title: String,
    pub window: RateWindow,
    #[serde(default = "known_usage")]
    pub usage_known: bool,
}

fn known_usage() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CodexCreditLimitSnapshot {
    pub title: String,
    pub used: f64,
    pub limit: f64,
    pub remaining: f64,
    pub remaining_percent: f64,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub resets_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn reset_credit_inventory_filters_status_and_expiry_and_round_trips() -> serde_json::Result<()>
    {
        let snapshot: LimitResetCreditsSnapshot = serde_json::from_value(serde_json::json!({
            "availableCount": 99,
            "updatedAt": "2026-01-01T00:00:00Z",
            "credits": [
                {"status":"available", "expiresAt":null},
                {"status":"available", "expiresAt":"2026-01-03T00:00:00Z"},
                {"status":"available", "expiresAt":"2026-01-02T00:00:00.123Z"},
                {"status":"available", "expiresAt":"2026-01-01T00:00:00Z"},
                {"status":"redeeming"}, {"status":"redeemed"},
                {"status":"expired"}, {"status":"future-status"}
            ]
        }))?;
        let available = snapshot.available_credits(snapshot.updated_at);
        assert_eq!(available.len(), 3);
        assert!(available[0].expires_at < available[1].expires_at);
        assert_eq!(available[2].expires_at, None);
        assert_eq!(
            snapshot
                .available_credits(snapshot.updated_at + time::Duration::days(3))
                .len(),
            1
        );
        assert_eq!(
            serde_json::from_value::<LimitResetCreditsSnapshot>(serde_json::to_value(&snapshot)?)?,
            snapshot
        );
        let legacy: UsageSnapshot =
            serde_json::from_value(serde_json::json!({"updatedAt":"2026-01-01T00:00:00Z"}))?;
        assert_eq!(legacy.reset_credits, None);
        Ok(())
    }

    #[test]
    fn legacy_and_regenerating_windows_round_trip() -> serde_json::Result<()> {
        let legacy: RateWindow = serde_json::from_value(serde_json::json!({"usedPercent": 20}))?;
        assert_eq!(legacy.next_regen_percent, None);
        let named: NamedRateWindow = serde_json::from_value(serde_json::json!({
            "id": "routines", "title": "Routines", "window": {"usedPercent": 20, "nextRegenPercent": 5}
        }))?;
        assert!(named.usage_known);
        assert_eq!(
            serde_json::to_value(&named)?["window"]["nextRegenPercent"],
            5.0
        );
        let unknown = NamedRateWindow {
            usage_known: false,
            ..named
        };
        assert_eq!(
            serde_json::from_value::<NamedRateWindow>(serde_json::to_value(&unknown)?)?,
            unknown
        );
        Ok(())
    }

    #[test]
    fn extra_windows_and_regeneration_cost_round_trip() -> serde_json::Result<()> {
        let snapshot: UsageSnapshot = serde_json::from_value(serde_json::json!({
            "updatedAt": "2026-01-01T00:00:00Z",
            "extraRateWindows": [{"id": "routines", "title": "Routines", "usageKnown": false,
                "window": {"usedPercent": 0}}],
            "providerCost": {"used": 25, "limit": 100, "currencyCode": "USD",
                "nextRegenAmount": 10, "updatedAt": "2026-01-01T00:00:00Z"}
        }))?;
        let encoded = serde_json::to_value(&snapshot)?;
        assert_eq!(encoded["extraRateWindows"][0]["usageKnown"], false);
        assert_eq!(encoded["providerCost"]["nextRegenAmount"], 10.0);
        assert_eq!(serde_json::from_value::<UsageSnapshot>(encoded)?, snapshot);
        let legacy: UsageSnapshot =
            serde_json::from_value(serde_json::json!({"updatedAt": "2026-01-01T00:00:00Z"}))?;
        assert_eq!(legacy.extra_rate_windows, None);
        Ok(())
    }

    #[test]
    fn monthly_limits_and_credit_balance_remain_distinct() -> serde_json::Result<()> {
        let value = serde_json::json!({
            "remaining": 900, "events": [], "updatedAt": "2026-01-01T00:00:00Z",
            "codexCreditLimit": {"title": "Monthly credit limit", "used": 30, "limit": 100,
                "remaining": 70, "remainingPercent": 70, "updatedAt": "2026-01-01T00:00:00Z"}
        });
        let credits: CreditsSnapshot = serde_json::from_value(value)?;
        assert_eq!(credits.remaining, 900.0);
        assert_eq!(
            credits
                .codex_credit_limit
                .as_ref()
                .map(|limit| limit.remaining),
            Some(70.0)
        );
        assert_eq!(
            serde_json::from_value::<CreditsSnapshot>(serde_json::to_value(&credits)?)?,
            credits
        );
        let legacy: CreditsSnapshot = serde_json::from_value(serde_json::json!({
            "remaining": 1, "events": [], "updatedAt": "2026-01-01T00:00:00Z"
        }))?;
        assert_eq!(legacy.codex_credit_limit, None);
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum UsageDataConfidence {
    Exact,
    Estimated,
    PercentOnly,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderDetailSeverity {
    Normal,
    Warning,
    Critical,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderDetailChartKind {
    Bars,
    Line,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDetailSection {
    #[serde(default, deserialize_with = "optional_detail_string")]
    pub title: Option<String>,
    #[serde(deserialize_with = "detail_rows")]
    pub rows: Vec<ProviderDetailRow>,
    pub chart: Option<ProviderDetailChart>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDetailRow {
    #[serde(default, deserialize_with = "optional_detail_string")]
    pub id: Option<String>,
    #[serde(deserialize_with = "required_detail_string")]
    pub label: String,
    #[serde(deserialize_with = "required_detail_string")]
    pub value: String,
    #[serde(default, deserialize_with = "optional_detail_string")]
    pub secondary_value: Option<String>,
    pub severity: Option<ProviderDetailSeverity>,
    pub progress: Option<ProviderDetailProgress>,
    #[serde(default, deserialize_with = "optional_finite")]
    pub usage_value: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDetailChart {
    pub kind: ProviderDetailChartKind,
    #[serde(default, deserialize_with = "optional_detail_string")]
    pub title: Option<String>,
    #[serde(default, deserialize_with = "optional_detail_string")]
    pub unit: Option<String>,
    #[serde(deserialize_with = "detail_points")]
    pub points: Vec<ProviderDetailChartPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDetailChartPoint {
    #[serde(deserialize_with = "required_detail_string")]
    pub label: String,
    #[serde(deserialize_with = "finite")]
    pub value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", try_from = "DetailProgressWire")]
pub struct ProviderDetailProgress {
    pub used: f64,
    pub total: f64,
    pub expected_used: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DetailProgressWire {
    used: f64,
    total: f64,
    expected_used: Option<f64>,
}

impl TryFrom<DetailProgressWire> for ProviderDetailProgress {
    type Error = String;
    fn try_from(value: DetailProgressWire) -> Result<Self, Self::Error> {
        if !value.used.is_finite() || !value.total.is_finite() || value.total <= 0.0 {
            return Err("progress requires finite values and a positive total".into());
        }
        if value.expected_used.is_some_and(|expected| {
            !expected.is_finite() || !(0.0..=value.total).contains(&expected)
        }) {
            return Err("expectedUsed must be between zero and total".into());
        }
        Ok(Self {
            used: value.used,
            total: value.total,
            expected_used: value.expected_used,
        })
    }
}

impl ProviderDetailProgress {
    pub fn used_percent(&self) -> f64 {
        self.used / self.total * 100.0
    }
    pub fn expected_used_percent(&self) -> Option<f64> {
        self.expected_used.map(|value| value / self.total * 100.0)
    }
}

fn required_detail_string<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<String, D::Error> {
    let value = String::deserialize(decoder)?;
    let value = value.trim();
    if value.is_empty()
        || unicode_segmentation::UnicodeSegmentation::graphemes(value, true).count() > 120
    {
        return Err(serde::de::Error::custom(
            "detail string must contain 1 to 120 characters",
        ));
    }
    Ok(value.to_owned())
}

fn optional_detail_string<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(decoder)?;
    let Some(value) = value else { return Ok(None) };
    let value = value.trim();
    if unicode_segmentation::UnicodeSegmentation::graphemes(value, true).count() > 120 {
        return Err(serde::de::Error::custom(
            "detail string exceeds 120 characters",
        ));
    }
    Ok((!value.is_empty()).then(|| value.to_owned()))
}

fn finite<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(decoder)?;
    if !value.is_finite() {
        return Err(serde::de::Error::custom("value must be finite"));
    }
    Ok(value)
}

fn optional_finite<'de, D: serde::Deserializer<'de>>(decoder: D) -> Result<Option<f64>, D::Error> {
    let value = Option::<f64>::deserialize(decoder)?;
    if value.is_some_and(|value| !value.is_finite()) {
        return Err(serde::de::Error::custom("value must be finite"));
    }
    Ok(value)
}

fn decode_details<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<ProviderDetailSection>, D::Error> {
    let values = Option::<Vec<ProviderDetailSection>>::deserialize(decoder)?.unwrap_or_default();
    if values.len() > 8 {
        return Err(serde::de::Error::custom(
            "detail collection exceeds 8 entries",
        ));
    }
    Ok(values)
}

fn detail_rows<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<ProviderDetailRow>, D::Error> {
    let values = Vec::<ProviderDetailRow>::deserialize(decoder)?;
    if values.len() > 24 {
        return Err(serde::de::Error::custom(
            "detail collection exceeds 24 entries",
        ));
    }
    Ok(values)
}

fn detail_points<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<ProviderDetailChartPoint>, D::Error> {
    let values = Vec::<ProviderDetailChartPoint>::deserialize(decoder)?;
    if values.len() > 120 {
        return Err(serde::de::Error::custom(
            "detail collection exceeds 120 entries",
        ));
    }
    Ok(values)
}

#[cfg(test)]
mod detail_contract_tests {
    use super::*;

    #[test]
    fn partial_balances_and_legacy_defaults_roundtrip() -> serde_json::Result<()> {
        let legacy: UsageSnapshot =
            serde_json::from_value(serde_json::json!({"updatedAt":"2026-01-01T00:00:00Z"}))?;
        assert!(legacy.details.is_empty());
        assert_eq!(legacy.data_confidence, UsageDataConfidence::Unknown);
        let snapshot: UsageSnapshot = serde_json::from_value(serde_json::json!({
            "updatedAt":"2026-01-01T00:00:00Z", "dataConfidence":"exact",
            "details":[{"rows":[{"id":" balance ","label":"Balance","value":"12.34 USD","usageValue":12.34}]}]
        }))?;
        assert!(snapshot.primary.is_none());
        assert_eq!(snapshot.details[0].rows[0].id.as_deref(), Some("balance"));
        assert_eq!(
            serde_json::from_value::<UsageSnapshot>(serde_json::to_value(&snapshot)?)?,
            snapshot
        );
        let error: ProviderErrorPayload =
            serde_json::from_value(serde_json::json!({"code":429,"message":"retry"}))?;
        assert_eq!(error.retry_after_seconds, None);
        for confidence in ["exact", "estimated", "percentOnly", "unknown"] {
            let decoded: UsageDataConfidence =
                serde_json::from_value(serde_json::json!(confidence))?;
            assert_eq!(serde_json::to_value(decoded)?, confidence);
        }
        Ok(())
    }

    #[test]
    fn detail_validation_matches_reference() -> serde_json::Result<()> {
        for progress in [
            serde_json::json!({"used":1,"total":0}),
            serde_json::json!({"used":1,"total":10,"expectedUsed":11}),
        ] {
            assert!(serde_json::from_value::<ProviderDetailProgress>(progress).is_err());
        }
        let progress: ProviderDetailProgress =
            serde_json::from_value(serde_json::json!({"used":120,"total":100,"expectedUsed":50}))?;
        assert_eq!(progress.used_percent(), 120.0);
        assert_eq!(progress.expected_used_percent(), Some(50.0));
        for label in [" ".to_owned(), "x".repeat(121)] {
            assert!(
                serde_json::from_value::<ProviderDetailRow>(
                    serde_json::json!({"label":label,"value":"1"})
                )
                .is_err()
            );
        }
        let row =
            serde_json::json!({"label":"e\u{301}".repeat(120),"value":"1","secondaryValue":" "});
        let decoded: ProviderDetailRow = serde_json::from_value(row.clone())?;
        assert_eq!(decoded.secondary_value, None);
        for count in [24, 25] {
            assert_eq!(
                serde_json::from_value::<ProviderDetailSection>(
                    serde_json::json!({"rows":vec![row.clone();count]})
                )
                .is_ok(),
                count == 24
            );
        }
        for count in [120, 121] {
            assert_eq!(serde_json::from_value::<ProviderDetailChart>(serde_json::json!({"kind":"bars","points":vec![serde_json::json!({"label":"day","value":1});count]})).is_ok(), count == 120);
        }
        for count in [8, 9] {
            assert_eq!(serde_json::from_value::<UsageSnapshot>(serde_json::json!({"updatedAt":"2026-01-01T00:00:00Z","details":vec![serde_json::json!({"rows":[]});count]})).is_ok(), count == 8);
        }
        Ok(())
    }
}

fn decode_confidence<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<UsageDataConfidence, D::Error> {
    Ok(match Option::<String>::deserialize(decoder)?.as_deref() {
        Some("exact") => UsageDataConfidence::Exact,
        Some("estimated") => UsageDataConfidence::Estimated,
        Some("percentOnly") => UsageDataConfidence::PercentOnly,
        _ => UsageDataConfidence::Unknown,
    })
}

#[test]
fn remaining_percentage_is_bounded_for_nonfinite_values() {
    for (used_percent, expected) in [
        (f64::NAN, 0.0),
        (f64::INFINITY, 0.0),
        (f64::NEG_INFINITY, 100.0),
        (-1.0, 100.0),
        (101.0, 0.0),
    ] {
        assert_eq!(
            RateWindow {
                used_percent,
                ..Default::default()
            }
            .remaining_percent(),
            expected
        );
    }
}
