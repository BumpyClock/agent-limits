use agent_stats_core::backend::{FetchRequest, fetch_native_usage, fetch_usage};
use agent_stats_core::config::{
    AppConfig, ProviderCookieSource, ProviderSourceMode, TokenAccountData, TokenAccountEntry,
};
use agent_stats_core::models::{ProviderErrorPayload, ProviderPayload};
use agent_stats_core::provider_metadata::{ProviderId, ProviderMetadata, provider_metadata};
use agent_stats_core::{DeviceFlowPollResult, poll_for_token, request_device_code};
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Global, ParentElement, ScrollHandle,
    Subscription, Task, Window,
};
use gpui_component::WindowExt;
use gpui_component::input::InputState;
use gpui_component::label::Label;
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration as StdDuration;
use time::OffsetDateTime;
use uuid::Uuid;

use super::forms::{build_provider_forms, build_token_account_forms};
use super::history;
use super::settings_ui::SettingsPane;
use super::types::{
    AppViewMode, CopilotDeviceFlowState, ProviderMoveDirection, ProviderSettingsForm,
    ProviderState, TokenAccountForm,
};
use crate::app::APP_TITLE;
use crate::settings::{AppSettings, SettingsWindowState};

pub(crate) struct AgentStatsApp {
    pub(crate) providers: Vec<ProviderState>,
    pub(crate) config: AppConfig,
    pub(crate) settings: AppSettings,
    pub(crate) provider_forms: HashMap<ProviderId, ProviderSettingsForm>,
    pub(crate) token_account_forms: HashMap<ProviderId, TokenAccountForm>,
    pub(crate) alert_threshold_input: Entity<InputState>,
    pub(crate) last_refresh: Option<OffsetDateTime>,
    pub(crate) refreshing: bool,
    pub(crate) error: Option<String>,
    pub(crate) history_error: Option<String>,
    pub(crate) save_error: Option<String>,
    pub(crate) copilot_device_flow: CopilotDeviceFlowState,
    pub(crate) copilot_device_flow_task: Option<Task<()>>,
    pub(crate) copilot_token_to_sync: Option<String>,
    pub(crate) view_mode: AppViewMode,
    pub(crate) preview_active_provider: Option<ProviderId>,
    pub(crate) main_scroll_handle: ScrollHandle,
    pub(crate) pending_main_provider_focus: Option<ProviderId>,
    pub(crate) history_range_days: u32,
    pub(crate) history_scroll_handle: ScrollHandle,
    pub(crate) preview_focus_handle: Option<FocusHandle>,
    pub(crate) preview_focus_subscription: Option<Subscription>,
    pub(crate) settings_pane: SettingsPane,
    pub(crate) refreshing_providers: HashSet<String>,
}

#[derive(Clone, Default)]
pub(crate) struct SharedUsageSnapshot {
    pub(crate) payloads: HashMap<String, ProviderPayload>,
    pub(crate) last_refresh: Option<OffsetDateTime>,
    pub(crate) refreshing: bool,
    pub(crate) error: Option<String>,
    pub(crate) history_error: Option<String>,
    pub(crate) refreshing_providers: HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RefreshScope {
    All,
    Provider(String),
}

#[derive(Default)]
struct RefreshQueue {
    active: Option<RefreshScope>,
    pending: VecDeque<RefreshScope>,
}

impl RefreshQueue {
    fn request(&mut self, scope: RefreshScope) {
        if scope == RefreshScope::All {
            self.pending.clear();
        }
        if !self.pending.contains(&RefreshScope::All) && !self.pending.contains(&scope) {
            self.pending.push_back(scope);
        }
    }

    fn start_next(&mut self) -> Option<RefreshScope> {
        if self.active.is_some() {
            return None;
        }
        self.active = self.pending.pop_front();
        self.active.clone()
    }
}

pub(crate) struct SharedUsageState {
    payloads: HashMap<String, ProviderPayload>,
    last_refresh: Option<OffsetDateTime>,
    error: Option<String>,
    history_error: Option<String>,
    refresh: RefreshQueue,
    settings: AppSettings,
    config: AppConfig,
    revision: u64,
    cadence_task: Option<Task<()>>,
}

impl Global for SharedUsageState {}

impl SharedUsageState {
    pub(crate) fn load() -> Self {
        let config = AppConfig::load_or_default().unwrap_or_else(|error| {
            log::error!("Failed to load config: {error}");
            AppConfig::default_config()
        });
        Self::new(AppSettings::load(), config)
    }

    fn new(settings: AppSettings, config: AppConfig) -> Self {
        Self {
            payloads: HashMap::new(),
            last_refresh: None,
            error: None,
            history_error: None,
            refresh: RefreshQueue::default(),
            settings,
            config,
            revision: 0,
            cadence_task: None,
        }
    }

    fn snapshot(&self) -> SharedUsageSnapshot {
        SharedUsageSnapshot {
            payloads: self.payloads.clone(),
            last_refresh: self.last_refresh,
            refreshing: self.refresh.active == Some(RefreshScope::All),
            error: self.error.clone(),
            history_error: self.history_error.clone(),
            refreshing_providers: match &self.refresh.active {
                Some(RefreshScope::Provider(provider)) => HashSet::from([provider.clone()]),
                _ => HashSet::new(),
            },
        }
    }

    fn complete_history(&mut self, result: Result<(), String>) {
        self.history_error = result.err();
    }

    fn complete(
        &mut self,
        scope: &RefreshScope,
        revision: u64,
        result: Result<Vec<ProviderPayload>, String>,
    ) -> Option<Vec<ProviderPayload>> {
        self.refresh.active = None;
        // A committed config queues a new full fetch. Old credentials must not publish results.
        if revision != self.revision {
            return None;
        }
        match (scope, result) {
            (RefreshScope::All, Ok(payloads)) => {
                self.payloads = payloads
                    .iter()
                    .cloned()
                    .map(|payload| (payload.provider.clone(), payload))
                    .collect();
                self.last_refresh = Some(OffsetDateTime::now_utc());
                self.error = None;
                Some(payloads)
            }
            (RefreshScope::All, Err(error)) => {
                self.error = Some(error);
                None
            }
            (RefreshScope::Provider(provider), result) => {
                let payloads =
                    result.unwrap_or_else(|error| vec![provider_error_payload(provider, &error)]);
                merge_provider_payloads(&mut self.payloads, provider, &payloads);
                Some(payloads)
            }
        }
    }
}

pub(crate) fn schedule_refresh_loop(cx: &mut App) {
    let shared = cx.global_mut::<SharedUsageState>();
    shared.cadence_task = None;
    let Some(duration) = shared.settings.refresh_cadence.duration() else {
        return;
    };
    let task = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(duration).await;
            cx.update(|cx| request_refresh(RefreshScope::All, cx));
        }
    });
    cx.global_mut::<SharedUsageState>().cadence_task = Some(task);
}

