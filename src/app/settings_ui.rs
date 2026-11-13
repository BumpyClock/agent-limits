use agent_stats_core::config::ProviderSourceMode;
use agent_stats_core::models::{
    ProviderPayload, ProviderStatusIndicator, RateWindow, UsageSnapshot,
};
use agent_stats_core::provider_metadata::{ProviderId, provider_icon_path};
use agent_stats_core::token_accounts::token_account_support;
use gpui::{
    AnyElement, App, ClipboardItem, Context, ElementId, Entity, Hsla, SharedString, WeakEntity,
    Window, div, prelude::*, px, svg,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Input, InputState};
use gpui_component::label::Label;
use gpui_component::menu::{ContextMenuExt, DropdownMenu, PopupMenuItem};
use gpui_component::progress::Progress;
use gpui_component::scroll::ScrollableElement as _;
use gpui_component::spinner::Spinner;
use gpui_component::switch::Switch;
use gpui_component::{ActiveTheme, Disableable, Icon, IconName, Sizable, StyledExt};
use std::rc::Rc;
use time::{Duration, OffsetDateTime};

use super::APP_TITLE;
use super::forms::{provider_settings_spec, source_mode_label};
use super::state::AgentStatsApp;
use super::types::{CopilotDeviceFlowState, ProviderMoveDirection, ProviderState};
use crate::settings::RefreshCadence;

const SIDEBAR_WIDTH: f32 = 260.0;
const DETAIL_MAX_WIDTH: f32 = 780.0;
const ICON_CHIP_SIDE: f32 = 20.0;
const BODY_TEXT: f32 = 13.0;
const FOOTNOTE_TEXT: f32 = 11.0;
const DISABLED_PROVIDER_OPACITY: f32 = 0.62;

const REFRESH_CADENCES: [RefreshCadence; 6] = [
    RefreshCadence::Manual,
    RefreshCadence::OneMinute,
    RefreshCadence::TwoMinutes,
    RefreshCadence::FiveMinutes,
    RefreshCadence::FifteenMinutes,
    RefreshCadence::ThirtyMinutes,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum SettingsPane {
    General,
    Notifications,
    Menu,
    About,
    Provider(ProviderId),
}

impl SettingsPane {
    pub(crate) fn title(&self) -> SharedString {
        match self {
            SettingsPane::General => "General".into(),
            SettingsPane::Notifications => "Notifications".into(),
            SettingsPane::Menu => "Menu".into(),
            SettingsPane::About => "About".into(),
            SettingsPane::Provider(provider_id) => provider_id.display_name().into(),
        }
    }

    pub(crate) fn persistence_token(&self) -> String {
        match self {
            SettingsPane::General => "general".to_string(),
            SettingsPane::Notifications => "notifications".to_string(),
            SettingsPane::Menu => "menu".to_string(),
            SettingsPane::About => "about".to_string(),
            SettingsPane::Provider(provider_id) => format!("provider:{provider_id}"),
        }
    }

    pub(crate) fn from_persistence_token(token: &str) -> Option<Self> {
        match token {
            "general" => Some(SettingsPane::General),
            "notifications" => Some(SettingsPane::Notifications),
            "menu" => Some(SettingsPane::Menu),
            "about" => Some(SettingsPane::About),
            _ => token
                .strip_prefix("provider:")
                .and_then(|provider_id| provider_id.parse::<ProviderId>().ok())
                .map(SettingsPane::Provider),
        }
    }

    /// Falls back to General when a remembered provider is no longer configured.
    pub(crate) fn resolve(self, provider_ids: &[ProviderId]) -> Self {
        match self {
            SettingsPane::Provider(provider_id) if !provider_ids.contains(&provider_id) => {
                SettingsPane::General
            }
            pane => pane,
        }
    }
}

struct AppPaneEntry {
    pane: SettingsPane,
    icon: IconName,
    color: u32,
}

// Colors mirror the SwiftUI system colors CodexBar uses for its sidebar chips.
const APP_PANES: [AppPaneEntry; 4] = [
    AppPaneEntry {
        pane: SettingsPane::General,
        icon: IconName::Settings,
        color: 0x8E8E93,
    },
    AppPaneEntry {
        pane: SettingsPane::Notifications,
        icon: IconName::Bell,
        color: 0xFF3B30,
    },
    AppPaneEntry {
        pane: SettingsPane::Menu,
        icon: IconName::Menu,
        color: 0x30B0C7,
    },
    AppPaneEntry {
        pane: SettingsPane::About,
        icon: IconName::Info,
        color: 0x34C759,
    },
];

struct ProviderErrorExpansion {
    expanded: bool,
}

pub(crate) fn render_settings(
    app: &mut AgentStatsApp,
    window: &mut Window,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let search = window.use_keyed_state("settings-sidebar-search", cx, |window, cx| {
        InputState::new(window, cx).placeholder("Search settings")
    });

    let provider_ids: Vec<ProviderId> = app
        .providers
        .iter()
        .map(|provider| provider.config.id)
        .collect();
    let pane = app.settings_pane.resolve(&provider_ids);

    let sidebar = render_sidebar(app, pane, &search, window, cx);
    let detail = match pane {
        SettingsPane::General => render_general_pane(app, cx),
        SettingsPane::Notifications => render_notifications_pane(app, cx),
        SettingsPane::Menu => render_menu_pane(app, cx),
        SettingsPane::About => render_about_pane(cx),
        SettingsPane::Provider(provider_id) => app
            .providers
            .iter()
            .find(|provider| provider.config.id == provider_id)
            .map(|provider| render_provider_pane(provider, app, window, cx))
            .unwrap_or_else(|| render_general_pane(app, cx)),
    };

    div()
        .size_full()
        .flex()
        .bg(cx.theme().background)
        .child(sidebar)
        .child(
            div()
                .id("settings-detail")
                .flex_1()
                .h_full()
                .min_w_0()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .w_full()
                        .max_w(px(DETAIL_MAX_WIDTH))
                        .px(px(20.0))
                        .pt(px(16.0))
                        .pb(px(24.0))
                        .flex()
                        .flex_col()
                        .gap(px(20.0))
                        .when_some(
                            app.save_error.as_ref().or(app.error.as_ref()),
                            |this, error| {
                                this.child(
                                    div()
                                        .text_size(px(BODY_TEXT))
                                        .text_color(cx.theme().danger)
                                        .child(error.clone()),
                                )
                            },
                        )
                        .child(detail),
                ),
        )
        .into_any_element()
}

