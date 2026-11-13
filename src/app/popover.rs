use agent_stats_core::models::{
    CreditsSnapshot, ProviderCostSnapshot, ProviderErrorPayload, ProviderPayload,
    ProviderStatusIndicator, RateWindow, UsageSnapshot,
};
use agent_stats_core::provider_metadata::{
    ProviderId, provider_dashboard_url, provider_icon_path, provider_status_url,
};
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, FontWeight, Hsla, KeyDownEvent,
    Pixels, Role, SharedString, Window, div, prelude::*, px, rgb, size, svg,
};
use gpui_component::{ActiveTheme, Icon};
use gpui_kit::assets::IconName;
use time::OffsetDateTime;

use super::APP_TITLE;
use super::forms::provider_settings_spec;
use super::state::AgentStatsApp;
use super::tray_format::{
    credits_number, format_updated_string, pace_detail_text, percent_text,
    reset_countdown_description, reset_line, usage_pace,
};
use super::types::ProviderState;
use crate::settings::AppSettings;

// Layout values mirror CodexBar's UsageMenuCardLayout and NSMenu metrics.
pub(crate) const MENU_WIDTH: f32 = 310.0;
const MENU_VERTICAL_INSET: f32 = 5.0;
const CARD_HORIZONTAL_PADDING: f32 = 20.0;
const CARD_VERTICAL_PADDING: f32 = 6.0;
const HEADER_LINE_SPACING: f32 = 4.0;
const HEADER_COLUMN_SPACING: f32 = 12.0;
const METRIC_SPACING: f32 = 12.0;
const BAR_HEIGHT: f32 = 6.0;
const MENU_ROW_HEIGHT: f32 = 24.0;
const MENU_ROW_TEXT_SIZE: f32 = 14.0;
const SWITCHER_PADDING: f32 = 16.0;
const SWITCHER_CELL_WIDTH: f32 = 68.0;
const SWITCHER_CELL_GAP: f32 = 2.0;
const SWITCHER_COLUMNS: usize = 4;

// macOS system text styles at default dynamic type.
const BODY_SIZE: f32 = 13.0;
const SUBHEADLINE_SIZE: f32 = 11.0;
const FOOTNOTE_SIZE: f32 = 10.0;

#[cfg(test)]
pub(crate) fn popover_icon_names() -> &'static [IconName] {
    &[
        IconName::RefreshCw,
        IconName::ChartLine,
        IconName::Activity,
        IconName::Key,
        IconName::Plus,
        IconName::Settings,
        IconName::Info,
        IconName::SquareX,
        IconName::Copy,
        IconName::Check,
        IconName::LayoutGrid,
        IconName::ChevronRight,
        IconName::CirclePlus,
        IconName::Clock,
    ]
}

pub(crate) fn install_appearance_sync(window: &mut Window, cx: &mut App) {
    gpui_component::Theme::sync_system_appearance(Some(window), cx);
    window
        .observe_window_appearance(|window, cx| {
            gpui_component::Theme::sync_system_appearance(Some(window), cx);
        })
        .detach();
}

// Dark values are sampled from the reference screenshots of the CodexBar menu.
fn macos_accent(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x3478F6).into()
    } else {
        rgb(0x007AFF).into()
    }
}

fn menu_highlight(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x558ADF).into()
    } else {
        rgb(0x007AFF).into()
    }
}

pub(crate) fn menu_surface(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x202020).into()
    } else {
        rgb(0xF2F2F2).into()
    }
}

fn separator_color(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x404040).into()
    } else {
        gpui::black().opacity(0.1)
    }
}

fn tertiary_text(cx: &App) -> Hsla {
    cx.theme().foreground.opacity(0.3)
}

fn error_color(cx: &App) -> Hsla {
    // Accessible-contrast variants of NSColor.systemRed keep small footnote text above 4.5:1.
    if cx.theme().is_dark() {
        rgb(0xFF6961).into()
    } else {
        rgb(0xD70015).into()
    }
}

fn secondary_text(cx: &App) -> Hsla {
    cx.theme().muted_foreground
}

fn progress_track(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        rgb(0x2C2C2C).into()
    } else {
        // tertiaryLabelColor (26% label alpha) at the reference's 22% opacity.
        cx.theme().foreground.opacity(0.26 * 0.22)
    }
}

fn stale_progress_color(cx: &App) -> Hsla {
    cx.theme().foreground.opacity(0.35)
}

fn hover_plate(cx: &App) -> Hsla {
    if cx.theme().is_dark() {
        cx.theme().foreground.opacity(0.06)
    } else {
        gpui::black().opacity(0.095)
    }
}

pub(crate) fn provider_brand_color(provider_id: ProviderId, cx: &App) -> Hsla {
    let hex = match provider_id {
        ProviderId::Codex => 0x49A3B0,
        ProviderId::Claude => 0xCC7C5E,
        ProviderId::Cursor => 0xF54E00,
        ProviderId::OpenCode => 0x3B82F6,
        ProviderId::Factory => 0xFF6B35,
        ProviderId::Gemini => 0xAB87EA,
        ProviderId::Antigravity => 0x60BA7E,
        ProviderId::Copilot => 0xA855F7,
        ProviderId::Zai => 0xE85A6A,
        ProviderId::MiniMax => 0xFE603C,
        ProviderId::Kimi => 0xFE603C,
        ProviderId::Kiro => 0x9046FF,
        ProviderId::VertexAI => 0x4285F4,
        ProviderId::Augment => 0x1AA049,
        ProviderId::JetBrains => 0xFF3399,
        ProviderId::KimiK2 => 0x4C00FF,
        ProviderId::Amp => 0xF34E3F,
        ProviderId::Synthetic => {
            // The near-black brand would disappear on a dark menu, so it follows the label color there.
            if cx.theme().is_dark() {
                return cx.theme().foreground;
            }
            0x141414
        }
        // Unregistered identities never reach the UI; the label color avoids inventing a brand.
        _ => return cx.theme().foreground,
    };
    rgb(hex).into()
}

struct RateLabels {
    primary: &'static str,
    secondary: &'static str,
    tertiary: &'static str,
}

const CODEX_SESSION_MINUTES: i64 = 5 * 60;
const CODEX_WEEKLY_MINUTES: i64 = 7 * 24 * 60;
const CODEX_MONTHLY_MINUTES: i64 = 30 * 24 * 60;

fn base_rate_labels(provider_id: ProviderId) -> RateLabels {
    let (primary, secondary, tertiary) = match provider_id {
        ProviderId::Codex | ProviderId::Claude => ("Session", "Weekly", "Sonnet"),
        ProviderId::Cursor => ("Total", "Cursor", "Third Party"),
        ProviderId::Gemini => ("Pro", "Flash", "Flash Lite"),
        ProviderId::Copilot => ("Premium", "Chat", "Sonnet"),
        ProviderId::Factory => ("Standard", "Premium", "Sonnet"),
        ProviderId::Zai | ProviderId::OpenCode => ("5-hour", "Weekly", "Sonnet"),
        ProviderId::Kiro => ("Credits", "Bonus", "Sonnet"),
        ProviderId::Antigravity => ("Gemini Models", "Claude and GPT", "Sonnet"),
        ProviderId::Augment => ("Credits", "Usage", "Sonnet"),
        ProviderId::Amp => ("Amp Free", "Balance", "Sonnet"),
        ProviderId::Kimi => ("7-day usage", "5-hour usage", "Sonnet"),
        ProviderId::JetBrains => ("Current", "Refill", "Sonnet"),
        ProviderId::MiniMax => ("Prompts", "Window", "Sonnet"),
        ProviderId::Synthetic => ("Five-hour quota", "Weekly quota", "Search hourly"),
        ProviderId::VertexAI => ("Requests", "Tokens", "Sonnet"),
        ProviderId::KimiK2 => ("Credits", "Credits", "Sonnet"),
        // Unregistered identities have no labels yet; these are CodexBar's descriptor defaults.
        _ => ("Session", "Weekly", "Sonnet"),
    };
    RateLabels {
        primary,
        secondary,
        tertiary,
    }
}