fn publish_usage(cx: &mut App) {
    // Requests can originate inside a view update. Publish after its lease has ended.
    cx.defer(|cx| {
        let snapshot = cx.global::<SharedUsageState>().snapshot();
        sync_tray(cx);
        super::sync_windows_after_usage_change(snapshot, cx);
    });
}

pub(crate) fn sync_tray(cx: &mut App) {
    let shared = cx.global::<SharedUsageState>();
    let snapshot = shared.snapshot();
    let providers = build_provider_states(&shared.config);
    let settings = shared.settings.clone();
    super::tray::sync_tray_from_snapshot(&snapshot, &providers, &settings, cx);
}

pub(crate) fn refresh_all(cx: &mut App) {
    request_refresh(RefreshScope::All, cx);
}

fn request_refresh(scope: RefreshScope, cx: &mut App) {
    cx.global_mut::<SharedUsageState>().refresh.request(scope);
    start_next_refresh(cx);
    publish_usage(cx);
}

fn start_next_refresh(cx: &mut App) {
    let shared = cx.global_mut::<SharedUsageState>();
    let Some(scope) = shared.refresh.start_next() else {
        return;
    };
    let revision = shared.revision;
    let request = FetchRequest {
        include_status: shared.settings.include_status,
        provider: match &scope {
            RefreshScope::All => None,
            RefreshScope::Provider(provider) => Some(provider.clone()),
        },
        ..Default::default()
    };
    if scope == RefreshScope::All {
        shared.error = None;
    }
    let use_native = std::env::var("AGENT_STATS_BACKEND_MODE")
        .map(|mode| mode != "codexbar")
        .unwrap_or(true);
    let task = cx.background_spawn(async move {
        let result = if use_native {
            fetch_native_usage(request)
        } else {
            fetch_usage(request)
        };
        result
            .map(|result| result.payloads)
            .map_err(|error| error.to_string())
    });
    cx.spawn(async move |cx| {
        let result = task.await;
        let history_payloads = cx.update(|cx| {
            let shared = cx.global_mut::<SharedUsageState>();
            let payloads = shared.complete(&scope, revision, result);
            let retention_days = shared.settings.history_retention_days;
            if payloads.is_some() {
                let mut providers = build_provider_states(&shared.config);
                for provider in &mut providers {
                    provider.payload = shared
                        .payloads
                        .get(&provider.config.id.to_string())
                        .cloned();
                }
                super::alerts::handle_limit_alerts(&providers, &shared.settings);
            }
            start_next_refresh(cx);
            publish_usage(cx);
            payloads.map(|payloads| (payloads, retention_days))
        });
        if let Some((payloads, retention_days)) = history_payloads {
            let result = cx
                .background_spawn(async move {
                    history::snapshot_usage(&payloads, retention_days)
                        .map_err(|error| format!("Failed to save history: {error:#}"))
                })
                .await;
            if let Err(error) = &result {
                log::error!("{error}");
            }
            cx.update(|cx| {
                cx.global_mut::<SharedUsageState>().complete_history(result);
                publish_usage(cx);
            });
        }
    })
    .detach();
}

impl AgentStatsApp {
    pub(crate) fn new(
        window: &mut Window,
        view_mode: AppViewMode,
        initial_main_provider: Option<ProviderId>,
        cx: &mut Context<Self>,
    ) -> Self {
        if cx.try_global::<SharedUsageState>().is_none() {
            cx.set_global(SharedUsageState::load());
            schedule_refresh_loop(cx);
        }
        let shared = cx.global::<SharedUsageState>();
        let settings = shared.settings.clone();
        let config = shared.config.clone();
        let providers = build_provider_states(&config);
        let provider_forms = build_provider_forms(&config, window, cx);
        let token_account_forms = build_token_account_forms(&config, window, cx);
        let alert_threshold_text = settings.alert_threshold_percent.to_string();
        let alert_threshold_input = super::forms::build_input_state(
            window,
            cx,
            Some(alert_threshold_text.as_str()),
            "Default threshold (%)",
            false,
        );
        let preview_active_provider = providers
            .iter()
            .find(|provider| {
                provider
                    .config
                    .enabled
                    .unwrap_or(provider.metadata.default_enabled)
            })
            .map(|provider| provider.config.id);
        let pending_main_provider_focus = if view_mode == AppViewMode::Main {
            initial_main_provider
        } else {
            None
        };

        let preview_focus_handle = if view_mode == AppViewMode::Preview {
            Some(cx.focus_handle())
        } else {
            None
        };
        let settings_pane = if view_mode == AppViewMode::Settings {
            let provider_ids: Vec<ProviderId> = providers
                .iter()
                .map(|provider| provider.config.id)
                .collect();
            let pane = SettingsWindowState::load()
                .selected_pane
                .as_deref()
                .and_then(SettingsPane::from_persistence_token)
                .map(|pane| pane.resolve(&provider_ids))
                .unwrap_or(SettingsPane::General);
            window.set_window_title(&pane.title());
            pane
        } else {
            SettingsPane::General
        };
        let shared_snapshot = cx
            .try_global::<SharedUsageState>()
            .map(|state| state.snapshot());
        let mut app = Self {
            providers,
            config,
            settings,
            provider_forms,
            token_account_forms,
            alert_threshold_input,
            last_refresh: None,
            refreshing: false,
            error: None,
            history_error: None,
            save_error: None,
            copilot_device_flow: CopilotDeviceFlowState::Idle,
            copilot_device_flow_task: None,
            copilot_token_to_sync: None,
            view_mode,
            preview_active_provider,
            main_scroll_handle: ScrollHandle::new(),
            pending_main_provider_focus,
            history_range_days: 30,
            history_scroll_handle: ScrollHandle::new(),
            preview_focus_handle,
            preview_focus_subscription: None,
            settings_pane,
            refreshing_providers: HashSet::new(),
        };
        if let Some(snapshot) = shared_snapshot.as_ref() {
            app.apply_shared_snapshot(snapshot);
        }
        if view_mode != AppViewMode::Settings
            && shared_snapshot.as_ref().is_none_or(|snapshot| {
                snapshot.payloads.is_empty()
                    && !snapshot.refreshing
                    && snapshot.refreshing_providers.is_empty()
            })
        {
            app.refresh_now(cx);
        }
        super::tray::sync_tray_from_app(&app, cx);
        app
    }

