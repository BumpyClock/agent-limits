use crate::config::{AppConfig, ProviderCookieSource, ProviderSourceMode};
use crate::models::ProviderPayload;
use crate::provider_metadata::provider_metadata;
use crate::providers::{ProviderFetchContext, registry};
use crate::token_accounts::{
    TokenAccountInjection, is_claude_oauth_token, normalized_claude_oauth_token,
    normalized_cookie_header, token_account_support,
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::process::Command;
use time::OffsetDateTime;

#[derive(Debug, Clone)]
pub struct FetchRequest {
    pub runtime: crate::providers::ProviderRuntime,
    pub include_credits: bool,
    pub include_status: bool,
    pub provider: Option<String>,
    pub source: Option<String>,
    pub pretty: bool,
}

impl Default for FetchRequest {
    fn default() -> Self {
        Self {
            runtime: crate::providers::ProviderRuntime::App,
            include_credits: true,
            include_status: false,
            provider: None,
            source: None,
            pretty: false,
        }
    }
}

pub type ProviderPayloads = Vec<ProviderPayload>;

#[derive(Debug, Clone)]
pub struct FetchResult {
    pub payloads: ProviderPayloads,
    pub raw_json: String,
}

#[derive(thiserror::Error, Debug)]
pub enum BackendError {
    #[error("backend binary not found: {0}")]
    MissingBackend(String),
    #[error("backend exited with status {status}: {stderr}")]
    BackendFailure { status: i32, stderr: String },
    #[error("backend output was not valid UTF-8")]
    InvalidUtf8,
    #[error("backend returned invalid JSON: {0}")]
    InvalidJson(String),
}

pub fn fetch_usage(request: FetchRequest) -> Result<FetchResult> {
    let backend = resolve_backend()?;
    let mut command = Command::new(&backend);
    command.arg("usage");
    command.arg("--format");
    command.arg("json");
    command.arg("--json-only");
    if request.pretty {
        command.arg("--pretty");
    }
    if request.include_status {
        command.arg("--status");
    }
    if let Some(provider) = &request.provider {
        command.arg("--provider");
        command.arg(provider);
    }
    if let Some(source) = &request.source {
        command.arg("--source");
        command.arg(source);
    }

    let output = command
        .output()
        .with_context(|| format!("Failed to execute backend command: {}", backend.display()))?;

    parse_backend_output(output)
}

fn parse_backend_output(output: std::process::Output) -> Result<FetchResult> {
    let parsed = (|| {
        let stdout = String::from_utf8(output.stdout).map_err(|_| BackendError::InvalidUtf8)?;
        let value: Value = serde_json::from_str(stdout.trim())
            .map_err(|error| BackendError::InvalidJson(error.to_string()))?;
        let payloads: ProviderPayloads = if value.is_array() {
            serde_json::from_value(value)
                .map_err(|error| BackendError::InvalidJson(error.to_string()))?
        } else {
            let payload: ProviderPayload = serde_json::from_value(value)
                .map_err(|error| BackendError::InvalidJson(error.to_string()))?;
            vec![payload]
        };
        Ok(FetchResult {
            payloads,
            raw_json: stdout,
        })
    })();

    // Provider failures use a nonzero exit even when stdout contains usable results.
    if !output.status.success()
        && !parsed
            .as_ref()
            .is_ok_and(|result| !result.payloads.is_empty())
    {
        let status = output.status.code().unwrap_or(-1);
        let stderr = String::from_utf8(output.stderr).unwrap_or_else(|_| "<invalid utf8>".into());
        return Err(BackendError::BackendFailure { status, stderr }.into());
    }

    parsed
}

pub fn fetch_native_usage(request: FetchRequest) -> Result<FetchResult> {
    let source_override = request
        .source
        .as_deref()
        .map(|raw| {
            ProviderSourceMode::parse(&raw.to_lowercase()).with_context(|| {
                format!("unknown source '{raw}'; expected auto, web, cli, oauth, or api")
            })
        })
        .transpose()?;
    let mut config = AppConfig::load_or_default()?;
    config.normalize();

    let now = OffsetDateTime::now_utc();
    let selected = select_providers(request.provider.as_deref(), &config)?;
    let mut payloads = Vec::new();
    let registry = registry();

    for provider_config in config.providers.iter() {
        if !selected.contains(&provider_config.id) {
            continue;
        }

        let provider = registry.provider(provider_config.id);
        let result =
            native_provider_context(provider_config, &request, source_override.clone(), now)
                .and_then(|context| provider.fetch(&context));

        match result {
            Ok(payload) => payloads.push(payload),
            Err(error) => payloads.push(ProviderPayload {
                provider: provider_config.id.to_string(),
                account: None,
                version: None,
                source: source_override
                    .as_ref()
                    .map(|mode| mode.as_str().to_string())
                    .unwrap_or_else(|| "native".to_string()),
                status: None,
                usage: None,
                credits: None,
                antigravity_plan_info: None,
                openai_dashboard: None,
                error: Some(error),
            }),
        }
    }

    let raw_json = serde_json::to_string(&payloads)?;

    Ok(FetchResult { payloads, raw_json })
}

fn native_provider_context(
    provider_config: &crate::config::ProviderConfig,
    request: &FetchRequest,
    source_override: Option<ProviderSourceMode>,
    now: OffsetDateTime,
) -> std::result::Result<ProviderFetchContext, crate::models::ProviderErrorPayload> {
    let mut effective_config = provider_config.clone();
    let mut oauth_token_override: Option<String> = None;

    let account = provider_config
        .token_accounts
        .as_ref()
        .and_then(|accounts| {
            let active_index = accounts
                .active_index
                .min(accounts.accounts.len().saturating_sub(1));
            accounts.accounts.get(active_index)
        });
    if let Some((account, support)) = account.zip(token_account_support(provider_config.id)) {
        let token = account.token.trim();
        if !token.is_empty() {
            match support.injection {
                TokenAccountInjection::CookieHeader
                    if provider_config.id == crate::provider_metadata::ProviderId::Claude
                        && is_claude_oauth_token(token) =>
                {
                    oauth_token_override = normalized_claude_oauth_token(token);
                }
                TokenAccountInjection::CookieHeader => {
                    let source = source_override
                        .clone()
                        .or(provider_config.source.clone())
                        .unwrap_or(ProviderSourceMode::Auto);
                    if effective_config.cookie_source == Some(ProviderCookieSource::Off)
                        && matches!(source, ProviderSourceMode::Auto | ProviderSourceMode::Web)
                    {
                        return Err(crate::models::ProviderErrorPayload {
                            retry_after_seconds: None,
                            code: 1,
                            message: concat!(
                                "Selected account requires cookies, but cookie access is disabled. ",
                                "Choose a non-cookie source explicitly to use its account.",
                            ).into(),
                            kind: Some("provider".into()),
                        });
                    }
                    effective_config.cookie_header = Some(normalized_cookie_header(token, support));
                    if support.requires_manual_cookie_source
                        && effective_config.cookie_source != Some(ProviderCookieSource::Off)
                    {
                        effective_config.cookie_source = Some(ProviderCookieSource::Manual);
                    }
                }
                TokenAccountInjection::Environment { .. } => {
                    effective_config.api_key = Some(token.to_string());
                }
            }
        }
    }

    Ok(ProviderFetchContext {
        runtime: request.runtime,
        include_credits: request.include_credits,
        provider_id: provider_config.id,
        provider_config: effective_config,
        source_override,
        include_status: request.include_status,
        now,
        oauth_token_override,
    })
}

pub fn select_providers(
    raw: Option<&str>,
    config: &AppConfig,
) -> Result<Vec<crate::provider_metadata::ProviderId>> {
    use crate::provider_metadata::ProviderId;
    match raw.map(str::to_lowercase).as_deref() {
        Some("all") => Ok(provider_metadata().iter().map(|entry| entry.id).collect()),
        Some("both") => Ok(vec![ProviderId::Codex, ProviderId::Claude]),
        Some(name) => Ok(vec![
            name.parse::<ProviderId>().map_err(anyhow::Error::msg)?,
        ]),
        None => Ok(config
            .providers
            .iter()
            .filter(|entry| {
                let default = provider_metadata()
                    .iter()
                    .find(|metadata| metadata.id == entry.id)
                    .is_some_and(|metadata| metadata.default_enabled);
                entry.is_enabled(default)
            })
            .map(|entry| entry.id)
            .collect()),
    }
}

fn resolve_backend() -> Result<std::path::PathBuf> {
    if let Ok(path) = std::env::var("AGENT_STATS_BACKEND") {
        return Ok(std::path::PathBuf::from(path));
    }
    if let Ok(path) = std::env::var("CODEXBAR_BIN") {
        return Ok(std::path::PathBuf::from(path));
    }

    let path =
        which::which("codexbar").map_err(|_| BackendError::MissingBackend("codexbar".into()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider_metadata::ProviderId;

    fn selected_account(provider: ProviderId, token: &str) -> crate::config::ProviderConfig {
        let mut config = AppConfig::default_config()
            .providers
            .into_iter()
            .find(|config| config.id == provider)
            .expect("provider config");
        config.cookie_source = Some(ProviderCookieSource::Off);
        config.cookie_header = Some("ambient-cookie-b".into());
        config.api_key = Some("ambient-api-b".into());
        config.token_accounts = Some(crate::config::TokenAccountData {
            version: 1,
            active_index: usize::MAX,
            accounts: vec![crate::config::TokenAccountEntry {
                token: token.into(),
                ..Default::default()
            }],
            extra: Default::default(),
        });
        config
    }

    #[test]
    fn selected_cookie_off_never_dispatches_auto_or_web_to_ambient_account() {
        for provider in [
            ProviderId::Claude,
            ProviderId::Cursor,
            ProviderId::OpenCode,
            ProviderId::Factory,
            ProviderId::MiniMax,
            ProviderId::Augment,
        ] {
            let config = selected_account(provider, "selected-cookie-a");
            for source in [ProviderSourceMode::Auto, ProviderSourceMode::Web] {
                let mut called = false;
                let result = native_provider_context(
                    &config,
                    &FetchRequest::default(),
                    Some(source),
                    OffsetDateTime::UNIX_EPOCH,
                )
                .map(|_| {
                    called = true;
                });
                assert!(
                    result.is_err(),
                    "{provider} selected disabled cookie must fail"
                );
                assert!(!called, "must not dispatch to ambient account B");
                assert_eq!(config.cookie_source, Some(ProviderCookieSource::Off));
                assert_eq!(config.cookie_header.as_deref(), Some("ambient-cookie-b"));
            }
            let result = native_provider_context(
                &config,
                &FetchRequest::default(),
                None,
                OffsetDateTime::UNIX_EPOCH,
            );
            assert!(result.is_err(), "default Auto must also fail");
        }
    }

    #[test]
    fn explicit_non_cookie_sources_preserve_off_and_source_precedence() {
        for (provider, source) in [
            (ProviderId::Claude, ProviderSourceMode::Oauth),
            (ProviderId::Claude, ProviderSourceMode::Cli),
            (ProviderId::Factory, ProviderSourceMode::Api),
            (ProviderId::MiniMax, ProviderSourceMode::Api),
            (ProviderId::Augment, ProviderSourceMode::Cli),
        ] {
            let mut config = selected_account(provider, "selected-cookie-a");
            config.source = Some(ProviderSourceMode::Web);
            let context = native_provider_context(
                &config,
                &FetchRequest::default(),
                Some(source.clone()),
                OffsetDateTime::UNIX_EPOCH,
            )
            .expect("explicit non-cookie choice");
            assert_eq!(context.source_mode(), source);
            assert_eq!(
                context.provider_config.cookie_source,
                Some(ProviderCookieSource::Off)
            );
            assert_eq!(
                context.provider_config.api_key.as_deref(),
                Some("ambient-api-b")
            );
            assert!(context.oauth_token_override.is_none());
            config.source = Some(source.clone());
            assert!(
                native_provider_context(
                    &config,
                    &FetchRequest::default(),
                    None,
                    OffsetDateTime::UNIX_EPOCH
                )
                .is_ok()
            );
            assert!(
                native_provider_context(
                    &config,
                    &FetchRequest::default(),
                    Some(ProviderSourceMode::Auto),
                    OffsetDateTime::UNIX_EPOCH
                )
                .is_err()
            );
        }
    }

    #[test]
    fn selected_oauth_and_api_accounts_work_with_cookies_off() {
        let config = selected_account(ProviderId::Claude, "Bearer sk-ant-oat-selected-a");
        let context = native_provider_context(
            &config,
            &FetchRequest::default(),
            None,
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("OAuth is not a cookie");
        assert_eq!(
            context.oauth_token_override.as_deref(),
            Some("sk-ant-oat-selected-a")
        );
        assert_eq!(
            context.provider_config.cookie_source,
            Some(ProviderCookieSource::Off)
        );
        let config = selected_account(ProviderId::Zai, "selected-api-a");
        let context = native_provider_context(
            &config,
            &FetchRequest::default(),
            None,
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("API is not a cookie");
        assert_eq!(
            context.provider_config.api_key.as_deref(),
            Some("selected-api-a")
        );
        assert_eq!(
            context.provider_config.cookie_source,
            Some(ProviderCookieSource::Off)
        );
    }

    #[test]
    fn enabled_cookie_injection_remains_manual_and_unpinned_off_still_dispatches() {
        for policy in [
            None,
            Some(ProviderCookieSource::Auto),
            Some(ProviderCookieSource::Manual),
        ] {
            let mut config = selected_account(ProviderId::Claude, "selected-cookie-a");
            config.cookie_source = policy;
            let context = native_provider_context(
                &config,
                &FetchRequest::default(),
                None,
                OffsetDateTime::UNIX_EPOCH,
            )
            .expect("enabled selected cookie");
            assert_eq!(
                context.provider_config.cookie_source,
                Some(ProviderCookieSource::Manual)
            );
            assert_eq!(
                context.provider_config.cookie_header.as_deref(),
                Some("sessionKey=selected-cookie-a")
            );
        }
        let mut config = selected_account(ProviderId::Claude, "selected-cookie-a");
        config.token_accounts = None;
        let context = native_provider_context(
            &config,
            &FetchRequest::default(),
            None,
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("unpinned Auto policy retained");
        assert_eq!(context.source_mode(), ProviderSourceMode::Auto);
        assert_eq!(
            context.provider_config.cookie_source,
            Some(ProviderCookieSource::Off)
        );
    }

    fn output(status: i32, stdout: &[u8]) -> std::process::Output {
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(status << 8)
        };
        #[cfg(windows)]
        let status = {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(status as u32)
        };
        std::process::Output {
            status,
            stdout: stdout.to_vec(),
            stderr: b"backend diagnostic".to_vec(),
        }
    }

    #[test]
    fn nonzero_exit_preserves_mixed_and_partial_provider_payloads() -> Result<()> {
        let stdout = br#"[
            {"provider":"codex","source":"cli","usage":{"updatedAt":"2026-01-01T00:00:00Z","primary":{"usedPercent":25}}},
            {"provider":"claude","source":"web","usage":{"updatedAt":"2026-01-01T00:00:00Z"},"error":{"code":1,"message":"partial data"}}
        ]"#;
        let result = parse_backend_output(output(1, stdout))?;
        assert_eq!(result.payloads.len(), 2);
        assert_eq!(
            result.payloads[0]
                .usage
                .as_ref()
                .and_then(|usage| usage.primary.as_ref())
                .map(|window| window.used_percent),
            Some(25.0)
        );
        assert!(result.payloads[1].usage.is_some());
        assert_eq!(
            result.payloads[1]
                .error
                .as_ref()
                .map(|error| error.message.as_str()),
            Some("partial data")
        );
        assert_eq!(result.raw_json.as_bytes(), stdout);
        Ok(())
    }

    #[test]
    fn nonzero_exit_preserves_single_provider_error() -> Result<()> {
        let result = parse_backend_output(output(
            2,
            br#"{"provider":"claude","source":"web","error":{"code":401,"message":"sign in"}}"#,
        ))?;
        assert_eq!(result.payloads.len(), 1);
        assert_eq!(
            result.payloads[0].error.as_ref().map(|error| error.code),
            Some(401)
        );
        Ok(())
    }

    #[test]
    fn process_failures_without_payloads_keep_exit_diagnostics() {
        for stdout in [b"".as_slice(), b"not JSON", b"{}", b"[]", b"[{}]", &[0xff]] {
            let error = parse_backend_output(output(7, stdout)).expect_err("no usable payload");
            assert!(
                matches!(error.downcast_ref::<BackendError>(), Some(BackendError::BackendFailure { status: 7, stderr }) if stderr == "backend diagnostic")
            );
        }
    }

    #[test]
    fn successful_exit_still_validates_output_and_accepts_empty_array() -> Result<()> {
        assert!(matches!(
            parse_backend_output(output(0, &[0xff]))
                .expect_err("UTF-8")
                .downcast_ref::<BackendError>(),
            Some(BackendError::InvalidUtf8)
        ));
        assert!(matches!(
            parse_backend_output(output(0, b"{}"))
                .expect_err("schema")
                .downcast_ref::<BackendError>(),
            Some(BackendError::InvalidJson(_))
        ));
        assert!(parse_backend_output(output(0, b"[]"))?.payloads.is_empty());
        Ok(())
    }

    #[test]
    fn unknown_source_fails_before_loading_accounts() {
        let result = fetch_native_usage(FetchRequest {
            source: Some("typo".into()),
            ..FetchRequest::default()
        });
        assert!(
            result
                .expect_err("unknown source must fail")
                .to_string()
                .contains("unknown source")
        );
    }

    #[test]
    fn explicit_selection_ignores_disabled_toggles() -> Result<()> {
        let mut config = AppConfig::default_config();
        for entry in &mut config.providers {
            entry.enabled = Some(false);
        }
        assert!(select_providers(None, &config)?.is_empty());
        assert_eq!(
            select_providers(Some("CODEX"), &config)?,
            vec![ProviderId::Codex]
        );
        assert_eq!(
            select_providers(Some("both"), &config)?,
            vec![ProviderId::Codex, ProviderId::Claude]
        );
        assert_eq!(
            select_providers(Some("all"), &config)?.len(),
            provider_metadata().len()
        );
        assert!(select_providers(Some("typo"), &config).is_err());
        assert!(select_providers(Some(""), &config).is_err());
        Ok(())
    }
}