fn codex_rate_title(window: &RateWindow, fallback: &'static str) -> &'static str {
    match window.window_minutes {
        Some(CODEX_SESSION_MINUTES) => "Session",
        Some(CODEX_WEEKLY_MINUTES) => "Weekly",
        Some(CODEX_MONTHLY_MINUTES) => "Monthly",
        _ => fallback,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct UsageMetric {
    pub(crate) id: String,
    pub(crate) title: String,
    /// The displayed percent (left or used). `None` means usage is unknown, never zero.
    pub(crate) percent: Option<f64>,
    pub(crate) percent_suffix: &'static str,
    pub(crate) reset_text: Option<String>,
    pub(crate) detail_text: Option<String>,
    pub(crate) status_text: Option<String>,
    /// Where the pace tip sits on the bar, in the bar's own percent space.
    pub(crate) pace_percent: Option<f64>,
    /// A deficit tip is red; a reserve or on-pace tip is green.
    pub(crate) pace_deficit: bool,
    pub(crate) warning_markers: Vec<f64>,
}

impl UsageMetric {
    pub(crate) fn title_line(&self) -> String {
        match self.percent {
            Some(percent) => format!(
                "{} {}",
                self.title,
                percent_text(percent, self.percent_suffix)
            ),
            None => self.title.clone(),
        }
    }
}

fn metric_from_window(
    id: &str,
    title: &str,
    window: &RateWindow,
    settings: &AppSettings,
    now: OffsetDateTime,
) -> UsageMetric {
    let percent_suffix = if settings.show_used { "used" } else { "left" };
    let percent = if settings.show_used {
        window.used_percent.clamp(0.0, 100.0)
    } else {
        window.remaining_percent()
    };
    let regen = window
        .next_regen_percent
        .filter(|regen| *regen > 0.0)
        .zip(window.resets_at);
    let (reset_text, detail_text) = match regen {
        Some((regen_percent, resets_at)) => {
            let after_remaining = (window.remaining_percent() + regen_percent).min(100.0);
            let (after, suffix) = if settings.show_used {
                ((100.0 - after_remaining).max(0.0), "used after next regen")
            } else {
                (after_remaining, "after next regen")
            };
            let ticks_to_full = window.used_percent.max(0.0) / regen_percent;
            let full_text = if ticks_to_full <= 0.1 {
                "Near full".to_string()
            } else if ticks_to_full < 1.5 {
                "Full in ~1 regen".to_string()
            } else {
                format!("Full in ~{:.0} regens", ticks_to_full.ceil())
            };
            (
                Some(format!(
                    "Regenerates {}",
                    reset_countdown_description(resets_at, now)
                )),
                Some(format!("{after:.0}% {suffix} · {full_text}")),
            )
        }
        None => (
            reset_line(
                window.resets_at,
                window.reset_description.as_deref(),
                settings.show_absolute_reset,
                now,
            ),
            None,
        ),
    };
    UsageMetric {
        id: id.to_string(),
        title: title.to_string(),
        percent: Some(percent),
        percent_suffix,
        reset_text,
        detail_text,
        status_text: None,
        pace_percent: None,
        pace_deficit: false,
        warning_markers: Vec::new(),
    }
}

/// CodexBar's pace lanes: a session lane on the primary window and a weekly lane on the
/// secondary window, for the providers whose descriptors declare them.
fn apply_pace(
    metric: &mut UsageMetric,
    provider_id: ProviderId,
    lane: &str,
    window: &RateWindow,
    settings: &AppSettings,
    now: OffsetDateTime,
) {
    if metric.detail_text.is_some() || metric.percent.is_none() {
        return;
    }
    let session = match (provider_id, lane) {
        (ProviderId::Codex | ProviderId::Claude, "primary") => true,
        (ProviderId::Codex | ProviderId::Claude | ProviderId::OpenCode, "secondary") => false,
        _ => return,
    };
    let pace = if session {
        if window
            .window_minutes
            .is_some_and(|minutes| minutes > CODEX_SESSION_MINUTES)
            || window.remaining_percent() <= 0.0
        {
            return;
        }
        usage_pace(
            window.used_percent,
            window.window_minutes,
            window.resets_at,
            CODEX_SESSION_MINUTES,
            now,
        )
        .filter(|pace| pace.expected_used_percent >= 3.0)
    } else {
        usage_pace(
            window.used_percent,
            window.window_minutes,
            window.resets_at,
            CODEX_WEEKLY_MINUTES,
            now,
        )
    };
    let Some(pace) = pace else {
        return;
    };
    metric.detail_text = Some(pace_detail_text(&pace, session, now));
    metric.pace_percent = Some(if settings.show_used {
        pace.expected_used_percent
    } else {
        100.0 - pace.expected_used_percent
    });
    metric.pace_deficit = pace.stage.is_deficit();
}

pub(crate) fn usage_metrics(
    provider_id: ProviderId,
    snapshot: &UsageSnapshot,
    settings: &AppSettings,
    now: OffsetDateTime,
) -> Vec<UsageMetric> {
    let mut labels = base_rate_labels(provider_id);
    if provider_id == ProviderId::Factory && snapshot.tertiary.is_some() {
        labels = RateLabels {
            primary: "5-hour",
            secondary: "Weekly",
            tertiary: "Monthly",
        };
    }
    let mut metrics = Vec::new();
    if let Some(window) = snapshot.primary.as_ref() {
        let title = if provider_id == ProviderId::Codex {
            codex_rate_title(window, labels.primary)
        } else {
            labels.primary
        };
        let mut metric = metric_from_window("primary", title, window, settings, now);
        apply_pace(&mut metric, provider_id, "primary", window, settings, now);
        metrics.push(metric);
    }
    if let Some(window) = snapshot.secondary.as_ref() {
        let title = if provider_id == ProviderId::Codex {
            codex_rate_title(window, labels.secondary)
        } else {
            labels.secondary
        };
        let mut metric = metric_from_window("secondary", title, window, settings, now);
        apply_pace(&mut metric, provider_id, "secondary", window, settings, now);
        metrics.push(metric);
    }
    let supports_tertiary = matches!(
        provider_id,
        ProviderId::Claude | ProviderId::Cursor | ProviderId::Gemini | ProviderId::Synthetic
    ) || provider_id == ProviderId::Factory;
    if let Some(window) = snapshot.tertiary.as_ref().filter(|_| supports_tertiary) {
        metrics.push(metric_from_window(
            "tertiary",
            labels.tertiary,
            window,
            settings,
            now,
        ));
    }
    for named in snapshot.extra_rate_windows.iter().flatten() {
        let mut metric = metric_from_window(&named.id, &named.title, &named.window, settings, now);
        if !named.usage_known {
            metric.status_text = Some(match metric.reset_text.take() {
                Some(reset) => format!("Unavailable - {reset}"),
                None => "Unavailable".to_string(),
            });
            metric.percent = None;
            metric.detail_text = None;
        }
        metrics.push(metric);
    }
    metrics
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CreditsPresentation {
    pub(crate) text: String,
    pub(crate) progress_percent: Option<f64>,
    pub(crate) scale_text: Option<String>,
    pub(crate) hint_text: Option<String>,
}

pub(crate) fn credits_presentation(
    credits: &CreditsSnapshot,
    now: OffsetDateTime,
) -> CreditsPresentation {
    match credits.codex_credit_limit.as_ref() {
        Some(limit) => {
            let mut hint_parts = vec![format!("{} used", credits_number(limit.used))];
            // The reference always phrases the credit-limit reset as an absolute date.
            if let Some(reset) = reset_line(limit.resets_at, None, true, now) {
                hint_parts.push(reset.replacen("Resets", "resets", 1));
            }
            CreditsPresentation {
                text: format!("{} left", credits_number(limit.remaining)),
                progress_percent: Some(limit.remaining_percent.clamp(0.0, 100.0)),
                scale_text: Some(format!("of {}", credits_number(limit.limit))),
                hint_text: Some(hint_parts.join(" · ")),
            }
        }
        None => {
            let scale = fallback_credits_scale(credits.remaining);
            CreditsPresentation {
                text: format!("{} left", credits_number(credits.remaining)),
                progress_percent: scale
                    .map(|scale| (credits.remaining / scale * 100.0).clamp(0.0, 100.0)),
                scale_text: scale.map(|scale| format!("{} tokens", token_count_text(scale))),
                hint_text: None,
            }
        }
    }
}

/// CodexBar scales an unlimited balance against the next power of ten.
fn fallback_credits_scale(balance: f64) -> Option<f64> {
    if !balance.is_finite() {
        return None;
    }
    let maximum = balance.max(0.0);
    let exponent = if maximum > 0.0 {
        maximum.log10().floor() + 1.0
    } else {
        0.0
    };
    Some(10f64.powf(exponent))
}

fn token_count_text(value: f64) -> String {
    let magnitude = value.abs();
    let sign = if value < 0.0 { "-" } else { "" };
    let units = [
        (999_500_000.0, 1_000_000_000.0, "B"),
        (999_500.0, 1_000_000.0, "M"),
        (1000.0, 1000.0, "K"),
    ];
    for (threshold, divisor, suffix) in units {
        if magnitude >= threshold {
            let scaled = magnitude / divisor;
            let formatted = if scaled >= 10.0 {
                format!("{scaled:.0}")
            } else {
                let text = format!("{scaled:.1}");
                text.strip_suffix(".0").map(str::to_string).unwrap_or(text)
            };
            return format!("{sign}{formatted}{suffix}");
        }
    }
    format!("{value:.0}")
}

fn currency_prefix(code: &str) -> String {
    match code.trim().to_uppercase().as_str() {
        "USD" => "$".to_string(),
        "" => String::new(),
        other => format!("{other} "),
    }
}

fn cost_lines(cost: &ProviderCostSnapshot) -> (String, Option<f64>) {
    let prefix = currency_prefix(&cost.currency_code);
    if cost.limit > 0.0 {
        let percent = (cost.used / cost.limit * 100.0).clamp(0.0, 100.0);
        (
            format!("{prefix}{:.2} / {prefix}{:.2}", cost.used, cost.limit),
            Some(percent),
        )
    } else {
        (format!("{prefix}{:.2}", cost.used), None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubtitleStyle {
    Info,
    Loading,
    Error,
}

pub(crate) fn card_subtitle(
    usage: Option<&UsageSnapshot>,
    error: Option<&ProviderErrorPayload>,
    refreshing: bool,
    now: OffsetDateTime,
) -> (String, SubtitleStyle) {
    if let Some(error) = error {
        let message = error.message.trim();
        if !message.is_empty() {
            return (message.to_string(), SubtitleStyle::Error);
        }
    }
    if refreshing {
        return ("Refreshing\u{2026}".to_string(), SubtitleStyle::Loading);
    }
    if let Some(usage) = usage {
        return (
            format_updated_string(usage.updated_at, now),
            SubtitleStyle::Info,
        );
    }
    ("Not fetched yet".to_string(), SubtitleStyle::Info)
}

/// Mirrors CodexBar's placeholder rules: a missing snapshot is "No usage yet", and a snapshot
/// without any meters is "Limits not available". Neither case may render as a zero bar.
pub(crate) fn card_placeholder(
    has_snapshot: bool,
    has_content: bool,
    refreshing: bool,
    has_error: bool,
) -> Option<&'static str> {
    if has_snapshot && !has_content && !has_error {
        return Some("Limits not available");
    }
    if !has_snapshot && !has_content && !refreshing && !has_error {
        return Some("No usage yet");
    }
    None
}

fn last_known_usage_text(captured_at: OffsetDateTime, now: OffsetDateTime) -> String {
    let relative = format_updated_string(captured_at, now);
    let relative = relative.strip_prefix("Updated ").unwrap_or(&relative);
    format!("Showing last-known usage captured {relative}.")
}

fn account_email(
    payload: Option<&ProviderPayload>,
    usage: Option<&UsageSnapshot>,
) -> Option<String> {
    let identity = usage.and_then(|usage| usage.identity.as_ref());
    identity
        .and_then(|identity| identity.account_email.as_deref())
        .or_else(|| payload.and_then(|payload| payload.account.as_deref()))
        .or_else(|| identity.and_then(|identity| identity.account_organization.as_deref()))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn plan_text(usage: Option<&UsageSnapshot>) -> Option<String> {
    let method = usage?.identity.as_ref()?.login_method.as_deref()?.trim();
    if method.is_empty() {
        return None;
    }
    let mut characters = method.chars();
    let first = characters.next()?;
    Some(first.to_uppercase().chain(characters).collect())
}

fn text(content: impl Into<SharedString>, font_size: f32, color: Hsla) -> gpui::Div {
    div()
        .text_size(px(font_size))
        .text_color(color)
        .child(content.into())
}

fn menu_separator(cx: &App) -> AnyElement {
    div()
        .py(px(5.0))
        .px(px(16.0))
        .child(div().h(px(1.0)).bg(separator_color(cx)))
        .into_any_element()
}

fn card_divider(cx: &App) -> AnyElement {
    div().h(px(1.0)).bg(separator_color(cx)).into_any_element()
}

pub(crate) fn render_usage_bar(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    percent: f64,
    tint: Hsla,
    cx: &App,
) -> AnyElement {
    render_marked_usage_bar(id, label, percent, tint, None, false, &[], cx)
}

/// Mirrors CodexBar's UsageProgressBar: quota-warning markers punch a gap with a slim neutral
/// stripe, and the pace tip punches a gap with a green (reserve) or red (deficit) stripe.
#[allow(clippy::too_many_arguments)]
fn render_marked_usage_bar(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    percent: f64,
    tint: Hsla,
    pace_percent: Option<f64>,
    pace_deficit: bool,
    warning_markers: &[f64],
    cx: &App,
) -> AnyElement {
    let clamped = percent.clamp(0.0, 100.0);
    let fraction = (clamped / 100.0) as f32;
    let punch = menu_surface(cx);
    let warning_stripe = cx.theme().foreground.opacity(0.75);
    let marker = |percent: f64, punch_width: f32, stripe_width: f32, stripe: Hsla| {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .left(gpui::relative((percent.clamp(0.0, 100.0) / 100.0) as f32))
            .w(px(0.0))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(px(-punch_width / 2.0))
                    .w(px(punch_width))
                    .flex()
                    .justify_center()
                    .bg(punch)
                    .child(div().h_full().w(px(stripe_width)).bg(stripe)),
            )
    };
    let pace_stripe: Hsla = if pace_deficit {
        rgb(0xFF453A).into()
    } else {
        rgb(0x32D74B).into()
    };
    div()
        .id(gpui::ElementId::Name(id.into()))
        .role(Role::ProgressIndicator)
        .aria_label(label)
        .aria_numeric_value(clamped)
        .aria_min_numeric_value(0.0)
        .aria_max_numeric_value(100.0)
        .relative()
        .w_full()
        .h(px(BAR_HEIGHT))
        .rounded_full()
        .overflow_hidden()
        .bg(progress_track(cx))
        .child(
            div()
                .h_full()
                .w(gpui::relative(fraction))
                .rounded_full()
                .bg(tint),
        )
        .children(
            warning_markers
                .iter()
                .filter(|percent| **percent > 0.0 && **percent < 100.0)
                .map(|percent| marker(*percent, 5.0, 1.0, warning_stripe)),
        )
        .children(pace_percent.map(|percent| marker(percent, 6.0, 2.0, pace_stripe)))
        .into_any_element()
}

pub(crate) fn render_metric_row(
    id_prefix: &str,
    metric: &UsageMetric,
    tint: Hsla,
    cx: &App,
) -> AnyElement {
    let secondary = secondary_text(cx);
    let body = div()
        .text_size(px(BODY_SIZE))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().foreground)
        .whitespace_nowrap();
    if let Some(status) = metric.status_text.as_ref() {
        return div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(body.child(metric.title.clone()))
            .child(text(status.clone(), FOOTNOTE_SIZE, secondary).truncate())
            .into_any_element();
    }
    let header = div()
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(8.0))
        .child(body.flex_none().child(metric.title_line()))
        .when_some(metric.reset_text.clone(), |this, reset| {
            this.child(
                text(reset, FOOTNOTE_SIZE, secondary)
                    .min_w_0()
                    .text_right()
                    .truncate(),
            )
        });
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(header)
        .when_some(metric.percent, |this, percent| {
            this.child(render_marked_usage_bar(
                format!("{id_prefix}-{}-bar", metric.id),
                metric.title_line(),
                percent,
                tint,
                metric.pace_percent,
                metric.pace_deficit,
                &metric.warning_markers,
                cx,
            ))
        })
        .when_some(metric.detail_text.clone(), |this, detail| {
            this.child(text(detail, FOOTNOTE_SIZE, secondary).line_clamp(2))
        })
        .into_any_element()
}

fn render_credits(
    id_prefix: &str,
    presentation: &CreditsPresentation,
    tint: Hsla,
    cx: &App,
) -> AnyElement {
    let secondary = secondary_text(cx);
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(text("Credits", BODY_SIZE, cx.theme().foreground).font_weight(FontWeight::MEDIUM))
        .when_some(presentation.progress_percent, |this, percent| {
            this.child(render_usage_bar(
                format!("{id_prefix}-credits-bar"),
                format!("Credits {}", presentation.text),
                percent,
                tint,
                cx,
            ))
        })
        .child(
            div()
                .flex()
                .justify_between()
                .child(text(
                    presentation.text.clone(),
                    FOOTNOTE_SIZE,
                    cx.theme().foreground,
                ))
                .when_some(presentation.scale_text.clone(), |this, scale| {
                    this.child(text(scale, FOOTNOTE_SIZE, secondary))
                }),
        )
        .when_some(presentation.hint_text.clone(), |this, hint| {
            this.child(text(hint, FOOTNOTE_SIZE, secondary).line_clamp(4))
        })
        .into_any_element()
}

fn render_cost(id_prefix: &str, cost: &ProviderCostSnapshot, tint: Hsla, cx: &App) -> AnyElement {
    let (line, percent) = cost_lines(cost);
    let title = match cost.period.as_deref().map(str::trim) {
        Some(period) if !period.is_empty() => format!("Cost · {period}"),
        _ => "Cost".to_string(),
    };
    let title_label = title.clone();
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(text(title, BODY_SIZE, cx.theme().foreground).font_weight(FontWeight::MEDIUM))
        .when_some(percent, |this, percent| {
            this.child(render_usage_bar(
                format!("{id_prefix}-cost-bar"),
                format!("{title_label} {line}"),
                percent,
                tint,
                cx,
            ))
        })
        .child(text(line, FOOTNOTE_SIZE, cx.theme().foreground))
        .into_any_element()
}

fn render_copy_button(
    provider_id: ProviderId,
    message: String,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let copied = window.use_keyed_state(
        SharedString::from(format!("copy-error-{provider_id}")),
        cx,
        |_window, _cx| false,
    );
    let did_copy = *copied.read(cx);
    let plate = hover_plate(cx);
    let icon = if did_copy {
        IconName::Check
    } else {
        IconName::Copy
    };
    div()
        .id(SharedString::from(format!(
            "copy-error-button-{provider_id}"
        )))
        .flex_none()
        .size(px(18.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.0))
        .role(Role::Button)
        .aria_label(if did_copy { "Copied" } else { "Copy error" })
        .cursor_pointer()
        .text_color(secondary_text(cx))
        .hover(move |style| style.bg(plate))
        .child(Icon::new(icon).size(px(11.0)))
        .on_click(move |_event, _window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(message.clone()));
            copied.update(cx, |state, cx| {
                *state = true;
                cx.notify();
            });
            let copied = copied.clone();
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(900))
                    .await;
                copied.update(cx, |state, cx| {
                    *state = false;
                    cx.notify();
                })
            })
            .detach();
        })
        .into_any_element()
}