    pub(crate) fn apply_state_update(
        &mut self,
        settings: AppSettings,
        config: AppConfig,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous_config = self.config.clone();
        let previous_threshold = self.settings.alert_threshold_percent.to_string();
        self.settings = settings;
        self.config = config;
        self.providers = build_provider_states(&self.config);
        super::forms::sync_provider_forms(
            &mut self.provider_forms,
            &previous_config,
            &self.config,
            window,
            cx,
        );
        if super::forms::should_sync_draft(
            &self.alert_threshold_input.read(cx).value(),
            &previous_threshold,
        ) {
            self.alert_threshold_input.update(cx, |state, cx| {
                state.set_value(
                    self.settings.alert_threshold_percent.to_string(),
                    window,
                    cx,
                );
            });
        }
        if self.view_mode == AppViewMode::Preview {
            self.preview_active_provider = self
                .providers
                .iter()
                .find(|provider| {
                    provider
                        .config
                        .enabled
                        .unwrap_or(provider.metadata.default_enabled)
                })
                .map(|provider| provider.config.id);
        }
        let shared_snapshot = cx
            .try_global::<SharedUsageState>()
            .map(|state| state.snapshot());
        if let Some(snapshot) = shared_snapshot.as_ref() {
            self.apply_shared_snapshot(snapshot);
        }
        super::tray::sync_tray_from_app(self, cx);
        cx.notify();
    }

    pub(crate) fn refresh_now(&mut self, cx: &mut Context<Self>) {
        refresh_all(cx);
        self.apply_shared_snapshot(&cx.global::<SharedUsageState>().snapshot());
        cx.notify();
    }

    fn update_payloads(&mut self, payload_map: HashMap<String, ProviderPayload>) {
        for provider in &mut self.providers {
            let payload = payload_map.get(&provider.config.id.to_string()).cloned();
            provider.payload = payload;
        }
    }

    pub(crate) fn apply_shared_snapshot(&mut self, snapshot: &SharedUsageSnapshot) {
        self.update_payloads(snapshot.payloads.clone());
        self.last_refresh = snapshot.last_refresh;
        self.refreshing = snapshot.refreshing;
        self.error = snapshot.error.clone();
        self.history_error = snapshot.history_error.clone();
        self.refreshing_providers = snapshot.refreshing_providers.clone();
    }

    pub(crate) fn update_setting(&mut self, settings: AppSettings, cx: &mut Context<Self>) -> bool {
        let cadence_changed = self.settings.refresh_cadence != settings.refresh_cadence;
        let refresh_needed = self.settings.include_status != settings.include_status;
        if let Err(error) = save_and_replace(&mut self.settings, settings, AppSettings::save) {
            self.report_save_error(format!("Failed to save settings: {error}"), cx);
            return false;
        }
        self.save_error = None;
        let shared = cx.global_mut::<SharedUsageState>();
        shared.settings = self.settings.clone();
        if refresh_needed {
            shared.revision += 1;
        }
        if cadence_changed {
            schedule_refresh_loop(cx);
        }
        if refresh_needed {
            self.refresh_now(cx);
        }
        super::sync_windows_after_settings_change(
            self.view_mode,
            self.settings.clone(),
            self.config.clone(),
            cx,
        );
        super::tray::sync_tray_from_app(self, cx);
        cx.notify();
        true
    }

    fn report_save_error(&mut self, error: String, cx: &mut Context<Self>) {
        log::error!("{error}");
        self.save_error = Some(error);
        cx.notify();
    }