fn select_pane(
    app: &WeakEntity<AgentStatsApp>,
    pane: SettingsPane,
    window: &mut Window,
    cx: &mut App,
) {
    if let Err(error) = app.update(cx, |app, cx| app.select_settings_pane(pane, window, cx)) {
        log::error!("Settings window lost its app state: {error}");
    }
}

fn update_app(
    app: &WeakEntity<AgentStatsApp>,
    cx: &mut App,
    update: impl FnOnce(&mut AgentStatsApp, &mut Context<AgentStatsApp>),
) {
    if let Err(error) = app.update(cx, update) {
        log::error!("Settings window lost its app state: {error}");
    }
}

fn search_words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|word| word.to_lowercase())
        .collect()
}

fn matches_search(words: &[String], field: &str) -> bool {
    let field = field.to_lowercase();
    words.iter().all(|word| field.contains(word.as_str()))
}

fn render_sidebar(
    app: &AgentStatsApp,
    pane: SettingsPane,
    search: &Entity<InputState>,
    _window: &mut Window,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let app_entity = cx.entity().downgrade();
    let query = search.read(cx).value().to_string();
    let words = search_words(&query);
    let has_query = !words.is_empty();

    let app_rows: Vec<AnyElement> = APP_PANES
        .iter()
        .filter(|entry| matches_search(&words, &entry.pane.title()))
        .map(|entry| {
            let chip = icon_chip(entry.icon.clone(), gpui::rgb(entry.color).into());
            sidebar_row(
                ElementId::Name(format!("settings-pane-{:?}", entry.pane).into()),
                entry.pane,
                pane == entry.pane,
                chip,
                entry.pane.title(),
                None,
                &app_entity,
                cx,
            )
        })
        .collect();
    let has_app_rows = !app_rows.is_empty();

    let enabled_count = app
        .providers
        .iter()
        .filter(|provider| provider.is_enabled())
        .count();
    let provider_count = app.providers.len();
    let provider_rows: Vec<AnyElement> = app
        .providers
        .iter()
        .enumerate()
        .filter(|(_, provider)| matches_search(&words, provider.metadata.display_name))
        .map(|(index, provider)| {
            render_sidebar_provider_row(
                app,
                provider,
                index,
                provider_count,
                has_query,
                pane,
                &app_entity,
                cx,
            )
        })
        .collect();
    let has_provider_rows = !provider_rows.is_empty();

    let muted = cx.theme().muted_foreground;
    let providers_header = div()
        .flex()
        .items_center()
        .justify_between()
        .px(px(8.0))
        .pt(px(14.0))
        .pb(px(4.0))
        .text_size(px(FOOTNOTE_TEXT))
        .font_semibold()
        .text_color(muted)
        .child("Providers")
        .child(
            div()
                .pr(px(10.0))
                .text_color(muted.opacity(0.7))
                .child(format!("{enabled_count} on")),
        );

    let empty_state = (!has_provider_rows && (!has_app_rows || !has_query)).then(|| {
        let message = if has_query {
            "No matching settings or providers"
        } else {
            "No matching providers"
        };
        let search = search.clone();
        div()
            .px(px(8.0))
            .py(px(4.0))
            .flex()
            .flex_col()
            .items_start()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(px(FOOTNOTE_TEXT))
                    .text_color(muted)
                    .child(message),
            )
            .child(
                Button::new("settings-clear-filters")
                    .label("Clear filters")
                    .ghost()
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        search.update(cx, |state, cx| state.set_value("", window, cx));
                    }),
            )
    });

    let search_field = Input::new(search)
        .prefix(Icon::new(IconName::Search).small().text_color(muted))
        .cleanable(true)
        .small();

    div()
        .id("settings-sidebar")
        .w(px(SIDEBAR_WIDTH))
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .bg(cx.theme().sidebar)
        .border_r_1()
        .border_color(cx.theme().sidebar_border)
        .child(
            div()
                .px(px(16.0))
                .pt(px(16.0))
                .pb(px(8.0))
                .child(search_field),
        )
        .child(
            div()
                .id("settings-sidebar-list")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .child(
                    div()
                        .px(px(8.0))
                        .pb(px(12.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .children(app_rows)
                        .child(providers_header)
                        .children(provider_rows)
                        .when_some(empty_state, |this, empty| this.child(empty)),
                ),
        )
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn sidebar_row(
    id: ElementId,
    target: SettingsPane,
    selected: bool,
    leading: AnyElement,
    title: SharedString,
    trailing: Option<AnyElement>,
    app_entity: &WeakEntity<AgentStatsApp>,
    cx: &App,
) -> AnyElement {
    let app_entity = app_entity.clone();
    let theme = cx.theme();
    div()
        .id(id)
        .h(px(28.0))
        .px(px(8.0))
        .rounded(px(6.0))
        .flex()
        .items_center()
        .gap(px(8.0))
        .text_size(px(BODY_TEXT))
        .text_color(theme.sidebar_foreground)
        .when(selected, |this| this.bg(theme.sidebar_accent))
        .when(!selected, |this| {
            this.hover(|style| style.bg(theme.sidebar_accent.opacity(0.5)))
        })
        .child(leading)
        .child(div().flex_1().min_w_0().truncate().child(title))
        .when_some(trailing, |this, trailing| this.child(trailing))
        .on_click(move |_, window, cx| select_pane(&app_entity, target, window, cx))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn render_sidebar_provider_row(
    app: &AgentStatsApp,
    provider: &ProviderState,
    index: usize,
    provider_count: usize,
    has_query: bool,
    pane: SettingsPane,
    app_entity: &WeakEntity<AgentStatsApp>,
    cx: &App,
) -> AnyElement {
    let provider_id = provider.config.id;
    let enabled = provider.is_enabled();
    let target = SettingsPane::Provider(provider_id);
    let theme = cx.theme();
    let icon_color = if enabled {
        theme.foreground
    } else {
        theme.muted_foreground
    };

    let status_indicator = provider
        .payload
        .as_ref()
        .and_then(|payload| payload.status.as_ref())
        .map(|status| status.indicator.clone());
    let trailing = div()
        .flex()
        .items_center()
        .gap(px(6.0))
        .when(app.is_provider_refreshing(provider_id) && enabled, |this| {
            this.child(Spinner::new().xsmall().color(theme.muted_foreground))
        })
        .when(enabled && app.settings.include_status, |this| {
            this.child(
                div()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(status_color(status_indicator.as_ref())),
            )
        })
        .into_any_element();

    let row = sidebar_row(
        ElementId::Name(format!("settings-provider-{provider_id}").into()),
        target,
        pane == target,
        provider_icon(provider_id, 16.0, icon_color),
        provider.metadata.display_name.into(),
        Some(trailing),
        app_entity,
        cx,
    );

    let can_reorder = !has_query;
    let is_first = index == 0;
    let is_last = index.saturating_add(1) >= provider_count;
    let app_entity = app_entity.clone();
    div()
        .id(ElementId::Name(
            format!("settings-provider-menu-{provider_id}").into(),
        ))
        .when(!enabled, |this| this.opacity(DISABLED_PROVIDER_OPACITY))
        .child(row)
        .context_menu(move |menu, _window, _cx| {
            let toggle_app = app_entity.clone();
            let up_app = app_entity.clone();
            let down_app = app_entity.clone();
            menu.item(
                PopupMenuItem::new(if enabled { "Disable" } else { "Enable" }).on_click(
                    move |_, _window, cx| {
                        update_app(&toggle_app, cx, |app, cx| {
                            app.update_provider_enabled(provider_id, !enabled, cx);
                        });
                    },
                ),
            )
            .separator()
            .item(
                PopupMenuItem::new("Move Up")
                    .disabled(!can_reorder || is_first)
                    .on_click(move |_, _window, cx| {
                        update_app(&up_app, cx, |app, cx| {
                            app.move_provider(provider_id, ProviderMoveDirection::Up, cx);
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Move Down")
                    .disabled(!can_reorder || is_last)
                    .on_click(move |_, _window, cx| {
                        update_app(&down_app, cx, |app, cx| {
                            app.move_provider(provider_id, ProviderMoveDirection::Down, cx);
                        });
                    }),
            )
        })
        .into_any_element()
}

fn icon_chip(icon: IconName, color: Hsla) -> AnyElement {
    div()
        .size(px(ICON_CHIP_SIDE))
        .flex_none()
        .rounded(px(5.0))
        .bg(color)
        .flex()
        .items_center()
        .justify_center()
        .child(Icon::new(icon).size(px(12.0)).text_color(gpui::white()))
        .into_any_element()
}

fn provider_icon(provider_id: ProviderId, side: f32, color: Hsla) -> AnyElement {
    svg()
        .flex_none()
        .size(px(side))
        .path(provider_icon_path(provider_id))
        .text_color(color)
        .into_any_element()
}

fn status_color(indicator: Option<&ProviderStatusIndicator>) -> Hsla {
    let color = match indicator {
        Some(ProviderStatusIndicator::None) => 0x34C759,
        Some(ProviderStatusIndicator::Minor) => 0xFFCC00,
        Some(ProviderStatusIndicator::Major) => 0xFF9500,
        Some(ProviderStatusIndicator::Critical) => 0xFF3B30,
        Some(ProviderStatusIndicator::Maintenance)
        | Some(ProviderStatusIndicator::Unknown)
        | None => 0x8E8E93,
    };
    gpui::rgb(color).into()
}

fn status_label(indicator: &ProviderStatusIndicator) -> &'static str {
    match indicator {
        ProviderStatusIndicator::None => "Operational",
        ProviderStatusIndicator::Minor => "Partial outage",
        ProviderStatusIndicator::Major => "Major outage",
        ProviderStatusIndicator::Critical => "Critical issue",
        ProviderStatusIndicator::Maintenance => "Maintenance",
        ProviderStatusIndicator::Unknown => "Status unknown",
    }
}

fn form_section(
    header: Option<SharedString>,
    rows: Vec<AnyElement>,
    footer: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let separator = theme.border.opacity(0.6);
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .when_some(header, |this, header| {
            this.child(
                div()
                    .px(px(2.0))
                    .text_size(px(BODY_TEXT))
                    .font_semibold()
                    .text_color(theme.foreground)
                    .child(header),
            )
        })
        .when(!rows.is_empty(), |this| {
            this.child(
                div()
                    .rounded(px(10.0))
                    .border_1()
                    .border_color(separator)
                    .bg(theme.group_box)
                    .flex()
                    .flex_col()
                    .children(rows.into_iter().enumerate().map(|(index, row)| {
                        div()
                            .px(px(12.0))
                            .py(px(9.0))
                            .when(index > 0, |this| this.border_t_1().border_color(separator))
                            .child(row)
                    })),
            )
        })
        .when_some(footer, |this, footer| {
            this.child(
                div()
                    .px(px(2.0))
                    .text_size(px(FOOTNOTE_TEXT))
                    .text_color(theme.muted_foreground)
                    .child(footer),
            )
        })
        .into_any_element()
}

fn form_row(label: AnyElement, control: Option<AnyElement>) -> AnyElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(16.0))
        .min_h(px(22.0))
        .child(div().flex_1().min_w_0().child(label))
        .when_some(control, |this, control| {
            this.child(div().flex_none().child(control))
        })
        .into_any_element()
}

fn row_label(title: impl Into<SharedString>, subtitle: Option<&str>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(BODY_TEXT))
                .text_color(theme.foreground)
                .child(title.into()),
        )
        .when_some(
            subtitle.filter(|text| !text.is_empty()),
            |this, subtitle| {
                this.child(
                    div()
                        .text_size(px(FOOTNOTE_TEXT))
                        .text_color(theme.muted_foreground)
                        .child(subtitle.to_string()),
                )
            },
        )
        .into_any_element()
}

fn info_row(label: &str, value: String, cx: &App) -> AnyElement {
    form_row(
        row_label(label.to_string(), None, cx),
        Some(
            div()
                .max_w(px(360.0))
                .text_size(px(BODY_TEXT))
                .text_color(cx.theme().muted_foreground)
                .text_right()
                .line_clamp(2)
                .child(value)
                .into_any_element(),
        ),
    )
}

struct PickerOption {
    label: SharedString,
    selected: bool,
    on_select: PickerHandler,
}

type PickerHandler = Rc<dyn Fn(&mut Window, &mut App)>;

fn menu_picker(id: impl Into<ElementId>, options: Vec<PickerOption>) -> AnyElement {
    let current = options
        .iter()
        .find(|option| option.selected)
        .map(|option| option.label.clone())
        .unwrap_or_default();
    let options = Rc::new(options);
    Button::new(id)
        .small()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(current)
                .child(Icon::new(IconName::ChevronsUpDown).size(px(12.0))),
        )
        .dropdown_menu(move |mut menu, _window, _cx| {
            for option in options.iter() {
                let on_select = option.on_select.clone();
                menu = menu.item(
                    PopupMenuItem::new(option.label.clone())
                        .checked(option.selected)
                        .on_click(move |_, window, cx| on_select(window, cx)),
                );
            }
            menu
        })
        .into_any_element()
}

fn render_general_pane(app: &AgentStatsApp, cx: &mut Context<AgentStatsApp>) -> AnyElement {
    let app_entity = cx.entity().downgrade();
    let cadence_options = REFRESH_CADENCES
        .iter()
        .map(|cadence| {
            let app_entity = app_entity.clone();
            let cadence = cadence.clone();
            PickerOption {
                label: cadence.label().into(),
                selected: app.settings.refresh_cadence == cadence,
                on_select: Rc::new(move |_window, cx| {
                    let cadence = cadence.clone();
                    update_app(&app_entity, cx, move |app, cx| {
                        let mut settings = app.settings.clone();
                        settings.refresh_cadence = cadence;
                        app.update_setting(settings, cx);
                    });
                }),
            }
        })
        .collect();

    let status_switch = Switch::new("settings-include-status")
        .checked(app.settings.include_status)
        .small()
        .on_click(cx.listener(|app, checked: &bool, _window, cx| {
            let mut settings = app.settings.clone();
            settings.include_status = *checked;
            app.update_setting(settings, cx);
        }));

    let manual_footer = (app.settings.refresh_cadence == RefreshCadence::Manual).then(|| {
        div()
            .child("Auto-refresh is off; use the menu's Refresh command.")
            .into_any_element()
    });

    let refreshing = form_section(
        Some("Refreshing".into()),
        vec![
            form_row(
                row_label("Refresh interval", None, cx),
                Some(menu_picker("settings-refresh-interval", cadence_options)),
            ),
            form_row(
                row_label(
                    "Check provider status",
                    Some("Polls provider status pages, surfacing incidents in the icon and menu."),
                    cx,
                ),
                Some(status_switch.into_any_element()),
            ),
        ],
        manual_footer,
        cx,
    );

    let version_footer = div()
        .pt(px(8.0))
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(FOOTNOTE_TEXT))
                .text_color(cx.theme().muted_foreground)
                .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
        )
        .child(
            Button::new("settings-quit")
                .label(format!("Quit {APP_TITLE}"))
                .primary()
                .small()
                .on_click(|_, _window, cx| cx.quit()),
        );

    div()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .child(refreshing)
        .child(version_footer)
        .into_any_element()
}