/// The remaining-percent alert threshold, resolved the same way `alerts.rs` resolves it.
fn warning_threshold(provider: &ProviderState, settings: &AppSettings) -> f64 {
    let sanitize = |value: f64, fallback: f64| {
        if value.is_finite() {
            value.clamp(0.0, 100.0)
        } else {
            fallback
        }
    };
    let global = sanitize(
        settings.alert_threshold_percent,
        AppSettings::default().alert_threshold_percent,
    );
    sanitize(
        provider.config.alert_threshold_percent.unwrap_or(global),
        global,
    )
}

/// CodexBar lists Codex limit reset credits from the ChatGPT dashboard. No provider in
/// `agent_stats_core` reports them yet, so the section says so instead of showing a count.
fn render_reset_credits_unavailable(cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            text("Limit Reset Credits", BODY_SIZE, cx.theme().foreground)
                .font_weight(FontWeight::MEDIUM),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_color(secondary_text(cx))
                .child(Icon::new(IconName::Clock).size(px(11.0)))
                .child(
                    text(
                        "Agent Stats does not read these yet",
                        FOOTNOTE_SIZE,
                        secondary_text(cx),
                    )
                    .truncate(),
                ),
        )
        .into_any_element()
}

fn render_detail_section(
    section: &agent_stats_core::models::ProviderDetailSection,
    tint: Hsla,
    cx: &App,
) -> AnyElement {
    use agent_stats_core::models::ProviderDetailSeverity;
    let secondary = secondary_text(cx);
    let rows = section.rows.iter().map(|row| {
        let value_color = match row.severity {
            Some(ProviderDetailSeverity::Critical) => error_color(cx),
            Some(ProviderDetailSeverity::Warning) => rgb(0xFF9F0A).into(),
            Some(ProviderDetailSeverity::Normal) | None => cx.theme().foreground,
        };
        let progress = row
            .progress
            .as_ref()
            .filter(|progress| progress.total > 0.0)
            .map(|progress| (progress.used / progress.total * 100.0).clamp(0.0, 100.0));
        div()
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(HEADER_COLUMN_SPACING))
                    .child(
                        text(row.label.clone(), SUBHEADLINE_SIZE, secondary)
                            .min_w_0()
                            .truncate(),
                    )
                    .child(
                        text(row.value.clone(), SUBHEADLINE_SIZE, value_color)
                            .font_weight(FontWeight::SEMIBOLD)
                            .flex_none(),
                    ),
            )
            .when_some(row.secondary_value.clone(), |this, value| {
                this.child(
                    text(value, SUBHEADLINE_SIZE, secondary)
                        .text_right()
                        .truncate(),
                )
            })
            .when_some(progress, |this, percent| {
                this.child(render_usage_bar(
                    format!("detail-{}-bar", row.id.as_deref().unwrap_or(&row.label)),
                    row.label.clone(),
                    percent,
                    tint,
                    cx,
                ))
            })
    });
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .when_some(section.title.clone(), |this, title| {
            this.child(
                text(title.to_uppercase(), SUBHEADLINE_SIZE, secondary)
                    .font_weight(FontWeight::SEMIBOLD),
            )
        })
        .children(rows)
        .into_any_element()
}

/// CodexBar renders credits and cost as their own menu sections below the card, so the popover
/// places these between menu separators.
pub(crate) fn render_card_extras(
    provider: &ProviderState,
    now: OffsetDateTime,
    cx: &App,
) -> Vec<AnyElement> {
    let provider_id = provider.config.id;
    let id_prefix = format!("card-{provider_id}");
    let payload = provider.payload.as_ref();
    let usage = payload.and_then(|payload| payload.usage.as_ref());
    let retained = payload.is_some_and(|payload| payload.error.is_some()) && usage.is_some();
    let tint = if retained {
        stale_progress_color(cx)
    } else {
        provider_brand_color(provider_id, cx)
    };
    let mut extras = Vec::new();
    if let Some(credits) = payload.and_then(|payload| payload.credits.as_ref()) {
        let presentation = credits_presentation(credits, now);
        extras.push(
            div()
                .px(px(CARD_HORIZONTAL_PADDING))
                .py(px(CARD_VERTICAL_PADDING))
                .child(render_credits(&id_prefix, &presentation, tint, cx))
                .into_any_element(),
        );
    }
    if let Some(cost) = usage.and_then(|usage| usage.provider_cost.as_ref()) {
        extras.push(
            div()
                .px(px(CARD_HORIZONTAL_PADDING))
                .py(px(CARD_VERTICAL_PADDING))
                .child(render_cost(&id_prefix, cost, tint, cx))
                .into_any_element(),
        );
    }
    extras
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CardLayout {
    Full,
    /// CodexBar's detailed Overview row: header plus quota rows, without section dividers or
    /// credit and cost sections.
    OverviewRow,
}

pub(crate) fn render_usage_card(
    provider: &ProviderState,
    settings: &AppSettings,
    refreshing: bool,
    now: OffsetDateTime,
    layout: CardLayout,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let provider_id = provider.config.id;
    let id_prefix = match layout {
        CardLayout::Full => format!("card-{provider_id}"),
        CardLayout::OverviewRow => format!("overview-{provider_id}"),
    };
    let payload = provider.payload.as_ref();
    let usage = payload.and_then(|payload| payload.usage.as_ref());
    let error = payload.and_then(|payload| payload.error.as_ref());
    let (subtitle, subtitle_style) = card_subtitle(usage, error, refreshing, now);
    let email = account_email(payload, usage);
    let plan = plan_text(usage);
    let secondary = secondary_text(cx);
    let retained = error.is_some() && usage.is_some();
    let tint = if retained {
        stale_progress_color(cx)
    } else {
        provider_brand_color(provider_id, cx)
    };

    let title_row = div()
        .flex()
        .items_baseline()
        .justify_between()
        .gap(px(HEADER_COLUMN_SPACING))
        .child(
            text(
                provider.metadata.display_name,
                BODY_SIZE,
                cx.theme().foreground,
            )
            .font_weight(FontWeight::SEMIBOLD)
            .flex_none(),
        )
        .when_some(email, |this, email| {
            this.child(
                text(email, SUBHEADLINE_SIZE, secondary)
                    .min_w_0()
                    .truncate(),
            )
        });

    let subtitle_color = match subtitle_style {
        SubtitleStyle::Error => error_color(cx),
        SubtitleStyle::Info | SubtitleStyle::Loading => secondary,
    };
    let copy_button = (subtitle_style == SubtitleStyle::Error)
        .then(|| render_copy_button(provider_id, subtitle.clone(), window, cx));
    let subtitle_row = div()
        .flex()
        .when(subtitle_style == SubtitleStyle::Error, |this| {
            this.items_start()
        })
        .when(subtitle_style != SubtitleStyle::Error, |this| {
            this.items_baseline()
        })
        .justify_between()
        .gap(px(HEADER_COLUMN_SPACING))
        .child(
            text(subtitle, FOOTNOTE_SIZE, subtitle_color)
                .min_w_0()
                .flex_1()
                .when(subtitle_style == SubtitleStyle::Error, |this| {
                    this.line_clamp(3)
                })
                .when(subtitle_style != SubtitleStyle::Error, |this| {
                    this.truncate()
                }),
        )
        .when_some(copy_button, |this, button| this.child(button))
        .when_some(plan, |this, plan| {
            this.child(text(plan, FOOTNOTE_SIZE, secondary).flex_none())
        });

    let stale_row = retained
        .then(|| usage.map(|usage| last_known_usage_text(usage.updated_at, now)))
        .flatten();
    let header = div()
        .flex()
        .flex_col()
        .gap(px(HEADER_LINE_SPACING))
        .child(title_row)
        .child(subtitle_row)
        .when_some(stale_row, |this, stale| {
            this.child(text(stale, FOOTNOTE_SIZE, secondary).truncate())
        });

    let threshold = warning_threshold(provider, settings);
    let metrics: Vec<UsageMetric> = usage
        .map(|usage| usage_metrics(provider_id, usage, settings, now))
        .unwrap_or_default()
        .into_iter()
        .map(|mut metric| {
            // CodexBar draws quota warnings only on the session and weekly lanes.
            if matches!(metric.id.as_str(), "primary" | "secondary") {
                let marker = if settings.show_used {
                    100.0 - threshold
                } else {
                    threshold
                };
                metric.warning_markers = vec![marker];
            }
            metric
        })
        .collect();

    let mut sections: Vec<AnyElement> = Vec::new();
    if !metrics.is_empty() {
        sections.push(
            div()
                .flex()
                .flex_col()
                .gap(px(METRIC_SPACING))
                .children(
                    metrics
                        .iter()
                        .map(|metric| render_metric_row(&id_prefix, metric, tint, cx)),
                )
                .into_any_element(),
        );
    }
    if layout == CardLayout::Full {
        if provider_id == ProviderId::Codex && usage.is_some() {
            if !sections.is_empty() {
                sections.push(card_divider(cx));
            }
            sections.push(render_reset_credits_unavailable(cx));
        }
        for section in usage
            .map(|usage| usage.details.as_slice())
            .unwrap_or_default()
        {
            if section.rows.is_empty() {
                continue;
            }
            sections.push(render_detail_section(section, tint, cx));
        }
    }
    if let Some(placeholder) = card_placeholder(
        usage.is_some(),
        !sections.is_empty(),
        refreshing,
        error.is_some(),
    ) {
        sections.push(text(placeholder, SUBHEADLINE_SIZE, secondary).into_any_element());
    }
    let has_details = !sections.is_empty();

    div()
        .w_full()
        .px(px(CARD_HORIZONTAL_PADDING))
        .py(px(CARD_VERTICAL_PADDING))
        .flex()
        .flex_col()
        .child(header)
        .when(has_details, |this| {
            let separator = match layout {
                CardLayout::Full => div().pt(px(6.0)).pb(px(10.0)).child(card_divider(cx)),
                CardLayout::OverviewRow => div().h(px(10.0)),
            };
            this.child(separator).child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(METRIC_SPACING))
                    .children(sections),
            )
        })
        .into_any_element()
}

