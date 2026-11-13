use agent_stats_core::provider_metadata::ProviderId;
use gpui::{
    Animation, AnimationExt, AnyElement, App, Context, Render, Window, div, prelude::*, px,
};
use gpui_component::animation::cubic_bezier;
use gpui_component::button::Button;
use gpui_component::label::Label;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::{ActiveTheme, Disableable, Selectable, StyledExt};
use std::collections::HashSet;
use std::str::FromStr;
use std::time::Duration as StdDuration;
use time::{Date, Duration, OffsetDateTime};

use super::history;
use super::state::AgentStatsApp;
use super::types::{AppViewMode, ProviderState};
use super::{About, KEY_CONTEXT, Minimize, OpenSettings, Refresh, Zoom};
use crate::settings::AppSettings;

impl Render for AgentStatsApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(token) = self.copilot_token_to_sync.take()
            && let Some(form) = self.provider_forms.get(&ProviderId::Copilot)
        {
            form.api_key
                .update(cx, |state, cx| state.set_value(token, window, cx));
        }

        let content: AnyElement = if self.view_mode == AppViewMode::Preview {
            super::popover::render_preview(self, window, cx)
        } else if self.view_mode == AppViewMode::Settings {
            super::settings_ui::render_settings(self, window, cx)
        } else if self.view_mode == AppViewMode::History {
            render_history(self, cx)
        } else {
            let now = OffsetDateTime::now_utc();
            let header = div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(Label::new("Agent Limits").text_lg().font_semibold())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(
                                    Button::new("refresh")
                                        .label("Refresh")
                                        .disabled(self.refreshing)
                                        .on_click(cx.listener(|app, _event, _window, cx| {
                                            app.refresh_now(cx);
                                        })),
                                )
                                .child(Button::new("settings").label("Settings").on_click(
                                    cx.listener(|_app, _event, _window, cx| {
                                        super::open_or_create_settings_window(cx);
                                    }),
                                )),
                        ),
                )
                .child(render_last_refresh(
                    self.last_refresh,
                    self.refreshing,
                    now,
                    cx,
                ));

            let error_banner = self.error.as_ref().map(|message| {
                div()
                    .rounded_md()
                    .border_1()
                    .bg(cx.theme().danger.opacity(0.12))
                    .paddings(px(10.0))
                    .child(
                        Label::new(format!("Refresh failed: {message}"))
                            .text_sm()
                            .text_color(cx.theme().danger_foreground),
                    )
            });

            let glance_strip = build_glance_summary(&self.providers, now)
                .map(|summary| render_glance_strip(&summary, now, cx));
            let scroll_handle = self.main_scroll_handle.clone();
            let pending_focus = self.pending_main_provider_focus.take();

            let mut provider_ids = Vec::new();
            let mut provider_cards = Vec::new();
            for provider in self
                .providers
                .iter()
                .filter(|provider| provider_is_enabled(provider))
            {
                provider_ids.push(provider.config.id);
                provider_cards.push(render_provider_card(
                    provider,
                    &self.settings,
                    self.is_provider_refreshing(provider.config.id),
                    now,
                    window,
                    cx,
                ));
            }

            let mut scroll_children = Vec::new();
            scroll_children.push(header.into_any_element());
            if let Some(banner) = error_banner {
                scroll_children.push(banner.into_any_element());
            }
            if let Some(strip) = glance_strip {
                scroll_children.push(strip.into_any_element());
            }
            let provider_start_index = scroll_children.len();
            scroll_children.extend(provider_cards);

            if let Some(provider_id) = pending_focus
                && let Some(provider_index) = provider_ids.iter().position(|id| *id == provider_id)
            {
                scroll_handle.scroll_to_top_of_item(provider_start_index + provider_index);
            }

            div()
                .id("main-scroll")
                .size_full()
                .flex()
                .flex_col()
                .gap(px(16.0))
                .paddings(px(16.0))
                .track_scroll(&scroll_handle)
                .overflow_y_scroll()
                .children(scroll_children)
                .vertical_scrollbar(&scroll_handle)
                .into_any_element()
        };

        div()
            .size_full()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(|_app, _: &OpenSettings, _window, cx| {
                super::open_or_create_settings_window(cx);
            }))
            .on_action(cx.listener(|app, _: &Refresh, _window, cx| {
                app.refresh_now(cx);
            }))
            .on_action(cx.listener(|app, _: &About, window, cx| {
                app.open_about_dialog(window, cx);
            }))
            .on_action(|_: &Minimize, window, _cx| {
                window.minimize_window();
            })
            .on_action(|_: &Zoom, window, _cx| {
                window.toggle_fullscreen();
            })
            .child(content)
    }
}