fn render_notifications_pane(app: &AgentStatsApp, cx: &mut Context<AgentStatsApp>) -> AnyElement {
    let threshold_input = Input::new(&app.alert_threshold_input)
        .suffix(Label::new("%").text_sm())
        .small()
        .w(px(96.0));
    let save_button = Button::new("settings-save-alert-threshold")
        .label("Save")
        .small()
        .on_click(cx.listener(|app, _event, window, cx| {
            app.save_alert_settings(window, cx);
        }));

    form_section(
        Some("Alerts".into()),
        vec![form_row(
            row_label(
                "Warn at",
                Some(
                    "Remaining percentage for session and weekly windows unless a provider overrides it.",
                ),
                cx,
            ),
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(threshold_input)
                    .child(save_button)
                    .into_any_element(),
            ),
        )],
        None,
        cx,
    )
}

fn render_menu_pane(app: &AgentStatsApp, cx: &mut Context<AgentStatsApp>) -> AnyElement {
    let app_entity = cx.entity().downgrade();
    let bool_option =
        |label: &'static str, selected: bool, apply: fn(&mut crate::settings::AppSettings)| {
            let app_entity = app_entity.clone();
            PickerOption {
                label: label.into(),
                selected,
                on_select: Rc::new(move |_window, cx| {
                    update_app(&app_entity, cx, |app, cx| {
                        let mut settings = app.settings.clone();
                        apply(&mut settings);
                        app.update_setting(settings, cx);
                    });
                }),
            }
        };

    let show_used = app.settings.show_used;
    let show_absolute_reset = app.settings.show_absolute_reset;
    let fill_options = vec![
        bool_option("As remaining", !show_used, |settings| {
            settings.show_used = false
        }),
        bool_option("As used", show_used, |settings| settings.show_used = true),
    ];
    let reset_options = vec![
        bool_option("Countdown", !show_absolute_reset, |settings| {
            settings.show_absolute_reset = false
        }),
        bool_option("Clock time", show_absolute_reset, |settings| {
            settings.show_absolute_reset = true
        }),
    ];

    form_section(
        Some("Usage".into()),
        vec![
            form_row(
                row_label("Usage bars fill", None, cx),
                Some(menu_picker("settings-usage-bars-fill", fill_options)),
            ),
            form_row(
                row_label("Reset times", None, cx),
                Some(menu_picker("settings-reset-times", reset_options)),
            ),
        ],
        None,
        cx,
    )
}

