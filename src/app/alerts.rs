use agent_stats_core::models::{RateWindow, UsageSnapshot};
use agent_stats_core::provider_metadata::ProviderId;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::Mutex;
use time::OffsetDateTime;

use super::notifications;
use super::types::ProviderState;
use crate::settings::AppSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum AlertWindowKind {
    Primary,
    Secondary,
    Tertiary,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct AlertKey {
    provider_id: ProviderId,
    account: Option<String>,
    organization: Option<String>,
    window_kind: AlertWindowKind,
}

#[derive(Default)]
struct AlertTracker {
    notified_windows: HashMap<AlertKey, String>,
}

static ALERT_TRACKER: Lazy<Mutex<AlertTracker>> = Lazy::new(|| Mutex::new(AlertTracker::default()));

pub(crate) fn handle_limit_alerts(providers: &[ProviderState], settings: &AppSettings) {
    let mut tracker = match ALERT_TRACKER.lock() {
        Ok(guard) => guard,
        Err(error) => {
            log::error!("Alert tracker lock poisoned: {error}");
            error.into_inner()
        }
    };

    deliver_limit_alerts_with_tracker(
        providers,
        settings,
        &mut tracker,
        notifications::post_limit_notification,
    );
}

fn deliver_limit_alerts_with_tracker(
    providers: &[ProviderState],
    settings: &AppSettings,
    tracker: &mut AlertTracker,
    mut deliver: impl FnMut(&str, &str) -> anyhow::Result<()>,
) {
    let alerts = collect_limit_alerts_with_tracker(providers, settings, tracker);
    for alert in alerts {
        if tracker.notified_windows.get(&alert.key) == Some(&alert.window_id) {
            continue;
        }
        match deliver(&alert.title, &alert.body) {
            Ok(()) => {
                tracker.notified_windows.insert(alert.key, alert.window_id);
            }
            Err(error) => log::error!("Failed to deliver notification: {error}"),
        }
    }
}

fn collect_limit_alerts_with_tracker(
    providers: &[ProviderState],
    settings: &AppSettings,
    tracker: &mut AlertTracker,
) -> Vec<LimitAlert> {
    let mut alerts = Vec::new();
    for provider in providers {
        if !provider
            .config
            .enabled
            .unwrap_or(provider.metadata.default_enabled)
        {
            continue;
        }
        let payload = provider.payload.as_ref();
        let snapshot = payload.and_then(|payload| payload.usage.as_ref());
        let Some(snapshot) = snapshot else {
            continue;
        };
        let threshold_percent = effective_threshold(provider, settings);
        if !threshold_percent.is_finite() {
            continue;
        }

        add_window_alerts(
            provider,
            snapshot,
            AlertWindowKind::Primary,
            snapshot.primary.as_ref(),
            threshold_percent,
            tracker,
            &mut alerts,
        );
        add_window_alerts(
            provider,
            snapshot,
            AlertWindowKind::Secondary,
            snapshot.secondary.as_ref(),
            threshold_percent,
            tracker,
            &mut alerts,
        );
        add_window_alerts(
            provider,
            snapshot,
            AlertWindowKind::Tertiary,
            snapshot.tertiary.as_ref(),
            threshold_percent,
            tracker,
            &mut alerts,
        );
    }
    alerts
}

fn add_window_alerts(
    provider: &ProviderState,
    snapshot: &UsageSnapshot,
    window_kind: AlertWindowKind,
    window: Option<&RateWindow>,
    threshold_percent: f64,
    tracker: &mut AlertTracker,
    alerts: &mut Vec<LimitAlert>,
) {
    let Some(window) = window else {
        return;
    };
    let remaining_percent = window.remaining_percent();
    if !remaining_percent.is_finite() {
        return;
    }
    let identity = snapshot.identity.as_ref();
    let key = AlertKey {
        provider_id: provider.config.id,
        account: provider
            .payload
            .as_ref()
            .and_then(|payload| payload.account.clone())
            .or_else(|| identity.and_then(|identity| identity.account_email.clone())),
        organization: identity.and_then(|identity| identity.account_organization.clone()),
        window_kind,
    };
    let window_id = window_identity(window, snapshot.updated_at);
    if remaining_percent > threshold_percent {
        if tracker
            .notified_windows
            .get(&key)
            .is_some_and(|identity| identity == "unknown")
        {
            tracker.notified_windows.remove(&key);
        }
        return;
    }
    if tracker
        .notified_windows
        .get(&key)
        .is_some_and(|delivered| delivered == &window_id || window_id == "unknown")
    {
        return;
    }

    let window_label = window_label(provider.config.id, window_kind);
    let title = format!(
        "{} {window_label} limit low",
        provider.metadata.display_name
    );
    let body = format!("{remaining_percent:.0}% remaining (threshold {threshold_percent:.0}%)");
    alerts.push(LimitAlert {
        key,
        window_id,
        title,
        body,
    });
}

fn effective_threshold(provider: &ProviderState, settings: &AppSettings) -> f64 {
    let default_threshold = AppSettings::default().alert_threshold_percent;
    let settings_threshold =
        sanitize_threshold(settings.alert_threshold_percent, default_threshold);
    let provider_threshold = provider
        .config
        .alert_threshold_percent
        .unwrap_or(settings_threshold);
    sanitize_threshold(provider_threshold, settings_threshold)
}

fn sanitize_threshold(value: f64, fallback: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 100.0)
    } else {
        fallback
    }
}