fn render_history(app: &mut AgentStatsApp, cx: &mut Context<AgentStatsApp>) -> AnyElement {
    let now = OffsetDateTime::now_utc();
    let range_days = app.history_range_days;
    let summary_result = history::load_history_summary(range_days, now);
    let scroll_handle = app.history_scroll_handle.clone();

    let header = div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(Label::new("History").text_lg().font_semibold())
        .child(
            Label::new("Daily usage aggregates with period comparisons.")
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        );

    let range_buttons = render_history_range_buttons(range_days, cx);

    let range_label = summary_result.as_ref().ok().map(|summary| {
        format_history_range_label(summary.range_start, summary.range_end, summary.range_days)
    });

    let range_caption = range_label.map(|label| {
        Label::new(label)
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .into_any_element()
    });

    let content = match summary_result {
        Ok(summary) => {
            if summary.providers.is_empty() {
                div()
                    .rounded_md()
                    .border_1()
                    .bg(cx.theme().secondary.opacity(0.35))
                    .paddings(px(12.0))
                    .child(
                        Label::new("No history data yet.")
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .into_any_element()
            } else {
                let provider_cards = render_history_provider_cards(app, &summary, cx);
                div()
                    .flex()
                    .flex_col()
                    .gap(px(16.0))
                    .children(provider_cards)
                    .into_any_element()
            }
        }
        Err(error) => div()
            .rounded_md()
            .border_1()
            .bg(cx.theme().danger.opacity(0.12))
            .paddings(px(12.0))
            .child(
                Label::new(format!("Failed to load history: {error}"))
                    .text_sm()
                    .text_color(cx.theme().danger_foreground),
            )
            .into_any_element(),
    };

    let mut children: Vec<AnyElement> = vec![header.into_any_element(), range_buttons];
    if let Some(error) = app.history_error.as_ref() {
        children.push(
            div()
                .rounded_md()
                .border_1()
                .bg(cx.theme().danger.opacity(0.12))
                .paddings(px(12.0))
                .child(
                    Label::new(error.clone())
                        .text_sm()
                        .text_color(cx.theme().danger_foreground),
                )
                .into_any_element(),
        );
    }
    if let Some(caption) = range_caption {
        children.push(caption);
    }
    children.push(content);

    div()
        .id("history-scroll")
        .size_full()
        .flex()
        .flex_col()
        .gap(px(16.0))
        .paddings(px(16.0))
        .track_scroll(&scroll_handle)
        .overflow_y_scroll()
        .vertical_scrollbar(&scroll_handle)
        .children(children)
        .into_any_element()
}

fn render_history_range_buttons(selected_days: u32, cx: &mut Context<AgentStatsApp>) -> AnyElement {
    let ranges = [7, 30, 90];
    let buttons = ranges.into_iter().map(|days| {
        let selected = selected_days == days;
        Button::new(format!("history-range-{days}"))
            .label(format!("{days}d"))
            .selected(selected)
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.history_range_days = days;
                cx.notify();
            }))
    });

    div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .child(
            Label::new("Range")
                .text_sm()
                .text_color(cx.theme().muted_foreground),
        )
        .children(buttons)
        .into_any_element()
}

fn render_history_provider_cards(
    app: &AgentStatsApp,
    summary: &history::HistorySummary,
    cx: &App,
) -> Vec<AnyElement> {
    let mut provider_order = Vec::new();
    let mut seen = HashSet::new();

    for provider in &app.providers {
        let key = provider.config.id.to_string();
        if summary.providers.contains_key(&key) {
            seen.insert(key.clone());
            provider_order.push(key);
        }
    }

    let mut extras: Vec<String> = summary
        .providers
        .keys()
        .filter(|provider| !seen.contains(*provider))
        .cloned()
        .collect();
    extras.sort();
    provider_order.extend(extras);

    provider_order
        .into_iter()
        .filter_map(|provider| {
            summary
                .providers
                .get(&provider)
                .map(|summary| render_history_provider_card(summary, cx))
        })
        .collect()
}