fn render_about_pane(cx: &App) -> AnyElement {
    let theme = cx.theme();
    div()
        .pt(px(40.0))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .size(px(64.0))
                .rounded(px(14.0))
                .bg(gpui::rgb(0x34C759))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    Icon::new(IconName::Info)
                        .size(px(36.0))
                        .text_color(gpui::white()),
                ),
        )
        .child(
            div()
                .text_size(px(20.0))
                .font_semibold()
                .text_color(theme.foreground)
                .child(APP_TITLE),
        )
        .child(
            div()
                .text_size(px(BODY_TEXT))
                .text_color(theme.muted_foreground)
                .child(format!("Version {}", env!("CARGO_PKG_VERSION"))),
        )
        .into_any_element()
}

fn render_provider_pane(
    provider: &ProviderState,
    app: &AgentStatsApp,
    window: &mut Window,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let provider_id = provider.config.id;
    let enabled = provider.is_enabled();
    let payload = provider.payload.as_ref();
    let usage = payload.and_then(|payload| payload.usage.as_ref());
    let now = OffsetDateTime::now_utc();
    let updated_text =
        provider_updated_text(usage, app.is_provider_refreshing(provider_id), payload, now);

    let mut sections = vec![form_section(
        None,
        provider_overview_rows(
            provider,
            payload,
            usage,
            enabled,
            app.is_provider_refreshing(provider_id),
            &updated_text,
            cx,
        ),
        None,
        cx,
    )];

    sections.push(form_section(
        Some("Usage".into()),
        provider_usage_rows(provider_id, usage, payload, enabled, app, now, cx),
        None,
        cx,
    ));

    if let Some(error) = payload.and_then(|payload| payload.error.as_ref()) {
        sections.push(form_section(
            None,
            vec![render_provider_error(provider, &error.message, window, cx)],
            None,
            cx,
        ));
    }

    let spec = provider_settings_spec(provider_id);
    let form = app.provider_forms.get(&provider_id);

    let mut connection_rows = Vec::new();
    if let Some(form) = form.filter(|_| !spec.source_modes.is_empty()) {
        let app_entity = cx.entity().downgrade();
        let options = spec
            .source_modes
            .iter()
            .map(|mode| {
                let app_entity = app_entity.clone();
                let mode = mode.clone();
                PickerOption {
                    label: source_mode_label(&mode).into(),
                    selected: form.source_mode == mode,
                    on_select: Rc::new(move |_window, cx| {
                        let mode: ProviderSourceMode = mode.clone();
                        update_app(&app_entity, cx, move |app, cx| {
                            app.update_provider_source_mode(provider_id, mode, cx);
                        });
                    }),
                }
            })
            .collect();
        connection_rows.push(form_row(
            row_label("Source", None, cx),
            Some(menu_picker(
                ElementId::Name(format!("settings-source-{provider_id}").into()),
                options,
            )),
        ));
    }
    if provider_id == ProviderId::Copilot {
        connection_rows.push(render_copilot_device_flow(app, cx));
    }
    if !connection_rows.is_empty() {
        sections.push(form_section(
            Some("Connection".into()),
            connection_rows,
            None,
            cx,
        ));
    }

    if let Some(token_accounts) = render_token_accounts_section(provider, app, cx) {
        sections.push(token_accounts);
    }

    if let Some(form) = form {
        let mut field = |title: &str, input: Input| {
            sections.push(form_section(
                Some(title.to_string().into()),
                vec![input.appearance(false).w_full().into_any_element()],
                None,
                cx,
            ));
        };
        if spec.show_cookie_header {
            field(
                "Cookie header",
                Input::new(&form.cookie_header)
                    .mask_toggle()
                    .cleanable(true),
            );
        }
        if spec.show_api_key {
            field(
                "API key",
                Input::new(&form.api_key).mask_toggle().cleanable(true),
            );
        }
        if spec.show_region {
            field("Region", Input::new(&form.region).cleanable(true));
        }
        if spec.show_workspace_id {
            field(
                "Workspace ID",
                Input::new(&form.workspace_id).cleanable(true),
            );
        }

        if spec.show_alert_threshold {
            sections.push(form_section(
                Some("Quota warnings".into()),
                vec![form_row(
                    row_label("Warn at", None, cx),
                    Some(
                        Input::new(&form.alert_threshold_percent)
                            .suffix(Label::new("%").text_sm())
                            .small()
                            .w(px(96.0))
                            .into_any_element(),
                    ),
                )],
                Some(
                    div()
                        .child("Uses the global quota warning settings unless customized here.")
                        .into_any_element(),
                ),
                cx,
            ));
        }

        if spec.is_visible() {
            sections.push(
                div()
                    .flex()
                    .justify_end()
                    .child(
                        Button::new(ElementId::Name(
                            format!("settings-save-{provider_id}").into(),
                        ))
                        .label("Save")
                        .primary()
                        .small()
                        .on_click(cx.listener(
                            move |app, _event, _window, cx| {
                                app.save_provider_settings(provider_id, cx);
                            },
                        )),
                    )
                    .into_any_element(),
            );
        }
    }

    div()
        .flex()
        .flex_col()
        .gap(px(20.0))
        .children(sections)
        .into_any_element()
}