fn switcher_remaining_percent(provider: &ProviderState) -> Option<f64> {
    let usage = provider.payload.as_ref()?.usage.as_ref()?;
    usage
        .secondary
        .as_ref()
        .or(usage.primary.as_ref())
        .map(RateWindow::remaining_percent)
}

/// CodexBar caps the merged Overview at six providers.
const OVERVIEW_PROVIDER_LIMIT: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwitcherSelection {
    Overview,
    Provider(ProviderId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FlyoutKind {
    PlanUsage,
    Cost,
}

#[derive(Default)]
struct PopoverNavigation {
    overview_selected: bool,
    highlighted_row: Option<usize>,
    /// The flyout row whose submenu is open. Kept apart from the highlight because the pointer
    /// leaves the row when it moves into the flyout window.
    open_flyout: Option<usize>,
    activation: Option<gpui::Subscription>,
    /// Row bounds from the last paint, in window coordinates, used to anchor flyouts.
    row_bounds: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<usize, Bounds<Pixels>>>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum MenuCommand {
    SelectProvider(ProviderId),
    SwitchAccount,
    OpenUrl(String),
    Refresh,
    Settings,
    About,
    Quit,
    OpenFlyout(FlyoutKind),
}

#[derive(Clone)]
struct MenuEntry {
    id: SharedString,
    icon: Option<IconName>,
    label: SharedString,
    enabled: bool,
    command: MenuCommand,
    shortcut: Option<&'static str>,
}

impl MenuEntry {
    fn new(
        id: &'static str,
        icon: Option<IconName>,
        label: impl Into<SharedString>,
        command: MenuCommand,
    ) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            enabled: true,
            command,
            shortcut: None,
        }
    }

    fn flyout(&self) -> Option<FlyoutKind> {
        match self.command {
            MenuCommand::OpenFlyout(kind) => Some(kind),
            _ => None,
        }
    }
}

#[cfg(target_os = "macos")]
const SHORTCUTS: [&str; 3] = ["\u{2318}R", "\u{2318},", "\u{2318}Q"];
#[cfg(not(target_os = "macos"))]
const SHORTCUTS: [&str; 3] = ["Ctrl+R", "Ctrl+,", "Ctrl+Q"];

pub(crate) fn switcher_segments(provider_ids: &[ProviderId]) -> Vec<SwitcherSelection> {
    let mut segments = Vec::with_capacity(provider_ids.len() + 1);
    if provider_ids.len() > 1 {
        segments.push(SwitcherSelection::Overview);
    }
    segments.extend(
        provider_ids
            .iter()
            .copied()
            .map(SwitcherSelection::Provider),
    );
    segments
}

/// Moves the keyboard highlight to the next enabled row, wrapping like NSMenu.
pub(crate) fn next_enabled_row(
    enabled: &[bool],
    current: Option<usize>,
    forward: bool,
) -> Option<usize> {
    let count = enabled.len();
    if count == 0 {
        return None;
    }
    let mut index = match (current, forward) {
        (Some(index), _) => index,
        (None, true) => count - 1,
        (None, false) => 0,
    };
    for _ in 0..count {
        index = if forward {
            (index + 1) % count
        } else {
            (index + count - 1) % count
        };
        if enabled.get(index).copied().unwrap_or(false) {
            return Some(index);
        }
    }
    None
}

fn perform_menu_command(
    command: &MenuCommand,
    navigation: &Entity<PopoverNavigation>,
    app: &mut AgentStatsApp,
    cx: &mut Context<AgentStatsApp>,
) {
    match command {
        MenuCommand::SelectProvider(provider_id) => {
            app.preview_active_provider = Some(*provider_id);
            navigation.update(cx, |navigation, _cx| {
                navigation.overview_selected = false;
                navigation.highlighted_row = None;
                navigation.open_flyout = None;
            });
            close_flyout(cx);
            note_selection_changed(cx);
            cx.notify();
        }
        MenuCommand::SwitchAccount => {
            super::open_or_create_settings_window(cx);
            super::close_preview_window(cx);
        }
        MenuCommand::OpenUrl(url) => {
            cx.open_url(url);
            super::close_preview_window(cx);
        }
        MenuCommand::Refresh => {
            if !app.refreshing {
                app.refresh_now(cx);
            }
        }
        MenuCommand::Settings => {
            super::open_or_create_settings_window(cx);
            super::close_preview_window(cx);
        }
        MenuCommand::About => super::show_about(cx),
        MenuCommand::Quit => cx.quit(),
        // Flyouts need the window to anchor against, so the row and key handlers open them.
        MenuCommand::OpenFlyout(_) => {}
    }
}

pub(crate) const FLYOUT_WIDTH: f32 = 310.0;
const FLYOUT_PADDING_X: f32 = 16.0;
const FLYOUT_PADDING_Y: f32 = 10.0;
const PLAN_CHART_HEIGHT: f32 = 130.0;
const PLAN_BAR_WIDTH: f32 = 6.0;
const SEGMENTED_HEIGHT: f32 = 24.0;

struct OpenFlyoutWindow {
    handle: gpui::AnyWindowHandle,
    provider_id: ProviderId,
    kind: FlyoutKind,
    pointer_inside: bool,
}

/// The flyout is its own popup window because a transparent gutter beside the menu is not
/// possible: the popup panel paints its whole frame.
#[derive(Default)]
struct FlyoutRegistry(Option<OpenFlyoutWindow>);
impl gpui::Global for FlyoutRegistry {}

pub(crate) fn close_flyout(cx: &mut App) {
    let Some(open) = cx.default_global::<FlyoutRegistry>().0.take() else {
        return;
    };
    if let Err(error) = open
        .handle
        .update(cx, |_root, window, _cx| window.remove_window())
    {
        log::debug!("flyout window already closed: {error}");
    }
}

fn flyout_window_is_active(cx: &mut App) -> bool {
    let Some(handle) = cx
        .default_global::<FlyoutRegistry>()
        .0
        .as_ref()
        .map(|open| open.handle)
    else {
        return false;
    };
    handle
        .update(cx, |_root, window, _cx| window.is_window_active())
        .unwrap_or(false)
}

/// A click in the flyout takes key status from the menu, but the flyout panel itself does not
/// report as active while the app is in the background. So a click under the pointer-tracked
/// flyout hands key status back to the menu, which keeps later outside clicks detectable.
fn dismiss_menus_unless_one_is_active(cx: &mut App) {
    cx.spawn(async move |cx| {
        // AppKit deactivates one panel before it activates the next; read the settled state.
        cx.background_executor()
            .timer(std::time::Duration::from_millis(120))
            .await;
        cx.update(|cx| {
            let pointer_in_flyout = cx
                .default_global::<FlyoutRegistry>()
                .0
                .as_ref()
                .is_some_and(|open| open.pointer_inside);
            if pointer_in_flyout {
                super::activate_preview_window(cx);
            } else if !flyout_window_is_active(cx) && !super::preview_window_is_active(cx) {
                close_flyout(cx);
                super::close_preview_window(cx);
            }
        })
    })
    .detach();
}

fn hide_flyout(navigation: &Entity<PopoverNavigation>, cx: &mut Context<AgentStatsApp>) {
    navigation.update(cx, |navigation, cx| {
        navigation.open_flyout = None;
        cx.notify();
    });
    close_flyout(cx);
}

fn flyout_origin(
    menu: Bounds<Pixels>,
    row: Option<Bounds<Pixels>>,
    height: f32,
    display: Option<Bounds<Pixels>>,
) -> gpui::Point<Pixels> {
    let width = px(FLYOUT_WIDTH);
    let row_top = row.map(|row| row.origin.y).unwrap_or(px(0.0));
    let mut x = menu.origin.x - width;
    let mut y = menu.origin.y + row_top - px(MENU_VERTICAL_INSET);
    if let Some(display) = display {
        // NSMenu opens a submenu on the other side when it would leave the screen.
        if x < display.origin.x {
            x = menu.origin.x + menu.size.width;
        }
        let bottom = display.origin.y + display.size.height;
        if y + px(height) > bottom {
            y = bottom - px(height);
        }
        if y < display.origin.y {
            y = display.origin.y;
        }
    }
    gpui::point(x, y)
}

fn open_flyout(
    app: &mut AgentStatsApp,
    kind: FlyoutKind,
    index: usize,
    navigation: &Entity<PopoverNavigation>,
    window: &mut Window,
    cx: &mut Context<AgentStatsApp>,
) {
    let Some(provider) = app
        .preview_active_provider
        .and_then(|id| {
            app.providers
                .iter()
                .find(|provider| provider.config.id == id)
        })
        .cloned()
    else {
        return;
    };
    navigation.update(cx, |navigation, cx| {
        navigation.open_flyout = Some(index);
        navigation.highlighted_row = Some(index);
        cx.notify();
    });
    let already_open = cx
        .default_global::<FlyoutRegistry>()
        .0
        .as_ref()
        .is_some_and(|open| open.provider_id == provider.config.id && open.kind == kind);
    if already_open {
        return;
    }
    let row = navigation.read(cx).row_bounds.borrow().get(&index).copied();
    let menu = window.bounds();
    let display = window.display(cx).map(|display| display.visible_bounds());
    let settings = app.settings.clone();
    let now = OffsetDateTime::now_utc();
    cx.defer(move |cx| {
        close_flyout(cx);
        let view_state = FlyoutView::state(kind, &provider, &settings, now, cx);
        let height = view_state.height();
        let origin = flyout_origin(menu, row, height, display);
        let bounds = Bounds::new(origin, size(px(FLYOUT_WIDTH), px(height)));
        let options = gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            titlebar: None,
            focus: false,
            show: true,
            kind: gpui::WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: gpui::WindowBackgroundAppearance::Opaque,
            app_id: Some(super::APP_ID.to_string()),
            window_decorations: Some(gpui::WindowDecorations::Client),
            ..Default::default()
        };
        let provider_id = provider.config.id;
        let opened = cx.open_window(options, move |window, cx| {
            install_appearance_sync(window, cx);
            let view = cx.new(|cx| FlyoutView::new(view_state, window, cx));
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        });
        match opened {
            Ok(handle) => {
                cx.set_global(FlyoutRegistry(Some(OpenFlyoutWindow {
                    handle: handle.into(),
                    provider_id,
                    kind,
                    pointer_inside: false,
                })));
            }
            Err(error) => log::error!("Failed to open the {kind:?} flyout: {error}"),
        }
    });
}

struct LaneOption {
    lane: super::history::PlanUsageLane,
    title: String,
}

enum PlanUsageLoad {
    Loading,
    Loaded(Vec<super::history::PlanUsageSeries>),
    Failed(String),
}

pub(crate) struct FlyoutView {
    kind: FlyoutKind,
    provider_id: ProviderId,
    tint: Hsla,
    lanes: Vec<LaneOption>,
    plan_usage: PlanUsageLoad,
    selected_lane: Option<super::history::PlanUsageLane>,
    hovered_point: Option<usize>,
    _load: Option<gpui::Task<()>>,
    _activation: Option<gpui::Subscription>,
}