    pub(crate) fn open_about_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let version = env!("CARGO_PKG_VERSION");
        window.open_alert_dialog(cx, move |dialog, _window, _cx| {
            dialog
                .title(format!("About {APP_TITLE}"))
                .child(Label::new(format!("{APP_TITLE} v{version}")))
        });
    }

    pub(crate) fn update_provider_enabled(
        &mut self,
        provider_id: ProviderId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.config.clone();
        if let Some(provider) = candidate
            .providers
            .iter_mut()
            .find(|provider| provider.id == provider_id)
        {
            provider.enabled = Some(enabled);
        }

        self.persist_config_and_refresh(candidate, cx);
    }

    pub(crate) fn update_provider_source_mode(
        &mut self,
        provider_id: ProviderId,
        mode: ProviderSourceMode,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.config.clone();
        if let Some(provider) = candidate
            .providers
            .iter_mut()
            .find(|provider| provider.id == provider_id)
        {
            provider.source = if mode == ProviderSourceMode::Auto {
                None
            } else {
                Some(mode.clone())
            };
        }

        if self.persist_config_and_refresh(candidate, cx)
            && let Some(form) = self.provider_forms.get_mut(&provider_id)
        {
            form.source_mode = mode;
        }
    }

    pub(crate) fn save_provider_settings(
        &mut self,
        provider_id: ProviderId,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.config.clone();
        let Some(form) = self.provider_forms.get(&provider_id) else {
            return;
        };

        let api_key_value = form.api_key.read(cx).value();
        let api_key_text = api_key_value.trim();
        let api_key = if api_key_text.is_empty() {
            None
        } else {
            Some(api_key_text.to_string())
        };

        let cookie_value = form.cookie_header.read(cx).value();
        let cookie_text = cookie_value.trim();
        let cookie_header = if cookie_text.is_empty() {
            None
        } else {
            Some(cookie_text.to_string())
        };

        let region_value = form.region.read(cx).value();
        let region_text = region_value.trim();
        let region = if region_text.is_empty() {
            None
        } else {
            Some(region_text.to_string())
        };

        let workspace_value = form.workspace_id.read(cx).value();
        let workspace_text = workspace_value.trim();
        let workspace_id = if workspace_text.is_empty() {
            None
        } else {
            Some(workspace_text.to_string())
        };

        let alert_threshold_value = form.alert_threshold_percent.read(cx).value();
        let alert_threshold_percent = match parse_alert_threshold_percent(&alert_threshold_value) {
            Ok(value) => value,
            Err(error) => {
                self.report_save_error(error, cx);
                return;
            }
        };
        if let Some(provider) = candidate
            .providers
            .iter_mut()
            .find(|provider| provider.id == provider_id)
        {
            provider.api_key = api_key;
            provider.cookie_header = cookie_header.clone();
            provider.region = region;
            provider.workspace_id = workspace_id;
            provider.alert_threshold_percent = alert_threshold_percent;
            provider.cookie_source = if cookie_header.is_some() {
                Some(ProviderCookieSource::Manual)
            } else {
                None
            };
            provider.source = if form.source_mode == ProviderSourceMode::Auto {
                None
            } else {
                Some(form.source_mode.clone())
            };
        }

        self.persist_config_and_refresh(candidate, cx);
    }

    pub(crate) fn save_alert_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.alert_threshold_input.read(cx).value();
        let threshold = match parse_alert_threshold_percent(&value) {
            Ok(value) => value.unwrap_or_else(|| AppSettings::default().alert_threshold_percent),
            Err(error) => {
                self.report_save_error(error, cx);
                return;
            }
        };
        let mut settings = self.settings.clone();
        settings.alert_threshold_percent = threshold;
        if self.update_setting(settings, cx) {
            self.alert_threshold_input.update(cx, |state, cx| {
                state.set_value(threshold.to_string(), window, cx);
            });
        }
    }

    pub(crate) fn add_token_account(
        &mut self,
        provider_id: ProviderId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.config.clone();
        let (label_state, token_state, label_value, token_value) = {
            let Some(form) = self.token_account_forms.get(&provider_id) else {
                return;
            };
            (
                form.label.clone(),
                form.token.clone(),
                form.label.read(cx).value(),
                form.token.read(cx).value(),
            )
        };
        let label_text = label_value.trim();
        let token_text = token_value.trim();

        if token_text.is_empty() {
            return;
        }

        {
            let Some(provider) = candidate
                .providers
                .iter_mut()
                .find(|provider| provider.id == provider_id)
            else {
                return;
            };

            let token_accounts = provider
                .token_accounts
                .get_or_insert_with(|| TokenAccountData {
                    version: 1,
                    active_index: 0,
                    accounts: Vec::new(),
                    extra: Default::default(),
                });

            let account_index = token_accounts.accounts.len() + 1;
            let label = if label_text.is_empty() {
                format!("Account {}", account_index)
            } else {
                label_text.to_string()
            };

            token_accounts.accounts.push(TokenAccountEntry {
                id: Uuid::new_v4().to_string(),
                label,
                token: token_text.to_string(),
                added_at: OffsetDateTime::now_utc().unix_timestamp_nanos() as f64 / 1_000_000_000.0,
                last_used: None,
                ..Default::default()
            });

            token_accounts.active_index = token_accounts.accounts.len().saturating_sub(1);
        }

        if !self.persist_config_and_refresh(candidate, cx) {
            return;
        }
        label_state.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
        token_state.update(cx, |state, cx| {
            state.set_value("", window, cx);
        });
    }

    pub(crate) fn remove_token_account(
        &mut self,
        provider_id: ProviderId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.config.clone();
        if remove_token_account_in_config(&mut candidate, provider_id, index) {
            self.persist_config_and_refresh(candidate, cx);
        }
    }

    pub(crate) fn set_active_token_account(
        &mut self,
        provider_id: ProviderId,
        index: usize,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.config.clone();
        {
            let Some(provider) = candidate
                .providers
                .iter_mut()
                .find(|provider| provider.id == provider_id)
            else {
                return;
            };

            let Some(token_accounts) = provider.token_accounts.as_mut() else {
                return;
            };

            if token_accounts.accounts.is_empty() {
                return;
            }

            let max_index = token_accounts.accounts.len().saturating_sub(1);
            token_accounts.active_index = index.min(max_index);
        }

        self.persist_config_and_refresh(candidate, cx);
    }

    pub(crate) fn select_settings_pane(
        &mut self,
        pane: SettingsPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_pane == pane {
            return;
        }
        self.settings_pane = pane;
        window.set_window_title(&pane.title());
        let state = SettingsWindowState {
            selected_pane: Some(pane.persistence_token()),
        };
        if let Err(error) = state.save() {
            log::error!("Failed to save settings window state: {error}");
        }
        cx.notify();
    }

    pub(crate) fn is_provider_refreshing(&self, provider_id: ProviderId) -> bool {
        self.refreshing || self.refreshing_providers.contains(&provider_id.to_string())
    }

    pub(crate) fn refresh_provider(&mut self, provider_id: ProviderId, cx: &mut Context<Self>) {
        request_refresh(RefreshScope::Provider(provider_id.to_string()), cx);
        self.apply_shared_snapshot(&cx.global::<SharedUsageState>().snapshot());
        cx.notify();
    }

    fn persist_config_and_refresh(&mut self, candidate: AppConfig, cx: &mut Context<Self>) -> bool {
        if let Err(error) = save_and_replace(&mut self.config, candidate, AppConfig::save) {
            self.report_save_error(format!("Failed to save config: {error}"), cx);
            return false;
        }
        self.save_error = None;
        self.providers = build_provider_states(&self.config);
        let shared = cx.global_mut::<SharedUsageState>();
        shared.config = self.config.clone();
        shared.revision += 1;
        self.refresh_now(cx);
        super::sync_windows_after_settings_change(
            self.view_mode,
            self.settings.clone(),
            self.config.clone(),
            cx,
        );
        super::tray::sync_tray_from_app(self, cx);
        cx.notify();
        true
    }

    pub(crate) fn move_provider(
        &mut self,
        provider_id: ProviderId,
        direction: ProviderMoveDirection,
        cx: &mut Context<Self>,
    ) {
        let mut candidate = self.config.clone();
        if move_provider_in_config(&mut candidate, provider_id, direction) {
            self.persist_config_and_refresh(candidate, cx);
        }
    }

    pub(crate) fn start_copilot_device_flow(&mut self, cx: &mut Context<Self>) {
        self.copilot_device_flow = CopilotDeviceFlowState::RequestingCode;
        cx.notify();
        self.copilot_device_flow_task = Some(cx.spawn(async |this, cx| {
            let result = cx.background_spawn(async { request_device_code() }).await;
            let expires_at = match this.update(cx, |app, cx| {
                let expires_at = match result {
                    Ok(response) => {
                        let expires_at = std::time::Instant::now()
                            .checked_add(StdDuration::from_secs(response.expires_in))
                            .unwrap_or_else(std::time::Instant::now);
                        app.copilot_device_flow = CopilotDeviceFlowState::ShowingCode {
                            user_code: response.user_code,
                            verification_uri: response.verification_uri,
                            device_code: response.device_code,
                            interval: response.interval.max(1),
                            expires_at,
                        };
                        Some(expires_at)
                    }
                    Err(error) => {
                        app.copilot_device_flow = CopilotDeviceFlowState::Error(error.message);
                        None
                    }
                };
                cx.notify();
                expires_at
            }) {
                Ok(expires_at) => expires_at,
                Err(error) => {
                    log::debug!("Copilot sign-in window closed: {error}");
                    return;
                }
            };
            if let Some(expires_at) = expires_at {
                cx.background_executor()
                    .timer(expires_at.saturating_duration_since(std::time::Instant::now()))
                    .await;
                if let Err(error) = this.update(cx, |app, cx| {
                    app.copilot_device_flow =
                        CopilotDeviceFlowState::Error("Device code expired. Try again.".into());
                    cx.notify();
                }) {
                    log::debug!("Copilot sign-in window closed: {error}");
                }
            }
        }));
    }

    pub(crate) fn start_copilot_polling(&mut self, cx: &mut Context<Self>) {
        let CopilotDeviceFlowState::ShowingCode {
            device_code,
            interval,
            user_code,
            expires_at,
            ..
        } = self.copilot_device_flow.clone()
        else {
            return;
        };
        self.copilot_device_flow = CopilotDeviceFlowState::Polling { user_code };
        cx.notify();
        self.copilot_device_flow_task = Some(cx.spawn(async move |this, cx| {
            let mut current_interval = interval;
            loop {
                let remaining = expires_at.saturating_duration_since(std::time::Instant::now());
                cx.background_executor()
                    .timer(StdDuration::from_secs(current_interval).min(remaining))
                    .await;
                let poll_result = if std::time::Instant::now() >= expires_at {
                    None
                } else {
                    let device_code = device_code.clone();
                    Some(
                        cx.background_spawn(async move { poll_for_token(&device_code) })
                            .await,
                    )
                };
                let keep_polling = match this.update(cx, |app, cx| {
                    if poll_result.is_none() {
                        app.copilot_device_flow =
                            CopilotDeviceFlowState::Error("Device code expired. Try again.".into());
                        cx.notify();
                        return false;
                    }
                    match poll_result {
                        Some(Ok(DeviceFlowPollResult::Token(token))) => {
                            app.complete_copilot_device_flow(token, cx);
                            false
                        }
                        Some(Ok(DeviceFlowPollResult::Pending)) => true,
                        Some(Ok(DeviceFlowPollResult::SlowDown)) => {
                            current_interval = current_interval.saturating_add(5);
                            true
                        }
                        Some(Err(error)) => {
                            app.copilot_device_flow = CopilotDeviceFlowState::Error(error.message);
                            cx.notify();
                            false
                        }
                        None => false,
                    }
                }) {
                    Ok(keep_polling) => keep_polling,
                    Err(error) => {
                        log::debug!("Copilot sign-in window closed: {error}");
                        false
                    }
                };
                if !keep_polling {
                    break;
                }
            }
        }));
    }

    fn complete_copilot_device_flow(&mut self, token: String, cx: &mut Context<Self>) {
        let mut candidate = self.config.clone();
        let Some(provider) = candidate
            .providers
            .iter_mut()
            .find(|provider| provider.id == ProviderId::Copilot)
        else {
            self.copilot_device_flow =
                CopilotDeviceFlowState::Error("Copilot is not configured.".into());
            cx.notify();
            return;
        };
        provider.api_key = Some(token.clone());
        provider.enabled = Some(true);
        if !self.persist_config_and_refresh(candidate, cx) {
            self.copilot_device_flow = CopilotDeviceFlowState::Error(
                self.save_error
                    .clone()
                    .unwrap_or_else(|| "Failed to save Copilot credentials.".into()),
            );
            cx.notify();
            return;
        }
        self.copilot_token_to_sync = Some(token);
        self.copilot_device_flow = CopilotDeviceFlowState::Success;
        cx.notify();
        self.copilot_device_flow_task = Some(cx.spawn(async |this, cx| {
            cx.background_executor()
                .timer(StdDuration::from_secs(3))
                .await;
            if let Err(error) = this.update(cx, |app, cx| {
                app.copilot_device_flow = CopilotDeviceFlowState::Idle;
                cx.notify();
            }) {
                log::debug!("Copilot sign-in window closed: {error}");
            }
        }));
    }

    pub(crate) fn cancel_copilot_device_flow(&mut self, cx: &mut Context<Self>) {
        self.copilot_device_flow = CopilotDeviceFlowState::Idle;
        self.copilot_device_flow_task = None;
        cx.notify();
    }
}