fn provider_overview_rows(
    provider: &ProviderState,
    payload: Option<&ProviderPayload>,
    usage: Option<&UsageSnapshot>,
    enabled: bool,
    refreshing: bool,
    updated_text: &str,
    cx: &mut Context<AgentStatsApp>,
) -> Vec<AnyElement> {
    let provider_id = provider.config.id;
    let theme = cx.theme();
    let detail_line = payload
        .and_then(|payload| payload.version.as_deref())
        .filter(|version| !version.trim().is_empty())
        .map(|version| format!("{} {}", provider.metadata.display_name, version.trim()))
        .or_else(|| {
            payload
                .map(|payload| payload.source.trim().to_string())
                .filter(|source| !source.is_empty())
        });
    let subtitle = match detail_line {
        Some(detail_line) => format!("{detail_line} • {updated_text}"),
        None => updated_text.to_string(),
    };

    let header = div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .py(px(2.0))
        .child(provider_icon(provider_id, 28.0, theme.muted_foreground))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .child(
                    div()
                        .text_size(px(15.0))
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(provider.metadata.display_name),
                )
                .child(
                    div()
                        .text_size(px(FOOTNOTE_TEXT))
                        .text_color(theme.muted_foreground)
                        .truncate()
                        .child(subtitle),
                ),
        )
        .child(
            Button::new(ElementId::Name(
                format!("settings-refresh-{provider_id}").into(),
            ))
            .icon(IconName::RefreshCw)
            .ghost()
            .small()
            .tooltip("Refresh")
            .loading(refreshing)
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.refresh_provider(provider_id, cx);
            })),
        )
        .child(
            Switch::new(ElementId::Name(
                format!("settings-enabled-{provider_id}").into(),
            ))
            .checked(enabled)
            .small()
            .accessibility_label("Enabled")
            .on_click(cx.listener(move |app, checked: &bool, _window, cx| {
                app.update_provider_enabled(provider_id, *checked, cx);
            })),
        )
        .into_any_element();

    let mut rows = vec![header];
    if let Some(payload) = payload {
        if !payload.source.trim().is_empty() {
            rows.push(info_row("Source", payload.source.trim().to_string(), cx));
        }
        if let Some(version) = payload
            .version
            .as_deref()
            .filter(|version| !version.trim().is_empty())
        {
            rows.push(info_row("Version", version.trim().to_string(), cx));
        }
    }
    rows.push(info_row("Updated", updated_text.to_string(), cx));
    if let Some(status) = payload.and_then(|payload| payload.status.as_ref()) {
        let value = status
            .description
            .as_deref()
            .map(str::trim)
            .filter(|description| !description.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| status_label(&status.indicator).to_string());
        rows.push(info_row("Status", value, cx));
    }
    if let Some(account) = provider_account_text(payload, usage) {
        rows.push(info_row("Account", account, cx));
    }
    if let Some(login_method) = usage
        .and_then(|usage| usage.identity.as_ref())
        .and_then(|identity| identity.login_method.as_deref())
        .map(str::trim)
        .filter(|method| !method.is_empty())
    {
        let label = if provider_id == ProviderId::Kiro {
            "Auth"
        } else {
            "Plan"
        };
        rows.push(info_row(label, login_method.to_string(), cx));
    }
    rows
}