impl FlyoutView {
    fn state(
        kind: FlyoutKind,
        provider: &ProviderState,
        settings: &AppSettings,
        now: OffsetDateTime,
        cx: &App,
    ) -> Self {
        use super::history::PlanUsageLane;
        let usage = provider
            .payload
            .as_ref()
            .and_then(|payload| payload.usage.as_ref());
        let lanes = usage
            .map(|usage| usage_metrics(provider.config.id, usage, settings, now))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|metric| {
                let lane = match metric.id.as_str() {
                    "primary" => PlanUsageLane::Primary,
                    "secondary" => PlanUsageLane::Secondary,
                    "tertiary" => PlanUsageLane::Tertiary,
                    _ => return None,
                };
                Some(LaneOption {
                    lane,
                    title: metric.title,
                })
            })
            .collect();
        Self {
            kind,
            provider_id: provider.config.id,
            tint: provider_brand_color(provider.config.id, cx),
            lanes,
            plan_usage: PlanUsageLoad::Loading,
            selected_lane: None,
            hovered_point: None,
            _load: None,
            _activation: None,
        }
    }

    /// Flyout heights are fixed per layout so the window never resizes after it opens; resizing an
    /// AppKit window keeps its bottom edge, which would move the flyout away from its row.
    fn height(&self) -> f32 {
        match self.kind {
            FlyoutKind::PlanUsage => {
                let segmented = if self.lanes.len() > 1 {
                    SEGMENTED_HEIGHT + 10.0
                } else {
                    0.0
                };
                FLYOUT_PADDING_Y * 2.0 + segmented + PLAN_CHART_HEIGHT + 10.0 + 18.0 + 10.0 + 16.0
            }
            FlyoutKind::Cost => FLYOUT_PADDING_Y * 2.0 + 104.0,
        }
    }

    fn new(mut state: Self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A click outside both the menu and the flyout dismisses them together, like NSMenu.
        state._activation = Some(cx.observe_window_activation(window, |_view, window, cx| {
            if !window.is_window_active() {
                dismiss_menus_unless_one_is_active(cx);
            }
        }));
        if state.kind == FlyoutKind::PlanUsage {
            let provider_key = state.provider_id.to_string();
            let now = OffsetDateTime::now_utc();
            let load =
                cx.background_spawn(
                    async move { super::history::load_plan_usage(&provider_key, now) },
                );
            state._load = Some(cx.spawn_in(window, async move |this, cx| {
                let result = load.await;
                if let Err(error) = this.update(cx, |view, cx| {
                    view.plan_usage = match result {
                        Ok(series) => PlanUsageLoad::Loaded(series),
                        Err(error) => PlanUsageLoad::Failed(format!("{error:#}")),
                    };
                    cx.notify();
                }) {
                    log::debug!("flyout closed before history loaded: {error}");
                }
            }));
        } else {
            state.plan_usage = PlanUsageLoad::Loaded(Vec::new());
        }
        state
    }
}

/// Port of CodexBar's proportional axis-label selection: up to four labels, scaled by how much of
/// the 30-slot chart is filled, dropping a trailing label that would crowd the right edge.
fn plan_axis_indexes(point_count: usize) -> Vec<usize> {
    use super::history::PLAN_USAGE_MAX_POINTS;
    const MAX_LABELS: usize = 4;
    if point_count == 0 {
        return Vec::new();
    }
    let occupied = point_count as f64 / PLAN_USAGE_MAX_POINTS as f64;
    let proportional = (MAX_LABELS as f64 * occupied).ceil() as usize;
    let budget = MAX_LABELS.min(proportional).min(point_count).max(1);
    if budget == 1 {
        return vec![0];
    }
    let step = (point_count - 1) as f64 / (budget - 1) as f64;
    let mut indexes: Vec<usize> = Vec::new();
    for position in 0..budget {
        let index = (position as f64 * step).round() as usize;
        if !indexes.contains(&index) {
            indexes.push(index);
        }
    }
    let cutoff = (point_count as f64 * 0.8).floor() as usize;
    if indexes.len() > 1 && indexes.last().is_some_and(|last| *last >= cutoff) {
        indexes.pop();
    }
    if point_count == PLAN_USAGE_MAX_POINTS && !indexes.contains(&(point_count - 1)) {
        indexes.push(point_count - 1);
    }
    indexes
}

fn plan_detail_line(point: Option<&super::history::PlanUsagePoint>) -> String {
    let Some(point) = point else {
        return "-".to_string();
    };
    let date = super::tray_format::month_day_time(point.date);
    if !point.observed {
        return format!("{date}: -");
    }
    let used = point.used_percent.clamp(0.0, 100.0);
    let rounded = (used * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{date}: {rounded:.0}% used")
    } else {
        format!("{date}: {rounded:.1}% used")
    }
}

impl FlyoutView {
    fn render_segmented(
        &self,
        selected: super::history::PlanUsageLane,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected_background = if cx.theme().is_dark() {
            cx.theme().foreground.opacity(0.32)
        } else {
            gpui::white()
        };
        div()
            .id("plan-usage-lanes")
            .role(Role::TabList)
            .aria_label("Plan usage window")
            .h(px(SEGMENTED_HEIGHT))
            .flex()
            .p(px(1.0))
            .rounded(px(6.0))
            .bg(progress_track(cx))
            .children(self.lanes.iter().map(|option| {
                let lane = option.lane;
                let is_selected = lane == selected;
                div()
                    .id(SharedString::from(format!("plan-lane-{lane:?}")))
                    .role(Role::Tab)
                    .aria_label(option.title.clone())
                    .aria_selected(is_selected)
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(5.0))
                    .cursor_pointer()
                    .text_size(px(BODY_SIZE))
                    .text_color(cx.theme().foreground)
                    .when(is_selected, |this| this.bg(selected_background))
                    .child(option.title.clone())
                    .on_click(cx.listener(move |view, _event, _window, cx| {
                        view.selected_lane = Some(lane);
                        view.hovered_point = None;
                        cx.notify();
                    }))
            }))
            .into_any_element()
    }

    fn render_plan_usage(&mut self, cx: &mut Context<Self>) -> AnyElement {
        use super::history::PLAN_USAGE_MAX_POINTS;
        let secondary = secondary_text(cx);
        let selected = self
            .selected_lane
            .filter(|lane| self.lanes.iter().any(|option| option.lane == *lane))
            .or_else(|| match &self.plan_usage {
                PlanUsageLoad::Loaded(series) => series
                    .iter()
                    .map(|series| series.lane)
                    .find(|lane| self.lanes.iter().any(|option| option.lane == *lane)),
                _ => None,
            })
            .or_else(|| self.lanes.first().map(|option| option.lane));
        let mut column = div().flex().flex_col().gap(px(10.0));
        if let Some(selected) = selected
            && self.lanes.len() > 1
        {
            column = column.child(self.render_segmented(selected, cx));
        }
        let empty_height = PLAN_CHART_HEIGHT + 10.0 + 18.0 + 10.0 + 16.0;
        let centered = |message: String, color: Hsla| {
            div()
                .h(px(empty_height))
                .flex()
                .items_center()
                .justify_center()
                .text_center()
                .child(text(message, SUBHEADLINE_SIZE, color))
                .into_any_element()
        };
        let series = match &self.plan_usage {
            PlanUsageLoad::Loading => {
                return column
                    .child(centered("Loading history\u{2026}".to_string(), secondary))
                    .into_any_element();
            }
            PlanUsageLoad::Failed(error) => {
                return column
                    .child(centered(
                        format!("History unavailable: {error}"),
                        error_color(cx),
                    ))
                    .into_any_element();
            }
            PlanUsageLoad::Loaded(series) => series,
        };
        let title = selected.and_then(|lane| {
            self.lanes
                .iter()
                .find(|option| option.lane == lane)
                .map(|option| option.title.to_lowercase())
        });
        let points = selected
            .and_then(|lane| series.iter().find(|series| series.lane == lane))
            .map(|series| series.points.clone())
            .unwrap_or_default();
        if points.is_empty() {
            let message = match title {
                Some(title) => format!("No {title} utilization data yet."),
                None => "No utilization data yet.".to_string(),
            };
            return column
                .child(centered(message, secondary))
                .into_any_element();
        }
        let plot_width = FLYOUT_WIDTH - FLYOUT_PADDING_X * 2.0;
        let slot_width = plot_width / PLAN_USAGE_MAX_POINTS as f32;
        let track = progress_track(cx);
        let rule = tertiary_text(cx);
        let tint = self.tint;
        let hovered = self.hovered_point.filter(|index| *index < points.len());
        let bars = (0..PLAN_USAGE_MAX_POINTS).map(|index| {
            let point = points.get(index);
            div()
                .id(("plan-bar", index))
                .relative()
                .w(px(slot_width))
                .h_full()
                .flex()
                .justify_center()
                .when_some(point, |this, point| {
                    let fraction = (point.used_percent.clamp(0.0, 100.0) / 100.0) as f32;
                    this.child(
                        div()
                            .w(px(PLAN_BAR_WIDTH))
                            .h_full()
                            .flex()
                            .flex_col()
                            .justify_end()
                            .bg(track)
                            .child(div().w_full().h(gpui::relative(fraction)).bg(tint)),
                    )
                    .on_hover(cx.listener(
                        move |view, hovered: &bool, _window, cx| {
                            if *hovered && view.hovered_point != Some(index) {
                                view.hovered_point = Some(index);
                                cx.notify();
                            }
                        },
                    ))
                })
                .when(hovered == Some(index), |this| {
                    this.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(slot_width / 2.0 - 0.5))
                            .w(px(1.0))
                            .bg(rule),
                    )
                })
        });
        let label_width = 48.0;
        let labels = plan_axis_indexes(points.len())
            .into_iter()
            .filter_map(|index| {
                let point = points.get(index)?;
                let center = slot_width * (index as f32 + 0.5);
                let left = (center - label_width / 2.0).clamp(0.0, plot_width - label_width);
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(left))
                        .w(px(label_width))
                        .text_center()
                        .child(text(
                            super::tray_format::short_month_day(point.date),
                            SUBHEADLINE_SIZE,
                            secondary,
                        )),
                )
            });
        let detail = plan_detail_line(
            hovered
                .and_then(|index| points.get(index))
                .or(points.last()),
        );
        let observed = points.iter().filter(|point| point.observed).count();
        column
            .child(
                div()
                    .id("plan-usage-chart")
                    .role(Role::Image)
                    .aria_label("Plan utilization chart")
                    .aria_description(format!("{observed} utilization samples"))
                    .h(px(PLAN_CHART_HEIGHT))
                    .flex()
                    .on_hover(cx.listener(|view, hovered: &bool, _window, cx| {
                        if !*hovered && view.hovered_point.is_some() {
                            view.hovered_point = None;
                            cx.notify();
                        }
                    }))
                    .children(bars),
            )
            .child(div().relative().h(px(18.0)).children(labels))
            .child(
                text(detail, SUBHEADLINE_SIZE, secondary)
                    .h(px(16.0))
                    .truncate(),
            )
            .into_any_element()
    }
}

/// CodexBar fills this flyout from a local token-cost scanner; `agent_stats_core` has none yet.
fn render_cost_unavailable(provider_id: ProviderId, cx: &App) -> AnyElement {
    let source = match provider_id {
        ProviderId::Claude => "Claude Code",
        _ => "Codex",
    };
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            text("Cost history unavailable", BODY_SIZE, cx.theme().foreground)
                .font_weight(FontWeight::MEDIUM),
        )
        .child(text(
            format!(
                "Daily token and cost charts come from scanning local {source} session logs. \
                 Agent Stats does not scan them yet, so there is no token or cost data to show."
            ),
            SUBHEADLINE_SIZE,
            secondary_text(cx),
        ))
        .into_any_element()
}

impl Render for FlyoutView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match self.kind {
            FlyoutKind::PlanUsage => self.render_plan_usage(cx),
            FlyoutKind::Cost => render_cost_unavailable(self.provider_id, cx),
        };
        div()
            .id("flyout")
            .role(Role::Menu)
            .aria_label(match self.kind {
                FlyoutKind::PlanUsage => "Plan Usage",
                FlyoutKind::Cost => "Cost",
            })
            .size_full()
            .bg(menu_surface(cx))
            .text_color(cx.theme().foreground)
            .px(px(FLYOUT_PADDING_X))
            .py(px(FLYOUT_PADDING_Y))
            .on_hover(|hovered: &bool, _window, cx| {
                if let Some(open) = cx.default_global::<FlyoutRegistry>().0.as_mut() {
                    open.pointer_inside = *hovered;
                }
            })
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "escape" | "left") {
                    cx.default_global::<FlyoutRegistry>().0 = None;
                    window.remove_window();
                }
            })
            .child(content)
    }
}