fn save_and_replace<T>(
    committed: &mut T,
    candidate: T,
    save: impl FnOnce(&T) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    save(&candidate)?;
    *committed = candidate;
    Ok(())
}

fn move_provider_in_config(
    config: &mut AppConfig,
    provider_id: ProviderId,
    direction: ProviderMoveDirection,
) -> bool {
    let current_index = config
        .providers
        .iter()
        .position(|provider| provider.id == provider_id);
    let Some(current_index) = current_index else {
        return false;
    };

    let target_index = match direction {
        ProviderMoveDirection::Up => current_index.saturating_sub(1),
        ProviderMoveDirection::Down => current_index.saturating_add(1),
    };

    if current_index == target_index {
        return false;
    }

    if target_index >= config.providers.len() {
        return false;
    }

    config.providers.swap(current_index, target_index);
    true
}

fn remove_token_account_in_config(
    config: &mut AppConfig,
    provider_id: ProviderId,
    index: usize,
) -> bool {
    let Some(provider) = config
        .providers
        .iter_mut()
        .find(|provider| provider.id == provider_id)
    else {
        return false;
    };
    let Some(token_accounts) = provider.token_accounts.as_mut() else {
        return false;
    };
    if index >= token_accounts.accounts.len() {
        return false;
    }
    token_accounts.accounts.remove(index);
    if token_accounts.accounts.is_empty() {
        provider.token_accounts = None;
        return true;
    }
    if index < token_accounts.active_index {
        token_accounts.active_index -= 1;
    }
    token_accounts.active_index = token_accounts
        .active_index
        .min(token_accounts.accounts.len().saturating_sub(1));
    true
}

// A single-provider fetch must not disturb other providers' snapshots. A provider the fetch did
// not return (for example one disabled meanwhile) drops its stale payload.
fn merge_provider_payloads(
    payloads: &mut HashMap<String, ProviderPayload>,
    provider_key: &str,
    fetched: &[ProviderPayload],
) {
    match fetched
        .iter()
        .find(|payload| payload.provider == provider_key)
    {
        Some(payload) => {
            payloads.insert(provider_key.to_string(), payload.clone());
        }
        None => {
            payloads.remove(provider_key);
        }
    }
}

fn provider_error_payload(provider_key: &str, message: &str) -> ProviderPayload {
    ProviderPayload {
        provider: provider_key.to_string(),
        account: None,
        version: None,
        source: String::new(),
        status: None,
        usage: None,
        credits: None,
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: Some(ProviderErrorPayload {
            retry_after_seconds: None,
            code: 1,
            message: message.to_string(),
            kind: None,
        }),
    }
}

fn build_provider_states(config: &AppConfig) -> Vec<ProviderState> {
    let metadata_map: HashMap<ProviderId, ProviderMetadata> = provider_metadata()
        .iter()
        .map(|metadata| (metadata.id, metadata.clone()))
        .collect();

    config
        .providers
        .iter()
        .filter_map(|provider| {
            metadata_map
                .get(&provider.id)
                .map(|metadata| ProviderState {
                    config: provider.clone(),
                    metadata: metadata.clone(),
                    payload: None,
                })
        })
        .collect()
}

fn parse_alert_threshold_percent(value: &str) -> Result<Option<f64>, String> {
    let trimmed_value = value.trim();
    if trimmed_value.is_empty() {
        return Ok(None);
    }
    let trimmed_value = trimmed_value.trim_end_matches('%').trim();
    if trimmed_value.is_empty() {
        return Ok(None);
    }
    let parsed_value: f64 = trimmed_value
        .parse()
        .map_err(|_| "Alert threshold must be a number between 0 and 100".to_string())?;
    if !parsed_value.is_finite() {
        return Err("Alert threshold must be a finite number between 0 and 100".to_string());
    }
    Ok(Some(parsed_value.clamp(0.0, 100.0)))
}

#[cfg(test)]
mod tests {
    use super::{
        ProviderId, ProviderMoveDirection, merge_provider_payloads, move_provider_in_config,
        provider_error_payload, remove_token_account_in_config,
    };
    use agent_stats_core::config::{
        AppConfig, ProviderConfig, TokenAccountData, TokenAccountEntry,
    };
    use agent_stats_core::models::ProviderPayload;
    use std::collections::HashMap;