fn provider_account_text(
    payload: Option<&ProviderPayload>,
    usage: Option<&UsageSnapshot>,
) -> Option<String> {
    let identity = usage.and_then(|snapshot| snapshot.identity.as_ref());
    let non_empty = |value: Option<&String>| {
        value
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    non_empty(identity.and_then(|identity| identity.account_email.as_ref()))
        .or_else(|| non_empty(payload.and_then(|payload| payload.account.as_ref())))
        .or_else(|| non_empty(identity.and_then(|identity| identity.account_organization.as_ref())))
}

fn provider_updated_text(
    usage: Option<&UsageSnapshot>,
    refreshing: bool,
    payload: Option<&ProviderPayload>,
    now: OffsetDateTime,
) -> String {
    if let Some(usage) = usage {
        return format_updated(usage.updated_at, now);
    }
    if refreshing {
        return "Refreshing".to_string();
    }
    if payload.is_some_and(|payload| payload.error.is_some()) {
        return "Unavailable".to_string();
    }
    "Not fetched yet".to_string()
}

fn format_updated(updated_at: OffsetDateTime, now: OffsetDateTime) -> String {
    let seconds = (now - updated_at).whole_seconds().abs();
    if seconds < 60 {
        return "Updated just now".to_string();
    }
    if seconds < 60 * 60 {
        return format!("Updated {}m ago", seconds / 60);
    }
    if seconds < 60 * 60 * 24 {
        return format!("Updated {}h ago", seconds / 3600);
    }
    time::format_description::parse("[hour repr:12]:[minute padding:zero] [period]")
        .ok()
        .and_then(|format| updated_at.format(&format).ok())
        .map(|text| format!("Updated {text}"))
        .unwrap_or_else(|| "Updated".to_string())
}

fn provider_usage_rows(
    provider_id: ProviderId,
    usage: Option<&UsageSnapshot>,
    payload: Option<&ProviderPayload>,
    enabled: bool,
    app: &AgentStatsApp,
    now: OffsetDateTime,
    cx: &App,
) -> Vec<AnyElement> {
    let mut rows = Vec::new();
    if let Some(usage) = usage {
        let tertiary_title = if provider_id == ProviderId::Claude {
            "Sonnet"
        } else {
            "Tertiary"
        };
        let windows = [
            ("Session", usage.primary.as_ref()),
            ("Weekly", usage.secondary.as_ref()),
            (tertiary_title, usage.tertiary.as_ref()),
        ];
        for (title, window) in windows {
            if let Some(window) = window {
                rows.push(render_metric_row(provider_id, title, window, app, now, cx));
            }
        }
        if let Some(presentation) = usage.reset_credits.as_ref().and_then(|snapshot| {
            super::tray_format::reset_credits_presentation(
                snapshot,
                app.settings.show_absolute_reset,
                now,
            )
        }) {
            rows.push(info_row(
                "Limit Reset Credits",
                format!("{} available", presentation.count),
                cx,
            ));
            rows.push(
                div()
                    .text_size(px(FOOTNOTE_TEXT))
                    .text_color(cx.theme().muted_foreground)
                    .children(
                        presentation
                            .expiries
                            .iter()
                            .enumerate()
                            .map(|(index, line)| div().child(format!("{}. {line}", index + 1))),
                    )
                    .into_any_element(),
            );
        }
    }
    if let Some(credits) = payload.and_then(|payload| payload.credits.as_ref()) {
        rows.push(info_row(
            "Credits",
            format!("{:.2} left", credits.remaining),
            cx,
        ));
    }

    if rows.is_empty() {
        let placeholder = if !enabled {
            "Disabled — no recent data"
        } else if app.is_provider_refreshing(provider_id) {
            "Refreshing"
        } else {
            "No usage yet"
        };
        rows.push(
            div()
                .text_size(px(FOOTNOTE_TEXT))
                .text_color(cx.theme().muted_foreground)
                .child(placeholder)
                .into_any_element(),
        );
    }
    rows
}

fn render_metric_row(
    provider_id: ProviderId,
    title: &str,
    window: &RateWindow,
    app: &AgentStatsApp,
    now: OffsetDateTime,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let show_used = app.settings.show_used;
    let percent = if show_used {
        window.used_percent
    } else {
        window.remaining_percent()
    };
    let percent = percent.clamp(0.0, 100.0);
    let suffix = if show_used { "used" } else { "left" };
    let reset_text = format_reset(window, app.settings.show_absolute_reset, now);

    div()
        .py(px(2.0))
        .flex()
        .flex_col()
        .gap(px(4.0))
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(BODY_TEXT))
                        .font_semibold()
                        .text_color(theme.foreground)
                        .child(title.to_string()),
                )
                .when_some(reset_text, |this, reset_text| {
                    this.child(
                        div()
                            .text_size(px(FOOTNOTE_TEXT))
                            .text_color(theme.muted_foreground)
                            .truncate()
                            .child(reset_text),
                    )
                }),
        )
        .child(
            Progress::new(ElementId::Name(
                format!("settings-metric-{provider_id}-{title}").into(),
            ))
            .value(percent as f32),
        )
        .child(
            div()
                .text_size(px(FOOTNOTE_TEXT))
                .text_color(theme.muted_foreground)
                .child(format!("{percent:.0}% {suffix}")),
        )
        .into_any_element()
}