fn render_history_provider_card(summary: &history::ProviderHistorySummary, cx: &App) -> AnyElement {
    let display_name = provider_display_name(&summary.provider);
    let current = summary.current;
    let delta_text = format_delta_text(current.average, summary.previous);

    let analytics = div()
        .flex()
        .flex_wrap()
        .gap(px(16.0))
        .child(render_history_metric(
            "Total usage",
            &format!("{:.1} pts", current.total),
            cx,
        ))
        .child(render_history_metric(
            "Avg / day",
            &format!("{:.1}%", current.average),
            cx,
        ))
        .child(render_history_metric("Δ vs prev", &delta_text, cx));

    let coverage = if current.days_with_data > 0 {
        format!("Tracked {} days", current.days_with_data)
    } else {
        "No tracked days".to_string()
    };

    let daily_rows = if summary.daily.is_empty() {
        vec![
            div()
                .child(
                    Label::new("No usage history in this range.")
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                )
                .into_any_element(),
        ]
    } else {
        summary
            .daily
            .iter()
            .rev()
            .map(|daily| render_history_day_row(daily, cx))
            .collect()
    };

    div()
        .rounded_lg()
        .border_1()
        .bg(cx.theme().secondary.opacity(0.35))
        .paddings(px(16.0))
        .flex()
        .flex_col()
        .gap(px(12.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(Label::new(display_name).text_lg().font_semibold())
                .child(
                    Label::new(coverage)
                        .text_sm()
                        .text_color(cx.theme().muted_foreground),
                ),
        )
        .child(analytics)
        .child(section_divider(cx))
        .child(div().flex().flex_col().gap(px(8.0)).children(daily_rows))
        .into_any_element()
}

fn render_history_metric(label: &str, value: &str, cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            Label::new(label.to_string())
                .text_xs()
                .text_color(cx.theme().muted_foreground),
        )
        .child(Label::new(value.to_string()).text_sm().font_semibold())
        .into_any_element()
}

fn render_history_day_row(daily: &history::DailyUsageAggregate, cx: &App) -> AnyElement {
    let date_label = format_history_day(daily.date);
    let value_label = format!("{:.1}%", daily.average);
    let sample_label = if daily.samples == 1 {
        "1 sample".to_string()
    } else {
        format!("{} samples", daily.samples)
    };

    div()
        .flex()
        .items_center()
        .justify_between()
        .child(Label::new(date_label).text_sm())
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Label::new(sample_label)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground),
                )
                .child(Label::new(value_label).text_sm().font_semibold()),
        )
        .into_any_element()
}

fn format_delta_text(current_average: f64, previous: Option<history::PeriodStats>) -> String {
    let Some(previous) = previous else {
        return "—".to_string();
    };

    if previous.days_with_data == 0 {
        return "—".to_string();
    }

    let delta = current_average - previous.average;
    if previous.average.abs() > 0.01 {
        let percent = (delta / previous.average) * 100.0;
        format!("{:+.1}% ({:+.0}%)", delta, percent)
    } else {
        format!("{:+.1}%", delta)
    }
}

fn provider_display_name(provider_id: &str) -> String {
    ProviderId::from_str(provider_id)
        .map(|id| id.display_name().to_string())
        .unwrap_or_else(|_| provider_id.to_string())
}

fn format_history_range_label(start: Date, end: Date, range_days: u32) -> String {
    let start_label = format_history_day(start);
    let end_label = format_history_day(end);
    format!("Last {range_days} days · {start_label}–{end_label}")
}

fn format_history_day(date: Date) -> String {
    let format = time::format_description::parse("[month repr:short] [day padding:zero]").ok();
    if let Some(format) = format
        && let Ok(text) = date.format(&format)
    {
        return text;
    }
    date.to_string()
}