    use super::{RefreshScope, SharedUsageState, parse_alert_threshold_percent, save_and_replace};
    use crate::settings::AppSettings;

    fn shared_state() -> SharedUsageState {
        SharedUsageState::new(
            AppSettings::default(),
            config_with_providers(&[ProviderId::Codex, ProviderId::Claude]),
        )
    }

    #[test]
    fn full_refresh_waits_for_provider_and_coalesces_pending_requests() {
        let mut state = shared_state();
        let provider = RefreshScope::Provider("claude".into());
        state.refresh.request(provider.clone());
        assert_eq!(state.refresh.start_next(), Some(provider.clone()));
        state.refresh.request(RefreshScope::All);
        state.refresh.request(RefreshScope::All);
        state
            .refresh
            .request(RefreshScope::Provider("codex".into()));
        assert_eq!(state.refresh.start_next(), None);
        assert!(!state.snapshot().refreshing);
        assert!(state.snapshot().refreshing_providers.contains("claude"));
        state.complete(&provider, 0, Ok(vec![payload("claude", "new")]));
        assert_eq!(state.refresh.start_next(), Some(RefreshScope::All));
        assert!(state.snapshot().refreshing_providers.is_empty());
        state.complete(&RefreshScope::All, 0, Ok(vec![]));
        assert_eq!(state.refresh.start_next(), None);
    }

    #[test]
    fn repeated_provider_intent_has_one_followup_and_preserves_other_providers() {
        let mut state = shared_state();
        let provider = RefreshScope::Provider("claude".into());
        state.refresh.request(RefreshScope::All);
        state.refresh.start_next();
        for _ in 0..3 {
            state.refresh.request(provider.clone());
        }
        state
            .refresh
            .request(RefreshScope::Provider("codex".into()));
        state.complete(&RefreshScope::All, 0, Ok(vec![]));
        assert_eq!(state.refresh.start_next(), Some(provider.clone()));
        state.complete(&provider, 0, Ok(vec![]));
        assert_eq!(
            state.refresh.start_next(),
            Some(RefreshScope::Provider("codex".into()))
        );
        state.complete(&RefreshScope::Provider("codex".into()), 0, Ok(vec![]));
        assert_eq!(state.refresh.start_next(), None);
    }