fn render_provider_switcher(
    providers: &[&ProviderState],
    selection: SwitcherSelection,
    navigation: &Entity<PopoverNavigation>,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let provider_ids: Vec<ProviderId> = providers
        .iter()
        .map(|provider| provider.config.id)
        .collect();
    let segments = switcher_segments(&provider_ids);
    let count = segments.len().max(1);
    // The reference lays four or more segments out as a fixed four-column grid of icon-over-label
    // cells, with the last row left-aligned. Three or fewer share one row of inline segments.
    let stacked = count > 3;
    let per_row = if stacked { SWITCHER_COLUMNS } else { count };
    let button_height = if stacked { 39.0 } else { 30.0 };
    let accent = macos_accent(cx);
    let unselected_text = secondary_text(cx);
    let hover = hover_plate(cx);
    let track = progress_track(cx);
    let segment_count = segments.len();

    let rows: Vec<AnyElement> = segments
        .chunks(per_row)
        .enumerate()
        .map(|(row_index, row)| {
            div()
                .flex()
                .gap(px(SWITCHER_CELL_GAP))
                .children(row.iter().enumerate().map(|(column, segment)| {
                    let position = row_index * per_row + column;
                    let selected = *segment == selection;
                    let foreground = if selected {
                        gpui::white()
                    } else {
                        unselected_text
                    };
                    let (element_id, title, icon): (SharedString, SharedString, AnyElement) =
                        match segment {
                            SwitcherSelection::Overview => (
                                "switcher-overview".into(),
                                "Overview".into(),
                                div()
                                    .flex_none()
                                    .text_color(foreground)
                                    .child(Icon::new(IconName::LayoutGrid).size(px(15.0)))
                                    .into_any_element(),
                            ),
                            SwitcherSelection::Provider(provider_id) => (
                                format!("switcher-{provider_id}").into(),
                                provider_id.display_name().into(),
                                svg()
                                    .flex_none()
                                    .size(px(15.0))
                                    .path(provider_icon_path(*provider_id))
                                    .text_color(foreground)
                                    .into_any_element(),
                            ),
                        };
                    let label = div()
                        .min_w_0()
                        .truncate()
                        .text_color(foreground)
                        .text_size(px(if stacked { 10.0 } else { 11.0 }))
                        .child(title.clone());
                    let content = if stacked {
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .child(icon)
                            .child(label)
                    } else {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(1.0))
                            .child(icon)
                            .child(label)
                    };
                    let indicator = match segment {
                        SwitcherSelection::Provider(provider_id) => providers
                            .iter()
                            .find(|provider| provider.config.id == *provider_id)
                            .and_then(|provider| switcher_remaining_percent(provider))
                            .map(|remaining| {
                                let fraction = (remaining / 100.0).clamp(0.0, 1.0) as f32;
                                div()
                                    .absolute()
                                    .bottom(px(2.0))
                                    .left(px(8.0))
                                    .right(px(8.0))
                                    .h(px(2.0))
                                    .rounded_full()
                                    .bg(track)
                                    .child(
                                        div()
                                            .h_full()
                                            .w(gpui::relative(fraction))
                                            .rounded_full()
                                            .bg(provider_brand_color(*provider_id, cx)),
                                    )
                            }),
                        SwitcherSelection::Overview => None,
                    };
                    let segment = *segment;
                    let navigation = navigation.clone();
                    div()
                        .id(gpui::ElementId::Name(element_id))
                        .role(Role::Tab)
                        .aria_label(title)
                        .aria_selected(selected)
                        .aria_position_in_set(position + 1)
                        .aria_size_of_set(segment_count)
                        .relative()
                        .when(stacked, |this| this.flex_none().w(px(SWITCHER_CELL_WIDTH)))
                        .when(!stacked, |this| this.flex_1())
                        .min_w_0()
                        .h(px(button_height))
                        .px(px(if stacked { 4.0 } else { 7.0 }))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(6.0))
                        .cursor_pointer()
                        .when(selected, |this| this.bg(accent))
                        .when(!selected, |this| this.hover(move |style| style.bg(hover)))
                        .child(content)
                        .children(indicator)
                        .on_click(cx.listener(move |app, _event, _window, cx| {
                            select_segment(segment, &navigation, app, cx);
                        }))
                }))
                .into_any_element()
        })
        .collect();

    div()
        .id("provider-switcher")
        .role(Role::TabList)
        .aria_label("Providers")
        .px(px(SWITCHER_PADDING))
        .pt(px(4.0))
        .pb(px(4.0))
        .flex()
        .flex_col()
        .gap(px(if stacked { 4.0 } else { 2.0 }))
        .children(rows)
        .into_any_element()
}

fn select_segment(
    segment: SwitcherSelection,
    navigation: &Entity<PopoverNavigation>,
    app: &mut AgentStatsApp,
    cx: &mut Context<AgentStatsApp>,
) {
    navigation.update(cx, |navigation, _cx| {
        navigation.overview_selected = segment == SwitcherSelection::Overview;
        navigation.highlighted_row = None;
        navigation.open_flyout = None;
    });
    close_flyout(cx);
    note_selection_changed(cx);
    if let SwitcherSelection::Provider(provider_id) = segment {
        app.preview_active_provider = Some(provider_id);
    }
    cx.notify();
}

