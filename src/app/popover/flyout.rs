use super::super::types::ProviderState;
use super::cost_chart::CostChart;
use super::{
    BODY_SIZE, FLYOUT_PADDING_X, FLYOUT_PADDING_Y, FLYOUT_WIDTH, FlyoutKind, FlyoutRegistry,
    PLAN_BAR_WIDTH, PLAN_CHART_HEIGHT, SEGMENTED_HEIGHT, SUBHEADLINE_SIZE,
    dismiss_menus_unless_one_is_active, error_color, menu_surface, progress_track,
    provider_brand_color, secondary_text, tertiary_text, text, usage_metrics,
};
use crate::settings::AppSettings;
use agent_stats_core::provider_metadata::ProviderId;
use gpui::{
    AnyElement, App, Context, Entity, Hsla, KeyDownEvent, Role, SharedString, Task, Window, div,
    prelude::*, px,
};
use gpui_component::ActiveTheme;
use time::OffsetDateTime;

pub(super) enum Load<T> {
    Loading,
    Loaded(T),
    Failed(String),
}

pub(super) fn load_history<V: 'static, T: Send + 'static>(
    cx: &mut Context<V>,
    fetch: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    apply: impl FnOnce(&mut V, Load<T>) + 'static,
) -> Task<()> {
    let work = cx.background_spawn(async move { fetch() });
    cx.spawn(async move |this, cx| {
        let result = match work.await {
            Ok(value) => Load::Loaded(value),
            Err(error) => Load::Failed(format!("{error:#}")),
        };
        if let Err(error) = this.update(cx, |view, cx| {
            apply(view, result);
            cx.notify();
        }) {
            log::debug!("flyout closed before history loaded: {error}");
        }
    })
}

pub(super) enum FlyoutState {
    Plan(PlanChart),
    Cost { provider: ProviderId, tint: Hsla },
}

impl FlyoutState {
    pub(super) fn new(
        kind: FlyoutKind,
        provider: &ProviderState,
        settings: &AppSettings,
        now: OffsetDateTime,
        cx: &App,
    ) -> Self {
        match kind {
            FlyoutKind::PlanUsage => Self::Plan(PlanChart::state(provider, settings, now, cx)),
            FlyoutKind::Cost => Self::Cost {
                provider: provider.config.id,
                tint: provider_brand_color(provider.config.id, cx),
            },
        }
    }

    pub(super) fn height(&self) -> f32 {
        let content_height = match self {
            Self::Plan(view) => view.height(),
            Self::Cost { .. } => CostChart::height(),
        };
        FLYOUT_PADDING_Y * 2.0 + content_height
    }
}

enum FlyoutContent {
    Plan(Entity<PlanChart>),
    Cost(Entity<CostChart>),
}

pub(super) struct FlyoutView {
    content: FlyoutContent,
    _activation: gpui::Subscription,
}

impl FlyoutView {
    pub(super) fn new(state: FlyoutState, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let content = match state {
            FlyoutState::Plan(state) => FlyoutContent::Plan(cx.new(|cx| state.load(cx))),
            FlyoutState::Cost { provider, tint } => {
                FlyoutContent::Cost(cx.new(|cx| CostChart::new(provider, tint, cx)))
            }
        };
        let activation = cx.observe_window_activation(window, |_view, window, cx| {
            if !window.is_window_active() {
                dismiss_menus_unless_one_is_active(cx);
            }
        });
        Self {
            content,
            _activation: activation,
        }
    }
}

struct LaneOption {
    lane: super::super::history::PlanUsageLane,
    title: String,
}

pub(super) struct PlanChart {
    provider_id: ProviderId,
    tint: Hsla,
    lanes: Vec<LaneOption>,
    plan_usage: Load<Vec<super::super::history::PlanUsageSeries>>,
    selected_lane: Option<super::super::history::PlanUsageLane>,
    hovered_point: Option<usize>,
    _load: Option<Task<()>>,
}

impl PlanChart {
    fn state(
        provider: &ProviderState,
        settings: &AppSettings,
        now: OffsetDateTime,
        cx: &App,
    ) -> Self {
        use super::super::history::PlanUsageLane;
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
            provider_id: provider.config.id,
            tint: provider_brand_color(provider.config.id, cx),
            lanes,
            plan_usage: Load::Loading,
            selected_lane: None,
            hovered_point: None,
            _load: None,
        }
    }

    fn height(&self) -> f32 {
        let segmented = if self.lanes.len() > 1 {
            SEGMENTED_HEIGHT + 10.0
        } else {
            0.0
        };
        segmented + PLAN_CHART_HEIGHT + 10.0 + 18.0 + 10.0 + 16.0
    }

    fn load(mut self, cx: &mut Context<Self>) -> Self {
        let provider = self.provider_id.to_string();
        self._load = Some(load_history(
            cx,
            move || super::super::history::load_plan_usage(&provider, OffsetDateTime::now_utc()),
            |view, result| view.plan_usage = result,
        ));
        self
    }
}

pub(super) fn plan_axis_indexes(point_count: usize) -> Vec<usize> {
    use super::super::history::PLAN_USAGE_MAX_POINTS;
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

pub(super) fn plan_detail_line(point: Option<&super::super::history::PlanUsagePoint>) -> String {
    let Some(point) = point else {
        return "-".to_string();
    };
    let date = super::super::tray_format::month_day_time(point.date);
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

impl PlanChart {
    fn render_segmented(
        &self,
        selected: super::super::history::PlanUsageLane,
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
        use super::super::history::PLAN_USAGE_MAX_POINTS;
        let secondary = secondary_text(cx);
        let selected = self
            .selected_lane
            .filter(|lane| self.lanes.iter().any(|option| option.lane == *lane))
            .or_else(|| match &self.plan_usage {
                Load::Loaded(series) => series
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
            Load::Loading => {
                return column
                    .child(centered("Loading history\u{2026}".to_string(), secondary))
                    .into_any_element();
            }
            Load::Failed(error) => {
                return column
                    .child(centered(
                        format!("History unavailable: {error}"),
                        error_color(cx),
                    ))
                    .into_any_element();
            }
            Load::Loaded(series) => series,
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
                            super::super::tray_format::short_month_day(point.date),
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

impl Render for PlanChart {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_plan_usage(cx)
    }
}

impl Render for FlyoutView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (label, content) = match &self.content {
            FlyoutContent::Plan(view) => ("Plan Usage", view.clone().into_any_element()),
            FlyoutContent::Cost(view) => ("Cost", view.clone().into_any_element()),
        };
        div()
            .id("flyout")
            .role(Role::Menu)
            .aria_label(label)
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
