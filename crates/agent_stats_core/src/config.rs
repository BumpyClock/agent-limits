use crate::provider_metadata::{ProviderId, provider_metadata};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderSourceMode {
    Auto,
    Web,
    Cli,
    Oauth,
    Api,
}

impl ProviderSourceMode {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "auto" => Some(ProviderSourceMode::Auto),
            "web" => Some(ProviderSourceMode::Web),
            "cli" => Some(ProviderSourceMode::Cli),
            "oauth" => Some(ProviderSourceMode::Oauth),
            "api" => Some(ProviderSourceMode::Api),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderSourceMode::Auto => "auto",
            ProviderSourceMode::Web => "web",
            ProviderSourceMode::Cli => "cli",
            ProviderSourceMode::Oauth => "oauth",
            ProviderSourceMode::Api => "api",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ProviderCookieSource {
    Auto,
    Manual,
    Off,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenAccountData {
    pub version: u32,
    pub active_index: usize,
    pub accounts: Vec<TokenAccountEntry>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenAccountEntry {
    pub id: String,
    pub label: String,
    pub token: String,
    pub added_at: f64,
    pub last_used: Option<f64>,
    pub external_identifier: Option<String>,
    pub usage_scope: Option<String>,
    pub organization_id: Option<String>,
    #[serde(rename = "workspaceID", alias = "workspaceId")]
    pub workspace_id: Option<String>,
    pub claude_config_directory: Option<String>,
    pub seat_credit_entitlement: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_rate_limits: Option<Vec<ProviderModelRateLimit>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelRateLimit {
    pub model: String,
    pub tokens_per_minute: i64,
    pub requests_per_minute: Option<i64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderConfig {
    pub id: ProviderId,
    pub enabled: Option<bool>,
    pub source: Option<ProviderSourceMode>,
    pub cookie_source: Option<ProviderCookieSource>,
    pub cookie_header: Option<String>,
    pub api_key: Option<String>,
    pub region: Option<String>,
    #[serde(rename = "workspaceID", alias = "workspaceId")]
    pub workspace_id: Option<String>,
    pub alert_threshold_percent: Option<f64>,
    pub token_accounts: Option<TokenAccountData>,
    pub enterprise_host: Option<String>,
    pub secret_key: Option<String>,
    pub extras_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_rate_limits: Option<Vec<ProviderModelRateLimit>>,
    pub plugin_settings: Option<HashMap<String, String>>,
    pub plugin_secrets: Option<HashMap<String, String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ProviderConfig {
    pub fn is_enabled(&self, default_enabled: bool) -> bool {
        self.enabled.unwrap_or(default_enabled)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "StoredAppConfig", into = "StoredAppConfig")]
pub struct AppConfig {
    pub version: u32,
    pub providers: Vec<ProviderConfig>,
    pub unknown_providers: Vec<(usize, Value)>,
    pub extra: Map<String, Value>,
}

impl fmt::Debug for AppConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AppConfig")
            .field("version", &self.version)
            .field("providers", &self.providers)
            .field("unknown_provider_count", &self.unknown_providers.len())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ProviderConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderConfig")
            .field("id", &self.id)
            .field("enabled", &self.enabled)
            .field("source", &self.source)
            .field("cookie_source", &self.cookie_source)
            .field("token_accounts", &self.token_accounts)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for TokenAccountData {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TokenAccountData")
            .field("version", &self.version)
            .field("active_index", &self.active_index)
            .field("accounts", &self.accounts)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for TokenAccountEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TokenAccountEntry")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("token", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for ProviderModelRateLimit {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderModelRateLimit")
            .field("model", &self.model)
            .field("tokens_per_minute", &self.tokens_per_minute)
            .field("requests_per_minute", &self.requests_per_minute)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize, Deserialize)]
struct StoredAppConfig {
    version: u32,
    providers: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl TryFrom<StoredAppConfig> for AppConfig {
    type Error = serde_json::Error;

    fn try_from(stored: StoredAppConfig) -> std::result::Result<Self, Self::Error> {
        let mut providers = Vec::new();
        let mut unknown_providers = Vec::new();
        for (index, value) in stored.providers.into_iter().enumerate() {
            let id = value.get("id").and_then(Value::as_str).ok_or_else(|| {
                <serde_json::Error as serde::de::Error>::custom("provider id must be a string")
            })?;
            if serde_json::from_value::<ProviderId>(Value::String(id.to_owned())).is_ok() {
                providers.push(serde_json::from_value(value)?);
            } else {
                unknown_providers.push((index, value));
            }
        }
        Ok(Self {
            version: stored.version,
            providers,
            unknown_providers,
            extra: stored.extra,
        })
    }
}

impl From<AppConfig> for StoredAppConfig {
    fn from(config: AppConfig) -> Self {
        // ProviderConfig contains only JSON-compatible fields.
        let mut providers: Vec<Value> = config
            .providers
            .into_iter()
            .map(|provider| serde_json::json!(provider))
            .collect();
        for (index, value) in config.unknown_providers {
            providers.insert(index.min(providers.len()), value);
        }
        Self {
            version: config.version,
            providers,
            extra: config.extra,
        }
    }
}

#[derive(thiserror::Error, Debug, PartialEq, Eq)]
pub enum ConfigError {
    #[error("config file not found")]
    NotFound,
    #[error("Unsupported config version {0}.")]
    UnsupportedVersion(u32),
}

impl AppConfig {
    pub fn load() -> Result<Self> {
        let path = config_path()?;
        if !path.exists() {
            return Err(ConfigError::NotFound.into());
        }
        let contents = fs::read_to_string(&path)
            .with_context(|| format!("Failed to read config at {}", path.display()))?;
        let mut config: AppConfig =
            serde_json::from_str(&contents).with_context(|| "Failed to parse config JSON")?;
        config.validate()?;
        config.normalize();
        Ok(config)
    }

    pub fn load_or_default() -> Result<Self> {
        match Self::load() {
            Ok(config) => Ok(config),
            Err(error) => {
                if error.downcast_ref::<ConfigError>() == Some(&ConfigError::NotFound) {
                    let config = Self::default_config();
                    config.save()?;
                    Ok(config)
                } else {
                    Err(error)
                }
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.version != 1 {
            return Err(ConfigError::UnsupportedVersion(self.version).into());
        }
        Ok(())
    }

    pub fn sanitized_for_dump(&self) -> Self {
        let mut sanitized = self.clone();
        redact_extra(&mut sanitized.extra);
        for provider in &mut sanitized.providers {
            for value in [
                &mut provider.api_key,
                &mut provider.cookie_header,
                &mut provider.secret_key,
            ]
            .into_iter()
            .flatten()
            {
                *value = "[REDACTED]".to_string();
            }
            if let Some(secrets) = &mut provider.plugin_secrets {
                for value in secrets.values_mut() {
                    *value = "[REDACTED]".to_string();
                }
            }
            redact_extra(&mut provider.extra);
            redact_rate_limit_extras(&mut provider.model_rate_limits);
            if let Some(accounts) = &mut provider.token_accounts {
                redact_extra(&mut accounts.extra);
                for account in &mut accounts.accounts {
                    account.token = "[REDACTED]".to_string();
                    redact_extra(&mut account.extra);
                    redact_rate_limit_extras(&mut account.model_rate_limits);
                }
            }
        }
        for (_, provider) in &mut sanitized.unknown_providers {
            if let Some(fields) = provider.as_object_mut() {
                for (key, value) in fields {
                    if key != "id" && key != "enabled" {
                        *value = Value::String("[REDACTED]".to_string());
                    }
                }
            }
        }
        sanitized
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&config_path()?)
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        self.validate()?;
        let contents = serde_json::to_string_pretty(self)?;
        replace_config(path, |file| {
            file.write_all(contents.as_bytes())
                .with_context(|| format!("Failed to write config at {}", path.display()))
        })
    }

    pub fn provider_map(&self) -> HashMap<ProviderId, ProviderConfig> {
        self.providers
            .iter()
            .cloned()
            .map(|provider| (provider.id, provider))
            .collect()
    }

    pub fn normalize(&mut self) {
        let mut seen = HashSet::new();
        let mut ordered = Vec::new();

        for mut provider in self.providers.drain(..) {
            if let Some(accounts) = &mut provider.token_accounts {
                accounts.active_index = accounts
                    .active_index
                    .min(accounts.accounts.len().saturating_sub(1));
            }
            if seen.insert(provider.id) {
                ordered.push(provider);
            }
        }

        for metadata in provider_metadata() {
            if !seen.contains(&metadata.id) {
                ordered.push(ProviderConfig {
                    id: metadata.id,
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
                    extra: Map::new(),
                });
            }
        }

        self.providers = ordered;
    }

    pub fn default_config() -> Self {
        let providers = provider_metadata()
            .iter()
            .map(|metadata| ProviderConfig {
                id: metadata.id,
                enabled: Some(metadata.default_enabled),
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
                extra: Map::new(),
            })
            .collect();

        AppConfig {
            version: 1,
            providers,
            unknown_providers: Vec::new(),
            extra: Map::new(),
        }
    }
}

fn replace_config(path: &Path, write: impl FnOnce(&mut fs::File) -> Result<()>) -> Result<()> {
    ensure_parent_dir(path)?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("Failed to create temporary config in {}", parent.display()))?;
    set_private_permissions(temporary.as_file())?;
    write(temporary.as_file_mut())?;
    temporary
        .as_file()
        .sync_all()
        .context("Failed to sync temporary config")?;
    // Rename replaces the destination entry, never a symlink's target.
    temporary
        .persist(path)
        .with_context(|| format!("Failed to replace config at {}", path.display()))?;
    Ok(())
}

fn redact_extra(extra: &mut Map<String, Value>) {
    for value in extra.values_mut() {
        *value = Value::String("[REDACTED]".to_string());
    }
}

fn redact_rate_limit_extras(limits: &mut Option<Vec<ProviderModelRateLimit>>) {
    if let Some(limits) = limits {
        for limit in limits {
            redact_extra(&mut limit.extra);
        }
    }
}

pub fn config_path() -> Result<PathBuf> {
    if let Ok(override_path) = std::env::var("AGENT_STATS_CONFIG") {
        return Ok(PathBuf::from(override_path));
    }

    let home = dirs::home_dir().context("Could not resolve home directory")?;
    Ok(home.join(".agent-status").join("config.json"))
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create config directory {}", parent.display()))?;
    }
    Ok(())
}

#[cfg(unix)]
fn set_private_permissions(file: &fs::File) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let permissions = fs::Permissions::from_mode(0o600);
    file.set_permissions(permissions)
        .context("Failed to set private config permissions")?;
    Ok(())
}

#[cfg(not(unix))]
fn set_private_permissions(_file: &fs::File) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_secret_extensions() -> Result<AppConfig> {
        Ok(serde_json::from_value(serde_json::json!({
            "version": 1, "rootExtension": {"nested": "fixture-secret"},
            "providers": [{
                "id": "claude", "apiKey": "fixture-secret", "cookieHeader": "fixture-secret",
                "secretKey": "fixture-secret", "pluginSecrets": {"key": "fixture-secret"},
                "providerExtension": ["fixture-secret"],
                "modelRateLimits": [{"model": "model", "tokensPerMinute": 10, "limitExtension": {"key":"fixture-secret"}}],
                "tokenAccounts": {"version": 1, "activeIndex": 99, "accountsExtension": "fixture-secret", "accounts": [{
                    "id": "one", "label": "Work", "token": "fixture-secret", "addedAt": 123,
                    "accountExtension": "fixture-secret",
                    "modelRateLimits": [{"model": "model", "tokensPerMinute": 20, "limitExtension": ["fixture-secret"]}]
                }]}
            }, {"id": "future-provider", "enabled": true, "opaque": "fixture-secret"}]
        }))?)
    }

    #[test]
    fn dump_and_debug_do_not_expose_nested_extensions_or_tokens() -> Result<()> {
        let config = config_with_secret_extensions()?;
        let original = serde_json::to_value(&config)?;
        let sanitized = serde_json::to_value(config.sanitized_for_dump())?;
        assert!(!sanitized.to_string().contains("fixture-secret"));
        assert_eq!(sanitized["rootExtension"], "[REDACTED]");
        assert_eq!(
            sanitized["providers"][0]["modelRateLimits"][0]["tokensPerMinute"],
            10
        );
        assert_eq!(
            sanitized["providers"][0]["tokenAccounts"]["accounts"][0]["label"],
            "Work"
        );
        assert_eq!(sanitized["providers"][1]["id"], "future-provider");
        assert_eq!(sanitized["providers"][1]["enabled"], true);
        let provider = &config.providers[0];
        let accounts = provider.token_accounts.as_ref().context("accounts")?;
        let limits = provider.model_rate_limits.as_ref().context("limits")?;
        for debug in [
            format!("{config:?}"),
            format!("{provider:?}"),
            format!("{accounts:?}"),
            format!("{:?}", accounts.accounts[0]),
            format!("{:?}", limits[0]),
        ] {
            assert!(!debug.contains("fixture-secret"));
        }
        assert_eq!(serde_json::to_value(&config)?, original);
        let decoded: AppConfig = serde_json::from_value(original.clone())?;
        assert_eq!(serde_json::to_value(decoded)?, original);
        Ok(())
    }

    #[test]
    fn active_index_normalization_matches_backend_selection_and_is_idempotent() -> Result<()> {
        for (count, requested, expected) in
            [(0, 99, 0), (1, 99, 0), (2, 99, 1), (2, 1, 1), (2, 0, 0)]
        {
            let mut config = config_with_secret_extensions()?;
            let accounts = config.providers[0]
                .token_accounts
                .as_mut()
                .context("accounts")?;
            accounts.accounts = vec![TokenAccountEntry::default(); count];
            accounts.active_index = requested;
            config.normalize();
            assert_eq!(
                config.providers[0]
                    .token_accounts
                    .as_ref()
                    .context("accounts")?
                    .active_index,
                expected
            );
            let normalized = serde_json::to_value(&config)?;
            config.normalize();
            assert_eq!(serde_json::to_value(&config)?, normalized);
        }
        Ok(())
    }

    #[test]
    fn config_replacement_round_trips_unknown_data_and_rejects_invalid_version() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("nested/config.json");
        let mut config = config_with_secret_extensions()?;
        config.save_to(&path)?;
        let saved = fs::read(&path)?;
        let decoded: AppConfig = serde_json::from_slice(&saved)?;
        assert_eq!(
            serde_json::to_value(decoded)?,
            serde_json::to_value(&config)?
        );
        config.version = 2;
        assert!(config.save_to(&path).is_err());
        assert_eq!(fs::read(&path)?, saved);
        Ok(())
    }

    #[test]
    fn interrupted_write_preserves_last_config_and_removes_temporary_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.json");
        let previous = br#"{"version":1,"providers":[]}"#;
        fs::write(&path, previous)?;
        let error = replace_config(&path, |file| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
            }
            file.write_all(b"partial secret")?;
            assert_eq!(fs::read(&path)?, previous);
            anyhow::bail!("injected write failure")
        })
        .expect_err("failed write must not commit");
        assert_eq!(error.to_string(), "injected write failure");
        assert_eq!(fs::read(&path)?, previous);
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn failed_rename_keeps_destination_and_cleans_temporary_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.json");
        fs::create_dir(&path)?;
        fs::write(path.join("last-valid"), b"previous")?;
        assert!(AppConfig::default_config().save_to(&path).is_err());
        assert_eq!(fs::read(path.join("last-valid"))?, b"previous");
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn replacement_is_private_and_replaces_symlink_without_touching_target() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let directory = tempfile::tempdir()?;
        let target = directory.path().join("target.json");
        let path = directory.path().join("config.json");
        fs::write(&target, b"untouched")?;
        symlink(&target, &path)?;
        let config = config_with_secret_extensions()?;
        config.save_to(&path)?;
        assert!(!fs::symlink_metadata(&path)?.file_type().is_symlink());
        assert_eq!(fs::read(&target)?, b"untouched");
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        config.save_to(&path)?;
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        Ok(())
    }

    #[test]
    fn dump_redacts_all_credentials_without_mutating_config() -> Result<()> {
        let config: AppConfig = serde_json::from_value(serde_json::json!({
            "version": 1,
            "providers": [{
                "id": "claude", "apiKey": "api-secret", "cookieHeader": "cookie-secret",
                "tokenAccounts": {"version": 1, "activeIndex": 0, "accounts": [{
                    "id": "account", "label": "Work", "token": "account-secret", "addedAt": 123
                }]}
            }]
        }))?;
        let dump = serde_json::to_value(config.sanitized_for_dump())?;
        assert_eq!(dump["providers"][0]["apiKey"], "[REDACTED]");
        assert_eq!(dump["providers"][0]["cookieHeader"], "[REDACTED]");
        assert_eq!(
            dump["providers"][0]["tokenAccounts"]["accounts"][0]["token"],
            "[REDACTED]"
        );
        assert_eq!(
            dump["providers"][0]["tokenAccounts"]["accounts"][0]["label"],
            "Work"
        );
        assert_eq!(
            serde_json::to_value(&config)?["providers"][0]["apiKey"],
            "api-secret"
        );
        Ok(())
    }

    #[test]
    fn normalization_preserves_unknown_provider_and_extension_data() -> Result<()> {
        let opaque = serde_json::json!({"id": "future-provider", "source": "future-source",
            "privateSetting": {"nested": [1, true, null]}});
        let mut config: AppConfig = serde_json::from_value(serde_json::json!({
            "version": 1, "hooks": {"onRefresh": "example"},
            "providers": [opaque.clone(), {"id": "copilot", "enterpriseHost": "github.example.com",
                "futureSetting": {"nested": [1, 2]}, "secretKey": "secret",
                "pluginSecrets": {"password": "private"},
                "tokenAccounts": {"version": 1, "activeIndex": 0, "futureAccountSetting": true,
                    "accounts": [{"id": "account", "label": "Work", "token": "token",
                        "addedAt": 123.125, "lastUsed": 456.875, "externalIdentifier": "login",
                        "usageScope": "team", "organizationId": "org", "workspaceID": "project",
                        "claudeConfigDirectory": "/example", "seatCreditEntitlement": "100",
                        "modelRateLimits": [], "futureIdentity": {"value": 4}}]}}]
        }))?;
        config.normalize();
        let serialized = serde_json::to_value(&config)?;
        assert_eq!(serialized["providers"][0], opaque);
        assert_eq!(serialized["hooks"]["onRefresh"], "example");
        let provider = &serialized["providers"][1];
        assert_eq!(provider["enterpriseHost"], "github.example.com");
        assert_eq!(
            provider["futureSetting"]["nested"],
            serde_json::json!([1, 2])
        );
        assert_eq!(provider["tokenAccounts"]["futureAccountSetting"], true);
        let account = &provider["tokenAccounts"]["accounts"][0];
        assert_eq!(account["addedAt"], 123.125);
        assert_eq!(account["lastUsed"], 456.875);
        assert_eq!(account["organizationId"], "org");
        assert_eq!(account["workspaceID"], "project");
        assert_eq!(account["externalIdentifier"], "login");
        assert_eq!(account["modelRateLimits"], serde_json::json!([]));
        assert_eq!(account["futureIdentity"]["value"], 4);
        let decoded: AppConfig = serde_json::from_value(serialized.clone())?;
        assert_eq!(serde_json::to_value(decoded)?, serialized);
        let dump = serde_json::to_value(config.sanitized_for_dump())?;
        assert_eq!(dump["providers"][0]["privateSetting"], "[REDACTED]");
        assert_eq!(dump["providers"][1]["secretKey"], "[REDACTED]");
        assert_eq!(
            dump["providers"][1]["pluginSecrets"]["password"],
            "[REDACTED]"
        );
        Ok(())
    }

    #[test]
    fn malformed_known_provider_is_not_hidden_as_unknown() {
        assert!(
            serde_json::from_value::<AppConfig>(serde_json::json!({
                "version": 1, "providers": [{"id": "copilot", "source": "invalid"}]
            }))
            .is_err()
        );
    }

    #[test]
    fn unsupported_versions_fail_validation() {
        let mut config = AppConfig::default_config();
        assert!(config.validate().is_ok());
        config.version = 2;
        let error = config
            .validate()
            .expect_err("future versions must not be rewritten");
        assert_eq!(
            error.downcast_ref::<ConfigError>(),
            Some(&ConfigError::UnsupportedVersion(2))
        );
    }
}