fn format_reset(window: &RateWindow, show_absolute: bool, now: OffsetDateTime) -> Option<String> {
    if let Some(description) = window.reset_description.as_deref() {
        let trimmed = description.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.to_lowercase().starts_with("resets") {
            return Some(trimmed.to_string());
        }
        return Some(format!("Resets {trimmed}"));
    }
    let resets_at = window.resets_at?;
    if show_absolute
        && let Some(text) =
            time::format_description::parse("[hour repr:12]:[minute padding:zero] [period]")
                .ok()
                .and_then(|format| resets_at.format(&format).ok())
    {
        return Some(format!("Resets at {text}"));
    }
    let remaining = resets_at - now;
    if remaining.is_negative() {
        return Some("Resetting soon".to_string());
    }
    let hours = remaining.whole_hours();
    let minutes = (remaining - Duration::hours(hours)).whole_minutes();
    if hours > 0 {
        Some(format!("Resets in {hours}h {minutes}m"))
    } else {
        Some(format!("Resets in {minutes}m"))
    }
}

fn render_provider_error(
    provider: &ProviderState,
    message: &str,
    window: &mut Window,
    cx: &mut Context<AgentStatsApp>,
) -> AnyElement {
    let provider_id = provider.config.id;
    let expansion = window.use_keyed_state(
        ElementId::Name(format!("settings-error-expanded-{provider_id}").into()),
        cx,
        |_, _| ProviderErrorExpansion { expanded: false },
    );
    let expanded = expansion.read(cx).expanded;
    let theme = cx.theme();
    let full = message.trim().to_string();
    let preview_line_count = 3;
    let is_long = full.lines().count() > preview_line_count || full.chars().count() > 240;
    let copy_text = full.clone();

    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(FOOTNOTE_TEXT))
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(format!(
                            "Last {} fetch failed:",
                            provider.metadata.display_name
                        )),
                )
                .child(
                    Button::new(ElementId::Name(
                        format!("settings-copy-error-{provider_id}").into(),
                    ))
                    .icon(IconName::Copy)
                    .ghost()
                    .xsmall()
                    .tooltip("Copy error")
                    .on_click(move |_, _window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                    }),
                ),
        )
        .child(
            div()
                .text_size(px(FOOTNOTE_TEXT))
                .text_color(theme.muted_foreground)
                .when(!expanded, |this| this.line_clamp(preview_line_count))
                .child(full),
        )
        .when(is_long, |this| {
            this.child(
                div().child(
                    Button::new(ElementId::Name(
                        format!("settings-error-toggle-{provider_id}").into(),
                    ))
                    .label(if expanded {
                        "Hide details"
                    } else {
                        "Show details"
                    })
                    .link()
                    .xsmall()
                    .on_click(move |_, _window, cx| {
                        expansion.update(cx, |state, cx| {
                            state.expanded = !state.expanded;
                            cx.notify();
                        });
                    }),
                ),
            )
        })
        .into_any_element()
}

fn render_token_accounts_section(
    provider: &ProviderState,
    app: &AgentStatsApp,
    cx: &mut Context<AgentStatsApp>,
) -> Option<AnyElement> {
    let provider_id = provider.config.id;
    let support = token_account_support(provider_id)?;
    let form = app.token_account_forms.get(&provider_id)?;
    let theme = cx.theme().clone();

    let accounts = provider
        .config
        .token_accounts
        .as_ref()
        .map(|data| data.accounts.as_slice())
        .unwrap_or(&[]);
    let active_index = provider
        .config
        .token_accounts
        .as_ref()
        .map(|data| data.active_index)
        .unwrap_or(0)
        .min(accounts.len().saturating_sub(1));

    let mut rows: Vec<AnyElement> = Vec::new();
    if accounts.is_empty() {
        rows.push(
            div()
                .text_size(px(FOOTNOTE_TEXT))
                .text_color(theme.muted_foreground)
                .child("No token accounts yet.")
                .into_any_element(),
        );
    }
    for (index, account) in accounts.iter().enumerate() {
        let active = index == active_index;
        let indicator = if active {
            Icon::new(IconName::CircleCheck)
                .size(px(13.0))
                .text_color(theme.primary)
        } else {
            Icon::new(IconName::Square)
                .size(px(13.0))
                .text_color(theme.muted_foreground)
        };
        let select = div()
            .id(ElementId::Name(
                format!("settings-token-account-{provider_id}-{index}").into(),
            ))
            .flex_1()
            .flex()
            .items_center()
            .gap(px(8.0))
            .cursor_pointer()
            .child(indicator)
            .child(
                div()
                    .text_size(px(FOOTNOTE_TEXT))
                    .text_color(theme.foreground)
                    .when(active, |this| this.font_semibold())
                    .child(account.label.clone()),
            )
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.set_active_token_account(provider_id, index, cx);
            }));
        let remove = Some({
            Button::new(ElementId::Name(
                format!("settings-token-remove-{provider_id}-{index}").into(),
            ))
            .label("Remove")
            .small()
            .on_click(cx.listener(move |app, _event, _window, cx| {
                app.remove_token_account(provider_id, index, cx);
            }))
            .into_any_element()
        });
        rows.push(
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .child(select)
                .when_some(remove, |this, remove| this.child(remove))
                .into_any_element(),
        );
    }

    let can_add = !form.token.read(cx).value().trim().is_empty();
    rows.push(
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(Input::new(&form.label).small().w(px(160.0)))
            .child(
                div()
                    .flex_1()
                    .child(Input::new(&form.token).mask_toggle().small()),
            )
            .child(
                Button::new(ElementId::Name(
                    format!("settings-token-add-{provider_id}").into(),
                ))
                .label("Add")
                .small()
                .disabled(!can_add)
                .on_click(cx.listener(move |app, _event, window, cx| {
                    app.add_token_account(provider_id, window, cx);
                })),
            )
            .into_any_element(),
    );

    let subtitle = support.subtitle.trim();
    let footer =
        (!subtitle.is_empty()).then(|| div().child(subtitle.to_string()).into_any_element());
    Some(form_section(Some(support.title.into()), rows, footer, cx))
}