fn window_identity(window: &RateWindow, updated_at: OffsetDateTime) -> String {
    if let Some(resets_at) = window.resets_at {
        return format!("reset:{}", resets_at.unix_timestamp());
    }
    if let Some(window_minutes) = window.window_minutes
        && window_minutes > 0
    {
        let window_seconds = window_minutes.saturating_mul(60);
        let bucket = updated_at.unix_timestamp() / window_seconds;
        return format!("bucket:{window_minutes}:{bucket}");
    }
    "unknown".to_string()
}

fn window_label(provider_id: ProviderId, window_kind: AlertWindowKind) -> &'static str {
    match window_kind {
        AlertWindowKind::Primary => "Session",
        AlertWindowKind::Secondary => "Weekly",
        AlertWindowKind::Tertiary => match provider_id {
            ProviderId::Claude => "Sonnet",
            _ => "Tertiary",
        },
    }
}

struct LimitAlert {
    key: AlertKey,
    window_id: String,
    title: String,
    body: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_stats_core::models::{ProviderPayload, UsageSnapshot};
    use agent_stats_core::provider_metadata::{ProviderMetadata, provider_metadata};

    fn test_provider_state(
        provider_id: ProviderId,
        remaining_percent: f64,
        resets_at: Option<OffsetDateTime>,
        window_minutes: Option<i64>,
    ) -> ProviderState {
        let used_percent = (100.0 - remaining_percent).clamp(0.0, 100.0);
        let window = RateWindow {
            next_regen_percent: None,
            used_percent,
            window_minutes,
            resets_at,
            reset_description: None,
        };
        let updated_at = OffsetDateTime::from_unix_timestamp(1_700_000_000)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let usage = UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            extra_rate_windows: None,
            primary: Some(window),
            secondary: None,
            tertiary: None,
            provider_cost: None,
            updated_at,
            identity: None,
        };
        let payload = ProviderPayload {
            provider: provider_id.to_string(),
            account: None,
            version: None,
            source: "test".to_string(),
            status: None,
            usage: Some(usage),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        };
        let metadata = provider_metadata()
            .iter()
            .find(|metadata| metadata.id == provider_id)
            .cloned()
            .unwrap_or_else(|| ProviderMetadata {
                id: provider_id,
                display_name: provider_id.display_name(),
                default_enabled: true,
            });
        ProviderState {
            config: agent_stats_core::config::ProviderConfig {
                id: provider_id,
                enabled: Some(true),
                source: None,
                cookie_source: None,
                cookie_header: None,
                api_key: None,
                region: None,
                workspace_id: None,
                alert_threshold_percent: None,
                token_accounts: None,
                enterprise_host: None,
                secret_key: None,
                extras_enabled: None,
                model_rate_limits: None,
                plugin_settings: None,
                plugin_secrets: None,
                extra: Default::default(),
            },
            metadata,
            payload: Some(payload),
        }
    }

    fn deliver_alerts(
        providers: &[ProviderState],
        settings: &AppSettings,
        tracker: &mut AlertTracker,
        succeeds: bool,
    ) -> usize {
        let mut attempts = 0;
        deliver_limit_alerts_with_tracker(providers, settings, tracker, |_, _| {
            attempts += 1;
            if succeeds {
                Ok(())
            } else {
                anyhow::bail!("notification rejected")
            }
        });
        attempts
    }

    #[test]
    fn sends_alert_once_per_window() {
        let updated_at = OffsetDateTime::from_unix_timestamp(1_700_000_000)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let resets_at = OffsetDateTime::from_unix_timestamp(1_700_100_000).unwrap_or(updated_at);
        let provider = test_provider_state(ProviderId::Codex, 5.0, Some(resets_at), Some(300));
        let settings = AppSettings {
            refresh_cadence: crate::settings::RefreshCadence::Manual,
            show_used: false,
            show_absolute_reset: false,
            include_status: false,
            alert_threshold_percent: 10.0,
            history_retention_days: 30,
        };
        let mut tracker = AlertTracker::default();

        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            1
        );
        assert_eq!(
            deliver_alerts(&[provider], &settings, &mut tracker, true),
            0
        );
    }

    fn set_remaining(provider: &mut ProviderState, remaining: f64) {
        if let Some(window) = provider
            .payload
            .as_mut()
            .and_then(|payload| payload.usage.as_mut())
            .and_then(|usage| usage.primary.as_mut())
        {
            window.used_percent = 100.0 - remaining;
        }
    }

    #[test]
    fn eligibility_does_not_commit_and_failed_delivery_is_retried() {
        let provider = test_provider_state(ProviderId::Codex, 5.0, None, Some(60));
        let settings = AppSettings::default();
        let mut tracker = AlertTracker::default();
        assert_eq!(
            collect_limit_alerts_with_tracker(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker
            )
            .len(),
            1
        );
        assert_eq!(
            collect_limit_alerts_with_tracker(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker
            )
            .len(),
            1
        );
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                false
            ),
            1
        );
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            1
        );
        assert_eq!(
            deliver_alerts(&[provider], &settings, &mut tracker, true),
            0
        );
    }

    #[test]
    fn reset_metadata_loss_does_not_repeat_a_delivered_alert() {
        let reset = OffsetDateTime::UNIX_EPOCH + time::Duration::days(1);
        let settings = AppSettings {
            alert_threshold_percent: 10.0,
            ..AppSettings::default()
        };
        let mut tracker = AlertTracker::default();
        for (deadline, expected) in [
            (Some(reset), 1),
            (None, 0),
            (Some(reset), 0),
            (Some(reset + time::Duration::days(1)), 1),
        ] {
            let provider = test_provider_state(ProviderId::Codex, 5.0, deadline, None);
            assert_eq!(
                deliver_alerts(&[provider], &settings, &mut tracker, true),
                expected
            );
        }
    }

    #[test]
    fn unknown_window_rearms_only_after_observed_recovery() {
        let mut provider = test_provider_state(ProviderId::Codex, 5.0, None, None);
        let settings = AppSettings {
            alert_threshold_percent: 10.0,
            ..AppSettings::default()
        };
        let mut tracker = AlertTracker::default();
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            1
        );
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            0
        );
        let mut missing = provider.clone();
        missing.payload = None;
        assert_eq!(deliver_alerts(&[missing], &settings, &mut tracker, true), 0);
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            0
        );
        set_remaining(&mut provider, 11.0);
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            0
        );
        set_remaining(&mut provider, 10.0);
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            1
        );
        assert_eq!(
            deliver_alerts(&[provider], &settings, &mut tracker, true),
            0
        );
    }

    #[test]
    fn known_window_recovery_does_not_rearm_but_next_window_does() -> anyhow::Result<()> {
        let now = OffsetDateTime::UNIX_EPOCH + time::Duration::hours(1);
        for resets_at in [Some(now), None] {
            let mut provider = test_provider_state(ProviderId::Codex, 5.0, resets_at, Some(60));
            let settings = AppSettings {
                alert_threshold_percent: 10.0,
                ..AppSettings::default()
            };
            let mut tracker = AlertTracker::default();
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                1
            );
            set_remaining(&mut provider, 50.0);
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                0
            );
            set_remaining(&mut provider, 5.0);
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                0
            );
            let usage = provider
                .payload
                .as_mut()
                .and_then(|payload| payload.usage.as_mut())
                .ok_or_else(|| anyhow::anyhow!("usage missing"))?;
            usage.updated_at += time::Duration::hours(1);
            if let Some(window) = usage.primary.as_mut() {
                window.resets_at = resets_at.map(|reset| reset + time::Duration::hours(1));
            }
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    false
                ),
                1
            );
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                1
            );
            assert_eq!(
                deliver_alerts(&[provider], &settings, &mut tracker, true),
                0
            );
        }
        Ok(())
    }

    #[test]
    fn recovery_with_changed_metadata_only_rearms_unknown_delivery() -> anyhow::Result<()> {
        let settings = AppSettings::default();
        for known_delivery in [false, true] {
            let reset = Some(OffsetDateTime::UNIX_EPOCH);
            let mut provider = test_provider_state(
                ProviderId::Codex,
                5.0,
                if known_delivery { reset } else { None },
                None,
            );
            let mut tracker = AlertTracker::default();
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                1
            );
            set_remaining(&mut provider, 90.0);
            let window = provider
                .payload
                .as_mut()
                .and_then(|payload| payload.usage.as_mut())
                .and_then(|usage| usage.primary.as_mut())
                .ok_or_else(|| anyhow::anyhow!("window missing"))?;
            window.resets_at = if known_delivery { None } else { reset };
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                0
            );
            set_remaining(&mut provider, 5.0);
            let window = provider
                .payload
                .as_mut()
                .and_then(|payload| payload.usage.as_mut())
                .and_then(|usage| usage.primary.as_mut())
                .ok_or_else(|| anyhow::anyhow!("window missing"))?;
            window.resets_at = if known_delivery { reset } else { None };
            assert_eq!(
                deliver_alerts(&[provider], &settings, &mut tracker, true),
                usize::from(!known_delivery)
            );
        }
        Ok(())
    }

    #[test]
    fn accounts_and_organizations_have_independent_delivery_lifecycles() -> anyhow::Result<()> {
        use agent_stats_core::models::ProviderIdentitySnapshot;
        let mut provider = test_provider_state(ProviderId::Claude, 5.0, None, None);
        let settings = AppSettings::default();
        let mut tracker = AlertTracker::default();
        for (email, organization, expected) in [
            ("a@example.com", "one", 1),
            ("b@example.com", "one", 1),
            ("a@example.com", "two", 1),
            ("a@example.com", "one", 0),
        ] {
            let payload = provider
                .payload
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("payload missing"))?;
            payload
                .usage
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("usage missing"))?
                .identity = Some(ProviderIdentitySnapshot {
                account_email: Some(email.into()),
                account_organization: Some(organization.into()),
                ..Default::default()
            });
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                expected
            );
        }
        set_remaining(&mut provider, 90.0);
        deliver_alerts(
            std::slice::from_ref(&provider),
            &settings,
            &mut tracker,
            true,
        );
        set_remaining(&mut provider, 5.0);
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            1
        );
        provider
            .payload
            .as_mut()
            .and_then(|payload| payload.usage.as_mut())
            .and_then(|usage| usage.identity.as_mut())
            .ok_or_else(|| anyhow::anyhow!("identity missing"))?
            .account_email = Some("b@example.com".into());
        assert_eq!(
            deliver_alerts(&[provider], &settings, &mut tracker, true),
            0
        );
        Ok(())
    }

    #[test]
    fn payload_account_scopes_deduplication_without_snapshot_identity() -> anyhow::Result<()> {
        let mut provider = test_provider_state(
            ProviderId::Codex,
            5.0,
            Some(OffsetDateTime::UNIX_EPOCH),
            None,
        );
        let settings = AppSettings::default();
        let mut tracker = AlertTracker::default();
        for (account, expected) in [("first", 1), ("second", 1), ("first", 0)] {
            provider
                .payload
                .as_mut()
                .ok_or_else(|| anyhow::anyhow!("payload missing"))?
                .account = Some(account.into());
            assert_eq!(
                deliver_alerts(
                    std::slice::from_ref(&provider),
                    &settings,
                    &mut tracker,
                    true
                ),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn disabled_and_missing_windows_do_not_consume_eligibility() -> anyhow::Result<()> {
        let mut provider = test_provider_state(ProviderId::Codex, 5.0, None, None);
        let settings = AppSettings::default();
        let mut tracker = AlertTracker::default();
        provider.config.enabled = Some(false);
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            0
        );
        provider.config.enabled = Some(true);
        let usage = provider
            .payload
            .as_mut()
            .and_then(|payload| payload.usage.as_mut())
            .ok_or_else(|| anyhow::anyhow!("usage missing"))?;
        let primary = usage.primary.take();
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            0
        );
        provider
            .payload
            .as_mut()
            .and_then(|payload| payload.usage.as_mut())
            .ok_or_else(|| anyhow::anyhow!("usage missing"))?
            .primary = primary;
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            1
        );
        Ok(())
    }

    #[test]
    fn delivery_failure_for_one_window_does_not_consume_other_windows() -> anyhow::Result<()> {
        let mut provider = test_provider_state(ProviderId::Claude, 10.0, None, None);
        provider.config.alert_threshold_percent = Some(10.0);
        let usage = provider
            .payload
            .as_mut()
            .and_then(|payload| payload.usage.as_mut())
            .ok_or_else(|| anyhow::anyhow!("usage missing"))?;
        usage.secondary = usage.primary.clone();
        usage.tertiary = usage.primary.clone();
        let settings = AppSettings {
            alert_threshold_percent: 0.0,
            ..AppSettings::default()
        };
        let mut tracker = AlertTracker::default();
        let mut messages = Vec::new();
        deliver_limit_alerts_with_tracker(
            std::slice::from_ref(&provider),
            &settings,
            &mut tracker,
            |title, body| {
                messages.push((title.to_owned(), body.to_owned()));
                if title.contains("Weekly") {
                    anyhow::bail!("rejected")
                }
                Ok(())
            },
        );
        assert_eq!(
            messages,
            vec![
                (
                    "Claude Session limit low".into(),
                    "10% remaining (threshold 10%)".into()
                ),
                (
                    "Claude Weekly limit low".into(),
                    "10% remaining (threshold 10%)".into()
                ),
                (
                    "Claude Sonnet limit low".into(),
                    "10% remaining (threshold 10%)".into()
                ),
            ]
        );
        assert_eq!(
            deliver_alerts(
                std::slice::from_ref(&provider),
                &settings,
                &mut tracker,
                true
            ),
            1
        );
        assert_eq!(
            deliver_alerts(&[provider], &settings, &mut tracker, true),
            0
        );
        Ok(())
    }

    #[test]
    fn repeated_provider_in_one_batch_delivers_once() {
        let provider = test_provider_state(ProviderId::Codex, 5.0, None, None);
        assert_eq!(
            deliver_alerts(
                &[provider.clone(), provider],
                &AppSettings::default(),
                &mut AlertTracker::default(),
                true
            ),
            1
        );
    }

    #[test]
    fn window_identity_uses_reset_timestamp() {
        let updated_at = OffsetDateTime::from_unix_timestamp(1_700_000_000)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let resets_at = OffsetDateTime::from_unix_timestamp(1_700_100_000).unwrap_or(updated_at);
        let window = RateWindow {
            next_regen_percent: None,
            used_percent: 50.0,
            window_minutes: Some(60),
            resets_at: Some(resets_at),
            reset_description: None,
        };

        let identity = window_identity(&window, updated_at);
        assert!(identity.starts_with("reset:"));
    }

    #[test]
    fn window_identity_uses_bucket_when_no_reset() {
        let updated_at = OffsetDateTime::from_unix_timestamp(1_700_000_000)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH);
        let window = RateWindow {
            next_regen_percent: None,
            used_percent: 50.0,
            window_minutes: Some(60),
            resets_at: None,
            reset_description: None,
        };

        let identity = window_identity(&window, updated_at);
        assert!(identity.starts_with("bucket:"));
    }
}
