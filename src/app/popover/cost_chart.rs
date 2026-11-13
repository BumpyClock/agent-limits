use super::flyout::{Load, load_history};
use super::{
    BODY_SIZE, FOOTNOTE_SIZE, PLAN_CHART_HEIGHT, SEGMENTED_HEIGHT, SUBHEADLINE_SIZE, error_color,
    hover_plate, secondary_text, text,
};
use agent_stats_core::{cost_history::CostHistory, provider_metadata::ProviderId};
use gpui::{
    AnyElement, Context, FontWeight, Hsla, Role, SharedString, Task, Window, div, prelude::*, px,
};
use gpui_component::ActiveTheme;
use time::OffsetDateTime;

const GAP: f32 = 10.0;
const TITLE_HEIGHT: f32 = 20.0;
const SUMMARY_HEIGHT: f32 = 18.0;
const AXIS_HEIGHT: f32 = 15.0;
const AXIS_GAP: f32 = 3.0;
const DETAIL_HEIGHT: f32 = 18.0;
const NOTE_HEIGHT: f32 = 32.0;
const FOOTER_HEIGHT: f32 = 16.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CostMetric {
    Cost,
    Tokens,
}

pub(super) struct CostChart {
    tint: Hsla,
    history: Load<Box<CostHistory>>,
    metric: CostMetric,
    hovered_point: Option<usize>,
    _load: Task<()>,
}

impl CostChart {
    pub(super) fn new(provider: ProviderId, tint: Hsla, cx: &mut Context<Self>) -> Self {
        let load = load_history(
            cx,
            move || {
                agent_stats_core::cost_history::scan(provider, OffsetDateTime::now_utc())
                    .map(Box::new)
            },
            |view: &mut Self, result| view.history = result,
        );
        Self {
            tint,
            history: Load::Loading,
            metric: CostMetric::Cost,
            hovered_point: None,
            _load: load,
        }
    }

    pub(super) fn height() -> f32 {
        TITLE_HEIGHT
            + 3.0 * SUMMARY_HEIGHT
            + SEGMENTED_HEIGHT
            + PLAN_CHART_HEIGHT
            + 2.0 * AXIS_HEIGHT
            + 2.0 * AXIS_GAP
            + DETAIL_HEIGHT
            + NOTE_HEIGHT
            + FOOTER_HEIGHT
            + 8.0 * GAP
    }
}

fn compact_tokens(tokens: u64) -> String {
    match tokens {
        1_000_000_000.. => format!("{:.1}B", tokens as f64 / 1_000_000_000.0),
        1_000_000.. => format!("{:.1}M", tokens as f64 / 1_000_000.0),
        1_000.. => format!("{:.1}K", tokens as f64 / 1_000.0),
        _ => tokens.to_string(),
    }
}