fn render_copilot_device_flow(app: &AgentStatsApp, cx: &mut Context<AgentStatsApp>) -> AnyElement {
    let theme = cx.theme().clone();
    let code_box = |text: String, size: f32| {
        div()
            .rounded(px(6.0))
            .bg(theme.primary.opacity(0.12))
            .px(px(10.0))
            .py(px(6.0))
            .text_size(px(size))
            .font_semibold()
            .text_color(theme.foreground)
            .child(text)
    };
    let caption = |text: &str| {
        div()
            .text_size(px(BODY_TEXT))
            .text_color(theme.foreground)
            .child(text.to_string())
    };

    match &app.copilot_device_flow {
        CopilotDeviceFlowState::Idle => {
            let has_token = app
                .config
                .providers
                .iter()
                .find(|provider| provider.id == ProviderId::Copilot)
                .and_then(|provider| provider.api_key.as_ref())
                .is_some_and(|key| !key.trim().is_empty());
            let label = if has_token {
                "Sign in again with GitHub"
            } else {
                "Sign in with GitHub"
            };
            form_row(
                row_label("GitHub account", None, cx),
                Some(
                    Button::new("settings-copilot-sign-in")
                        .label(label)
                        .small()
                        .on_click(cx.listener(|app, _event, _window, cx| {
                            app.start_copilot_device_flow(cx);
                        }))
                        .into_any_element(),
                ),
            )
        }
        CopilotDeviceFlowState::RequestingCode => form_row(
            caption("Requesting device code…").into_any_element(),
            Some(Spinner::new().small().into_any_element()),
        ),
        CopilotDeviceFlowState::ShowingCode {
            user_code,
            verification_uri,
            ..
        } => {
            let user_code = user_code.clone();
            let verification_uri = verification_uri.clone();
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(caption("Enter this code on GitHub:"))
                .child(div().flex().child(code_box(user_code.clone(), 17.0)))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .child(
                            Button::new("settings-copilot-open-browser")
                                .label("Open Browser & Start")
                                .primary()
                                .small()
                                .on_click(cx.listener(move |app, _event, _window, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        user_code.clone(),
                                    ));
                                    cx.open_url(&verification_uri);
                                    app.start_copilot_polling(cx);
                                })),
                        )
                        .child(
                            Button::new("settings-copilot-cancel-code")
                                .label("Cancel")
                                .small()
                                .on_click(cx.listener(|app, _event, _window, cx| {
                                    app.cancel_copilot_device_flow(cx);
                                })),
                        ),
                )
                .into_any_element()
        }
        CopilotDeviceFlowState::Polling { user_code } => div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(Spinner::new().small())
                    .child(caption("Waiting for authentication…")),
            )
            .child(
                div()
                    .flex()
                    .child(code_box(format!("Code: {user_code}"), BODY_TEXT)),
            )
            .child(
                div().child(
                    Button::new("settings-copilot-cancel-polling")
                        .label("Cancel")
                        .small()
                        .on_click(cx.listener(|app, _event, _window, cx| {
                            app.cancel_copilot_device_flow(cx);
                        })),
                ),
            )
            .into_any_element(),
        CopilotDeviceFlowState::Success => form_row(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Icon::new(IconName::CircleCheck)
                        .small()
                        .text_color(theme.success),
                )
                .child(caption("Login successful!"))
                .into_any_element(),
            None,
        ),
        CopilotDeviceFlowState::Error(message) => form_row(
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    Icon::new(IconName::CircleAlert)
                        .small()
                        .text_color(theme.danger),
                )
                .child(
                    div()
                        .text_size(px(BODY_TEXT))
                        .text_color(theme.foreground)
                        .child(message.clone()),
                )
                .into_any_element(),
            Some(
                Button::new("settings-copilot-retry")
                    .label("Try again")
                    .small()
                    .on_click(cx.listener(|app, _event, _window, cx| {
                        app.start_copilot_device_flow(cx);
                    }))
                    .into_any_element(),
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::SettingsPane;
    use agent_stats_core::provider_metadata::ProviderId;

    #[test]
    fn pane_tokens_round_trip() {
        let panes = [
            SettingsPane::General,
            SettingsPane::Notifications,
            SettingsPane::Menu,
            SettingsPane::About,
            SettingsPane::Provider(ProviderId::Claude),
            SettingsPane::Provider(ProviderId::VertexAI),
        ];
        for pane in panes {
            assert_eq!(
                SettingsPane::from_persistence_token(&pane.persistence_token()),
                Some(pane)
            );
        }
    }

    #[test]
    fn unknown_pane_tokens_are_rejected() {
        assert_eq!(SettingsPane::from_persistence_token(""), None);
        assert_eq!(SettingsPane::from_persistence_token("plugins"), None);
        assert_eq!(SettingsPane::from_persistence_token("provider:nope"), None);
    }

    #[test]
    fn remembered_provider_falls_back_when_not_configured() {
        let configured = [ProviderId::Codex, ProviderId::Claude];
        assert_eq!(
            SettingsPane::Provider(ProviderId::Claude).resolve(&configured),
            SettingsPane::Provider(ProviderId::Claude)
        );
        assert_eq!(
            SettingsPane::Provider(ProviderId::Kiro).resolve(&configured),
            SettingsPane::General
        );
        assert_eq!(SettingsPane::Menu.resolve(&[]), SettingsPane::Menu);
    }
}
