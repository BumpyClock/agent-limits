use time::OffsetDateTime;

#[cfg(any(target_os = "macos", target_os = "windows"))]
use agent_stats_core::models::{
    CreditsSnapshot, ProviderCostSnapshot, ProviderErrorPayload, ProviderPayload, UsageSnapshot,
};

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn build_account_line(
    payload: Option<&ProviderPayload>,
    usage: Option<&UsageSnapshot>,
) -> Option<String> {
    let identity = usage.and_then(|usage| usage.identity.as_ref());

    let email = identity
        .and_then(|identity| identity.account_email.as_ref())
        .map(|value| value.trim())
        .filter(|value| !value.is_empty());
    let account = payload
        .and_then(|payload| payload.account.as_ref())
        .map(|value| value.trim())
        .filter(|value| !value.is_empty());
    let organization = identity
        .and_then(|identity| identity.account_organization.as_ref())
        .map(|value| value.trim())
        .filter(|value| !value.is_empty());
    let login_method = identity
        .and_then(|identity| identity.login_method.as_ref())
        .map(|value| value.trim())
        .filter(|value| !value.is_empty());

    let mut parts = Vec::new();
    if let Some(email) = email {
        parts.push(email.to_string());
    } else if let Some(account) = account {
        parts.push(account.to_string());
    }

    if let Some(organization) = organization
        && parts.iter().all(|value| value != organization)
    {
        parts.push(organization.to_string());
    }

    if let Some(method) = login_method {
        parts.push(method.to_string());
    }

    if parts.is_empty() {
        None
    } else {
        Some(format!("Account: {}", trim_menu_text(&parts.join(" | "))))
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn format_updated_line(
    usage: Option<&UsageSnapshot>,
    error: Option<&ProviderErrorPayload>,
    refreshing: bool,
    now: OffsetDateTime,
) -> String {
    if let Some(error) = error {
        let message = error.message.trim();
        if !message.is_empty() {
            return trim_menu_text(message);
        }
    }

    if refreshing {
        return "Refreshing\u{2026}".to_string();
    }

    if let Some(usage) = usage {
        return format_updated_string(usage.updated_at, now);
    }

    "Not fetched yet".to_string()
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn format_credits_line(credits: &CreditsSnapshot) -> String {
    format!("Credits: {} left", credits_number(credits.remaining))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn format_cost_line(cost: &ProviderCostSnapshot) -> String {
    let currency = currency_symbol(&cost.currency_code);
    if cost.limit > 0.0 {
        format!(
            "Cost: {}{:.2} of {}{:.2}",
            currency, cost.used, currency, cost.limit
        )
    } else {
        format!("Cost: {}{:.2}", currency, cost.used)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn trim_menu_text(text: &str) -> String {
    let max = 72usize;
    if text.chars().count() <= max {
        return text.to_string();
    }

    let trimmed: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{trimmed}...")
}

pub(crate) fn format_updated_string(updated_at: OffsetDateTime, now: OffsetDateTime) -> String {
    let elapsed_seconds = (now - updated_at).whole_seconds();
    if elapsed_seconds > -60 && elapsed_seconds < 60 {
        return "Updated just now".to_string();
    }
    let seconds = elapsed_seconds.max(0);
    // Mirrors RelativeDateTimeFormatter's abbreviated English output used by the reference.
    if seconds < 60 * 60 {
        return format!("Updated {} min. ago", (seconds / 60).max(1));
    }
    if seconds < 24 * 60 * 60 {
        return format!("Updated {} hr. ago", (seconds / 3600).max(1));
    }
    format!("Updated {}", format_clock_time(to_local_time(updated_at)))
}

/// Uses the offset in effect at the timestamp itself, so a date across a DST change still shows
/// the wall-clock time it had then. Falls back to UTC when the platform cannot report an offset.
pub(crate) fn to_local_time(value: OffsetDateTime) -> OffsetDateTime {
    match time::UtcOffset::local_offset_at(value) {
        Ok(offset) => value.to_offset(offset),
        Err(error) => {
            log::debug!("local offset unavailable, showing UTC: {error}");
            value
        }
    }
}

pub(crate) fn format_clock_time(value: OffsetDateTime) -> String {
    let hour = value.hour();
    let display_hour = match hour % 12 {
        0 => 12,
        other => other,
    };
    let period = if hour < 12 { "AM" } else { "PM" };
    format!("{display_hour}:{:02} {period}", value.minute())
}

fn countdown_minutes(resets_at: OffsetDateTime, now: OffsetDateTime) -> i64 {
    let seconds = (resets_at - now).as_seconds_f64();
    if seconds < 1.0 {
        return 0;
    }
    ((seconds / 60.0).ceil() as i64).max(1)
}

/// Countdown without a leading preposition, e.g. "1d 2h", "3h 31m", "11m" or "now".
pub(crate) fn reset_countdown_duration(resets_at: OffsetDateTime, now: OffsetDateTime) -> String {
    let total_minutes = countdown_minutes(resets_at, now);
    if total_minutes == 0 {
        return "now".to_string();
    }
    let days = total_minutes / (24 * 60);
    let hours = (total_minutes / 60) % 24;
    let minutes = total_minutes % 60;
    if days > 0 {
        if hours > 0 {
            return format!("{days}d {hours}h");
        }
        if minutes > 0 {
            return format!("{days}d {minutes}m");
        }
        return format!("{days}d");
    }
    if hours > 0 {
        if minutes > 0 {
            return format!("{hours}h {minutes}m");
        }
        return format!("{hours}h");
    }
    format!("{total_minutes}m")
}

pub(crate) fn reset_countdown_description(
    resets_at: OffsetDateTime,
    now: OffsetDateTime,
) -> String {
    let duration = reset_countdown_duration(resets_at, now);
    if duration == "now" {
        duration
    } else {
        format!("in {duration}")
    }
}

fn reset_absolute_description(resets_at: OffsetDateTime, now: OffsetDateTime) -> String {
    let resets_at = to_local_time(resets_at);
    let now = to_local_time(now);
    let time_text = format_clock_time(resets_at);
    if resets_at.date() == now.date() {
        return time_text;
    }
    if now.date().next_day() == Some(resets_at.date()) {
        return format!("tomorrow, {time_text}");
    }
    format!(
        "{} {}, {time_text}",
        short_month_name(resets_at.month()),
        resets_at.day()
    )
}

fn short_month_name(month: time::Month) -> &'static str {
    use time::Month;
    match month {
        Month::January => "Jan",
        Month::February => "Feb",
        Month::March => "Mar",
        Month::April => "Apr",
        Month::May => "May",
        Month::June => "Jun",
        Month::July => "Jul",
        Month::August => "Aug",
        Month::September => "Sep",
        Month::October => "Oct",
        Month::November => "Nov",
        Month::December => "Dec",
    }
}

/// The reference prefers the structured timestamp, falls back to the provider's own wording,
/// and shows nothing when neither exists.
pub(crate) fn reset_line(
    resets_at: Option<OffsetDateTime>,
    reset_description: Option<&str>,
    show_absolute: bool,
    now: OffsetDateTime,
) -> Option<String> {
    if let Some(resets_at) = resets_at {
        if show_absolute {
            return Some(format!(
                "Resets {}",
                timestamp_description(resets_at, true, now)
            ));
        }
        let duration = timestamp_description(resets_at, false, now);
        if duration == "now" {
            return Some("Resets now".to_string());
        }
        return Some(format!("Resets in {duration}"));
    }
    let trimmed = reset_description?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lowercased = trimmed.to_lowercase();
    // Lowercasing can change byte lengths for non-ASCII text, so slicing must stay fallible.
    for (prefix, replacement) in [
        ("resets in ", "Resets in"),
        ("reset in ", "Resets in"),
        ("resets ", "Resets"),
        ("reset ", "Resets"),
    ] {
        if lowercased.starts_with(prefix)
            && let Some(rest) = trimmed.get(prefix.len()..)
        {
            return Some(format!("{replacement} {rest}"));
        }
    }
    Some(format!("Resets {trimmed}"))
}

#[derive(Debug, PartialEq)]
pub(crate) struct ResetCreditsPresentation {
    pub count: usize,
    pub summary: String,
    pub expiries: Vec<String>,
}

fn timestamp_description(at: OffsetDateTime, show_absolute: bool, now: OffsetDateTime) -> String {
    if show_absolute {
        reset_absolute_description(at, now)
    } else {
        reset_countdown_duration(at, now)
    }
}

pub(crate) fn reset_credits_presentation(
    snapshot: &agent_stats_core::models::LimitResetCreditsSnapshot,
    show_absolute: bool,
    now: OffsetDateTime,
) -> Option<ResetCreditsPresentation> {
    let credits = snapshot.available_credits(now);
    if credits.is_empty() {
        return None;
    }
    let compact: Vec<_> = credits
        .iter()
        .map(|credit| {
            credit
                .expires_at
                .map(|expiry| timestamp_description(expiry, show_absolute, now))
                .unwrap_or_else(|| "No expiry".to_owned())
        })
        .collect();
    let expiries = credits
        .iter()
        .zip(&compact)
        .map(|(credit, description)| {
            if credit.expires_at.is_none() {
                description.clone()
            } else if show_absolute || description == "now" {
                format!("Expires {description}")
            } else {
                format!("Expires in {description}")
            }
        })
        .collect();
    let mut summary: Vec<_> = compact.into_iter().take(4).collect();
    if credits.len() > 4 {
        summary.push(format!("+{}", credits.len() - 4));
    }
    Some(ResetCreditsPresentation {
        count: credits.len(),
        summary: summary.join(" · "),
        expiries,
    })
}

pub(crate) fn percent_text(percent: f64, suffix: &str) -> String {
    let clamped = percent.clamp(0.0, 100.0);
    if clamped > 0.0 && clamped < 1.0 {
        return format!("<1% {suffix}");
    }
    format!("{clamped:.0}% {suffix}")
}

/// Matches CodexBar's en_US_POSIX decimal formatter, which has no grouping separator: the
/// reference menu shows "41345 left", not "41,345 left".
pub(crate) fn credits_number(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    let whole = rounded.trunc().abs() as u64;
    let fraction = ((rounded - rounded.trunc()).abs() * 100.0).round() as u64;
    let sign = if rounded < 0.0 { "-" } else { "" };
    let mut text = format!("{sign}{whole}");
    if fraction > 0 {
        let fraction_text = format!("{fraction:02}");
        text.push('.');
        text.push_str(fraction_text.trim_end_matches('0'));
    }
    text
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
#[cfg(any(target_os = "macos", target_os = "windows"))]
fn currency_symbol(code: &str) -> &str {
    match code.trim().to_uppercase().as_str() {
        "USD" => "$",
        "EUR" => "EUR ",
        "GBP" => "GBP ",
        _ => "",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaceStage {
    OnTrack,
    SlightlyAhead,
    Ahead,
    FarAhead,
    SlightlyBehind,
    Behind,
    FarBehind,
}

impl PaceStage {
    fn for_delta(delta: f64) -> Self {
        let magnitude = delta.abs();
        if magnitude <= 2.0 {
            Self::OnTrack
        } else if magnitude <= 6.0 {
            if delta >= 0.0 {
                Self::SlightlyAhead
            } else {
                Self::SlightlyBehind
            }
        } else if magnitude <= 12.0 {
            if delta >= 0.0 {
                Self::Ahead
            } else {
                Self::Behind
            }
        } else if delta >= 0.0 {
            Self::FarAhead
        } else {
            Self::FarBehind
        }
    }

    pub(crate) fn is_deficit(self) -> bool {
        matches!(self, Self::SlightlyAhead | Self::Ahead | Self::FarAhead)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct UsagePace {
    pub(crate) stage: PaceStage,
    pub(crate) delta_percent: f64,
    pub(crate) expected_used_percent: f64,
    pub(crate) eta_seconds: Option<f64>,
    pub(crate) will_last_to_reset: bool,
}

/// Port of CodexBar's `UsagePace.weekly`. The work-day adjustment is left out because this app
/// has no work-day setting.
pub(crate) fn usage_pace(
    used_percent: f64,
    window_minutes: Option<i64>,
    resets_at: Option<OffsetDateTime>,
    default_window_minutes: i64,
    now: OffsetDateTime,
) -> Option<UsagePace> {
    let resets_at = resets_at?;
    let minutes = window_minutes.unwrap_or(default_window_minutes);
    if minutes <= 0 {
        return None;
    }
    let duration = minutes as f64 * 60.0;
    let time_until_reset = (resets_at - now).as_seconds_f64();
    if time_until_reset <= 0.0 || time_until_reset > duration {
        return None;
    }
    let elapsed = (duration - time_until_reset).clamp(0.0, duration);
    let expected = (elapsed / duration * 100.0).clamp(0.0, 100.0);
    let actual = used_percent.clamp(0.0, 100.0);
    if elapsed == 0.0 && actual > 0.0 {
        return None;
    }
    let delta = actual - expected;
    let mut eta_seconds = None;
    let mut will_last_to_reset = false;
    if actual >= 100.0 {
        eta_seconds = Some(0.0);
    } else if elapsed > 0.0 && actual > 0.0 {
        let rate = actual / elapsed;
        let candidate = (100.0 - actual) / rate;
        if candidate >= time_until_reset {
            will_last_to_reset = true;
        } else {
            eta_seconds = Some(candidate);
        }
    } else if elapsed > 0.0 {
        will_last_to_reset = true;
    }
    Some(UsagePace {
        stage: PaceStage::for_delta(delta),
        delta_percent: delta,
        expected_used_percent: expected,
        eta_seconds,
        will_last_to_reset,
    })
}

/// CodexBar's pace detail line, e.g. "On pace · Runs out in 4d 18h" or "13% in reserve · Lasts
/// until reset". Session windows say "Projected empty" instead of "Runs out".
pub(crate) fn pace_detail_text(pace: &UsagePace, session: bool, now: OffsetDateTime) -> String {
    let delta = pace.delta_percent.abs().round() as i64;
    let left = if delta == 0 || pace.stage == PaceStage::OnTrack {
        "On pace".to_string()
    } else if pace.stage.is_deficit() {
        format!("{delta}% in deficit")
    } else {
        format!("{delta}% in reserve")
    };
    let right = if pace.will_last_to_reset {
        Some("Lasts until reset".to_string())
    } else {
        pace.eta_seconds.map(|seconds| {
            let eta = now + time::Duration::seconds_f64(seconds);
            let duration = reset_countdown_duration(eta, now);
            match (session, duration == "now") {
                (true, true) => "Projected empty now".to_string(),
                (true, false) => format!("Projected empty in {duration}"),
                (false, true) => "Runs out now".to_string(),
                (false, false) => format!("Runs out in {duration}"),
            }
        })
    };
    match right {
        Some(right) => format!("{left} · {right}"),
        None => left,
    }
}

/// "Nov 17", in local time.
pub(crate) fn short_month_day(value: OffsetDateTime) -> String {
    let local = to_local_time(value);
    format!("{} {}", short_month_name(local.month()), local.day())
}

/// "Nov 17 at 11:29 pm", in local time, matching the chart detail lines.
pub(crate) fn month_day_time(value: OffsetDateTime) -> String {
    let local = to_local_time(value);
    let hour = local.hour();
    let display_hour = match hour % 12 {
        0 => 12,
        other => other,
    };
    let period = if hour < 12 { "am" } else { "pm" };
    format!(
        "{} {} at {display_hour}:{:02} {period}",
        short_month_name(local.month()),
        local.day(),
        local.minute()
    )
}

#[cfg(test)]
mod tests {
    use super::{
        PaceStage, credits_number, format_updated_string, pace_detail_text, percent_text,
        reset_countdown_description, reset_line, usage_pace,
    };
    use time::{Duration, OffsetDateTime};

    fn fixed_now() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_000_000).unwrap_or(OffsetDateTime::UNIX_EPOCH)
    }

    #[test]
    fn reset_credit_summary_lists_expiries_and_hides_empty_inventory() {
        use agent_stats_core::models::{
            LimitResetCredit, LimitResetCreditStatus, LimitResetCreditsSnapshot,
        };
        let mut snapshot = LimitResetCreditsSnapshot {
            credits: (1..=6)
                .map(|days| LimitResetCredit {
                    status: LimitResetCreditStatus::Available,
                    expires_at: Some(fixed_now() + Duration::days(days)),
                })
                .collect(),
            available_count: 6,
            updated_at: fixed_now(),
        };
        let presentation =
            super::reset_credits_presentation(&snapshot, false, fixed_now()).expect("credits");
        assert_eq!(presentation.count, 6);
        assert_eq!(presentation.summary, "1d · 2d · 3d · 4d · +2");
        assert_eq!(presentation.expiries.len(), 6);
        assert_eq!(
            presentation.expiries.last().map(String::as_str),
            Some("Expires in 6d")
        );
        let absolute = super::reset_credits_presentation(&snapshot, true, fixed_now())
            .expect("absolute expiries");
        assert!(
            absolute
                .expiries
                .iter()
                .all(|expiry| !expiry.contains("Expires in"))
        );
        assert_eq!(
            super::reset_credits_presentation(&snapshot, false, fixed_now() + Duration::days(7)),
            None
        );
        snapshot.credits.clear();
        assert_eq!(
            super::reset_credits_presentation(&snapshot, false, fixed_now()),
            None
        );
        snapshot.credits.push(LimitResetCredit {
            status: LimitResetCreditStatus::Available,
            expires_at: None,
        });
        let presentation =
            super::reset_credits_presentation(&snapshot, false, fixed_now()).expect("no expiry");
        assert_eq!(presentation.summary, "No expiry");
    }

    #[test]
    fn reset_countdown_matches_reference_cases() {
        let now = fixed_now();
        let cases = [
            (10 * 60 + 1, "in 11m"),
            (3 * 3600 + 31 * 60, "in 3h 31m"),
            (26 * 3600 + 60, "in 1d 2h"),
            (26 * 3600, "in 1d 2h"),
            (24 * 3600 + 5 * 60, "in 1d 5m"),
            (2 * 24 * 3600, "in 2d"),
            (24 * 3600 - 59, "in 1d"),
            (3600, "in 1h"),
            (-10, "now"),
        ];
        for (seconds, expected) in cases {
            let reset = now + Duration::seconds(seconds);
            assert_eq!(
                reset_countdown_description(reset, now),
                expected,
                "{seconds}s"
            );
        }
    }

    #[test]
    fn reset_line_prefers_timestamp_then_description() {
        let now = fixed_now();
        let reset = now + Duration::seconds(10 * 60 + 1);
        assert_eq!(
            reset_line(Some(reset), Some("ignored"), false, now).as_deref(),
            Some("Resets in 11m")
        );
        assert_eq!(
            reset_line(None, Some("resets in 2h"), false, now).as_deref(),
            Some("Resets in 2h")
        );
        assert_eq!(
            reset_line(None, Some("tomorrow"), false, now).as_deref(),
            Some("Resets tomorrow")
        );
        assert_eq!(reset_line(None, Some("  "), false, now), None);
        assert_eq!(reset_line(None, None, false, now), None);
        assert_eq!(
            reset_line(Some(now), None, false, now).as_deref(),
            Some("Resets now")
        );
    }

    #[test]
    fn updated_string_uses_reference_phrasing() {
        let now = fixed_now();
        assert_eq!(
            format_updated_string(now - Duration::seconds(30), now),
            "Updated just now"
        );
        assert_eq!(
            format_updated_string(now - Duration::minutes(5), now),
            "Updated 5 min. ago"
        );
        assert_eq!(
            format_updated_string(now - Duration::hours(5), now),
            "Updated 5 hr. ago"
        );
        let old = format_updated_string(now - Duration::hours(26), now);
        assert!(old.starts_with("Updated ") && !old.contains("ago"));
    }

    #[test]
    fn percent_and_credit_formatting() {
        assert_eq!(percent_text(0.4, "left"), "<1% left");
        assert_eq!(percent_text(42.6, "used"), "43% used");
        assert_eq!(percent_text(130.0, "left"), "100% left");
        assert_eq!(credits_number(1234.5), "1234.5");
        assert_eq!(credits_number(41344.99784), "41345");
        assert_eq!(credits_number(-1234.5), "-1234.5");
        assert_eq!(credits_number(-0.25), "-0.25");
        assert_eq!(credits_number(12.0), "12");
    }

    #[test]
    fn weekly_pace_matches_reference_rules() {
        let now = fixed_now();
        let week = 7 * 24 * 60;
        // 2 of 7 days elapsed with 30% used sits within the on-pace band of the 28.6% line.
        let resets_at = now + Duration::days(5);
        let Some(pace) = usage_pace(30.0, Some(week), Some(resets_at), week, now) else {
            panic!("pace should exist inside the window");
        };
        assert_eq!(pace.stage, PaceStage::OnTrack);
        assert_eq!(
            pace_detail_text(&pace, false, now),
            "On pace · Runs out in 4d 16h"
        );
        assert_eq!(
            pace_detail_text(&pace, true, now),
            "On pace · Projected empty in 4d 16h"
        );

        let Some(heavy) = usage_pace(45.0, Some(week), Some(resets_at), week, now) else {
            panic!("pace should exist inside the window");
        };
        assert!(heavy.stage.is_deficit());
        assert!(pace_detail_text(&heavy, false, now).starts_with("16% in deficit · Runs out in"));

        let light = usage_pace(10.0, Some(week), Some(resets_at), week, now);
        let Some(light) = light else {
            panic!("pace should exist inside the window");
        };
        assert_eq!(
            pace_detail_text(&light, false, now),
            "19% in reserve · Lasts until reset"
        );

        assert!(usage_pace(31.0, Some(week), None, week, now).is_none());
        assert!(usage_pace(31.0, Some(week), Some(now + Duration::days(8)), week, now).is_none());
        assert!(usage_pace(31.0, Some(week), Some(now - Duration::hours(1)), week, now).is_none());
    }
}
