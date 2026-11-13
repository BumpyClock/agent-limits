use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

const DEFAULT_ALERT_THRESHOLD_PERCENT: f64 = 10.0;
const DEFAULT_HISTORY_RETENTION_DAYS: u32 = 30;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RefreshCadence {
    Manual,
    OneMinute,
    TwoMinutes,
    FiveMinutes,
    FifteenMinutes,
    ThirtyMinutes,
}

impl RefreshCadence {
    pub fn duration(&self) -> Option<Duration> {
        match self {
            RefreshCadence::Manual => None,
            RefreshCadence::OneMinute => Some(Duration::from_secs(60)),
            RefreshCadence::TwoMinutes => Some(Duration::from_secs(120)),
            RefreshCadence::FiveMinutes => Some(Duration::from_secs(300)),
            RefreshCadence::FifteenMinutes => Some(Duration::from_secs(900)),
            RefreshCadence::ThirtyMinutes => Some(Duration::from_secs(1800)),
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            RefreshCadence::Manual => "Manual",
            RefreshCadence::OneMinute => "1 min",
            RefreshCadence::TwoMinutes => "2 min",
            RefreshCadence::FiveMinutes => "5 min",
            RefreshCadence::FifteenMinutes => "15 min",
            RefreshCadence::ThirtyMinutes => "30 min",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    pub refresh_cadence: RefreshCadence,
    pub show_used: bool,
    pub show_absolute_reset: bool,
    pub include_status: bool,
    #[serde(default = "default_alert_threshold_percent")]
    pub alert_threshold_percent: f64,
    #[serde(default = "default_history_retention_days")]
    pub history_retention_days: u32,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            refresh_cadence: RefreshCadence::FiveMinutes,
            show_used: false,
            show_absolute_reset: false,
            include_status: true,
            alert_threshold_percent: DEFAULT_ALERT_THRESHOLD_PERCENT,
            history_retention_days: DEFAULT_HISTORY_RETENTION_DAYS,
        }
    }
}

impl AppSettings {
    pub fn load() -> Self {
        let path = settings_path();
        if let Ok(contents) = fs::read_to_string(&path)
            && let Ok(settings) = serde_json::from_str(&contents)
        {
            return settings;
        }
        Self::default()
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&settings_path())
    }

    fn save_to(&self, path: &Path) -> Result<()> {
        ensure_parent_dir(path)?;
        let contents = serde_json::to_vec_pretty(self)?;
        let temporary_path = path.with_file_name(format!(".settings-{}.tmp", uuid::Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary_path).with_context(|| {
            format!("Failed to create settings at {}", temporary_path.display())
        })?;
        let result = (|| {
            file.write_all(&contents)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temporary_path, path)
                .with_context(|| format!("Failed to replace settings at {}", path.display()))
        })();
        if result.is_err()
            && let Err(error) = fs::remove_file(&temporary_path)
        {
            log::error!(
                "Failed to remove temporary settings at {}: {error}",
                temporary_path.display()
            );
        }
        result
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SettingsWindowState {
    #[serde(default)]
    pub selected_pane: Option<String>,
}

impl SettingsWindowState {
    pub fn load() -> Self {
        fs::read_to_string(settings_window_state_path())
            .ok()
            .and_then(|contents| serde_json::from_str(&contents).ok())
            .unwrap_or_default()
    }

    // Pane navigation must not broadcast preference changes to other windows.
    pub fn save(&self) -> Result<()> {
        let path = settings_window_state_path();
        ensure_parent_dir(&path)?;
        let contents = serde_json::to_string_pretty(self)?;
        fs::write(&path, contents).with_context(|| {
            format!(
                "Failed to write settings window state to {}",
                path.display()
            )
        })?;
        Ok(())
    }
}

fn settings_window_state_path() -> PathBuf {
    settings_path().with_file_name("settings-window.json")
}

fn default_alert_threshold_percent() -> f64 {
    DEFAULT_ALERT_THRESHOLD_PERCENT
}

fn default_history_retention_days() -> u32 {
    DEFAULT_HISTORY_RETENTION_DAYS
}

fn settings_path() -> PathBuf {
    if let Ok(path) = std::env::var("AGENT_STATS_SETTINGS") {
        return PathBuf::from(path);
    }
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".agent-stats").join("settings.json")
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("Failed to create settings directory {}", parent.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{AppSettings, SettingsWindowState};

    #[test]
    fn settings_save_preserves_fractional_threshold_and_private_permissions() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = directory.path().join("settings.json");
        let settings = AppSettings {
            alert_threshold_percent: 12.75,
            ..Default::default()
        };
        settings.save_to(&path).expect("settings saved");
        let saved: AppSettings =
            serde_json::from_slice(&std::fs::read(&path).expect("read settings"))
                .expect("parse settings");
        assert_eq!(saved.alert_threshold_percent, 12.75);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn failed_settings_replace_keeps_existing_target_and_cleans_temporary_file() {
        let directory = tempfile::tempdir().expect("temporary directory");
        let target = directory.path().join("settings.json");
        std::fs::create_dir(&target).expect("blocking directory");
        std::fs::write(target.join("existing"), "unchanged").expect("existing data");
        assert!(AppSettings::default().save_to(&target).is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("existing")).expect("existing data"),
            "unchanged"
        );
        assert_eq!(
            std::fs::read_dir(directory.path())
                .expect("directory")
                .count(),
            1
        );
    }

    #[test]
    fn settings_window_state_tolerates_missing_pane() {
        let state: SettingsWindowState = serde_json::from_str("{}").expect("parses");
        assert_eq!(state.selected_pane, None);
    }

    #[test]
    fn settings_window_state_round_trips_pane_token() {
        let state = SettingsWindowState {
            selected_pane: Some("provider:claude".to_string()),
        };
        let json = serde_json::to_string(&state).expect("serializes");
        assert!(json.contains("selectedPane"));
        let parsed: SettingsWindowState = serde_json::from_str(&json).expect("parses");
        assert_eq!(parsed, state);
    }
}