fn render_provider_card(
    provider: &ProviderState,
    settings: &AppSettings,
    refreshing: bool,
    now: OffsetDateTime,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let card = super::popover::render_usage_card(
        provider,
        settings,
        refreshing,
        now,
        super::popover::CardLayout::Full,
        window,
        cx,
    );
    let extras = super::popover::render_card_extras(provider, now, cx);
    let status = super::popover::status_line(provider.payload.as_ref(), now);
    div()
        .rounded_lg()
        .border_1()
        .border_color(cx.theme().border)
        // The menu surface keeps the bar markers' punched gaps the same colour as the card.
        .bg(super::popover::menu_surface(cx))
        .py(px(8.0))
        .child(card)
        .children(extras.into_iter().flat_map(|extra| {
            [
                div()
                    .mx(px(20.0))
                    .my(px(6.0))
                    .h(px(1.0))
                    .bg(cx.theme().border)
                    .into_any_element(),
                extra,
            ]
        }))
        .when_some(status, |this, status| {
            this.child(
                div()
                    .px(px(20.0))
                    .pt(px(6.0))
                    .text_size(px(13.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(status),
            )
        })
        .into_any_element()
}

struct GlanceSummary {
    next_reset: Option<OffsetDateTime>,
    highest_used: Option<f64>,
    stale_count: usize,
}

fn provider_is_enabled(provider: &ProviderState) -> bool {
    provider
        .config
        .enabled
        .unwrap_or(provider.metadata.default_enabled)
}

fn build_glance_summary(providers: &[ProviderState], now: OffsetDateTime) -> Option<GlanceSummary> {
    let mut has_snapshot = false;
    let mut next_reset: Option<OffsetDateTime> = None;
    let mut highest_used: Option<f64> = None;
    let mut stale_count = 0;

    for provider in providers
        .iter()
        .filter(|provider| provider_is_enabled(provider))
    {
        let usage = provider
            .payload
            .as_ref()
            .and_then(|payload| payload.usage.as_ref());
        let Some(snapshot) = usage else {
            continue;
        };
        has_snapshot = true;

        if now - snapshot.updated_at > Duration::minutes(30) {
            stale_count += 1;
        }

        for window in [
            snapshot.primary.as_ref(),
            snapshot.secondary.as_ref(),
            snapshot.tertiary.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let used = clamp_percent(window.used_percent);
            highest_used = Some(highest_used.map_or(used, |current| current.max(used)));
            if let Some(resets_at) = window.resets_at
                && resets_at > now
            {
                next_reset = Some(next_reset.map_or(resets_at, |current| current.min(resets_at)));
            }
        }
    }

    if !has_snapshot {
        return None;
    }

    if next_reset.is_none() && highest_used.is_none() && stale_count == 0 {
        return None;
    }

    Some(GlanceSummary {
        next_reset,
        highest_used,
        stale_count,
    })
}

fn render_glance_strip(summary: &GlanceSummary, now: OffsetDateTime, cx: &App) -> AnyElement {
    let mut pills: Vec<AnyElement> = Vec::new();

    if let Some(next_reset) = summary.next_reset {
        let value = super::tray_format::reset_countdown_description(next_reset, now);
        pills.push(render_glance_pill("Next reset", &value, cx));
    }

    if let Some(highest_used) = summary.highest_used {
        pills.push(render_glance_pill(
            "Highest used",
            &format!("{highest_used:.0}% used"),
            cx,
        ));
    }

    if summary.stale_count > 0 {
        pills.push(render_glance_pill(
            "Stale providers",
            &summary.stale_count.to_string(),
            cx,
        ));
    }

    div()
        .flex()
        .flex_wrap()
        .gap(px(8.0))
        .children(pills)
        .with_animation(
            "glance-fade",
            Animation::new(StdDuration::from_millis(150))
                .with_easing(cubic_bezier(0.25, 1.0, 0.5, 1.0)),
            |this, delta| this.opacity(0.4 + (0.6 * delta)),
        )
        .into_any_element()
}

fn render_glance_pill(label: &str, value: &str, cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .paddings(px(8.0))
        .rounded_md()
        .border_1()
        .bg(cx.theme().secondary.opacity(0.5))
        .child(
            Label::new(label.to_string())
                .text_xs()
                .text_color(cx.theme().muted_foreground),
        )
        .child(Label::new(value.to_string()).text_sm().font_semibold())
        .into_any_element()
}

fn section_divider(cx: &App) -> AnyElement {
    div()
        .h(px(1.0))
        .bg(cx.theme().border.opacity(0.6))
        .into_any_element()
}

fn clamp_percent(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

fn render_last_refresh(
    last_refresh: Option<OffsetDateTime>,
    refreshing: bool,
    now: OffsetDateTime,
    cx: &App,
) -> AnyElement {
    let text = if refreshing {
        "Updating...".to_string()
    } else {
        last_refresh
            .map(|time| super::tray_format::format_updated_string(time, now))
            .unwrap_or_else(|| "Not updated yet".to_string())
    };

    Label::new(text)
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .into_any_element()
}