impl CostChart {
    fn render_cost_history(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let secondary = secondary_text(cx);
        let mut column = div().flex().flex_col().gap(px(GAP)).child(
            text(
                "Local usage · Last 31 days",
                BODY_SIZE,
                cx.theme().foreground,
            )
            .font_weight(FontWeight::MEDIUM)
            .h(px(TITLE_HEIGHT)),
        );
        let history = match &self.history {
            Load::Loading => {
                return column
                    .child(text(
                        "Reading local usage history…",
                        SUBHEADLINE_SIZE,
                        secondary,
                    ))
                    .into_any_element();
            }
            Load::Failed(error) => {
                return column
                    .child(text(
                        format!("History unavailable: {error}"),
                        SUBHEADLINE_SIZE,
                        error_color(cx),
                    ))
                    .into_any_element();
            }
            Load::Loaded(history) => history,
        };
        if history.total.requests == 0 {
            return column
                .child(text(
                    if history.is_partial() {
                        "Some local history could not be read."
                    } else {
                        "No local usage in the last 31 days."
                    },
                    SUBHEADLINE_SIZE,
                    secondary,
                ))
                .into_any_element();
        }
        let metric = self.metric;
        let totals = [
            ("Today", Some(&history.today)),
            ("Last 31 days", Some(&history.total)),
            (
                "Latest session",
                history
                    .latest_session
                    .as_ref()
                    .map(|session| &session.totals),
            ),
        ];
        for (title, totals) in totals {
            if let Some(totals) = totals {
                let value = match metric {
                    CostMetric::Cost => totals.cost_label(),
                    CostMetric::Tokens => compact_tokens(totals.tokens.total()),
                };
                column = column.child(
                    div()
                        .flex()
                        .h(px(SUMMARY_HEIGHT))
                        .justify_between()
                        .child(text(title, SUBHEADLINE_SIZE, secondary))
                        .child(
                            text(value, SUBHEADLINE_SIZE, cx.theme().foreground)
                                .font_weight(FontWeight::SEMIBOLD),
                        ),
                );
            }
        }
        let selected = self.metric;
        column = column.child(
            div().flex().gap(px(4.0)).children(
                [(CostMetric::Cost, "Cost"), (CostMetric::Tokens, "Tokens")]
                    .into_iter()
                    .map(|(metric, label)| {
                        div()
                            .id(SharedString::from(format!("cost-metric-{label}")))
                            .role(Role::Button)
                            .aria_label(label)
                            .flex_1()
                            .h(px(SEGMENTED_HEIGHT))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.0))
                            .cursor_pointer()
                            .bg(if metric == selected {
                                hover_plate(cx)
                            } else {
                                gpui::transparent_black()
                            })
                            .child(text(label, SUBHEADLINE_SIZE, cx.theme().foreground))
                            .on_click(cx.listener(move |view, _event, _window, cx| {
                                view.metric = metric;
                                view.hovered_point = None;
                                cx.notify();
                            }))
                    }),
            ),
        );
        let value = |day: &agent_stats_core::cost_history::CostDay| match metric {
            CostMetric::Cost => day.totals.estimated_cost_usd,
            CostMetric::Tokens => day.totals.tokens.total() as f64,
        };
        let maximum = history.days.iter().map(value).fold(0.0_f64, f64::max);
        let scale_label = match metric {
            CostMetric::Cost => format!("${maximum:.2}"),
            CostMetric::Tokens => compact_tokens(maximum as u64),
        };
        let hovered = self.hovered_point;
        let tint = self.tint;
        let bars = history.days.iter().enumerate().map(|(index, day)| {
            let fraction = if maximum > 0.0 {
                (value(day) / maximum) as f32
            } else {
                0.0
            };
            let label = format!(
                "{}: {} tokens, {} estimated",
                day.date,
                day.totals.tokens.total(),
                day.totals.cost_label()
            );
            div()
                .id(("cost-day", index))
                .role(Role::Image)
                .aria_label(label)
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .justify_end()
                .cursor_pointer()
                .bg(if hovered == Some(index) {
                    hover_plate(cx)
                } else {
                    gpui::transparent_black()
                })
                .child(
                    div()
                        .w_full()
                        .h(gpui::relative(fraction))
                        .min_h(px(if value(day) > 0.0 { 2.0 } else { 0.0 }))
                        .bg(tint),
                )
                .on_hover(cx.listener(move |view, hovered: &bool, _window, cx| {
                    if *hovered && view.hovered_point != Some(index) {
                        view.hovered_point = Some(index);
                        cx.notify();
                    }
                }))
        });
        column = column.child(
            div()
                .flex()
                .flex_col()
                .gap(px(AXIS_GAP))
                .child(text(scale_label, FOOTNOTE_SIZE, secondary).h(px(AXIS_HEIGHT)))
                .child(
                    div()
                        .id("cost-history-chart")
                        .role(Role::Image)
                        .aria_label("Daily local usage")
                        .h(px(PLAN_CHART_HEIGHT))
                        .flex()
                        .gap(px(2.0))
                        .children(bars)
                        .on_hover(cx.listener(|view, hovered: &bool, _window, cx| {
                            if !*hovered && view.hovered_point.is_some() {
                                view.hovered_point = None;
                                cx.notify();
                            }
                        })),
                )
                .child(
                    div().flex().h(px(AXIS_HEIGHT)).justify_between().children(
                        [
                            0,
                            history.days.len() / 2,
                            history.days.len().saturating_sub(1),
                        ]
                        .into_iter()
                        .filter_map(|index| {
                            history.days.get(index).map(|day| {
                                text(
                                    day.date.get(5..).unwrap_or(&day.date).to_string(),
                                    FOOTNOTE_SIZE,
                                    secondary,
                                )
                            })
                        }),
                    ),
                ),
        );
        if let Some(day) = hovered
            .and_then(|index| history.days.get(index))
            .or(history.days.last())
        {
            column = column.child(
                text(
                    format!(
                        "{} · {} tokens · {}",
                        day.date,
                        compact_tokens(day.totals.tokens.total()),
                        day.totals.cost_label()
                    ),
                    SUBHEADLINE_SIZE,
                    secondary,
                )
                .h(px(DETAIL_HEIGHT))
                .truncate(),
            );
        }
        let note = if history.is_partial() {
            "Partial local history. Totals are lower bounds."
        } else if history.total.unpriced_requests > 0 {
            "Some models have unknown prices. Token totals include them."
        } else {
            "API-rate estimates, not subscription spend."
        };
        column
            .child(text(note, FOOTNOTE_SIZE, secondary).h(px(NOTE_HEIGHT)))
            .child(
                text(
                    "Local sessions only · Latest session within this range",
                    FOOTNOTE_SIZE,
                    secondary,
                )
                .h(px(FOOTER_HEIGHT)),
            )
            .into_any_element()
    }
}

impl Render for CostChart {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_cost_history(cx)
    }
}