fn render_menu_row(
    entry: &MenuEntry,
    index: usize,
    highlighted: bool,
    navigation: &Entity<PopoverNavigation>,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let flyout = entry.flyout();
    let flyout_open = flyout.is_some()
        && navigation.read(cx).open_flyout == Some(index)
        && cx.default_global::<FlyoutRegistry>().0.is_some();
    let highlighted = highlighted || flyout_open;
    let accent = menu_highlight(cx);
    let foreground = if !entry.enabled {
        cx.theme().muted_foreground
    } else if highlighted {
        gpui::white()
    } else {
        cx.theme().foreground
    };
    let trailing_color = if highlighted && entry.enabled {
        gpui::white().opacity(0.75)
    } else {
        tertiary_text(cx)
    };
    let hover_navigation = navigation.clone();
    let click_navigation = navigation.clone();
    let command = entry.command.clone();
    let enabled = entry.enabled;
    let row_bounds = navigation.read(cx).row_bounds.clone();
    div()
        .id(gpui::ElementId::Name(entry.id.clone()))
        .role(Role::MenuItem)
        .aria_label(entry.label.clone())
        .when(!enabled, |this| this.aria_description("Unavailable"))
        .when(flyout.is_some(), |this| this.aria_expanded(flyout_open))
        .when(highlighted, |this| this.aria_active_descendant())
        .relative()
        .mx(px(5.0))
        .h(px(MENU_ROW_HEIGHT))
        .px(px(9.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .rounded(px(5.0))
        .text_size(px(MENU_ROW_TEXT_SIZE))
        .text_color(foreground)
        .when(highlighted && enabled, |this| this.bg(accent))
        .when(enabled, |this| this.cursor_pointer())
        .on_hover(cx.listener(move |app, hovered: &bool, window, cx| {
            let previous_flyout = hover_navigation
                .read(cx)
                .open_flyout
                .filter(|_| cx.default_global::<FlyoutRegistry>().0.is_some());
            hover_navigation.update(cx, |navigation, cx| {
                if *hovered {
                    navigation.highlighted_row = Some(index);
                } else if navigation.highlighted_row == Some(index) {
                    navigation.highlighted_row = None;
                }
                cx.notify();
            });
            if !*hovered {
                return;
            }
            // NSMenu opens a submenu on hover and closes it when another row is hovered.
            match flyout {
                Some(kind) if previous_flyout != Some(index) => {
                    open_flyout(app, kind, index, &hover_navigation, window, cx);
                }
                Some(_) => {}
                None if previous_flyout.is_some() => {
                    hide_flyout(&hover_navigation, cx);
                }
                None => {}
            }
        }))
        .when(enabled, |this| {
            this.on_click(cx.listener(move |app, _event, window, cx| match command {
                MenuCommand::OpenFlyout(kind) => {
                    open_flyout(app, kind, index, &click_navigation, window, cx);
                }
                _ => perform_menu_command(&command, &click_navigation, app, cx),
            }))
        })
        .child(
            gpui::canvas(
                move |bounds, _window, _cx| {
                    row_bounds.borrow_mut().insert(index, bounds);
                },
                |_bounds, _state, _window, _cx| {},
            )
            .absolute()
            .size_full(),
        )
        .when(entry.icon.is_some() || flyout.is_none(), |this| {
            this.child(
                div()
                    .flex_none()
                    .w(px(16.0))
                    .flex()
                    .justify_center()
                    .when_some(entry.icon, |this, icon| {
                        this.child(Icon::new(icon).size(px(14.0)))
                    }),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(entry.label.clone()),
        )
        .when_some(entry.shortcut, |this, shortcut| {
            this.child(
                div()
                    .flex_none()
                    .text_size(px(MENU_ROW_TEXT_SIZE))
                    .text_color(trailing_color)
                    .child(shortcut),
            )
        })
        .when(flyout.is_some(), |this| {
            this.child(
                div()
                    .flex_none()
                    .text_color(if highlighted {
                        gpui::white()
                    } else {
                        cx.theme().foreground
                    })
                    .child(Icon::new(IconName::ChevronRight).size(px(14.0))),
            )
        })
        .into_any_element()
}

fn render_overview_row(
    provider: &ProviderState,
    navigation_state: (&Entity<PopoverNavigation>, usize, bool),
    settings: &AppSettings,
    refreshing: bool,
    now: OffsetDateTime,
    window: &mut Window,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let (navigation, index, highlighted) = navigation_state;
    let provider_id = provider.config.id;
    let card = render_usage_card(
        provider,
        settings,
        refreshing,
        now,
        CardLayout::OverviewRow,
        window,
        cx,
    );
    let plate = hover_plate(cx);
    let hover_navigation = navigation.clone();
    let click_navigation = navigation.clone();
    div()
        .id(SharedString::from(format!("overview-row-{provider_id}")))
        .role(Role::MenuItem)
        .aria_label(format!("Show {} details", provider.metadata.display_name))
        .when(highlighted, |this| this.aria_active_descendant())
        .mx(px(5.0))
        .rounded(px(5.0))
        .cursor_pointer()
        .when(highlighted, |this| this.bg(plate))
        .on_hover(move |hovered, _window, cx| {
            hover_navigation.update(cx, |navigation, cx| {
                if *hovered {
                    navigation.highlighted_row = Some(index);
                } else if navigation.highlighted_row == Some(index) {
                    navigation.highlighted_row = None;
                }
                cx.notify();
            });
        })
        .on_click(cx.listener(move |app, _event, _window, cx| {
            perform_menu_command(
                &MenuCommand::SelectProvider(provider_id),
                &click_navigation,
                app,
                cx,
            );
        }))
        .child(div().mx(px(-5.0)).child(card))
        .into_any_element()
}

pub(crate) fn status_line(
    payload: Option<&ProviderPayload>,
    now: OffsetDateTime,
) -> Option<String> {
    let status = payload?.status.as_ref()?;
    if status.indicator == ProviderStatusIndicator::None {
        return None;
    }
    let label = status
        .description
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match status.indicator {
            ProviderStatusIndicator::Minor => "Partial outage".to_string(),
            ProviderStatusIndicator::Major => "Major outage".to_string(),
            ProviderStatusIndicator::Critical => "Critical issue".to_string(),
            ProviderStatusIndicator::Maintenance => "Maintenance".to_string(),
            ProviderStatusIndicator::None | ProviderStatusIndicator::Unknown => {
                "Status unknown".to_string()
            }
        });
    match status.updated_at {
        Some(updated) => Some(format!(
            "{label} \u{2014} {}",
            format_updated_string(updated, now)
        )),
        None => Some(label),
    }
}

fn provider_is_enabled(provider: &ProviderState) -> bool {
    provider
        .config
        .enabled
        .unwrap_or(provider.metadata.default_enabled)
}

fn provider_menu_entries(provider: &ProviderState) -> Vec<MenuEntry> {
    let provider_id = provider.config.id;
    let payload = provider.payload.as_ref();
    let mut entries = Vec::new();
    if provider_settings_spec(provider_id).is_visible() {
        let has_account =
            account_email(payload, payload.and_then(|payload| payload.usage.as_ref())).is_some();
        let (label, icon) = if has_account {
            ("Switch Account...", IconName::Key)
        } else {
            ("Add Account...", IconName::Plus)
        };
        entries.push(MenuEntry::new(
            "preview-switch-account",
            Some(icon),
            label,
            MenuCommand::SwitchAccount,
        ));
    }
    if let Some(url) = provider_dashboard_url(provider_id) {
        entries.push(MenuEntry::new(
            "preview-dashboard",
            Some(IconName::ChartLine),
            "Usage Dashboard",
            MenuCommand::OpenUrl(url.to_string()),
        ));
    }
    let status_url = payload
        .and_then(|payload| payload.status.as_ref())
        .map(|status| status.url.clone())
        .or_else(|| provider_status_url(provider_id).map(str::to_string));
    if let Some(url) = status_url {
        entries.push(MenuEntry::new(
            "preview-status",
            Some(IconName::Activity),
            "Status Page",
            MenuCommand::OpenUrl(url),
        ));
    }
    entries
}

/// CodexBar opens the dashboard's purchase link, or the Codex dashboard when none was scraped.
fn buy_credits_entry(provider: &ProviderState) -> Option<MenuEntry> {
    let payload = provider.payload.as_ref()?;
    if provider.config.id != ProviderId::Codex || payload.credits.is_none() {
        return None;
    }
    let url = payload
        .openai_dashboard
        .as_ref()
        .and_then(|dashboard| dashboard.credits_purchase_url.clone())
        .filter(|url| url.starts_with("https://"))
        .or_else(|| provider_dashboard_url(ProviderId::Codex).map(str::to_string))?;
    Some(MenuEntry::new(
        "preview-buy-credits",
        Some(IconName::CirclePlus),
        "Buy Credits...",
        MenuCommand::OpenUrl(url),
    ))
}

/// Plan Usage follows any provider with rate windows. Cost is offered for the providers whose
/// token cost CodexBar scans locally.
fn flyout_entries(provider: &ProviderState) -> Vec<MenuEntry> {
    let usage = provider
        .payload
        .as_ref()
        .and_then(|payload| payload.usage.as_ref());
    let mut entries = Vec::new();
    let has_windows = usage.is_some_and(|usage| {
        usage.primary.is_some() || usage.secondary.is_some() || usage.tertiary.is_some()
    });
    if has_windows {
        entries.push(MenuEntry::new(
            "preview-plan-usage",
            None,
            "Plan Usage",
            MenuCommand::OpenFlyout(FlyoutKind::PlanUsage),
        ));
    }
    if usage.is_some() && matches!(provider.config.id, ProviderId::Codex | ProviderId::Claude) {
        entries.push(MenuEntry::new(
            "preview-cost",
            None,
            "Cost",
            MenuCommand::OpenFlyout(FlyoutKind::Cost),
        ));
    }
    entries
}

fn meta_menu_entries(refreshing: bool) -> Vec<MenuEntry> {
    let [refresh_shortcut, settings_shortcut, quit_shortcut] = SHORTCUTS;
    let mut refresh = MenuEntry::new(
        "preview-refresh",
        Some(IconName::RefreshCw),
        "Refresh",
        MenuCommand::Refresh,
    );
    refresh.enabled = !refreshing;
    refresh.shortcut = Some(refresh_shortcut);
    let mut settings = MenuEntry::new(
        "preview-settings",
        Some(IconName::Settings),
        "Settings...",
        MenuCommand::Settings,
    );
    settings.shortcut = Some(settings_shortcut);
    let mut quit = MenuEntry::new(
        "preview-quit",
        Some(IconName::SquareX),
        "Quit",
        MenuCommand::Quit,
    );
    quit.shortcut = Some(quit_shortcut);
    vec![
        refresh,
        settings,
        MenuEntry::new(
            "preview-about",
            Some(IconName::Info),
            format!("About {APP_TITLE}"),
            MenuCommand::About,
        ),
        quit,
    ]
}

pub(crate) fn render_preview(
    app: &mut AgentStatsApp,
    window: &mut Window,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let now = OffsetDateTime::now_utc();
    if let Some(handle) = app.preview_focus_handle.as_ref()
        && !handle.contains_focused(window, cx)
    {
        handle.focus(window, cx);
    }
    if app.preview_focus_subscription.is_none()
        && let Some(handle) = app.preview_focus_handle.as_ref().cloned()
    {
        app.preview_focus_subscription =
            Some(window.on_focus_out(&handle, cx, |_event, _window, cx| {
                dismiss_menus_unless_one_is_active(cx);
            }));
    }
    let navigation = window.use_keyed_state("popover-navigation", cx, |_window, _cx| {
        PopoverNavigation::default()
    });
    if navigation.read(cx).activation.is_none() {
        // A click outside both the menu and its flyout dismisses them together, like NSMenu.
        let subscription = cx.observe_window_activation(window, |_app, window, cx| {
            if !window.is_window_active() {
                dismiss_menus_unless_one_is_active(cx);
            }
        });
        navigation.update(cx, |navigation, _cx| {
            navigation.activation = Some(subscription)
        });
    }

    let providers: Vec<ProviderState> = app
        .providers
        .iter()
        .filter(|provider| provider_is_enabled(provider))
        .cloned()
        .collect();
    let provider_refs: Vec<&ProviderState> = providers.iter().collect();
    let provider_ids: Vec<ProviderId> = providers
        .iter()
        .map(|provider| provider.config.id)
        .collect();
    let active_provider = app
        .preview_active_provider
        .filter(|id| provider_ids.contains(id))
        .or_else(|| provider_ids.first().copied());
    if active_provider != app.preview_active_provider {
        app.preview_active_provider = active_provider;
    }
    let includes_overview = provider_ids.len() > 1;
    let overview_selected = includes_overview && navigation.read(cx).overview_selected;
    let selection = match (overview_selected, active_provider) {
        (true, _) => Some(SwitcherSelection::Overview),
        (false, Some(provider_id)) => Some(SwitcherSelection::Provider(provider_id)),
        (false, None) => None,
    };
    // Overview keeps the actions of the last selected provider, as the reference does.
    let selected =
        active_provider.and_then(|id| providers.iter().find(|provider| provider.config.id == id));
    let card_selected = selected.filter(|_| !overview_selected);

    let overview_providers: Vec<&ProviderState> = if overview_selected {
        providers.iter().take(OVERVIEW_PROVIDER_LIMIT).collect()
    } else {
        Vec::new()
    };
    // Rows are grouped the way CodexBar's menu groups them; each group is drawn between separators.
    let mut entries: Vec<MenuEntry> = Vec::new();
    for provider in &overview_providers {
        entries.push(MenuEntry {
            id: format!("overview-row-{}", provider.config.id).into(),
            icon: None,
            label: provider.metadata.display_name.into(),
            enabled: true,
            command: MenuCommand::SelectProvider(provider.config.id),
            shortcut: None,
        });
    }
    let buy_credits_index = card_selected.and_then(buy_credits_entry).map(|entry| {
        entries.push(entry);
        entries.len() - 1
    });
    let flyout_start = entries.len();
    entries.extend(card_selected.map(flyout_entries).unwrap_or_default());
    let provider_entry_start = entries.len();
    entries.extend(selected.map(provider_menu_entries).unwrap_or_default());
    let meta_entry_start = entries.len();
    entries.extend(meta_menu_entries(app.refreshing));

    let highlighted = navigation
        .read(cx)
        .highlighted_row
        .filter(|index| *index < entries.len());
    let render_rows = |range: std::ops::Range<usize>,
                       entries: &[MenuEntry],
                       cx: &mut Context<AgentStatsApp>|
     -> Vec<AnyElement> {
        range
            .filter_map(|index| {
                let entry = entries.get(index)?;
                Some(render_menu_row(
                    entry,
                    index,
                    highlighted == Some(index),
                    &navigation,
                    cx,
                ))
            })
            .collect()
    };

    let mut sections: Vec<AnyElement> = Vec::new();
    if let Some(error) = app.error.as_ref() {
        sections.push(
            div()
                .px(px(CARD_HORIZONTAL_PADDING))
                .py(px(CARD_VERTICAL_PADDING))
                .child(text(
                    format!("Refresh failed: {error}"),
                    BODY_SIZE,
                    cx.theme().danger,
                ))
                .into_any_element(),
        );
    }
    if let Some(selection) = selection {
        if includes_overview {
            sections.push(render_provider_switcher(
                &provider_refs,
                selection,
                &navigation,
                cx,
            ));
            sections.push(menu_separator(cx));
        }
        match selection {
            SwitcherSelection::Overview => {
                for (index, provider) in overview_providers.iter().enumerate() {
                    if index > 0 {
                        sections.push(menu_separator(cx));
                    }
                    sections.push(render_overview_row(
                        provider,
                        (&navigation, index, highlighted == Some(index)),
                        &app.settings,
                        app.is_provider_refreshing(provider.config.id),
                        now,
                        window,
                        cx,
                    ));
                }
            }
            SwitcherSelection::Provider(_) => {
                if let Some(provider) = card_selected {
                    sections.push(render_usage_card(
                        provider,
                        &app.settings,
                        app.is_provider_refreshing(provider.config.id),
                        now,
                        CardLayout::Full,
                        window,
                        cx,
                    ));
                    for (position, extra) in render_card_extras(provider, now, cx)
                        .into_iter()
                        .enumerate()
                    {
                        sections.push(menu_separator(cx));
                        sections.push(extra);
                        if position == 0
                            && let Some(index) = buy_credits_index
                        {
                            sections.extend(render_rows(index..index + 1, &entries, cx));
                        }
                    }
                }
            }
        }
    } else {
        sections.push(
            div()
                .px(px(CARD_HORIZONTAL_PADDING))
                .py(px(CARD_VERTICAL_PADDING))
                .child(text("No usage configured.", BODY_SIZE, secondary_text(cx)))
                .into_any_element(),
        );
    }

    let flyout_rows = render_rows(flyout_start..provider_entry_start, &entries, cx);
    if !flyout_rows.is_empty() {
        sections.push(menu_separator(cx));
        sections.push(
            div()
                .flex()
                .flex_col()
                .children(flyout_rows)
                .into_any_element(),
        );
    }
    let mut action_rows = render_rows(provider_entry_start..meta_entry_start, &entries, cx);
    if let Some(line) = selected.and_then(|provider| status_line(provider.payload.as_ref(), now)) {
        action_rows.push(
            div()
                .h(px(MENU_ROW_HEIGHT))
                .px(px(14.0))
                .flex()
                .items_center()
                .child(text(line, BODY_SIZE, secondary_text(cx)).truncate())
                .into_any_element(),
        );
    }
    if !action_rows.is_empty() {
        sections.push(menu_separator(cx));
        sections.push(
            div()
                .flex()
                .flex_col()
                .children(action_rows)
                .into_any_element(),
        );
    }
    sections.push(menu_separator(cx));
    let meta_rows = render_rows(meta_entry_start..entries.len(), &entries, cx);
    sections.push(
        div()
            .flex()
            .flex_col()
            .children(meta_rows)
            .into_any_element(),
    );

    let segments: Vec<SwitcherSelection> = if includes_overview {
        switcher_segments(&provider_ids)
    } else {
        Vec::new()
    };
    let enabled_rows: Vec<bool> = entries.iter().map(|entry| entry.enabled).collect();
    let commands: Vec<MenuCommand> = entries.iter().map(|entry| entry.command.clone()).collect();
    let key_navigation = navigation.clone();
    let panel = div()
        .w_full()
        .flex()
        .flex_col()
        .py(px(MENU_VERTICAL_INSET))
        .on_children_prepainted(|bounds, window, cx| {
            update_preview_window_height(bounds, window, cx);
        })
        .children(sections);

    let container = div()
        .id("usage-popover")
        .role(Role::Menu)
        .aria_label(format!("{APP_TITLE} usage"))
        .size_full()
        .on_key_down(cx.listener(move |app, event: &KeyDownEvent, window, cx| {
            let current_row = key_navigation.read(cx).highlighted_row;
            let current_flyout =
                current_row
                    .and_then(|row| commands.get(row))
                    .and_then(|command| match command {
                        MenuCommand::OpenFlyout(kind) => Some(*kind),
                        _ => None,
                    });
            match event.keystroke.key.as_str() {
                "escape" => {
                    close_flyout(cx);
                    window.remove_window();
                }
                "up" | "down" => {
                    let forward = event.keystroke.key == "down";
                    let next = next_enabled_row(&enabled_rows, current_row, forward);
                    let flyout_was_open = key_navigation.read(cx).open_flyout.is_some();
                    key_navigation.update(cx, |navigation, _cx| {
                        navigation.highlighted_row = next;
                    });
                    if flyout_was_open {
                        hide_flyout(&key_navigation, cx);
                    }
                    cx.notify();
                }
                "enter" | "space" => {
                    if let Some(row) = current_row
                        && enabled_rows.get(row).copied().unwrap_or(false)
                        && let Some(command) = commands.get(row)
                    {
                        match current_flyout {
                            Some(kind) => open_flyout(app, kind, row, &key_navigation, window, cx),
                            None => perform_menu_command(command, &key_navigation, app, cx),
                        }
                    }
                }
                // On a submenu row the arrows open and close the flyout, as in NSMenu; elsewhere
                // they move between provider segments.
                "right" if current_flyout.is_some() => {
                    if let (Some(row), Some(kind)) = (current_row, current_flyout) {
                        open_flyout(app, kind, row, &key_navigation, window, cx);
                    }
                }
                "left" if key_navigation.read(cx).open_flyout.is_some() => {
                    hide_flyout(&key_navigation, cx);
                }
                "left" | "right" => {
                    if segments.is_empty() {
                        return;
                    }
                    let current = if key_navigation.read(cx).overview_selected {
                        Some(SwitcherSelection::Overview)
                    } else {
                        app.preview_active_provider.map(SwitcherSelection::Provider)
                    };
                    let position = current
                        .and_then(|current| segments.iter().position(|segment| *segment == current))
                        .unwrap_or(0);
                    let count = segments.len();
                    let next = if event.keystroke.key == "right" {
                        (position + 1) % count
                    } else {
                        (position + count - 1) % count
                    };
                    if let Some(segment) = segments.get(next).copied() {
                        select_segment(segment, &key_navigation, app, cx);
                    }
                }
                _ => {}
            }
        }))
        .child(
            div()
                .id("preview-scroll")
                .size_full()
                .overflow_y_scroll()
                .bg(menu_surface(cx))
                .text_color(cx.theme().popover_foreground)
                .child(panel),
        );

    match app.preview_focus_handle.as_ref() {
        Some(handle) => container.track_focus(handle).into_any_element(),
        None => container.into_any_element(),
    }
}

/// The last measured menu height. A new popover opens at this height, and stays hidden until its
/// first measurement, so it never appears at one size and then jumps to another.
#[derive(Default)]
struct PreviewHeightCache {
    last: Option<f32>,
    pending_reveal: Option<gpui::AnyWindowHandle>,
    /// A new popover opens on its default provider, so heights measured after the user switched
    /// tabs would seed the next open with the wrong size.
    selection_changed: bool,
}

fn note_selection_changed(cx: &mut App) {
    cx.default_global::<PreviewHeightCache>().selection_changed = true;
}
impl gpui::Global for PreviewHeightCache {}

/// Height used when the popover has never been measured in this run.
const FIRST_OPEN_HEIGHT: f32 = 520.0;

pub(crate) fn reveal_after_measure(handle: gpui::AnyWindowHandle, cx: &mut App) {
    cx.default_global::<PreviewHeightCache>().pending_reveal = Some(handle);
}

pub(crate) fn initial_preview_height(cx: &mut App) -> f32 {
    let cache = cx.default_global::<PreviewHeightCache>();
    cache.selection_changed = false;
    cache.last.unwrap_or(FIRST_OPEN_HEIGHT)
}

fn update_preview_window_height(
    children_bounds: Vec<Bounds<Pixels>>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(top) = children_bounds
        .iter()
        .map(|bounds| f32::from(bounds.origin.y))
        .reduce(f32::min)
    else {
        return;
    };
    let bottom = children_bounds
        .iter()
        .map(|bounds| f32::from(bounds.origin.y + bounds.size.height))
        .fold(top, f32::max);
    let desired_height = (bottom - top) + MENU_VERTICAL_INSET * 2.0;
    let max_height = window
        .display(cx)
        .map(|display| f32::from(display.visible_bounds().size.height) - 40.0)
        .unwrap_or(800.0);
    let clamped_height = desired_height.clamp(120.0, max_height.max(120.0));
    let cache = cx.default_global::<PreviewHeightCache>();
    if !cache.selection_changed {
        cache.last = Some(clamped_height);
    }
    let current_height = f32::from(window.bounds().size.height);
    if (current_height - clamped_height).abs() > 1.0 {
        let width = window.bounds().size.width;
        window.resize(size(width, px(clamped_height)));
    }
    let cache = cx.default_global::<PreviewHeightCache>();
    if cache.pending_reveal == Some(window.window_handle()) {
        cache.pending_reveal = None;
        // macOS queues resize before activation. The Linux backend defers X11 mapping
        // and Wayland buffer presentation until the measured geometry is ready.
        window.activate_window();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        SubtitleStyle, SwitcherSelection, card_placeholder, card_subtitle, credits_presentation,
        next_enabled_row, plan_axis_indexes, plan_detail_line, switcher_segments, usage_metrics,
    };
    use crate::settings::AppSettings;
    use agent_stats_core::models::{
        CodexCreditLimitSnapshot, CreditsSnapshot, NamedRateWindow, ProviderErrorPayload,
        RateWindow, UsageSnapshot,
    };
    use agent_stats_core::provider_metadata::ProviderId;
    use time::{Duration, OffsetDateTime};

    fn now() -> OffsetDateTime {
        OffsetDateTime::from_unix_timestamp(1_000_000).unwrap_or(OffsetDateTime::UNIX_EPOCH)
    }

    fn window(used: f64, minutes: Option<i64>, resets_in: Option<Duration>) -> RateWindow {
        RateWindow {
            next_regen_percent: None,
            used_percent: used,
            window_minutes: minutes,
            resets_at: resets_in.map(|offset| now() + offset),
            reset_description: None,
        }
    }

    fn snapshot() -> UsageSnapshot {
        UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            extra_rate_windows: None,
            primary: None,
            secondary: None,
            tertiary: None,
            provider_cost: None,
            updated_at: now(),
            identity: None,
        }
    }

    fn settings() -> AppSettings {
        AppSettings {
            show_used: false,
            show_absolute_reset: false,
            ..AppSettings::default()
        }
    }

    #[test]
    fn codex_titles_follow_window_length_and_reset_uses_days() {
        let mut usage = snapshot();
        usage.primary = Some(window(25.0, Some(300), Some(Duration::minutes(90))));
        usage.secondary = Some(window(60.0, Some(30 * 24 * 60), Some(Duration::hours(26))));
        let metrics = usage_metrics(ProviderId::Codex, &usage, &settings(), now());
        assert_eq!(metrics[0].title_line(), "Session 75% left");
        assert_eq!(metrics[0].reset_text.as_deref(), Some("Resets in 1h 30m"));
        assert_eq!(metrics[1].title_line(), "Monthly 40% left");
        assert_eq!(metrics[1].reset_text.as_deref(), Some("Resets in 1d 2h"));
    }

    #[test]
    fn unknown_extra_window_has_no_bar() {
        let mut usage = snapshot();
        usage.extra_rate_windows = Some(vec![NamedRateWindow {
            id: "extra".to_string(),
            title: "Extra usage".to_string(),
            window: window(0.0, None, None),
            usage_known: false,
        }]);
        let metrics = usage_metrics(ProviderId::Claude, &usage, &settings(), now());
        assert_eq!(metrics[0].percent, None);
        assert_eq!(metrics[0].status_text.as_deref(), Some("Unavailable"));
    }

    #[test]
    fn regen_window_shows_regeneration_detail() {
        let mut usage = snapshot();
        let mut regen = window(40.0, None, Some(Duration::minutes(11)));
        regen.next_regen_percent = Some(20.0);
        usage.primary = Some(regen);
        let metrics = usage_metrics(ProviderId::Synthetic, &usage, &settings(), now());
        assert_eq!(metrics[0].reset_text.as_deref(), Some("Regenerates in 11m"));
        assert_eq!(
            metrics[0].detail_text.as_deref(),
            Some("80% after next regen · Full in ~2 regens")
        );
    }

    #[test]
    fn codex_credit_limit_drives_credits_bar() {
        let credits = CreditsSnapshot {
            codex_credit_limit: Some(CodexCreditLimitSnapshot {
                title: "Monthly credit limit".to_string(),
                used: 250.0,
                limit: 1000.0,
                remaining: 750.0,
                remaining_percent: 75.0,
                resets_at: None,
                updated_at: now(),
            }),
            remaining: 750.0,
            events: Vec::new(),
            updated_at: now(),
        };
        let presentation = credits_presentation(&credits, now());
        assert_eq!(presentation.progress_percent, Some(75.0));
        assert_eq!(presentation.scale_text.as_deref(), Some("of 1000"));
        assert_eq!(presentation.text, "750 left");
        assert_eq!(presentation.hint_text.as_deref(), Some("250 used"));

        let unlimited = CreditsSnapshot {
            codex_credit_limit: None,
            remaining: 41_345.0,
            events: Vec::new(),
            updated_at: now(),
        };
        let presentation = credits_presentation(&unlimited, now());
        assert_eq!(presentation.scale_text.as_deref(), Some("100K tokens"));
        assert_eq!(presentation.text, "41345 left");
    }

    #[test]
    fn overview_tab_leads_only_when_several_providers() {
        assert_eq!(
            switcher_segments(&[ProviderId::Codex]),
            vec![SwitcherSelection::Provider(ProviderId::Codex)]
        );
        assert_eq!(
            switcher_segments(&[ProviderId::Codex, ProviderId::Claude]),
            vec![
                SwitcherSelection::Overview,
                SwitcherSelection::Provider(ProviderId::Codex),
                SwitcherSelection::Provider(ProviderId::Claude),
            ]
        );
    }

    #[test]
    fn keyboard_highlight_skips_disabled_rows_and_wraps() {
        let enabled = [false, true, true, false];
        assert_eq!(next_enabled_row(&enabled, None, true), Some(1));
        assert_eq!(next_enabled_row(&enabled, Some(2), true), Some(1));
        assert_eq!(next_enabled_row(&enabled, None, false), Some(2));
        assert_eq!(next_enabled_row(&enabled, Some(1), false), Some(2));
        assert_eq!(next_enabled_row(&[false, false], None, true), None);
    }

    #[test]
    fn absent_data_uses_reference_placeholders() {
        assert_eq!(
            card_placeholder(false, false, false, false),
            Some("No usage yet")
        );
        assert_eq!(card_placeholder(false, false, true, false), None);
        assert_eq!(card_placeholder(false, false, false, true), None);
        assert_eq!(
            card_placeholder(true, false, false, false),
            Some("Limits not available")
        );
        assert_eq!(card_placeholder(true, true, false, false), None);
        assert_eq!(card_placeholder(false, true, false, false), None);
    }

    #[test]
    fn subtitle_priority_matches_reference() {
        let error = ProviderErrorPayload {
            retry_after_seconds: None,
            code: 1,
            message: "Token expired".to_string(),
            kind: None,
        };
        let usage = snapshot();
        assert_eq!(
            card_subtitle(Some(&usage), Some(&error), true, now()).1,
            SubtitleStyle::Error
        );
        assert_eq!(
            card_subtitle(Some(&usage), None, true, now()).0,
            "Refreshing\u{2026}"
        );
        assert_eq!(card_subtitle(None, None, false, now()).0, "Not fetched yet");
    }

    #[test]
    fn weekly_lane_gets_pace_line_and_tip() {
        let mut usage = snapshot();
        usage.primary = None;
        usage.secondary = Some(window(30.0, Some(7 * 24 * 60), Some(Duration::days(5))));
        let metrics = usage_metrics(ProviderId::Codex, &usage, &settings(), now());
        assert_eq!(
            metrics[0].detail_text.as_deref(),
            Some("On pace · Runs out in 4d 16h")
        );
        let tip = metrics[0].pace_percent.unwrap_or_default();
        // Two of seven days elapsed, drawn in remaining-percent space.
        assert!((tip - (100.0 - 200.0 / 7.0)).abs() < 0.01);
        assert!(!metrics[0].pace_deficit);

        // Without a reset timestamp there is nothing to pace against.
        usage.secondary = Some(window(30.0, None, None));
        let metrics = usage_metrics(ProviderId::Claude, &usage, &settings(), now());
        assert_eq!(metrics[0].detail_text, None);
        assert_eq!(metrics[0].pace_percent, None);
    }

    #[test]
    fn plan_axis_labels_scale_with_filled_slots() {
        assert_eq!(plan_axis_indexes(0), Vec::<usize>::new());
        assert_eq!(plan_axis_indexes(1), vec![0]);
        assert_eq!(plan_axis_indexes(15), vec![0]);
        assert_eq!(plan_axis_indexes(20), vec![0, 10]);
        assert_eq!(plan_axis_indexes(30), vec![0, 10, 19, 29]);
    }

    #[test]
    fn plan_detail_line_marks_unobserved_periods() {
        use crate::app::history::PlanUsagePoint;
        assert_eq!(plan_detail_line(None), "-");
        let observed = PlanUsagePoint {
            date: now(),
            used_percent: 31.0,
            observed: true,
        };
        assert!(plan_detail_line(Some(&observed)).ends_with(": 31% used"));
        let gap = PlanUsagePoint {
            observed: false,
            ..observed
        };
        assert!(plan_detail_line(Some(&gap)).ends_with(": -"));
    }
}