    #[test]
    fn completion_without_any_view_releases_busy_state_and_publishes_payloads() {
        let mut state = shared_state();
        state.refresh.request(RefreshScope::All);
        state.refresh.start_next();
        let history = state.complete(
            &RefreshScope::All,
            0,
            Ok(vec![payload("codex", "completed")]),
        );
        let snapshot = state.snapshot();
        assert!(!snapshot.refreshing);
        assert!(snapshot.refreshing_providers.is_empty());
        assert_eq!(snapshot.payloads["codex"].source, "completed");
        assert!(snapshot.last_refresh.is_some());
        assert_eq!(history.expect("history completion").len(), 1);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn tray_projection_without_views_tracks_provider_and_full_refreshes() {
        let mut state = shared_state();
        state
            .payloads
            .insert("codex".into(), payload("codex", "old"));
        let scope = RefreshScope::Provider("claude".into());
        state.refresh.request(scope.clone());
        state.refresh.start_next();
        let providers = super::build_provider_states(&state.config);
        let snapshots = super::super::tray_menu::build_snapshots(&providers, &state.snapshot());
        let codex = snapshots
            .iter()
            .find(|snapshot| snapshot.id == ProviderId::Codex)
            .expect("Codex tray entry");
        let claude = snapshots
            .iter()
            .find(|snapshot| snapshot.id == ProviderId::Claude)
            .expect("Claude tray entry");
        assert!(!codex.refreshing);
        assert!(claude.refreshing);
        assert_eq!(codex.payload.as_ref().expect("cached usage").source, "old");

        state.complete(&scope, 0, Ok(vec![payload("claude", "new")]));
        let snapshots = super::super::tray_menu::build_snapshots(&providers, &state.snapshot());
        assert!(snapshots.iter().all(|snapshot| !snapshot.refreshing));
        assert_eq!(
            snapshots
                .iter()
                .find(|snapshot| snapshot.id == ProviderId::Claude)
                .and_then(|snapshot| snapshot.payload.as_ref())
                .expect("completed usage")
                .source,
            "new"
        );

        state.refresh.request(RefreshScope::All);
        state.refresh.start_next();
        let snapshots = super::super::tray_menu::build_snapshots(&providers, &state.snapshot());
        assert!(snapshots.iter().all(|snapshot| snapshot.refreshing));
        state.complete(&RefreshScope::All, 0, Err("offline".into()));
        let snapshots = super::super::tray_menu::build_snapshots(&providers, &state.snapshot());
        assert!(snapshots.iter().all(|snapshot| !snapshot.refreshing));
        assert_eq!(
            snapshots
                .iter()
                .find(|snapshot| snapshot.id == ProviderId::Claude)
                .and_then(|snapshot| snapshot.payload.as_ref())
                .expect("last good usage")
                .source,
            "new"
        );

        state.refresh.request(scope.clone());
        state.refresh.start_next();
        state.complete(&scope, 0, Err("provider offline".into()));
        let snapshots = super::super::tray_menu::build_snapshots(&providers, &state.snapshot());
        let claude = snapshots
            .iter()
            .find(|snapshot| snapshot.id == ProviderId::Claude)
            .expect("failed provider entry");
        assert!(!claude.refreshing);
        assert_eq!(
            claude.error.as_ref().expect("provider error").message,
            "provider offline"
        );
        assert_eq!(
            snapshots
                .iter()
                .find(|snapshot| snapshot.id == ProviderId::Codex)
                .and_then(|snapshot| snapshot.payload.as_ref())
                .expect("unaffected provider")
                .source,
            "old"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn tray_projection_uses_committed_order_enablement_and_payloads_not_view_cache() {
        let mut state = shared_state();
        state.config.providers.reverse();
        let mut providers = super::build_provider_states(&state.config);
        for provider in &mut providers {
            provider.payload = Some(payload(&provider.config.id.to_string(), "stale view"));
        }
        state
            .payloads
            .insert("codex".into(), payload("codex", "authoritative"));
        let snapshots = super::super::tray_menu::build_snapshots(&providers, &state.snapshot());
        assert_eq!(
            snapshots
                .iter()
                .map(|snapshot| snapshot.id)
                .collect::<Vec<_>>(),
            vec![ProviderId::Claude, ProviderId::Codex]
        );
        assert!(snapshots.first().expect("Claude entry").payload.is_none());
        assert_eq!(
            snapshots
                .last()
                .and_then(|snapshot| snapshot.payload.as_ref())
                .expect("Codex payload")
                .source,
            "authoritative"
        );

        state
            .config
            .providers
            .iter_mut()
            .find(|provider| provider.id == ProviderId::Claude)
            .expect("Claude config")
            .enabled = Some(false);
        let providers = super::build_provider_states(&state.config);
        let snapshots = super::super::tray_menu::build_snapshots(&providers, &state.snapshot());
        assert_eq!(
            snapshots
                .iter()
                .map(|snapshot| snapshot.id)
                .collect::<Vec<_>>(),
            vec![ProviderId::Codex]
        );
    }

    #[test]
    fn history_write_failure_is_published_separately_and_clears_only_after_save_success() {
        let mut state = shared_state();
        state.refresh.request(RefreshScope::All);
        state.refresh.start_next();
        let accepted = state.complete(
            &RefreshScope::All,
            0,
            Ok(vec![payload("codex", "accepted")]),
        );
        assert!(accepted.is_some());
        let accepted_at = state.snapshot().last_refresh;

        state.complete_history(Err("Failed to save history: disk full".into()));
        let snapshot = state.snapshot();
        assert_eq!(
            snapshot.history_error.as_deref(),
            Some("Failed to save history: disk full")
        );
        assert!(snapshot.error.is_none());
        assert_eq!(snapshot.last_refresh, accepted_at);
        assert_eq!(snapshot.payloads["codex"].source, "accepted");
        assert!(!snapshot.refreshing);

        let scope = RefreshScope::Provider("claude".into());
        state.refresh.request(scope.clone());
        state.refresh.start_next();
        state.complete(&scope, 0, Ok(vec![payload("claude", "new")]));
        assert!(state.snapshot().history_error.is_some());
        state.refresh.request(RefreshScope::All);
        state.refresh.start_next();
        state.complete_history(Ok(()));
        assert!(state.snapshot().history_error.is_none());
        assert!(state.snapshot().refreshing);
        assert_eq!(state.snapshot().payloads["codex"].source, "accepted");
    }

    #[test]
    fn history_completion_does_not_clear_a_usage_fetch_error() {
        let mut state = shared_state();
        state.complete(&RefreshScope::All, 0, Err("offline".into()));
        state.complete_history(Err("disk full".into()));
        assert_eq!(state.snapshot().error.as_deref(), Some("offline"));
        state.complete_history(Ok(()));
        assert_eq!(state.snapshot().error.as_deref(), Some("offline"));
        assert!(state.snapshot().history_error.is_none());
    }

    #[test]
    fn full_failure_preserves_last_good_snapshot_and_unblocks_retry() {
        let mut state = shared_state();
        state
            .payloads
            .insert("codex".into(), payload("codex", "old"));
        state.refresh.request(RefreshScope::All);
        state.refresh.start_next();
        assert!(
            state
                .complete(&RefreshScope::All, 0, Err("offline".into()))
                .is_none()
        );
        assert!(!state.snapshot().refreshing);
        assert_eq!(state.snapshot().payloads["codex"].source, "old");
        assert_eq!(state.snapshot().error.as_deref(), Some("offline"));
        state.refresh.request(RefreshScope::All);
        assert_eq!(state.refresh.start_next(), Some(RefreshScope::All));
        state.complete(
            &RefreshScope::All,
            0,
            Ok(vec![payload("codex", "recovered")]),
        );
        assert!(state.snapshot().error.is_none());
    }

    #[test]
    fn provider_failure_releases_busy_and_preserves_other_payloads() {
        let mut state = shared_state();
        state
            .payloads
            .insert("codex".into(), payload("codex", "old"));
        let scope = RefreshScope::Provider("claude".into());
        state.refresh.request(scope.clone());
        state.refresh.start_next();
        state.complete(&scope, 0, Err("offline".into()));
        assert!(state.snapshot().refreshing_providers.is_empty());
        assert_eq!(state.snapshot().payloads["codex"].source, "old");
        assert_eq!(
            state.snapshot().payloads["claude"]
                .error
                .as_ref()
                .expect("provider error")
                .message,
            "offline"
        );
    }

    #[test]
    fn config_changes_while_busy_discard_stale_results_and_fetch_latest_once() {
        let mut state = shared_state();
        let scope = RefreshScope::Provider("claude".into());
        state.refresh.request(scope.clone());
        state.refresh.start_next();
        state.revision += 1;
        state.refresh.request(RefreshScope::All);
        state.revision += 1;
        state.refresh.request(RefreshScope::All);
        assert!(
            state
                .complete(&scope, 0, Ok(vec![payload("claude", "stale")]))
                .is_none()
        );
        assert!(state.snapshot().payloads.is_empty());
        assert_eq!(state.refresh.start_next(), Some(RefreshScope::All));
        state.complete(&RefreshScope::All, 2, Ok(vec![payload("claude", "latest")]));
        assert_eq!(state.snapshot().payloads["claude"].source, "latest");
        assert_eq!(state.refresh.start_next(), None);
    }

    #[test]
    fn stale_failure_does_not_replace_current_error() {
        let mut state = shared_state();
        state.revision = 1;
        assert!(
            state
                .complete(&RefreshScope::All, 0, Err("obsolete".into()))
                .is_none()
        );
        assert!(state.snapshot().error.is_none());
    }

    #[test]
    fn failed_candidate_save_keeps_committed_config_and_settings() {
        let mut config = config_with_providers(&[ProviderId::Codex]);
        let mut candidate = config.clone();
        candidate.providers[0].api_key = Some("new-token".into());
        let failure = save_and_replace(&mut config, candidate, |_| anyhow::bail!("disk full"));
        assert!(failure.is_err());
        assert!(config.providers[0].api_key.is_none());
        let mut settings = AppSettings::default();
        let candidate = AppSettings {
            alert_threshold_percent: 12.75,
            ..settings.clone()
        };
        assert!(
            save_and_replace(&mut settings, candidate.clone(), |_| anyhow::bail!(
                "read only"
            ))
            .is_err()
        );
        assert_eq!(settings.alert_threshold_percent, 10.0);
        save_and_replace(&mut settings, candidate, |_| Ok(())).expect("successful save");
        assert_eq!(settings.alert_threshold_percent, 12.75);
    }

    #[test]
    fn alert_threshold_validation_preserves_fractional_values_and_rejects_nonfinite_input() {
        assert_eq!(
            parse_alert_threshold_percent("12.75 %").expect("valid"),
            Some(12.75)
        );
        assert_eq!(
            parse_alert_threshold_percent("").expect("global default"),
            None
        );
        assert!(parse_alert_threshold_percent("wrong").is_err());
        assert!(parse_alert_threshold_percent("NaN").is_err());
        assert!(parse_alert_threshold_percent("inf").is_err());
    }

    fn config_with_token_accounts(labels: &[&str], active_index: usize) -> AppConfig {
        let mut config = config_with_providers(&[ProviderId::Codex, ProviderId::Claude]);
        let accounts = labels
            .iter()
            .map(|label| TokenAccountEntry {
                id: format!("id-{label}"),
                label: label.to_string(),
                token: format!("token-{label}"),
                ..Default::default()
            })
            .collect();
        config.providers[1].token_accounts = Some(TokenAccountData {
            version: 1,
            active_index,
            accounts,
            extra: Default::default(),
        });
        config
    }

    fn token_state(config: &AppConfig) -> Option<(Vec<String>, String)> {
        let data = config.providers[1].token_accounts.as_ref()?;
        let ids = data
            .accounts
            .iter()
            .map(|account| account.id.clone())
            .collect();
        let active = data.accounts.get(data.active_index)?.id.clone();
        Some((ids, active))
    }

    #[test]
    fn removing_account_before_active_keeps_active_identity() {
        let mut config = config_with_token_accounts(&["a", "b", "c"], 2);
        assert!(remove_token_account_in_config(
            &mut config,
            ProviderId::Claude,
            0
        ));
        let (ids, active) = token_state(&config).expect("accounts remain");
        assert_eq!(ids, vec!["id-b", "id-c"]);
        assert_eq!(active, "id-c");
    }

    #[test]
    fn removing_account_after_active_keeps_active_identity() {
        let mut config = config_with_token_accounts(&["a", "b", "c"], 0);
        assert!(remove_token_account_in_config(
            &mut config,
            ProviderId::Claude,
            2
        ));
        let (ids, active) = token_state(&config).expect("accounts remain");
        assert_eq!(ids, vec!["id-a", "id-b"]);
        assert_eq!(active, "id-a");
    }

    #[test]
    fn removing_active_last_account_selects_new_last() {
        let mut config = config_with_token_accounts(&["a", "b", "c"], 2);
        assert!(remove_token_account_in_config(
            &mut config,
            ProviderId::Claude,
            2
        ));
        let (_, active) = token_state(&config).expect("accounts remain");
        assert_eq!(active, "id-b");
    }

    #[test]
    fn removing_only_account_clears_token_accounts() {
        let mut config = config_with_token_accounts(&["a"], 0);
        assert!(remove_token_account_in_config(
            &mut config,
            ProviderId::Claude,
            0
        ));
        assert!(config.providers[1].token_accounts.is_none());
    }

    #[test]
    fn removing_out_of_range_account_is_noop() {
        let mut config = config_with_token_accounts(&["a", "b"], 1);
        assert!(!remove_token_account_in_config(
            &mut config,
            ProviderId::Claude,
            5
        ));
        assert!(!remove_token_account_in_config(
            &mut config,
            ProviderId::Codex,
            0
        ));
        let (ids, active) = token_state(&config).expect("accounts unchanged");
        assert_eq!(ids, vec!["id-a", "id-b"]);
        assert_eq!(active, "id-b");
    }

    fn payload(provider: &str, source: &str) -> ProviderPayload {
        let mut payload = provider_error_payload(provider, "unused");
        payload.error = None;
        payload.source = source.to_string();
        payload
    }

    #[test]
    fn single_provider_merge_preserves_other_snapshots() {
        let mut payloads = HashMap::from([
            ("codex".to_string(), payload("codex", "old")),
            ("claude".to_string(), payload("claude", "old")),
        ]);
        merge_provider_payloads(&mut payloads, "claude", &[payload("claude", "new")]);
        assert_eq!(payloads["codex"].source, "old");
        assert_eq!(payloads["claude"].source, "new");
    }

    #[test]
    fn single_provider_merge_ignores_other_fetched_providers() {
        let mut payloads = HashMap::from([("codex".to_string(), payload("codex", "old"))]);
        merge_provider_payloads(
            &mut payloads,
            "claude",
            &[payload("codex", "unexpected"), payload("claude", "new")],
        );
        assert_eq!(payloads["codex"].source, "old");
        assert_eq!(payloads["claude"].source, "new");
    }

    #[test]
    fn single_provider_merge_drops_missing_provider_only() {
        let mut payloads = HashMap::from([
            ("codex".to_string(), payload("codex", "old")),
            ("claude".to_string(), payload("claude", "old")),
        ]);
        merge_provider_payloads(&mut payloads, "claude", &[]);
        assert!(!payloads.contains_key("claude"));
        assert_eq!(payloads["codex"].source, "old");
    }

    #[test]
    fn failed_single_provider_fetch_records_error_for_that_provider() {
        let mut payloads = HashMap::from([("codex".to_string(), payload("codex", "old"))]);
        merge_provider_payloads(
            &mut payloads,
            "claude",
            &[provider_error_payload("claude", "network down")],
        );
        assert_eq!(
            payloads["claude"]
                .error
                .as_ref()
                .map(|error| error.message.as_str()),
            Some("network down")
        );
        assert_eq!(payloads["codex"].source, "old");
    }

    fn config_with_providers(ids: &[ProviderId]) -> AppConfig {
        let providers = ids
            .iter()
            .map(|provider_id| ProviderConfig {
                id: *provider_id,
                enabled: None,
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
            })
            .collect();

        AppConfig {
            version: 1,
            providers,
            unknown_providers: Vec::new(),
            extra: Default::default(),
        }
    }

    fn provider_ids(config: &AppConfig) -> Vec<ProviderId> {
        config
            .providers
            .iter()
            .map(|provider| provider.id)
            .collect()
    }

    #[test]
    fn move_provider_up_within_bounds() {
        let mut config =
            config_with_providers(&[ProviderId::Codex, ProviderId::Claude, ProviderId::Cursor]);

        let moved =
            move_provider_in_config(&mut config, ProviderId::Cursor, ProviderMoveDirection::Up);

        assert!(moved);
        assert_eq!(
            provider_ids(&config),
            vec![ProviderId::Codex, ProviderId::Cursor, ProviderId::Claude]
        );
    }

    #[test]
    fn move_provider_down_within_bounds() {
        let mut config =
            config_with_providers(&[ProviderId::Codex, ProviderId::Claude, ProviderId::Cursor]);

        let moved =
            move_provider_in_config(&mut config, ProviderId::Codex, ProviderMoveDirection::Down);

        assert!(moved);
        assert_eq!(
            provider_ids(&config),
            vec![ProviderId::Claude, ProviderId::Codex, ProviderId::Cursor]
        );
    }

    #[test]
    fn move_provider_up_at_start_is_noop() {
        let mut config = config_with_providers(&[ProviderId::Codex, ProviderId::Claude]);

        let moved =
            move_provider_in_config(&mut config, ProviderId::Codex, ProviderMoveDirection::Up);

        assert!(!moved);
        assert_eq!(
            provider_ids(&config),
            vec![ProviderId::Codex, ProviderId::Claude]
        );
    }

    #[test]
    fn move_provider_down_at_end_is_noop() {
        let mut config = config_with_providers(&[ProviderId::Codex, ProviderId::Claude]);

        let moved =
            move_provider_in_config(&mut config, ProviderId::Claude, ProviderMoveDirection::Down);

        assert!(!moved);
        assert_eq!(
            provider_ids(&config),
            vec![ProviderId::Codex, ProviderId::Claude]
        );
    }
}
