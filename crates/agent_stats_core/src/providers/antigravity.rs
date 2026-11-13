use crate::models::{
    AntigravityPlanInfoSummary, ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload,
    RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;

use super::{Provider, ProviderFetchContext};
use regex::Regex;
use serde::Deserialize;
use std::time::Duration;
use time::OffsetDateTime;

pub struct AntigravityProvider;

const DEFAULT_TIMEOUT_SECS: u64 = 8;

impl Provider for AntigravityProvider {
    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let home =
            dirs::home_dir().ok_or_else(|| provider_error("Could not resolve home directory."))?;
        let selected = context.oauth_token_override.clone().or_else(|| {
            let accounts = context.provider_config.token_accounts.as_ref()?;
            accounts
                .accounts
                .get(accounts.active_index)
                .map(|account| account.token.clone())
        });
        let injected = selected
            .clone()
            .or_else(|| std::env::var("ANTIGRAVITY_OAUTH_CREDENTIALS_JSON").ok());
        let shared = home.join(".codexbar/antigravity/oauth_creds.json");
        let expected = selected
            .as_deref()
            .and_then(|raw| parse_oauth_credentials(raw).ok())
            .and_then(|credentials| credential_email(&credentials));
        let enforce_owner =
            context.source_mode() == crate::config::ProviderSourceMode::Auto && selected.is_some();
        let stages = source_stages(context.source_mode(), injected.is_some() || shared.exists())?;
        run_stages(&stages, |stage| {
            let mut result = match stage {
                SourceStage::App | SourceStage::Ide => {
                    fetch_local(stage, expected.as_deref(), None)
                }
                SourceStage::Cli => fetch_cli(
                    expected.as_deref(),
                    if context.source_mode() == crate::config::ProviderSourceMode::Auto {
                        injected.as_deref()
                    } else {
                        None
                    },
                ),
                SourceStage::Oauth => fetch_remote_oauth(injected.as_deref(), &shared),
                SourceStage::Offline => {
                    let gemini =
                        gemini_home(&home, std::env::var("GEMINI_CLI_HOME").ok().as_deref());
                    offline_payload(&home, &gemini, context.now)
                }
            }?;
            if enforce_owner
                && matches!(
                    stage,
                    SourceStage::App | SourceStage::Cli | SourceStage::Ide
                )
            {
                validate_owner(
                    result
                        .usage
                        .as_ref()
                        .and_then(|usage| usage.identity.as_ref())
                        .and_then(|identity| identity.account_email.as_deref()),
                    expected.as_deref(),
                )?;
            }
            if let Some(usage) = &mut result.usage {
                usage.updated_at = context.now;
            }
            Ok(result)
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceStage {
    App,
    Cli,
    Ide,
    Oauth,
    Offline,
}

fn source_stages(
    mode: crate::config::ProviderSourceMode,
    oauth_available: bool,
) -> Result<Vec<SourceStage>, ProviderErrorPayload> {
    use crate::config::ProviderSourceMode;
    match mode {
        ProviderSourceMode::Oauth => Ok(vec![SourceStage::Oauth]),
        ProviderSourceMode::Auto | ProviderSourceMode::Cli => {
            let mut stages = vec![SourceStage::App, SourceStage::Cli, SourceStage::Ide];
            if mode == ProviderSourceMode::Auto && oauth_available {
                stages.push(SourceStage::Oauth);
            }
            stages.push(SourceStage::Offline);
            Ok(stages)
        }
        _ => Err(provider_error(
            "Antigravity supports Auto/CLI/OAuth source modes only.",
        )),
    }
}

fn run_stages(
    stages: &[SourceStage],
    mut fetch: impl FnMut(SourceStage) -> Result<ProviderPayload, ProviderErrorPayload>,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    let mut failure = provider_error("Antigravity language server not detected.");
    for stage in stages {
        match fetch(*stage) {
            Ok(payload) => return Ok(payload),
            Err(error) => {
                if !error.message.contains("not detected")
                    && !error.message.contains("CSRF token not found")
                    && !error.message.contains("no offline conversations")
                    || failure.message.contains("not detected")
                {
                    failure = error;
                }
            }
        }
    }
    Err(failure)
}

fn validate_owner(found: Option<&str>, expected: Option<&str>) -> Result<(), ProviderErrorPayload> {
    match (
        found.map(str::trim).filter(|email| !email.is_empty()),
        expected.map(str::trim).filter(|email| !email.is_empty()),
    ) {
        (Some(found), Some(expected)) if found.eq_ignore_ascii_case(expected) => Ok(()),
        _ => Err(provider_error(
            "The local Antigravity session does not match the selected account.",
        )),
    }
}

fn gemini_home(home: &std::path::Path, override_path: Option<&str>) -> std::path::PathBuf {
    override_path
        .map(str::trim)
        .filter(|path| !path.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.join(".gemini"))
}

fn payload_from_usage(snapshot: UsageSnapshot, source: &str) -> ProviderPayload {
    ProviderPayload {
        provider: ProviderId::Antigravity.to_string(),
        account: snapshot
            .identity
            .as_ref()
            .and_then(|identity| identity.account_email.clone()),
        version: None,
        source: source.into(),
        status: None,
        usage: Some(snapshot),
        credits: None,
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: None,
    }
}

fn fetch_local(
    stage: SourceStage,
    expected: Option<&str>,
    binary: Option<&std::path::Path>,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    let processes = detect_process_infos(stage)?;
    let mut failure =
        provider_error("Antigravity language server not detected. Launch Antigravity and retry.");
    let deadline = std::time::Instant::now() + Duration::from_secs(DEFAULT_TIMEOUT_SECS);
    let mut best: Option<ProviderPayload> = None;
    for process in processes {
        if binary.is_some_and(|binary| !matches_cli_binary(&process.command, binary)) {
            continue;
        }
        if std::time::Instant::now() >= deadline {
            break;
        }
        let attempt = (|| {
            let ports = listening_ports(process.pid).unwrap_or_default();
            let endpoints = local_endpoints(
                &ports,
                &process.csrf_token,
                process.extension_port,
                process.extension_csrf_token.as_deref(),
                cfg!(target_os = "linux"),
            );
            let request = RequestContext {
                endpoints,
                timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
                deadline,
            };
            let snapshot = fetch_quota(&request)?;
            if let Some(expected) = expected {
                validate_owner(
                    snapshot
                        .identity
                        .as_ref()
                        .and_then(|identity| identity.account_email.as_deref()),
                    Some(expected),
                )?;
            }
            let mut payload = payload_from_usage(
                snapshot,
                match stage {
                    SourceStage::App => "app",
                    SourceStage::Ide => "ide",
                    _ => "cli",
                },
            );
            payload.antigravity_plan_info = fetch_plan_info(&request).ok().flatten();
            Ok(payload)
        })();
        match attempt {
            Ok(payload) => {
                if best
                    .as_ref()
                    .is_none_or(|best| local_usage_score(&payload) > local_usage_score(best))
                {
                    best = Some(payload);
                }
            }
            Err(error) => failure = error,
        }
    }
    best.ok_or(failure)
}

fn local_usage_score(payload: &ProviderPayload) -> usize {
    let Some(usage) = &payload.usage else {
        return 0;
    };
    let windows = [&usage.primary, &usage.secondary, &usage.tertiary]
        .iter()
        .filter(|window| window.is_some())
        .count();
    let identity = usage.identity.as_ref();
    let identity_score =
        2 * usize::from(identity.is_some_and(|identity| identity.account_email.is_some()))
            + usize::from(identity.is_some_and(|identity| identity.login_method.is_some()));
    usage
        .extra_rate_windows
        .as_ref()
        .map(|windows| {
            1000 + windows.len() + 20 * windows.iter().filter(|window| window.usage_known).count()
        })
        .unwrap_or(windows * 11)
        + identity_score
}

fn matches_cli_binary(command: &str, binary: &std::path::Path) -> bool {
    let path = binary.to_string_lossy();
    if command
        .strip_prefix(path.as_ref())
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with(char::is_whitespace))
    {
        return true;
    }
    let Some(executable) = command.split_whitespace().next() else {
        return false;
    };
    match (
        std::fs::canonicalize(executable),
        std::fs::canonicalize(binary),
    ) {
        (Ok(found), Ok(expected)) => found == expected,
        _ => false,
    }
}

fn resolve_cli_binary(
    explicit: Option<&str>,
    path: Option<&std::ffi::OsStr>,
    home: &std::path::Path,
) -> Option<std::path::PathBuf> {
    if let Some(explicit) = explicit {
        return which::which(explicit).ok();
    }
    let mut candidates: Vec<_> = path
        .map(std::env::split_paths)
        .into_iter()
        .flatten()
        .map(|directory| directory.join("agy"))
        .collect();
    candidates.extend([
        home.join(".local/bin/agy"),
        "/opt/homebrew/bin/agy".into(),
        "/usr/local/bin/agy".into(),
    ]);
    candidates
        .into_iter()
        .find(|path| which::which(path).is_ok())
        .or_else(|| {
            let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
            let mut command = std::process::Command::new(shell);
            command.args(["-lic", "command -v agy"]);
            let output = run_cli_command(command, Duration::from_secs(2)).ok()?;
            output.lines().rev().map(str::trim).find_map(|line| {
                if line.starts_with('/') {
                    which::which(line).ok()
                } else {
                    None
                }
            })
        })
}

fn cli_version(output: &str) -> Option<(u64, u64, u64)> {
    let output = output.trim();
    if !Regex::new(r"^[0-9]+\.[0-9]+\.[0-9]+$")
        .ok()?
        .is_match(output)
    {
        return None;
    }
    let mut parts = output.split('.');
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

fn fetch_cli(
    expected: Option<&str>,
    scoped: Option<&str>,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    let home =
        dirs::home_dir().ok_or_else(|| provider_error("Could not resolve home directory."))?;
    let binary = resolve_cli_binary(
        std::env::var("ANTIGRAVITY_CLI_PATH").ok().as_deref(),
        std::env::var_os("PATH").as_deref(),
        &home,
    )
    .ok_or_else(|| provider_error("Antigravity CLI not detected."))?;
    let warm = fetch_local(SourceStage::Cli, expected, Some(&binary));
    if warm.is_ok() {
        return warm;
    }
    let mut command = std::process::Command::new(&binary);
    command
        .arg("--version")
        .env_remove("ANTIGRAVITY_OAUTH_CREDENTIALS_JSON")
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    let version = run_cli_command(command, Duration::from_secs(3))
        .ok()
        .and_then(|text| cli_version(&text));
    let legacy = if version.is_none_or(|version| version < (1, 2, 2)) {
        spawn_cli_probe(&binary, expected)
    } else {
        Err(provider_error(
            "Antigravity CLI requires an unavailable CSRF token.",
        ))
    };
    if legacy.is_ok() || (scoped.is_some() && !cfg!(target_os = "macos")) {
        return legacy;
    }
    if version.is_none_or(|version| version < (1, 1, 11)) {
        return Err(provider_error(
            "CLI usage reports require agy 1.1.11 or later.",
        ));
    }
    let directory = std::env::temp_dir().join(format!("agent-limits-agy-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&directory)
        .map_err(|_| provider_error("Could not create CLI probe directory."))?;
    let result = (|| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| provider_error("Could not secure CLI probe directory."))?;
            for name in ["open", "xdg-open"] {
                let path = directory.join(name);
                std::fs::write(&path, b"#!/bin/sh\nexit 1\n")
                    .map_err(|_| provider_error("Could not disable CLI browser launch."))?;
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
                    .map_err(|_| provider_error("Could not disable CLI browser launch."))?;
            }
        }
        let staged_email = scoped
            .map(|raw| stage_cli_credentials(raw, &directory))
            .transpose()?;
        let mut command = std::process::Command::new(binary);
        if scoped.is_some() {
            let environment = [
                "PATH",
                "TMPDIR",
                "LANG",
                "LC_ALL",
                "HTTP_PROXY",
                "HTTPS_PROXY",
                "ALL_PROXY",
                "NO_PROXY",
                "http_proxy",
                "https_proxy",
                "all_proxy",
                "no_proxy",
            ];
            command.env_clear();
            for key in environment {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
            command
                .env("HOME", &directory)
                .env("PWD", &directory)
                .env("SSH_TTY", "codexbar-scoped");
        }
        command
            .args([
                "-p",
                "/usage",
                "--output-format",
                "json",
                "--print-timeout",
                "90s",
            ])
            .current_dir(&directory)
            .env_remove("ANTIGRAVITY_OAUTH_CREDENTIALS_JSON")
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    directory.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .env("BROWSER", directory.join("open"));
        let report = run_cli_command(command, Duration::from_secs(90))?;
        let mut snapshot = parse_cli_usage(&report)?;
        if let Some(expected) = staged_email {
            let staged: serde_json::Value = serde_json::from_slice(
                &std::fs::read(directory.join(".gemini/antigravity-cli/antigravity-oauth-token"))
                    .map_err(|_| provider_error("Scoped Antigravity credentials unavailable."))?,
            )
            .map_err(|_| provider_error("Invalid scoped Antigravity credentials."))?;
            let token = staged
                .pointer("/token/access_token")
                .and_then(serde_json::Value::as_str)
                .filter(|token| !token.trim().is_empty())
                .ok_or_else(|| provider_error("Scoped Antigravity token unavailable."))?;
            if let Some(claim) = staged.get("id_token")
                && let Some(email) = credential_email(&serde_json::json!({"idToken":claim}))
            {
                validate_owner(Some(&email), Some(&expected))?;
            }
            let identity: serde_json::Value = ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(Duration::from_secs(15))
                .build()
                .get("https://www.googleapis.com/oauth2/v2/userinfo")
                .set("Authorization", &format!("Bearer {token}"))
                .call()
                .map_err(|_| provider_error("Scoped Antigravity account could not be verified."))?
                .into_json()
                .map_err(|_| provider_error("Scoped Antigravity identity response invalid."))?;
            validate_owner(
                identity.get("email").and_then(serde_json::Value::as_str),
                Some(&expected),
            )?;
            snapshot.identity = Some(ProviderIdentitySnapshot {
                provider_id: Some(ProviderId::Antigravity.to_string()),
                account_email: Some(expected),
                account_organization: None,
                login_method: None,
            });
        }
        Ok(payload_from_usage(snapshot, "cli"))
    })();
    if let Err(error) = std::fs::remove_dir_all(&directory) {
        log::warn!(
            "Could not remove Antigravity probe directory: {}",
            error.kind()
        );
    }
    if scoped.is_some() && result.is_err() {
        legacy
    } else {
        result
    }
}

fn stage_cli_credentials(
    raw: &str,
    home: &std::path::Path,
) -> Result<String, ProviderErrorPayload> {
    use std::io::Write;
    let credentials = parse_oauth_credentials(raw)?;
    let field = |key| {
        credentials
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                provider_error(
                    "Antigravity account credentials lack required token or expiry fields.",
                )
            })
    };
    let access = field("accessToken")?;
    let refresh = field("refreshToken")?;
    let expiry = credentials
        .get("expiryDateMilliseconds")
        .and_then(serde_json::Value::as_f64)
        .and_then(|milliseconds| {
            OffsetDateTime::from_unix_timestamp_nanos((milliseconds * 1_000_000.0) as i128).ok()
        })
        .and_then(|date| {
            date.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .ok_or_else(|| {
            provider_error("Antigravity account credentials lack required token or expiry fields.")
        })?;
    let expected = credential_email(&credentials)
        .ok_or_else(|| provider_error("Scoped Antigravity account identity unavailable."))?;
    let payload = serde_json::json!({"token":{"access_token":access,"token_type":"Bearer","refresh_token":refresh,"expiry":expiry},"auth_method":"consumer","id_token":credentials.get("idToken")});
    let directory = home.join(".gemini/antigravity-cli");
    std::fs::create_dir_all(&directory)
        .map_err(|_| provider_error("Could not stage Antigravity credentials."))?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(directory.join("antigravity-oauth-token"))
        .map_err(|_| provider_error("Could not stage Antigravity credentials."))?;
    file.write_all(payload.to_string().as_bytes())
        .map_err(|_| provider_error("Could not stage Antigravity credentials."))?;
    Ok(expected)
}

fn run_cli_command(
    command: std::process::Command,
    timeout: Duration,
) -> Result<String, ProviderErrorPayload> {
    let output = super::process::capture(command, None, timeout)
        .map_err(|error| provider_error(&format!("Antigravity CLI: {error}")))?;
    if !output.status.is_some_and(|status| status.success()) {
        return Err(provider_error("Antigravity CLI request failed."));
    }
    String::from_utf8(output.stdout).map_err(|_| provider_error("Invalid Antigravity CLI output."))
}

fn spawn_cli_probe(
    binary: &std::path::Path,
    expected: Option<&str>,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    use std::sync::{Arc, Mutex, atomic::AtomicBool};
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize {
            rows: 50,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|_| provider_error("Could not open Antigravity terminal."))?;
    super::process::prepare_pty_reader(&*pair.master).map_err(|error| provider_error(&error))?;
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|_| provider_error("Could not read Antigravity terminal."))?;
    let mut command = portable_pty::CommandBuilder::new(binary);
    command.env_remove("ANTIGRAVITY_OAUTH_CREDENTIALS_JSON");
    command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|_| provider_error("Could not start Antigravity terminal."))?;
    let mut child = super::process::OwnedPtyChild::new(child);
    drop(pair.slave);
    let output = Arc::new(Mutex::new(Vec::new()));
    let stopped = Arc::new(AtomicBool::new(false));
    let reader = std::thread::Builder::new()
        .spawn({
            let output = output.clone();
            let stopped = stopped.clone();
            move || {
                super::process::read_pty(&mut reader, &stopped, |chunk| match output.lock() {
                    Ok(mut output) => {
                        output.extend_from_slice(chunk);
                        Ok(true)
                    }
                    Err(_) => Err(std::io::Error::other("antigravity output capture poisoned")),
                })
            }
        })
        .map_err(|error| provider_error(&format!("Could not start terminal reader: {error}")))?;
    let result = (|| {
        let pid = child
            .process_id()
            .ok_or_else(|| provider_error("Antigravity CLI process unavailable."))?;

        let mut last_error = provider_error("Antigravity CLI has no listening ports.");
        while std::time::Instant::now() < deadline {
            if output
                .lock()
                .ok()
                .is_some_and(|bytes| authentication_prompt(&String::from_utf8_lossy(&bytes)))
            {
                return Err(provider_error(
                    "Antigravity CLI is signed out. Run agy in a terminal to sign in, then retry.",
                ));
            }
            if child
                .try_wait()
                .map_err(|_| provider_error("Could not wait for Antigravity CLI."))?
                .is_some()
            {
                break;
            }
            if let Ok(ports) = listening_ports_until(pid, deadline) {
                let request = RequestContext {
                    endpoints: local_endpoints(&ports, "", None, None, cfg!(target_os = "linux")),
                    timeout: Duration::from_secs(2),
                    deadline,
                };
                match fetch_quota(&request) {
                    Ok(snapshot) => {
                        let found = snapshot
                            .identity
                            .as_ref()
                            .and_then(|identity| identity.account_email.as_deref());
                        if expected.is_none() || validate_owner(found, expected).is_ok() {
                            return Ok(payload_from_usage(snapshot, "cli"));
                        }
                        if found.is_some_and(|email| !email.trim().is_empty()) {
                            return Err(provider_error(
                                "The local Antigravity session does not match the selected account.",
                            ));
                        }
                    }
                    Err(error) => last_error = error,
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Err(last_error)
    })();
    let cleanup = child.stop();
    drop(pair.master);
    let reader_result = super::process::finish_pty_reader(&stopped, reader);
    cleanup.map_err(|error| provider_error(&error))?;
    reader_result.map_err(|error| provider_error(&error))?;
    result
}

fn authentication_prompt(output: &str) -> bool {
    let text: String = output
        .chars()
        .map(|character| if character.is_ascii() { character } else { ' ' })
        .collect();
    [
        r"(?i)select\s+login\s+method\s*:?",
        r"(?i)you\s+are\s+not\s+logged\s+into\s+antigravity",
        r"(?i)keyring\s*auth\s*:\s*timed\s+out\b",
    ]
    .iter()
    .any(|pattern| Regex::new(pattern).is_ok_and(|pattern| pattern.is_match(&text)))
}

// ---------------------------------------------------------------------------
// Process detection
// ---------------------------------------------------------------------------

struct ProcessInfo {
    pid: u32,
    command: String,
    extension_port: Option<u16>,
    extension_csrf_token: Option<String>,
    csrf_token: String,
}

fn detect_process_infos(stage: SourceStage) -> Result<Vec<ProcessInfo>, ProviderErrorPayload> {
    let user = std::process::Command::new("id")
        .arg("-u")
        .output()
        .map_err(|_| provider_error("Could not resolve process owner."))?;
    let user = String::from_utf8_lossy(&user.stdout);
    let output = std::process::Command::new("/bin/ps")
        .args(["-u", user.trim(), "-o", "pid=,command="])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|error| {
            provider_error(&format!(
                "Failed to run ps for Antigravity detection: {error}"
            ))
        })?;

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut saw_antigravity = false;
    let mut processes = Vec::new();

    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let Some((pid, command)) = parse_process_line(trimmed) else {
            continue;
        };

        if process_kind(command) != Some(stage) {
            continue;
        }
        saw_antigravity = true;
        let token = match extract_flag("--csrf_token", command) {
            Some(token) => token,
            None if stage == SourceStage::Cli => "",
            None => continue,
        };
        let port = extract_flag("--extension_server_port", command)
            .and_then(|value| value.parse::<u16>().ok());

        processes.push(ProcessInfo {
            pid,
            command: command.to_owned(),
            extension_port: port,
            extension_csrf_token: extract_flag("--extension_server_csrf_token", command)
                .map(str::to_owned),
            csrf_token: token.to_string(),
        });
    }

    if !processes.is_empty() {
        return Ok(processes);
    }
    if saw_antigravity {
        Err(provider_error(
            "Antigravity CSRF token not found. Restart Antigravity and retry.",
        ))
    } else {
        Err(provider_error(
            "Antigravity language server not detected. Launch Antigravity and retry.",
        ))
    }
}

fn parse_process_line(line: &str) -> Option<(u32, &str)> {
    let mut parts = line.splitn(2, |character: char| character.is_whitespace());
    let pid_str = parts.next()?.trim();
    let command = parts.next()?.trim();
    let pid = pid_str.parse::<u32>().ok()?;
    if command.is_empty() {
        return None;
    }
    Some((pid, command))
}

fn process_kind(command: &str) -> Option<SourceStage> {
    let lower = command.to_ascii_lowercase();
    let server =
        Regex::new(r"(^|[/\\])language(?:_|-)server(?:[_-][a-z0-9]+)*(?:\.exe)?(\s|$)").ok()?;
    if server.is_match(&lower) && is_antigravity_command_line(&lower) {
        let ide = [
            "antigravity ide.app/",
            "antigravity ide.app\\",
            "--app_data_dir antigravity-ide",
            "--app_data_dir=antigravity-ide",
            "/extensions/antigravity/bin/language_server",
            "\\extensions\\antigravity\\bin\\language_server",
        ]
        .iter()
        .any(|marker| lower.contains(marker));
        return Some(if ide {
            SourceStage::Ide
        } else {
            SourceStage::App
        });
    }
    let cli = Regex::new(r"(^|[/\\])(?:(?:antigravity-cli|antigravity_cli)([\s/\\]|$)|agy(\s|$))")
        .ok()?;
    cli.is_match(&lower).then_some(SourceStage::Cli)
}

fn is_antigravity_command_line(lower_command: &str) -> bool {
    if [
        "antigravity.app/",
        "antigravity.app\\",
        "/gemini.app/",
        "\\gemini.app\\",
        "antigravity ide.app/",
        "antigravity ide.app\\",
    ]
    .iter()
    .any(|marker| lower_command.contains(marker))
    {
        return true;
    }
    if lower_command.contains("--app_data_dir") && lower_command.contains("antigravity") {
        return true;
    }
    if lower_command.contains("/antigravity/") || lower_command.contains("\\antigravity\\") {
        return true;
    }
    false
}

fn extract_flag<'a>(flag: &str, command: &'a str) -> Option<&'a str> {
    let escaped = regex::escape(flag);
    let pattern = format!(r"{}[=\s]+(\S+)", escaped);
    let regex = Regex::new(&pattern).ok()?;
    let captures = regex.captures(command)?;
    captures.get(1).map(|matched| matched.as_str())
}

// ---------------------------------------------------------------------------
// Port detection
// ---------------------------------------------------------------------------

fn listening_ports(pid: u32) -> Result<Vec<u16>, ProviderErrorPayload> {
    listening_ports_until(pid, std::time::Instant::now() + Duration::from_secs(2))
}

fn listening_ports_until(
    pid: u32,
    deadline: std::time::Instant,
) -> Result<Vec<u16>, ProviderErrorPayload> {
    let lsof_path = ["/usr/sbin/lsof", "/usr/bin/lsof"]
        .iter()
        .find(|path| std::path::Path::new(path).exists())
        .ok_or_else(|| {
            provider_error("Antigravity port detection needs lsof. Install it, then retry.")
        })?;

    let mut command = std::process::Command::new(lsof_path);
    command.args(["-nP", "-iTCP", "-sTCP:LISTEN", "-a", "-p", &pid.to_string()]);
    let output = super::process::capture_until(command, None, deadline, |_, _, _| false)
        .map_err(|error| provider_error(&format!("Failed to run lsof for Antigravity: {error}")))?;
    if output.stopped {
        return Err(provider_error("Antigravity port detection timed out."));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let ports = parse_listening_ports(&stdout);

    if ports.is_empty() {
        return Err(provider_error(
            "Antigravity is running but not exposing ports yet. Try again in a few seconds.",
        ));
    }

    Ok(ports)
}

fn parse_listening_ports(output: &str) -> Vec<u16> {
    let regex = match Regex::new(r":(\d+)\s+\(LISTEN\)") {
        Ok(regex) => regex,
        Err(_) => return Vec::new(),
    };
    let mut ports: std::collections::BTreeSet<u16> = std::collections::BTreeSet::new();
    for captures in regex.captures_iter(output) {
        if let Some(matched) = captures.get(1)
            && let Ok(port) = matched.as_str().parse::<u16>()
        {
            ports.insert(port);
        }
    }
    ports.into_iter().collect()
}

// ---------------------------------------------------------------------------
// HTTP requests
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalEndpoint {
    https: bool,
    port: u16,
    csrf_token: String,
}

struct RequestContext {
    endpoints: Vec<LocalEndpoint>,
    timeout: Duration,
    deadline: std::time::Instant,
}

fn local_endpoints(
    ports: &[u16],
    language_token: &str,
    extension_port: Option<u16>,
    extension_token: Option<&str>,
    linux: bool,
) -> Vec<LocalEndpoint> {
    let mut endpoints = Vec::new();
    for port in ports {
        endpoints.push(LocalEndpoint {
            https: true,
            port: *port,
            csrf_token: language_token.into(),
        });
        if linux {
            endpoints.push(LocalEndpoint {
                https: false,
                port: *port,
                csrf_token: language_token.into(),
            });
        }
    }
    if let Some(port) = extension_port {
        for token in extension_token.into_iter().chain(Some(language_token)) {
            let endpoint = LocalEndpoint {
                https: false,
                port,
                csrf_token: token.into(),
            };
            if !endpoints.contains(&endpoint) {
                endpoints.push(endpoint);
            }
        }
    }
    endpoints
}

const GET_USER_STATUS_PATH: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";
const GET_COMMAND_MODEL_CONFIGS_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/GetCommandModelConfigs";

fn default_request_body() -> String {
    serde_json::json!({
        "metadata": {
            "ideName": "antigravity",
            "extensionName": "antigravity",
            "ideVersion": "unknown",
            "locale": "en"
        }
    })
    .to_string()
}

#[derive(Debug)]
struct LoopbackCertificateVerifier {
    provider: std::sync::Arc<rustls::crypto::CryptoProvider>,
}

impl rustls::client::danger::ServerCertVerifier for LoopbackCertificateVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        if matches!(server_name, rustls::pki_types::ServerName::IpAddress(address) if std::net::IpAddr::from(*address).is_loopback())
        {
            Ok(rustls::client::danger::ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "Local probe TLS is restricted to loopback addresses.".into(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn build_agent(timeout: Duration) -> Result<ureq::Agent, ProviderErrorPayload> {
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let verifier = LoopbackCertificateVerifier {
        provider: provider.clone(),
    };
    let configuration = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| provider_error("Could not configure local probe TLS."))?
        .dangerous()
        .with_custom_certificate_verifier(std::sync::Arc::new(verifier))
        .with_no_client_auth();
    Ok(ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(timeout)
        .tls_config(std::sync::Arc::new(configuration))
        .build())
}

fn make_request(
    path: &str,
    body: &str,
    context: &RequestContext,
) -> Result<String, ProviderErrorPayload> {
    let mut failure =
        provider_error("Antigravity port detection failed: no working API port found");
    for endpoint in &context.endpoints {
        let remaining = context
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        let agent = build_agent(context.timeout.min(remaining))?;
        let result = send_local_request(&agent, endpoint, path, body).and_then(|text| {
            if path.ends_with("RetrieveUserQuotaSummary") {
                parse_quota_summary(&text)?;
            } else if path == GET_USER_STATUS_PATH {
                parse_user_status_response(&text)?;
            } else if path == GET_COMMAND_MODEL_CONFIGS_PATH {
                parse_command_model_response(&text)?;
            }
            Ok(text)
        });
        match result {
            Ok(text) => return Ok(text),
            Err(error) => failure = error,
        }
    }
    Err(failure)
}

fn send_local_request(
    agent: &ureq::Agent,
    endpoint: &LocalEndpoint,
    path: &str,
    body: &str,
) -> Result<String, ProviderErrorPayload> {
    if ![
        GET_USER_STATUS_PATH,
        GET_COMMAND_MODEL_CONFIGS_PATH,
        "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary",
        "/exa.language_server_pb.LanguageServerService/GetUnleashData",
    ]
    .contains(&path)
    {
        return Err(provider_error("Unknown local probe endpoint."));
    }
    let scheme = if endpoint.https { "https" } else { "http" };
    let url = format!("{scheme}://127.0.0.1:{}{path}", endpoint.port);
    match agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("Connect-Protocol-Version", "1")
        .set("X-Codeium-Csrf-Token", &endpoint.csrf_token)
        .send_string(body)
    {
        Ok(response) if response.status() < 300 => response
            .into_string()
            .map_err(|_| provider_error("Antigravity local response unreadable.")),
        Ok(_) => Err(provider_error(
            "Antigravity local redirects are not followed.",
        )),
        Err(ureq::Error::Status(300..=399, _)) => Err(provider_error(
            "Antigravity local redirects are not followed.",
        )),
        Err(ureq::Error::Status(401, _)) | Err(ureq::Error::Status(403, _)) => Err(provider_error(
            "Antigravity session expired. Restart Antigravity and retry.",
        )),
        Err(ureq::Error::Status(code, _)) => Err(provider_error(&format!(
            "Antigravity API error: HTTP {code}"
        ))),
        Err(_) => Err(provider_error("Antigravity local request failed.")),
    }
}

// ---------------------------------------------------------------------------
// Quota fetch + parsing
// ---------------------------------------------------------------------------

fn fetch_quota(context: &RequestContext) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let mut summary_ready = false;
    fetch_quota_with(|path, body| {
        let remaining = context
            .deadline
            .saturating_duration_since(std::time::Instant::now());
        let budget = if path == GET_USER_STATUS_PATH && summary_ready {
            remaining.min(Duration::from_secs(1))
        } else if path == GET_COMMAND_MODEL_CONFIGS_PATH {
            remaining
        } else {
            remaining / 2
        };
        let attempt = RequestContext {
            endpoints: context.endpoints.clone(),
            timeout: context.timeout.min(budget),
            deadline: std::time::Instant::now() + budget,
        };
        let response = make_request(path, body, &attempt)?;
        if path.ends_with("RetrieveUserQuotaSummary") {
            summary_ready = parse_quota_summary(&response)
                .ok()
                .and_then(|snapshot| snapshot.extra_rate_windows)
                .is_some_and(|windows| windows.iter().any(|window| window.usage_known));
        }
        Ok(response)
    })
}

fn fetch_quota_with(
    mut request: impl FnMut(&str, &str) -> Result<String, ProviderErrorPayload>,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let body = default_request_body();
    if let Ok(response) = request(
        "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary",
        r#"{"forceRefresh":true}"#,
    ) && let Ok(mut snapshot) = parse_quota_summary(&response)
        && snapshot
            .extra_rate_windows
            .as_ref()
            .is_some_and(|windows| windows.iter().any(|window| window.usage_known))
    {
        if let Ok(identity) =
            request(GET_USER_STATUS_PATH, &body).and_then(|text| parse_user_status_response(&text))
        {
            snapshot.identity = Some(ProviderIdentitySnapshot {
                provider_id: Some(ProviderId::Antigravity.to_string()),
                account_email: identity.account_email,
                account_organization: None,
                login_method: identity.account_plan,
            });
        }
        return Ok(snapshot);
    }
    request(GET_USER_STATUS_PATH, &body)
        .and_then(|text| parse_user_status_response(&text))
        .and_then(|snapshot| snapshot.to_usage_snapshot())
        .or_else(|_| {
            request(GET_COMMAND_MODEL_CONFIGS_PATH, &body)
                .and_then(|text| parse_command_model_response(&text))
                .and_then(|snapshot| snapshot.to_usage_snapshot())
        })
}

fn fetch_plan_info(
    context: &RequestContext,
) -> Result<Option<AntigravityPlanInfoSummary>, ProviderErrorPayload> {
    let body = default_request_body();
    let response_text = make_request(GET_USER_STATUS_PATH, &body, context)?;
    let response: UserStatusResponse = serde_json::from_str(&response_text).map_err(|error| {
        provider_error(&format!("Could not parse Antigravity user status: {error}"))
    })?;

    if let Some(ref code) = response.code
        && let Some(error_message) = invalid_code(code)
    {
        return Err(provider_error(&format!(
            "Antigravity API error: {error_message}"
        )));
    }

    let user_status = match response.user_status {
        Some(status) => status,
        None => return Ok(None),
    };

    let plan_info = match user_status.plan_status.and_then(|status| status.plan_info) {
        Some(info) => info,
        None => return Ok(None),
    };

    Ok(Some(AntigravityPlanInfoSummary {
        plan_name: plan_info.plan_name,
        plan_display_name: plan_info.plan_display_name,
        display_name: plan_info.display_name,
        product_name: plan_info.product_name,
        plan_short_name: plan_info.plan_short_name,
    }))
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserStatusResponse {
    code: Option<CodeValue>,
    #[allow(dead_code)]
    message: Option<String>,
    user_status: Option<UserStatus>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CommandModelConfigResponse {
    code: Option<CodeValue>,
    #[allow(dead_code)]
    message: Option<String>,
    client_model_configs: Option<Vec<ModelConfig>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UserStatus {
    email: Option<String>,
    plan_status: Option<PlanStatus>,
    cascade_model_config_data: Option<ModelConfigData>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanStatus {
    plan_info: Option<PlanInfo>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanInfo {
    plan_name: Option<String>,
    plan_display_name: Option<String>,
    display_name: Option<String>,
    product_name: Option<String>,
    plan_short_name: Option<String>,
}

impl PlanInfo {
    fn preferred_name(&self) -> Option<&str> {
        let candidates = [
            self.plan_display_name.as_deref(),
            self.display_name.as_deref(),
            self.product_name.as_deref(),
            self.plan_name.as_deref(),
            self.plan_short_name.as_deref(),
        ];
        candidates.into_iter().flatten().find_map(|value| {
            let trimmed = value.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelConfigData {
    client_model_configs: Option<Vec<ModelConfig>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ModelConfig {
    #[serde(default, alias = "displayName")]
    label: String,
    #[allow(dead_code)]
    model_or_alias: ModelAlias,
    quota_info: Option<QuotaInfo>,
}

#[derive(Debug, Deserialize)]
struct ModelAlias {
    #[allow(dead_code)]
    model: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct QuotaInfo {
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum CodeValue {
    Int(i64),
    Str(String),
}

impl CodeValue {
    fn is_ok(&self) -> bool {
        match self {
            CodeValue::Int(value) => *value == 0,
            CodeValue::Str(value) => {
                let lower = value.to_lowercase();
                lower == "ok" || lower == "success" || value == "0"
            }
        }
    }

    fn raw_value(&self) -> String {
        match self {
            CodeValue::Int(value) => value.to_string(),
            CodeValue::Str(value) => value.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Snapshot types + mapping
// ---------------------------------------------------------------------------

struct ModelQuota {
    label: String,
    remaining_fraction: Option<f64>,
    reset_time: Option<OffsetDateTime>,
}

impl ModelQuota {
    fn remaining_percent(&self) -> f64 {
        match self.remaining_fraction {
            Some(fraction) => (fraction * 100.0).clamp(0.0, 100.0),
            None => 0.0,
        }
    }
}

struct StatusSnapshot {
    model_quotas: Vec<ModelQuota>,
    account_email: Option<String>,
    account_plan: Option<String>,
}

impl StatusSnapshot {
    fn to_usage_snapshot(&self) -> Result<UsageSnapshot, ProviderErrorPayload> {
        if self.model_quotas.is_empty() {
            return Err(provider_error(
                "Could not parse Antigravity quota: No quota models available",
            ));
        }
        let ordered = select_models(&self.model_quotas);
        let primary = ordered
            .iter()
            .find(|quota| model_family(&quota.label) == Some(true))
            .map(|quota| rate_window_from_quota(quota));
        let secondary = ordered
            .iter()
            .find(|quota| model_family(&quota.label) == Some(false))
            .map(|quota| rate_window_from_quota(quota));
        let identity = ProviderIdentitySnapshot {
            provider_id: Some(ProviderId::Antigravity.to_string()),
            account_email: self.account_email.clone(),
            account_organization: None,
            login_method: self.account_plan.clone(),
        };

        Ok(UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            extra_rate_windows: None,
            primary,
            secondary,
            tertiary: None,
            provider_cost: None,
            updated_at: OffsetDateTime::now_utc(),
            identity: Some(identity),
        })
    }
}

fn rate_window_from_quota(quota: &ModelQuota) -> RateWindow {
    let remaining = quota.remaining_percent();
    let used_percent = (100.0 - remaining).clamp(0.0, 100.0);

    RateWindow {
        next_regen_percent: None,
        used_percent,
        window_minutes: None,
        resets_at: quota.reset_time,
        reset_description: quota.reset_time.as_ref().and_then(|date| {
            let format = time::format_description::parse(
                "[month repr:short] [day] at [hour repr:12]:[minute][period case:lower]",
            )
            .ok()?;
            date.format(&format).ok()
        }),
    }
}

// ---------------------------------------------------------------------------
// Model selection
// ---------------------------------------------------------------------------

fn model_family(label: &str) -> Option<bool> {
    let label = label.to_ascii_lowercase();
    if ["lite", "autocomplete", "image"]
        .iter()
        .any(|excluded| label.contains(excluded))
        || label.starts_with("tab_")
    {
        return None;
    }
    if label.contains("gemini") && (label.contains("pro") || label.contains("flash")) {
        Some(true)
    } else if label.contains("claude") || label.contains("gpt") || label.contains("openai") {
        Some(false)
    } else {
        None
    }
}

fn select_models(models: &[ModelQuota]) -> Vec<&ModelQuota> {
    let mut sorted: Vec<_> = models
        .iter()
        .filter(|model| model.remaining_fraction.is_some())
        .collect();
    sorted.sort_by(|left, right| {
        left.remaining_percent()
            .total_cmp(&right.remaining_percent())
            .then_with(|| match (left.reset_time, right.reset_time) {
                (Some(left), Some(right)) => left.cmp(&right),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            })
            .then_with(|| left.label.to_lowercase().cmp(&right.label.to_lowercase()))
    });
    let gemini = sorted
        .iter()
        .copied()
        .find(|model| model_family(&model.label) == Some(true));
    let claude = sorted
        .iter()
        .copied()
        .find(|model| model_family(&model.label) == Some(false));
    if gemini.is_none() && claude.is_none() {
        return sorted;
    }
    gemini.into_iter().chain(claude).collect()
}

#[cfg(test)]
fn is_claude_without_thinking(label: &str) -> bool {
    let lower = label.to_lowercase();
    lower.contains("claude") && !lower.contains("thinking")
}

#[cfg(test)]
fn is_gemini_pro_low(label: &str) -> bool {
    let lower = label.to_lowercase();
    lower.contains("pro") && lower.contains("low")
}

#[cfg(test)]
fn is_gemini_flash(label: &str) -> bool {
    let lower = label.to_lowercase();
    lower.contains("gemini") && lower.contains("flash")
}

// ---------------------------------------------------------------------------
// Response parsing
// ---------------------------------------------------------------------------

fn parse_user_status_response(text: &str) -> Result<StatusSnapshot, ProviderErrorPayload> {
    let response: UserStatusResponse = serde_json::from_str(text).map_err(|error| {
        provider_error(&format!("Could not parse Antigravity user status: {error}"))
    })?;

    if let Some(ref code) = response.code
        && let Some(error_message) = invalid_code(code)
    {
        return Err(provider_error(&format!(
            "Antigravity API error: {error_message}"
        )));
    }

    let user_status = response
        .user_status
        .ok_or_else(|| provider_error("Could not parse Antigravity quota: Missing userStatus"))?;

    let model_configs = user_status
        .cascade_model_config_data
        .and_then(|data| data.client_model_configs)
        .unwrap_or_default();

    let models: Vec<ModelQuota> = model_configs
        .into_iter()
        .filter_map(quota_from_config)
        .collect();

    let plan_name = user_status
        .plan_status
        .and_then(|status| status.plan_info)
        .and_then(|info| info.preferred_name().map(|name| name.to_string()));

    Ok(StatusSnapshot {
        model_quotas: models,
        account_email: user_status.email,
        account_plan: plan_name,
    })
}

fn parse_command_model_response(text: &str) -> Result<StatusSnapshot, ProviderErrorPayload> {
    let response: CommandModelConfigResponse = serde_json::from_str(text).map_err(|error| {
        provider_error(&format!(
            "Could not parse Antigravity model configs: {error}"
        ))
    })?;

    if let Some(ref code) = response.code
        && let Some(error_message) = invalid_code(code)
    {
        return Err(provider_error(&format!(
            "Antigravity API error: {error_message}"
        )));
    }

    let model_configs = response.client_model_configs.unwrap_or_default();
    let models: Vec<ModelQuota> = model_configs
        .into_iter()
        .filter_map(quota_from_config)
        .collect();

    Ok(StatusSnapshot {
        model_quotas: models,
        account_email: None,
        account_plan: None,
    })
}

fn quota_from_config(config: ModelConfig) -> Option<ModelQuota> {
    let quota = config.quota_info?;
    let reset_time = quota.reset_time.as_deref().and_then(parse_reset_time);
    Some(ModelQuota {
        label: if config.label.trim().is_empty() {
            config.model_or_alias.model
        } else {
            config.label
        },
        remaining_fraction: quota.remaining_fraction,
        reset_time,
    })
}

fn invalid_code(code: &CodeValue) -> Option<String> {
    if code.is_ok() {
        None
    } else {
        Some(code.raw_value())
    }
}

fn parse_reset_time(value: &str) -> Option<OffsetDateTime> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    // ISO-8601 preferred
    if let Ok(date) = OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc3339)
    {
        return Some(date);
    }
    // Numeric epoch seconds as fallback
    if let Ok(seconds) = trimmed.parse::<f64>() {
        return OffsetDateTime::from_unix_timestamp(seconds as i64).ok();
    }
    None
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some("provider".to_string()),
    }
}

#[cfg(test)]
fn truncate_body(body: &str, max_length: usize) -> String {
    let cleaned = body.replace('\n', " ").replace('\r', "").trim().to_string();
    if cleaned.len() > max_length {
        format!("{}…", &cleaned[..max_length])
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_identifier_supplies_missing_display_label() {
        let snapshot = parse_command_model_response(r#"{"clientModelConfigs":[{"modelOrAlias":{"model":"gemini-3-pro-low"},"quotaInfo":{"remainingFraction":0.4}}]}"#).expect("fixture");
        let usage = snapshot.to_usage_snapshot().expect("usage");
        assert_eq!(usage.primary.expect("primary").used_percent, 60.0);
        assert_eq!(snapshot.model_quotas[0].label, "gemini-3-pro-low");
    }

    #[test]
    fn test_is_claude_without_thinking() {
        assert!(is_claude_without_thinking("Claude 3.5 Sonnet"));
        assert!(!is_claude_without_thinking("Claude 3.5 Sonnet Thinking"));
        assert!(!is_claude_without_thinking("Gemini Flash"));
    }

    #[test]
    fn test_is_gemini_pro_low() {
        assert!(is_gemini_pro_low("Gemini Pro Low"));
        assert!(!is_gemini_pro_low("Gemini Pro"));
        assert!(!is_gemini_pro_low("Gemini Flash"));
    }

    #[test]
    fn test_is_gemini_flash() {
        assert!(is_gemini_flash("Gemini 2.0 Flash"));
        assert!(!is_gemini_flash("Gemini Pro Low"));
        assert!(!is_gemini_flash("Claude 3.5 Sonnet"));
    }

    #[test]
    fn test_parse_reset_time_iso() {
        let result = parse_reset_time("2026-01-28T15:00:00Z");
        assert!(result.is_some());
    }

    #[test]
    fn test_parse_reset_time_epoch() {
        let result = parse_reset_time("1738076400");
        assert!(result.is_some());
    }

    #[test]
    fn test_parse_reset_time_empty() {
        assert!(parse_reset_time("").is_none());
        assert!(parse_reset_time("  ").is_none());
    }

    #[test]
    fn test_parse_reset_time_garbage() {
        assert!(parse_reset_time("not-a-date").is_none());
    }

    #[test]
    fn test_code_value_ok() {
        let int_zero = CodeValue::Int(0);
        assert!(int_zero.is_ok());

        let int_nonzero = CodeValue::Int(5);
        assert!(!int_nonzero.is_ok());

        let str_ok = CodeValue::Str("OK".to_string());
        assert!(str_ok.is_ok());

        let str_success = CodeValue::Str("success".to_string());
        assert!(str_success.is_ok());

        let str_zero = CodeValue::Str("0".to_string());
        assert!(str_zero.is_ok());

        let str_error = CodeValue::Str("INTERNAL".to_string());
        assert!(!str_error.is_ok());
    }

    #[test]
    fn test_select_models_preferred_order() {
        let models = vec![
            ModelQuota {
                label: "Gemini 2.0 Flash".to_string(),
                remaining_fraction: Some(0.9),
                reset_time: None,
            },
            ModelQuota {
                label: "Gemini Pro Low".to_string(),
                remaining_fraction: Some(0.5),
                reset_time: None,
            },
            ModelQuota {
                label: "Claude 3.5 Sonnet".to_string(),
                remaining_fraction: Some(0.7),
                reset_time: None,
            },
        ];

        let selected = select_models(&models);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].label, "Gemini Pro Low");
        assert_eq!(selected[1].label, "Claude 3.5 Sonnet");
    }

    #[test]
    fn test_select_models_fallback_sorted() {
        let models = vec![
            ModelQuota {
                label: "Model A".to_string(),
                remaining_fraction: Some(0.8),
                reset_time: None,
            },
            ModelQuota {
                label: "Model B".to_string(),
                remaining_fraction: Some(0.2),
                reset_time: None,
            },
        ];

        let selected = select_models(&models);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].label, "Model B");
        assert_eq!(selected[1].label, "Model A");
    }

    #[test]
    fn test_parse_user_status_response_valid() {
        let json = r#"{
            "code": 0,
            "userStatus": {
                "email": "user@example.com",
                "planStatus": {
                    "planInfo": {
                        "planName": "Pro",
                        "planDisplayName": "Antigravity Pro",
                        "displayName": null,
                        "productName": null,
                        "planShortName": "pro"
                    }
                },
                "cascadeModelConfigData": {
                    "clientModelConfigs": [
                        {
                            "label": "Claude 3.5 Sonnet",
                            "modelOrAlias": { "model": "claude-3-5-sonnet" },
                            "quotaInfo": {
                                "remainingFraction": 0.75,
                                "resetTime": "2026-01-28T15:00:00Z"
                            }
                        },
                        {
                            "label": "Gemini Pro Low",
                            "modelOrAlias": { "model": "gemini-pro-low" },
                            "quotaInfo": {
                                "remainingFraction": 0.5,
                                "resetTime": null
                            }
                        }
                    ]
                }
            }
        }"#;

        let snapshot = parse_user_status_response(json);
        assert!(snapshot.is_ok());
        let snapshot = snapshot.expect("parse should succeed");
        assert_eq!(snapshot.account_email.as_deref(), Some("user@example.com"));
        assert_eq!(snapshot.account_plan.as_deref(), Some("Antigravity Pro"));
        assert_eq!(snapshot.model_quotas.len(), 2);

        let usage = snapshot.to_usage_snapshot();
        assert!(usage.is_ok());
        let usage = usage.expect("usage mapping should succeed");
        let primary = usage.primary.as_ref().expect("primary should exist");
        assert!((primary.used_percent - 50.0).abs() < 0.01);
        assert_eq!(
            usage
                .secondary
                .as_ref()
                .expect("Claude/GPT pool")
                .used_percent,
            25.0
        );
    }

    #[test]
    fn test_parse_user_status_response_error_code() {
        let json = r#"{"code": "INTERNAL", "message": "something broke"}"#;
        let result = parse_user_status_response(json);
        assert!(result.is_err());
        let error = result.err().expect("should be error");
        assert!(error.message.contains("INTERNAL"));
    }

    #[test]
    fn test_parse_command_model_response_valid() {
        let json = r#"{
            "code": 0,
            "clientModelConfigs": [
                {
                    "label": "Claude 3.5 Sonnet",
                    "modelOrAlias": { "model": "claude-3-5-sonnet" },
                    "quotaInfo": {
                        "remainingFraction": 0.6
                    }
                }
            ]
        }"#;

        let snapshot = parse_command_model_response(json);
        assert!(snapshot.is_ok());
        let snapshot = snapshot.expect("parse should succeed");
        assert_eq!(snapshot.model_quotas.len(), 1);
        assert!(snapshot.account_email.is_none());
    }

    #[test]
    fn test_rate_window_from_quota() {
        let quota = ModelQuota {
            label: "Test".to_string(),
            remaining_fraction: Some(0.75),
            reset_time: None,
        };
        let window = rate_window_from_quota(&quota);
        assert!((window.used_percent - 25.0).abs() < 0.01);
        assert!(window.reset_description.is_none());
    }

    #[test]
    fn test_rate_window_from_quota_with_reset() {
        let reset = OffsetDateTime::parse(
            "2026-01-28T15:00:00Z",
            &time::format_description::well_known::Rfc3339,
        )
        .ok();
        let quota = ModelQuota {
            label: "Test".to_string(),
            remaining_fraction: Some(0.5),
            reset_time: reset,
        };
        let window = rate_window_from_quota(&quota);
        assert!((window.used_percent - 50.0).abs() < 0.01);
        assert!(window.reset_description.is_some());
    }

    #[test]
    fn test_parse_listening_ports() {
        let output = "COMMAND   PID USER   FD   TYPE  DEVICE SIZE/OFF NODE NAME\n\
                       language_ 123 user   8u   IPv4  0x1234  0t0  TCP 127.0.0.1:42100 (LISTEN)\n\
                       language_ 123 user   9u   IPv4  0x5678  0t0  TCP 127.0.0.1:42101 (LISTEN)\n";
        let ports = parse_listening_ports(output);
        assert_eq!(ports, vec![42100, 42101]);
    }

    #[test]
    fn test_parse_listening_ports_empty() {
        let output = "COMMAND   PID USER   FD   TYPE  DEVICE SIZE/OFF NODE NAME\n";
        let ports = parse_listening_ports(output);
        assert!(ports.is_empty());
    }

    #[test]
    fn test_parse_process_line() {
        let result = parse_process_line("12345 /path/to/language_server_macos --csrf_token abc123");
        assert!(result.is_some());
        let (pid, command) = result.expect("should parse");
        assert_eq!(pid, 12345);
        assert!(command.contains("language_server_macos"));
    }

    #[test]
    fn test_parse_process_line_no_pid() {
        assert!(parse_process_line("notanumber some command").is_none());
    }

    #[test]
    fn test_is_antigravity_command_line() {
        assert!(is_antigravity_command_line(
            "/app/antigravity/language_server_macos --csrf_token abc"
        ));
        assert!(is_antigravity_command_line(
            "language_server_macos --app_data_dir /data/antigravity"
        ));
        assert!(!is_antigravity_command_line(
            "language_server_macos --app_data_dir /data/other"
        ));
    }

    #[test]
    fn test_extract_flag() {
        let command = "/bin/language_server_macos --csrf_token abc123 --extension_server_port 9000";
        assert_eq!(extract_flag("--csrf_token", command), Some("abc123"));
        assert_eq!(
            extract_flag("--extension_server_port", command),
            Some("9000")
        );
        assert_eq!(extract_flag("--nonexistent", command), None);
    }

    #[test]
    fn test_extract_flag_equals_syntax() {
        let command = "language_server_macos --csrf_token=abc123";
        assert_eq!(extract_flag("--csrf_token", command), Some("abc123"));
    }

    #[test]
    fn test_invalid_code() {
        assert!(invalid_code(&CodeValue::Int(0)).is_none());
        assert!(invalid_code(&CodeValue::Str("OK".to_string())).is_none());
        assert!(invalid_code(&CodeValue::Int(5)).is_some());
        assert!(invalid_code(&CodeValue::Str("INTERNAL".to_string())).is_some());
    }

    #[test]
    fn test_snapshot_to_usage_no_models() {
        let snapshot = StatusSnapshot {
            model_quotas: vec![],
            account_email: None,
            account_plan: None,
        };
        let result = snapshot.to_usage_snapshot();
        assert!(result.is_err());
    }

    #[test]
    fn test_truncate_body() {
        assert_eq!(truncate_body("short", 100), "short");
        assert_eq!(truncate_body("hello world", 5), "hello…");
        assert_eq!(truncate_body("line1\nline2", 20), "line1 line2");
    }

    #[test]
    fn test_plan_info_preferred_name() {
        let info = PlanInfo {
            plan_name: Some("basic".to_string()),
            plan_display_name: Some("Pro Plan".to_string()),
            display_name: None,
            product_name: None,
            plan_short_name: None,
        };
        assert_eq!(info.preferred_name(), Some("Pro Plan"));

        let info_empty_display = PlanInfo {
            plan_name: Some("basic".to_string()),
            plan_display_name: Some("  ".to_string()),
            display_name: None,
            product_name: Some("Product X".to_string()),
            plan_short_name: None,
        };
        assert_eq!(info_empty_display.preferred_name(), Some("Product X"));

        let all_none = PlanInfo {
            plan_name: None,
            plan_display_name: None,
            display_name: None,
            product_name: None,
            plan_short_name: None,
        };
        assert_eq!(all_none.preferred_name(), None);
    }
}

fn quota_family(id: &str, title: &str) -> Option<bool> {
    let id = id.to_ascii_lowercase();
    if id.contains("gemini") {
        return Some(true);
    }
    if id.contains("3p") || id.contains("third-party") {
        return Some(false);
    }
    let title = title.to_ascii_lowercase();
    if title.contains("gemini") {
        Some(true)
    } else if title.contains("claude") || title.contains("gpt") {
        Some(false)
    } else {
        None
    }
}

fn quota_cadence(id: &str, name: &str, explicit: Option<&str>) -> Option<i64> {
    let explicit = explicit.map(str::trim).filter(|value| !value.is_empty());
    let values = explicit
        .map(|value| vec![value])
        .unwrap_or_else(|| vec![id, name]);
    let matches = |aliases: &[&str]| {
        values.iter().any(|value| {
            let normalized = value.trim().to_ascii_lowercase().replace('_', "-");
            let normalized = normalized.strip_suffix(" limit").unwrap_or(&normalized);
            aliases
                .iter()
                .any(|alias| normalized == *alias || normalized.ends_with(&format!("-{alias}")))
        })
    };
    if matches(&["session", "5h", "5-hour", "five hour", "five-hour"]) {
        Some(300)
    } else if matches(&["weekly"]) {
        Some(10080)
    } else {
        None
    }
}

fn parse_quota_summary(text: &str) -> Result<UsageSnapshot, ProviderErrorPayload> {
    use serde_json::Value;
    let json: Value =
        serde_json::from_str(text).map_err(|_| provider_error("Invalid quota summary JSON."))?;
    if let Some(code) = json.get("code") {
        let code: CodeValue = serde_json::from_value(code.clone())
            .map_err(|_| provider_error("Invalid quota summary code."))?;
        if invalid_code(&code).is_some() {
            return Err(provider_error("Quota summary request failed."));
        }
    }
    let root = json
        .get("response")
        .or_else(|| json.get("summary"))
        .unwrap_or(&json);
    let groups = root
        .get("groups")
        .and_then(Value::as_array)
        .ok_or_else(|| provider_error("Missing quota groups."))?;
    let mut windows = Vec::new();
    for group in groups {
        for bucket in group
            .get("buckets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(id) = bucket
                .get("bucketId")
                .or_else(|| bucket.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let remaining = bucket
                .get("remainingFraction")
                .or_else(|| bucket.pointer("/remaining/remainingFraction"))
                .and_then(Value::as_f64)
                .or_else(|| {
                    (bucket.pointer("/remaining/case").and_then(Value::as_str)
                        == Some("remainingFraction"))
                    .then(|| bucket.pointer("/remaining/value").and_then(Value::as_f64))
                    .flatten()
                });
            let known = remaining.is_some()
                && bucket.get("disabled").and_then(Value::as_bool) != Some(true);
            let name = bucket
                .get("displayName")
                .or_else(|| bucket.get("name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .unwrap_or(id);
            let minutes = quota_cadence(id, name, bucket.get("window").and_then(Value::as_str));
            let group_name = group
                .get("displayName")
                .or_else(|| group.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("Quota")
                .trim();
            let group_lower = group_name.to_ascii_lowercase();
            let group_name = if group_lower.contains("gemini")
                && !group_name.chars().any(|character| character.is_numeric())
            {
                "Gemini"
            } else if group_lower.contains("claude") || group_lower.contains("gpt") {
                "Claude/GPT"
            } else if group_name.is_empty() {
                "Quota"
            } else {
                group_name
            };
            let title = format!(
                "{group_name} {}",
                match minutes {
                    Some(300) => "5-hour",
                    Some(10080) => "weekly",
                    _ => name,
                }
            );
            windows.push(crate::models::NamedRateWindow {
                id: format!("antigravity-quota-summary-{id}"),
                title,
                usage_known: known,
                window: RateWindow {
                    next_regen_percent: None,
                    used_percent: (100.0 - remaining.unwrap_or(1.0) * 100.0).clamp(0.0, 100.0),
                    window_minutes: minutes,
                    resets_at: bucket
                        .get("resetTime")
                        .and_then(Value::as_str)
                        .and_then(|value| {
                            OffsetDateTime::parse(
                                value,
                                &time::format_description::well_known::Rfc3339,
                            )
                            .ok()
                        }),
                    reset_description: bucket
                        .get("description")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                },
            });
        }
    }
    if windows.is_empty() {
        return Err(provider_error("Missing quota groups."));
    }
    let representative = |gemini: bool| {
        let known: Vec<_> = windows
            .iter()
            .filter(|window| {
                window.usage_known && quota_family(&window.id, &window.title) == Some(gemini)
            })
            .collect();
        let ordinary: Vec<_> = known
            .iter()
            .copied()
            .filter(|window| {
                let id = window.id.to_ascii_lowercase().replace('_', "-");
                let id = id.strip_suffix(" limit").unwrap_or(&id);
                [
                    "session",
                    "5h",
                    "5-hour",
                    "five hour",
                    "five-hour",
                    "weekly",
                ]
                .iter()
                .any(|cadence| id == format!("antigravity-quota-summary-gemini-{cadence}"))
            })
            .collect();
        let candidates = if ordinary.is_empty() {
            &known
        } else {
            &ordinary
        };
        candidates
            .iter()
            .max_by(|left, right| {
                left.window
                    .used_percent
                    .total_cmp(&right.window.used_percent)
                    .then_with(|| {
                        right
                            .title
                            .to_ascii_lowercase()
                            .cmp(&left.title.to_ascii_lowercase())
                    })
            })
            .map(|window| window.window.clone())
    };
    Ok(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        primary: representative(true),
        secondary: representative(false),
        tertiary: None,
        extra_rate_windows: Some(windows),
        provider_cost: None,
        updated_at: OffsetDateTime::now_utc(),
        identity: None,
    })
}

#[cfg(test)]
mod quota_summary_tests {
    use super::*;
    #[test]
    fn disabled_and_unknown_buckets_do_not_become_usage() {
        let snapshot = parse_quota_summary(r#"{"summary":{"groups":[{"buckets":[{"id":"disabled","disabled":true,"remainingFraction":0},{"id":"unknown"},{"id":"gemini-daily","remaining":{"case":"remainingFraction","value":0.25}}]}]}}"#).expect("fixture");
        assert_eq!(snapshot.primary.expect("primary").used_percent, 75.0);
        let rows = snapshot.extra_rate_windows.expect("rows");
        assert!(!rows[0].usage_known);
        assert!(!rows[1].usage_known);
        assert!(rows[2].usage_known);
        assert!(
            parse_quota_summary(r#"{"groups":[{"buckets":[{"id":"unknown"}]}]}"#)
                .expect("unknown summary")
                .primary
                .is_none()
        );
    }
}

fn parse_cli_usage(text: &str) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let mut report: serde_json::Value =
        serde_json::from_str(text).map_err(|_| provider_error("Invalid CLI usage report."))?;
    if report.get("status").and_then(serde_json::Value::as_str) != Some("SUCCESS")
        || report
            .pointer("/command/name")
            .and_then(serde_json::Value::as_str)
            != Some("usage")
    {
        return Err(provider_error("Unsuccessful CLI usage report."));
    }
    fn normalize(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(object) => {
                for (snake, camel) in [
                    ("bucket_id", "bucketId"),
                    ("display_name", "displayName"),
                    ("remaining_fraction", "remainingFraction"),
                    ("reset_time", "resetTime"),
                ] {
                    if let Some(value) = object.remove(snake) {
                        object.insert(camel.into(), value);
                    }
                }
                for value in object.values_mut() {
                    normalize(value);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    normalize(value);
                }
            }
            _ => {}
        }
    }
    normalize(&mut report);
    let snapshot = parse_quota_summary(
        &report
            .pointer("/command/data")
            .ok_or_else(|| provider_error("Missing CLI quota data."))?
            .to_string(),
    )?;
    if !snapshot
        .extra_rate_windows
        .as_ref()
        .is_some_and(|windows| windows.iter().any(|window| window.usage_known))
    {
        return Err(provider_error("CLI usage report has no known quota."));
    }
    Ok(snapshot)
}

fn offline_payload(
    home: &std::path::Path,
    gemini_home: &std::path::Path,
    now: OffsetDateTime,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    fn count(directory: &std::path::Path, extension: &str) -> usize {
        std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|entry| {
                !entry.file_name().to_string_lossy().starts_with('.')
                    && entry.path().extension().is_some_and(|value| {
                        value.to_string_lossy().eq_ignore_ascii_case(extension)
                    })
            })
            .count()
    }
    let count = count(&gemini_home.join("antigravity-cli/conversations"), "db")
        + count(&gemini_home.join("antigravity"), "db")
        + count(&gemini_home.join("antigravity/conversations"), "db");
    let count = if count > 0 {
        count
    } else {
        self::offline_cache_count(home)
    };
    if count == 0 {
        return Err(provider_error(
            "Antigravity is not running and no offline conversations are available.",
        ));
    }
    Ok(ProviderPayload {
        provider: ProviderId::Antigravity.to_string(),
        account: None,
        version: None,
        source: "offline".into(),
        status: None,
        usage: Some(UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            primary: None,
            secondary: None,
            tertiary: None,
            provider_cost: None,
            updated_at: now,
            identity: Some(ProviderIdentitySnapshot {
                provider_id: Some(ProviderId::Antigravity.to_string()),
                account_email: None,
                account_organization: None,
                login_method: Some("offline".into()),
            }),
            extra_rate_windows: Some(vec![crate::models::NamedRateWindow {
                id: "antigravity-offline-conversations".into(),
                title: format!(
                    "Offline · {count} conversation{}",
                    if count == 1 { "" } else { "s" }
                ),
                usage_known: false,
                window: RateWindow {
                    next_regen_percent: None,
                    used_percent: 0.0,
                    window_minutes: None,
                    resets_at: None,
                    reset_description: None,
                },
            }]),
        }),
        credits: None,
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: None,
    })
}

fn offline_cache_count(home: &std::path::Path) -> usize {
    std::fs::read_dir(home.join(".config/tokscale/antigravity-cache/sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            !entry.file_name().to_string_lossy().starts_with('.')
                && entry
                    .path()
                    .extension()
                    .is_some_and(|value| value.to_string_lossy().eq_ignore_ascii_case("jsonl"))
        })
        .count()
}

fn parse_oauth_credentials(raw: &str) -> Result<serde_json::Value, ProviderErrorPayload> {
    let mut value: serde_json::Value = serde_json::from_str(raw)
        .map_err(|_| provider_error("Invalid Antigravity OAuth credentials."))?;
    let object = value
        .as_object_mut()
        .ok_or_else(|| provider_error("Invalid Antigravity OAuth credentials."))?;
    for (snake, camel, internal) in [
        ("access_token", "accessToken", "accessToken"),
        ("refresh_token", "refreshToken", "refreshToken"),
        ("id_token", "idToken", "idToken"),
        ("expiry_date", "expiresAt", "expiryDateMilliseconds"),
        ("project_id", "projectId", "projectID"),
        ("client_id", "clientId", "clientID"),
        ("client_secret", "clientSecret", "clientSecret"),
    ] {
        if let Some(field) = object.get(snake).or_else(|| object.get(camel)).cloned() {
            object.insert(internal.into(), field);
        }
    }
    Ok(value)
}

fn credential_email(credentials: &serde_json::Value) -> Option<String> {
    use base64::Engine;
    let claim = credentials
        .get("idToken")
        .and_then(serde_json::Value::as_str)
        .and_then(|token| token.split('.').nth(1))
        .and_then(|payload| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(payload.trim_end_matches('='))
                .ok()
        })
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .and_then(|claims| {
            claims
                .get("email")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    claim
        .or_else(|| {
            credentials
                .get("email")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        })
        .map(|email| email.trim().to_owned())
        .filter(|email| !email.is_empty())
}

fn remote_quota_with(
    mut request: impl FnMut(&str) -> Result<serde_json::Value, ProviderErrorPayload>,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let summary =
        request("https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary")
            .and_then(|response| parse_quota_summary(&response.to_string()));
    match summary {
        Ok(snapshot)
            if snapshot
                .extra_rate_windows
                .as_ref()
                .is_some_and(|windows| windows.iter().any(|window| window.usage_known)) =>
        {
            return Ok(snapshot);
        }
        Err(error) if error.code == 401 => return Err(error),
        _ => {}
    }
    let fetch_buckets =
        |request: &mut dyn FnMut(&str) -> Result<serde_json::Value, ProviderErrorPayload>| {
            match request("https://cloudcode-pa.googleapis.com/v1internal:retrieveUserQuota") {
                Ok(response) => remote_bucket_models(&response),
                Err(error) if error.code == 403 => Ok(Vec::new()),
                Err(error) => Err(error),
            }
        };
    let models =
        match request("https://cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels") {
            Ok(response) => {
                let models = remote_models(&response)?;
                if !models.is_empty()
                    && models.iter().all(|(_, quota)| {
                        quota
                            .remaining_fraction
                            .is_some_and(|fraction| fraction >= 0.999)
                    })
                {
                    let mut verified = fetch_buckets(&mut request)?;
                    if !verified
                        .iter()
                        .any(|(_, quota)| quota.remaining_fraction.is_some())
                    {
                        verified.clear();
                    }
                    for (id, quota) in &mut verified {
                        if let Some((_, original)) = models
                            .iter()
                            .find(|(model_id, _)| model_id.trim().eq_ignore_ascii_case(id.trim()))
                        {
                            quota.label = original.label.clone();
                            quota.reset_time = quota.reset_time.or(original.reset_time);
                            quota.remaining_fraction =
                                quota.remaining_fraction.or(original.remaining_fraction);
                        }
                    }
                    verified
                } else {
                    models
                }
            }
            Err(error) if error.code == 403 => fetch_buckets(&mut request)?,
            Err(error) => return Err(error),
        };
    let snapshot = StatusSnapshot {
        model_quotas: models.into_iter().map(|(_, quota)| quota).collect(),
        account_email: None,
        account_plan: None,
    };
    if snapshot
        .model_quotas
        .iter()
        .all(|quota| quota.remaining_fraction.is_none())
    {
        return Ok(UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            primary: None,
            secondary: None,
            tertiary: None,
            extra_rate_windows: None,
            provider_cost: None,
            updated_at: OffsetDateTime::now_utc(),
            identity: None,
        });
    }
    snapshot.to_usage_snapshot()
}

fn remote_models(
    response: &serde_json::Value,
) -> Result<Vec<(String, ModelQuota)>, ProviderErrorPayload> {
    let Some(models) = response.get("models") else {
        return Ok(Vec::new());
    };
    let models = models
        .as_object()
        .ok_or_else(|| provider_error("Invalid Antigravity models response."))?;
    Ok(models
        .iter()
        .filter_map(|(id, model)| {
            let quota = model.get("quotaInfo")?.as_object()?;
            let label = model
                .get("displayName")
                .or_else(|| model.get("label"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .unwrap_or(id);
            Some((
                id.clone(),
                ModelQuota {
                    label: label.into(),
                    remaining_fraction: quota
                        .get("remainingFraction")
                        .and_then(serde_json::Value::as_f64),
                    reset_time: quota
                        .get("resetTime")
                        .and_then(serde_json::Value::as_str)
                        .and_then(parse_reset_time),
                },
            ))
        })
        .collect())
}

fn remote_bucket_models(
    response: &serde_json::Value,
) -> Result<Vec<(String, ModelQuota)>, ProviderErrorPayload> {
    let buckets = response
        .get("buckets")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| provider_error("No Antigravity quota buckets in response."))?;
    let mut models = std::collections::BTreeMap::<String, ModelQuota>::new();
    for bucket in buckets {
        let Some(id) = bucket
            .get("modelId")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let fraction = bucket
            .get("remainingFraction")
            .and_then(serde_json::Value::as_f64);
        if models.get(id).is_some_and(|existing| {
            existing.remaining_fraction.unwrap_or(f64::MAX) <= fraction.unwrap_or(f64::MAX)
        }) {
            continue;
        }
        models.insert(
            id.into(),
            ModelQuota {
                label: id.into(),
                remaining_fraction: fraction,
                reset_time: bucket
                    .get("resetTime")
                    .and_then(serde_json::Value::as_str)
                    .and_then(parse_reset_time),
            },
        );
    }
    Ok(models.into_iter().collect())
}

fn load_oauth_credentials(
    injected: Option<&str>,
    path: &std::path::Path,
) -> Result<serde_json::Value, ProviderErrorPayload> {
    let data = match injected {
        Some(raw) => raw.to_owned(),
        None => std::fs::read_to_string(path)
            .map_err(|_| provider_error("Antigravity OAuth credentials not found."))?,
    };
    parse_oauth_credentials(&data)
}

fn oauth_client(credentials: &serde_json::Value) -> Option<(String, String)> {
    let field = |key| {
        credentials
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    if let (Some(id), Some(secret)) = (field("clientID"), field("clientSecret")) {
        return Some((id, secret));
    }
    let environment = |key| {
        std::env::var(key)
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    if let (Some(id), Some(secret)) = (
        environment("ANTIGRAVITY_OAUTH_CLIENT_ID"),
        environment("ANTIGRAVITY_OAUTH_CLIENT_SECRET"),
    ) {
        return Some((id, secret));
    }
    let home = dirs::home_dir()?;
    let mut bundles = Vec::new();
    for root in [
        std::path::PathBuf::from("/Applications"),
        home.join("Applications"),
    ] {
        bundles.push(root.join("Antigravity.app"));
        let entries = std::fs::read_dir(root).ok().into_iter().flatten().flatten();
        for entry in entries {
            if entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "app")
            {
                continue;
            }
            let output = std::process::Command::new("plutil")
                .args(["-extract", "CFBundleIdentifier", "raw", "-o", "-"])
                .arg(entry.path().join("Contents/Info.plist"))
                .output()
                .ok();
            if output.is_some_and(|output| {
                output.status.success()
                    && [
                        "com.google.antigravity",
                        "com.google.antigravity-ide",
                        "com.google.GeminiMacOS",
                    ]
                    .contains(&String::from_utf8_lossy(&output.stdout).trim())
            }) && !bundles.contains(&entry.path())
            {
                bundles.push(entry.path());
            }
        }
    }
    for bundle in bundles {
        for relative in [
            "Contents/Resources/app/extensions/antigravity/bin/language_server_macos_arm",
            "Contents/Resources/app/extensions/antigravity/bin/language_server_macos_x64",
            "Contents/Resources/app/extensions/antigravity/bin/language_server_macos",
            "Contents/Resources/app/out/main.js",
            "Contents/Resources/bin/language_server",
            "Contents/Resources/bin/language_server_macos",
            "Contents/MacOS/Gemini",
        ] {
            if let Ok(bytes) = std::fs::read(bundle.join(relative))
                && let Some(client) = client_from_artifact(&bytes)
            {
                return Some(client);
            }
        }
    }
    None
}

fn unambiguous_client(bytes: &[u8]) -> Option<(String, String)> {
    let ids =
        regex::bytes::Regex::new(r"[0-9]+-[A-Za-z0-9_-]+\.apps\.googleusercontent\.com").ok()?;
    let secrets = regex::bytes::Regex::new(r"GOCSPX-[A-Za-z0-9_-]{28}").ok()?;
    let unique = |pattern: &regex::bytes::Regex| {
        let values: std::collections::BTreeSet<_> = pattern
            .find_iter(bytes)
            .map(|value| value.as_bytes())
            .collect();
        if values.len() == 1 {
            String::from_utf8(values.first()?.to_vec()).ok()
        } else {
            None
        }
    };
    Some((unique(&ids)?, unique(&secrets)?))
}

fn client_from_artifact(bytes: &[u8]) -> Option<(String, String)> {
    if let Ok(text) = std::str::from_utf8(bytes) {
        let start = text
            .find("vs/platform/cloudCode/common/oauthClient.js")
            .unwrap_or(0);
        let region: String = text.get(start..)?.chars().take(4000).collect();
        if let Some(client) = unambiguous_client(region.as_bytes()) {
            return Some(client);
        }
    }
    binary_client(bytes).or_else(|| unambiguous_client(bytes))
}

fn binary_client(bytes: &[u8]) -> Option<(String, String)> {
    let word = |offset: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            bytes.get(offset..offset.checked_add(4)?)?.try_into().ok()?,
        ))
    };
    if bytes.len() < 32
        || word(0)? != 0xFEED_FACF
        || ![0x0100_000C, 0x0100_0007].contains(&word(4)?)
    {
        return None;
    }
    let commands_end = 32usize.checked_add(word(20)? as usize)?;
    if commands_end > bytes.len() {
        return None;
    }
    let mut command = 32usize;
    let mut first = None;
    let client_id_pattern =
        Regex::new(r"^[0-9]+-[A-Za-z0-9_-]+\.apps\.googleusercontent\.com$").ok()?;
    let secret_pattern = Regex::new(r"^GOCSPX-[A-Za-z0-9_-]{28}$").ok()?;
    for _ in 0..word(16)?.min(4096) {
        if command.checked_add(8)? > commands_end {
            return None;
        }
        let size = word(command + 4)? as usize;
        if size < 8 || size > commands_end - command {
            return None;
        }
        let segment = command;
        command += size;
        if word(segment)? != 0x19
            || size < 72
            || !bytes
                .get(segment + 8..segment + 24)?
                .starts_with(b"__TEXT\0")
            || word(segment + 24)? & 4095 != 0
            || word(segment + 40)? != 0
            || word(segment + 44)? != 0
            || word(segment + 52)? != 0
        {
            continue;
        }
        let text_end = word(segment + 48)? as usize;
        if text_end > bytes.len() {
            continue;
        }
        let sections = word(segment + 64)? as usize;
        if sections > (size - 72) / 80 {
            return None;
        }
        for index in 0..sections {
            let section = segment + 72 + index * 80;
            if !bytes.get(section..section + 16)?.starts_with(b"__text\0")
                || word(section + 44)? != 0
            {
                continue;
            }
            let start = word(section + 48)? as usize;
            let length = word(section + 40)? as usize;
            if start < commands_end || start > text_end || length > text_end - start {
                return None;
            }
            let intel = word(4)? == 0x0100_0007;
            let marker = if intel {
                [0x48, 0xC7, 0x40, 0x08]
            } else {
                [0x01, 0x08, 0x00, 0xA9]
            };
            let reference = |offset: usize| -> Option<(usize, usize)> {
                if intel {
                    if word(offset)? & 0x00FF_FFFF != 0x000D_8D48 {
                        return None;
                    }
                    Some((
                        (offset + 7).checked_add_signed(word(offset + 3)? as i32 as isize)?,
                        0,
                    ))
                } else {
                    let page = word(offset)?;
                    let add = word(offset + 4)?;
                    let count = word(offset + 8)?;
                    if !offset.is_multiple_of(4)
                        || page & 0x9F00_001F != 0x9000_0001
                        || add & 0xFFC0_03FF != 0x9100_0021
                        || count & 0xFFE0_001F != 0xD280_0002
                    {
                        return None;
                    }
                    let immediate = ((page >> 5) & 0x7FFFF) << 2 | ((page >> 29) & 3);
                    let pages = ((immediate << 11) as i32 >> 11) as isize;
                    Some((
                        (offset & !4095)
                            .checked_add_signed(pages * 4096)?
                            .checked_add(((add >> 10) & 4095) as usize)?,
                        ((count >> 5) & 0xFFFF) as usize,
                    ))
                }
            };
            for (position, _) in bytes
                .get(start..start + length)?
                .windows(4)
                .enumerate()
                .filter(|(_, bytes)| *bytes == marker)
            {
                let Some(record) = (start + position).checked_sub(if intel { 0 } else { 12 })
                else {
                    continue;
                };
                if record < start || record + if intel { 37 } else { 32 } > start + length {
                    continue;
                }
                let fields = if intel {
                    match (reference(record + 8), reference(record + 26)) {
                        (Some(id), Some(secret))
                            if bytes.get(record + 15..record + 22)?
                                == [0x48, 0x89, 0x08, 0x48, 0xC7, 0x40, 0x18]
                                && word(record + 33)? == 0x1048_8948 =>
                        {
                            Some((
                                (id.0, word(record + 4)? as usize),
                                (secret.0, word(record + 22)? as usize),
                            ))
                        }
                        _ => None,
                    }
                } else {
                    reference(record)
                        .zip(reference(record + 16))
                        .filter(|_| word(record + 28) == Some(0xA901_0801))
                };
                let Some((id, secret)) = fields else {
                    continue;
                };
                if !(30..=256).contains(&id.1)
                    || secret.1 != 35
                    || id.0 < commands_end
                    || secret.0 < commands_end
                    || id.0.checked_add(id.1)? > text_end
                    || secret.0.checked_add(secret.1)? > text_end
                {
                    continue;
                }
                let id = std::str::from_utf8(bytes.get(id.0..id.0 + id.1)?).ok()?;
                let secret = std::str::from_utf8(bytes.get(secret.0..secret.0 + secret.1)?).ok()?;
                if !client_id_pattern.is_match(id) || !secret_pattern.is_match(secret) {
                    continue;
                }
                let client = (id.to_owned(), secret.to_owned());
                if id == "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com"
                {
                    return Some(client);
                }
                if first.is_none() {
                    first = Some(client);
                }
            }
        }
    }
    first
}

fn fetch_remote_oauth(
    injected: Option<&str>,
    path: &std::path::Path,
) -> Result<ProviderPayload, ProviderErrorPayload> {
    use serde_json::{Value, json};
    let credentials = load_oauth_credentials(injected, path)?;
    let mut token = credentials
        .get("accessToken")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| provider_error("Antigravity OAuth credentials have no access token."))?
        .to_owned();
    let expiry = credentials
        .get("expiryDateMilliseconds")
        .and_then(Value::as_f64);
    if expiry.is_some_and(|expiry| {
        expiry / 1000.0 <= OffsetDateTime::now_utc().unix_timestamp() as f64 + 60.0
    }) {
        let refresh = credentials
            .get("refreshToken")
            .and_then(Value::as_str)
            .ok_or_else(|| provider_error("Antigravity OAuth requires reauthentication."))?;
        let (client, secret) = oauth_client(&credentials).ok_or_else(|| provider_error("Could not discover a matching Antigravity OAuth client. Install Antigravity or set ANTIGRAVITY_OAUTH_CLIENT_ID and ANTIGRAVITY_OAUTH_CLIENT_SECRET."))?;
        let response: Value = ureq::post("https://oauth2.googleapis.com/token")
            .timeout(Duration::from_secs(10))
            .send_form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("client_id", client.as_str()),
                ("client_secret", secret.as_str()),
            ])
            .map_err(|_| provider_error("Antigravity OAuth token refresh failed."))?
            .into_json()
            .map_err(|_| provider_error("Invalid Antigravity OAuth token response."))?;
        token = response
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| provider_error("Antigravity OAuth returned no access token."))?
            .to_owned();
    }
    let platform = if cfg!(target_os = "linux") {
        "linux"
    } else {
        "darwin"
    };
    let architecture = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "amd64"
    };
    let user_agent = format!("antigravity/hub/2.9.1 {platform}/{architecture}");
    let agent = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(Duration::from_secs(10))
        .build();
    let request = |endpoint: &str, body: Value| -> Result<Value, ProviderErrorPayload> {
        agent
            .post(endpoint)
            .set("Authorization", &format!("Bearer {token}"))
            .set("User-Agent", &user_agent)
            .send_json(body)
            .map_err(|error| match error {
                ureq::Error::Status(401, _) => ProviderErrorPayload {
                    retry_after_seconds: None,
                    code: 401,
                    message: "Antigravity OAuth session expired.".into(),
                    kind: Some("notLoggedIn".into()),
                },
                ureq::Error::Status(403, _) => ProviderErrorPayload {
                    retry_after_seconds: None,
                    code: 403,
                    message: "Antigravity quota endpoint is not permitted for this account.".into(),
                    kind: Some("permissionDenied".into()),
                },
                _ => provider_error("Antigravity remote quota request failed."),
            })?
            .into_json()
            .map_err(|_| provider_error("Invalid Antigravity remote quota response."))
    };
    let status = request(
        "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
        json!({"metadata":{"ideType":"ANTIGRAVITY","platform":"PLATFORM_UNSPECIFIED","pluginType":"GEMINI"}}),
    )?;
    let project = credentials
        .get("projectID")
        .and_then(Value::as_str)
        .or_else(|| {
            status
                .get("cloudaicompanionProject")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            status
                .pointer("/cloudaicompanionProject/id")
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|project| !project.is_empty());
    if project.is_none()
        && status.get("currentTier").is_none_or(Value::is_null)
        && status
            .get("ineligibleTiers")
            .and_then(Value::as_array)
            .is_some_and(|tiers| {
                tiers.iter().any(|tier| {
                    tier.get("reasonCode").and_then(Value::as_str)
                        == Some("GOOGLE_TOS_NOT_SUPPORTED_BY_CLIENT")
                })
            })
    {
        return Err(provider_error(
            "Antigravity OAuth client requires reauthentication.",
        ));
    }
    if project.is_none()
        && status
            .get("allowedTiers")
            .and_then(Value::as_array)
            .is_some_and(|tiers| !tiers.is_empty())
    {
        return Err(provider_error(
            "Antigravity account onboarding is required and was not performed.",
        ));
    }
    let body = project
        .map(|project| json!({"project":project}))
        .unwrap_or_else(|| json!({}));
    let mut snapshot = remote_quota_with(|endpoint| request(endpoint, body.clone()))?;
    let email = credential_email(&credentials);
    snapshot.identity = Some(ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Antigravity.to_string()),
        account_email: email.clone(),
        account_organization: None,
        login_method: status
            .pointer("/paidTier/name")
            .or_else(|| status.pointer("/currentTier/name"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    });
    Ok(ProviderPayload {
        provider: ProviderId::Antigravity.to_string(),
        account: email,
        version: None,
        source: "oauth".into(),
        status: None,
        usage: Some(snapshot),
        credits: None,
        antigravity_plan_info: None,
        openai_dashboard: None,
        error: None,
    })
}

#[cfg(test)]
mod source_fixture_tests {
    use super::*;
    #[test]
    fn cli_reports_require_success_and_decode_snake_case() {
        let report = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[{"bucket_id":"gemini-daily","remaining_fraction":0.4}]}]}}}"#;
        let usage = parse_cli_usage(report).expect("fixture");
        assert_eq!(usage.primary.expect("quota").used_percent, 60.0);
        assert!(parse_cli_usage(&report.replace("SUCCESS", "ERROR")).is_err());
    }
    #[test]
    fn offline_conversations_are_not_reported_as_known_quota() {
        let directory = tempfile::tempdir().expect("fixture directory");
        let gemini = directory.path().join("gemini");
        std::fs::create_dir_all(gemini.join("antigravity-cli/conversations"))
            .expect("fixture directory");
        std::fs::write(gemini.join("antigravity-cli/conversations/one.db"), b"").expect("fixture");
        let payload = offline_payload(directory.path(), &gemini, OffsetDateTime::UNIX_EPOCH)
            .expect("offline");
        assert_eq!(payload.source, "offline");
        let usage = payload.usage.expect("usage");
        assert!(usage.primary.is_none());
        let windows = usage.extra_rate_windows.expect("rows");
        assert_eq!(windows[0].title, "Offline · 1 conversation");
        assert!(!windows[0].usage_known);
    }
}

#[cfg(test)]
mod detection_parity_tests {
    use super::*;
    use crate::config::ProviderSourceMode;
    use serde_json::json;

    #[test]
    fn source_order_and_explicit_oauth_are_authoritative() {
        assert_eq!(
            source_stages(ProviderSourceMode::Auto, true).expect("auto"),
            vec![
                SourceStage::App,
                SourceStage::Cli,
                SourceStage::Ide,
                SourceStage::Oauth,
                SourceStage::Offline
            ]
        );
        assert_eq!(
            source_stages(ProviderSourceMode::Cli, true).expect("cli"),
            vec![
                SourceStage::App,
                SourceStage::Cli,
                SourceStage::Ide,
                SourceStage::Offline
            ]
        );
        assert_eq!(
            source_stages(ProviderSourceMode::Auto, false).expect("auto"),
            source_stages(ProviderSourceMode::Cli, true).expect("cli")
        );
        let mut visited = Vec::new();
        assert!(
            run_stages(
                &source_stages(ProviderSourceMode::Oauth, true).expect("oauth"),
                |stage| {
                    visited.push(stage);
                    Err(provider_error("rejected"))
                }
            )
            .is_err()
        );
        assert_eq!(visited, vec![SourceStage::Oauth]);
    }

    #[test]
    fn injected_credentials_never_fall_back_to_shared_account() {
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("credentials.json");
        std::fs::write(
            &path,
            r#"{"access_token":"shared-fixture","email":"shared@example.test"}"#,
        )
        .expect("fixture");
        assert!(load_oauth_credentials(Some("invalid"), &path).is_err());
        let selected = load_oauth_credentials(Some(r#"{"access_token":"selected-fixture","accessToken":"wrong-fixture","email":"selected@example.test","expiry_date":123,"projectId":"project"}"#), &path).expect("selected");
        assert_eq!(selected["accessToken"], "selected-fixture");
        assert_eq!(selected["expiryDateMilliseconds"], 123);
        assert_eq!(selected["projectID"], "project");
        assert_eq!(
            credential_email(&selected).as_deref(),
            Some("selected@example.test")
        );
        assert!(
            validate_owner(Some("shared@example.test"), Some("selected@example.test")).is_err()
        );
        assert!(validate_owner(None, Some("selected@example.test")).is_err());
        assert!(
            validate_owner(
                Some(" Selected@Example.Test "),
                Some("selected@example.test")
            )
            .is_ok()
        );
    }

    #[test]
    fn id_token_email_wins_over_stale_stored_email() {
        use base64::Engine;
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(br#"{"email":"claim@example.test"}"#);
        let credentials = parse_oauth_credentials(&json!({"id_token": format!("header.{claims}.signature"), "email":"stale@example.test"}).to_string()).expect("credentials");
        assert_eq!(
            credential_email(&credentials).as_deref(),
            Some("claim@example.test")
        );
    }

    #[test]
    fn process_sources_remain_distinct_across_platforms() {
        assert_eq!(
            process_kind(
                "/Applications/Gemini.app/Contents/MacOS/language_server_macos --csrf_token token"
            ),
            Some(SourceStage::App)
        );
        assert_eq!(
            process_kind(
                "/Applications/Antigravity IDE.app/extensions/antigravity/bin/language_server_macos --csrf_token token"
            ),
            Some(SourceStage::Ide)
        );
        assert_eq!(
            process_kind("/opt/antigravity/language_server_linux_x64 --csrf_token token"),
            Some(SourceStage::App)
        );
        assert_eq!(
            process_kind("/home/test/.local/bin/agy"),
            Some(SourceStage::Cli)
        );
        assert_eq!(
            process_kind("/Applications/NotGemini.app/language_server_macos"),
            None
        );
        assert_eq!(process_kind("/bin/not-agy"), None);
    }

    #[test]
    fn extension_endpoint_preserves_its_own_csrf_token() {
        let endpoints = local_endpoints(&[9001], "language", Some(9002), Some("extension"), false);
        assert_eq!(
            endpoints,
            vec![
                LocalEndpoint {
                    https: true,
                    port: 9001,
                    csrf_token: "language".into()
                },
                LocalEndpoint {
                    https: false,
                    port: 9002,
                    csrf_token: "extension".into()
                },
                LocalEndpoint {
                    https: false,
                    port: 9002,
                    csrf_token: "language".into()
                },
            ]
        );
        assert_eq!(local_endpoints(&[9001], "", None, None, true).len(), 2);
    }

    #[test]
    fn summary_fetch_joins_identity_before_owner_validation() {
        let mut paths = Vec::new();
        let usage = fetch_quota_with(|path, body| {
            paths.push(path.to_owned());
            if path.ends_with("RetrieveUserQuotaSummary") {
                assert_eq!(body, r#"{"forceRefresh":true}"#);
                Ok(r#"{"groups":[{"buckets":[{"id":"gemini-session","remainingFraction":0.25}]}]}"#.into())
            } else {
                Ok(r#"{"userStatus":{"email":"owner@example.test"}}"#.into())
            }
        }).expect("usage");
        assert_eq!(paths.len(), 2);
        assert_eq!(
            usage.identity.expect("identity").account_email.as_deref(),
            Some("owner@example.test")
        );
        assert_eq!(usage.primary.expect("quota").window_minutes, Some(300));
    }

    #[test]
    fn quota_families_and_unknown_lanes_are_not_ranked_together() {
        let usage = parse_quota_summary(r#"{"groups":[{"displayName":"Gemini","buckets":[{"id":"gemini-session","remainingFraction":0.8},{"id":"gemini-weekly","remainingFraction":0.6},{"id":"gemini-4-weekly","remainingFraction":0.01},{"id":"gemini-disabled","remainingFraction":0,"disabled":true}]},{"displayName":"Claude","buckets":[{"id":"3p-session","remainingFraction":0.1},{"id":"3p-weekly","remaining":{"case":"unlimited","value":1}}]}]}"#).expect("summary");
        assert_eq!(usage.primary.expect("ordinary Gemini").used_percent, 40.0);
        assert_eq!(usage.secondary.expect("third party").used_percent, 90.0);
        assert!(usage.tertiary.is_none());
        let rows = usage.extra_rate_windows.expect("rows");
        assert_eq!(rows.iter().filter(|row| !row.usage_known).count(), 2);
        assert!(parse_cli_usage(r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"buckets":[{"id":"gemini-session"}]}]}}}"#).is_err());
    }

    #[test]
    fn full_remote_placeholders_require_bucket_verification() {
        let mut calls = Vec::new();
        let usage = remote_quota_with(|endpoint| {
            calls.push(endpoint.to_owned());
            if endpoint.ends_with("retrieveUserQuotaSummary") {
                Err(provider_error("unavailable"))
            } else if endpoint.ends_with("fetchAvailableModels") {
                Ok(json!({"models":{"gemini-pro":{"quotaInfo":{"remainingFraction":1.0}}}}))
            } else {
                Ok(json!({"buckets":[]}))
            }
        })
        .expect("unknown usage");
        assert_eq!(calls.len(), 3);
        assert!(usage.primary.is_none());
        assert!(remote_bucket_models(&json!({})).is_err());
    }

    #[test]
    fn remote_auth_failure_does_not_fall_through() {
        let mut calls = 0;
        let error = remote_quota_with(|_| {
            calls += 1;
            Err(ProviderErrorPayload {
                retry_after_seconds: None,
                code: 401,
                message: "expired".into(),
                kind: Some("notLoggedIn".into()),
            })
        })
        .expect_err("expired");
        assert_eq!(error.code, 401);
        assert_eq!(calls, 1);
    }

    #[test]
    fn offline_discovery_prefers_databases_over_cache_and_ignores_hidden_files() {
        let directory = tempfile::tempdir().expect("directory");
        let gemini = gemini_home(directory.path(), Some(" /explicit/profile "));
        assert_eq!(gemini, std::path::PathBuf::from("/explicit/profile"));
        let gemini = directory.path().join("profile");
        for relative in [
            "antigravity",
            "antigravity/conversations",
            "antigravity-cli/conversations",
        ] {
            std::fs::create_dir_all(gemini.join(relative)).expect("directory");
            std::fs::write(gemini.join(relative).join("one.DB"), "").expect("fixture");
            std::fs::write(gemini.join(relative).join(".hidden.db"), "").expect("fixture");
        }
        let cache = directory
            .path()
            .join(".config/tokscale/antigravity-cache/sessions");
        std::fs::create_dir_all(&cache).expect("cache");
        std::fs::write(cache.join("session.jsonl"), "").expect("fixture");
        let payload = offline_payload(directory.path(), &gemini, OffsetDateTime::UNIX_EPOCH)
            .expect("offline");
        assert_eq!(
            payload
                .usage
                .expect("usage")
                .extra_rate_windows
                .expect("rows")
                .first()
                .expect("row")
                .title,
            "Offline · 3 conversations"
        );
        let payload = offline_payload(
            directory.path(),
            &directory.path().join("empty"),
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("cache");
        assert_eq!(
            payload
                .usage
                .expect("usage")
                .extra_rate_windows
                .expect("rows")
                .first()
                .expect("row")
                .title,
            "Offline · 1 conversation"
        );
    }

    #[test]
    fn local_tls_exception_rejects_remote_names_and_redirects() {
        use rustls::client::danger::ServerCertVerifier;
        use std::io::{Read, Write};
        let verifier = LoopbackCertificateVerifier {
            provider: std::sync::Arc::new(rustls::crypto::ring::default_provider()),
        };
        let certificate = rustls::pki_types::CertificateDer::from(Vec::new());
        for name in ["example.test", "192.0.2.1"] {
            assert!(
                verifier
                    .verify_server_cert(
                        &certificate,
                        &[],
                        &rustls::pki_types::ServerName::try_from(name).expect("name"),
                        &[],
                        rustls::pki_types::UnixTime::now()
                    )
                    .is_err()
            );
        }
        assert!(
            verifier
                .verify_server_cert(
                    &certificate,
                    &[],
                    &rustls::pki_types::ServerName::try_from("127.0.0.1").expect("loopback"),
                    &[],
                    rustls::pki_types::UnixTime::now()
                )
                .is_ok()
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                stream.read_exact(&mut byte).expect("request headers");
                request.push(byte[0]);
            }
            let mut body = [0u8; 2];
            stream.read_exact(&mut body).expect("request body");
            assert_eq!(&body, b"{}");
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: https://example.test/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").expect("redirect");
        });
        let agent = build_agent(Duration::from_secs(1)).expect("agent");
        let endpoint = LocalEndpoint {
            https: false,
            port,
            csrf_token: "fixture".into(),
        };
        let error = send_local_request(&agent, &endpoint, GET_USER_STATUS_PATH, "{}")
            .expect_err("redirect refused");
        assert!(error.message.contains("redirects"), "{}", error.message);
        server.join().expect("server");
        assert!(send_local_request(&agent, &endpoint, "@example.test/", "{}").is_err());
    }
}

#[cfg(test)]
mod credential_discovery_tests {
    use super::*;

    #[test]
    fn scoped_home_contains_only_selected_file_credentials() {
        let directory = tempfile::tempdir().expect("home");
        let email = stage_cli_credentials(r#"{"access_token":"selected-fixture","refresh_token":"refresh-fixture","expiry_date":1800000000000,"email":"selected@example.test"}"#, directory.path()).expect("staging");
        assert_eq!(email, "selected@example.test");
        let path = directory
            .path()
            .join(".gemini/antigravity-cli/antigravity-oauth-token");
        let payload: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("payload")).expect("JSON");
        assert_eq!(payload["token"]["access_token"], "selected-fixture");
        assert_eq!(payload["auth_method"], "consumer");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        assert!(
            stage_cli_credentials(r#"{"access_token":"incomplete"}"#, directory.path()).is_err()
        );
    }

    #[test]
    fn explicit_disabled_cli_does_not_find_another_install() {
        assert!(
            resolve_cli_binary(
                Some("/nonexistent/agy"),
                Some(std::ffi::OsStr::new("/usr/local/bin")),
                std::path::Path::new("/home/test")
            )
            .is_none()
        );
        assert!(matches_cli_binary(
            "/one/agy --flag",
            std::path::Path::new("/one/agy")
        ));
        assert!(!matches_cli_binary(
            "/another/agy",
            std::path::Path::new("/one/agy")
        ));
        assert!(!matches_cli_binary(
            "/one/agy-unrelated",
            std::path::Path::new("/one/agy")
        ));
        assert_eq!(cli_version("1.2.2"), Some((1, 2, 2)));
        assert_eq!(cli_version("1.2.2-beta"), None);
    }

    #[test]
    fn recoverable_startup_is_not_a_login_prompt() {
        assert!(!authentication_prompt("You are currently not signed in"));
        assert!(authentication_prompt("Select login method:"));
        assert!(authentication_prompt("KEYRING AUTH: timed out"));
        assert!(authentication_prompt("You are not logged into Antigravity"));
    }

    #[test]
    fn oauth_binary_records_do_not_cross_pair_pooled_secrets() {
        fn word(bytes: &mut [u8], offset: usize, value: u32) {
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        fn copy(bytes: &mut [u8], offset: usize, value: &[u8]) {
            bytes[offset..offset + value.len()].copy_from_slice(value);
        }
        let consumer = "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
        let other = "123456789012-other.apps.googleusercontent.com";
        let first_secret = format!("GOCSPX-{}", "a".repeat(28));
        let consumer_secret = format!("GOCSPX-{}", "b".repeat(28));
        for intel in [false, true] {
            let mut bytes = vec![0u8; 16384];
            for (offset, value) in [
                (0, 0xFEED_FACF),
                (4, if intel { 0x0100_0007 } else { 0x0100_000C }),
                (16, 1),
                (20, 152),
                (32, 0x19),
                (36, 152),
                (60, 1),
                (64, 16384),
                (80, 16384),
                (96, 1),
                (136, 512),
                (140, 1),
                (144, 128),
                (152, 512),
            ] {
                word(&mut bytes, offset, value);
            }
            copy(&mut bytes, 40, b"__TEXT");
            copy(&mut bytes, 104, b"__text");
            for (index, (id, secret)) in [
                (other, first_secret.as_str()),
                (consumer, consumer_secret.as_str()),
            ]
            .into_iter()
            .enumerate()
            {
                let instruction = 512 + index * 64;
                let secret_offset = 8192 + (1 - index) * 128;
                let id_offset = 12288 + index * 128;
                copy(&mut bytes, secret_offset, secret.as_bytes());
                copy(&mut bytes, id_offset, id.as_bytes());
                if intel {
                    copy(&mut bytes, instruction, &[0x48, 0xC7, 0x40, 0x08]);
                    word(&mut bytes, instruction + 4, id.len() as u32);
                    copy(&mut bytes, instruction + 8, &[0x48, 0x8D, 0x0D]);
                    word(
                        &mut bytes,
                        instruction + 11,
                        (id_offset - instruction - 15) as u32,
                    );
                    copy(
                        &mut bytes,
                        instruction + 15,
                        &[0x48, 0x89, 0x08, 0x48, 0xC7, 0x40, 0x18],
                    );
                    word(&mut bytes, instruction + 22, 35);
                    copy(&mut bytes, instruction + 26, &[0x48, 0x8D, 0x0D]);
                    word(
                        &mut bytes,
                        instruction + 29,
                        (secret_offset - instruction - 33) as u32,
                    );
                    copy(&mut bytes, instruction + 33, &[0x48, 0x89, 0x48, 0x10]);
                } else {
                    for (field, address, length) in
                        [(0, id_offset, id.len()), (1, secret_offset, 35)]
                    {
                        let offset = instruction + field * 16;
                        let pages = ((address >> 12) - (offset >> 12)) as u32;
                        word(
                            &mut bytes,
                            offset,
                            0x9000_0001 | (pages & 3) << 29 | (pages >> 2) << 5,
                        );
                        word(
                            &mut bytes,
                            offset + 4,
                            0x9100_0021 | ((address & 4095) as u32) << 10,
                        );
                        word(&mut bytes, offset + 8, 0xD280_0002 | (length as u32) << 5);
                        word(
                            &mut bytes,
                            offset + 12,
                            if field == 0 { 0xA900_0801 } else { 0xA901_0801 },
                        );
                    }
                }
            }
            assert_eq!(
                client_from_artifact(&bytes),
                Some((consumer.into(), consumer_secret.clone()))
            );
            bytes[if intel { 548 } else { 543 }] = 0;
            bytes[if intel { 593 } else { 591 }] = 0;
            assert!(client_from_artifact(&bytes).is_none());
        }
    }
}

#[cfg(test)]
mod missing_metric_tests {
    use super::*;
    #[test]
    fn claude_only_model_response_does_not_fabricate_gemini_usage() {
        let snapshot = StatusSnapshot {
            model_quotas: vec![ModelQuota {
                label: "Claude Sonnet".into(),
                remaining_fraction: Some(0.4),
                reset_time: None,
            }],
            account_email: None,
            account_plan: None,
        };
        let usage = snapshot.to_usage_snapshot().expect("Claude usage");
        assert!(usage.primary.is_none());
        assert_eq!(usage.secondary.expect("Claude").used_percent, 60.0);
    }
    #[test]
    fn unknown_verification_cannot_confirm_full_remote_quota() {
        let usage = remote_quota_with(|endpoint| {
            if endpoint.ends_with("retrieveUserQuotaSummary") { Err(provider_error("unavailable")) }
            else if endpoint.ends_with("fetchAvailableModels") { Ok(serde_json::json!({"models":{"gemini-pro":{"quotaInfo":{"remainingFraction":1.0}}}})) }
            else { Ok(serde_json::json!({"buckets":[{"modelId":"gemini-pro"}]})) }
        }).expect("unknown");
        assert!(usage.primary.is_none());
        assert!(usage.secondary.is_none());
    }
}

#[cfg(test)]
mod provider_data_state_tests {
    use super::*;

    #[test]
    fn excluded_flash_lite_cannot_displace_usable_pro() {
        let snapshot = parse_command_model_response(r#"{"clientModelConfigs":[{"label":"Gemini Flash-Lite","modelOrAlias":{"model":"gemini-flash-lite"},"quotaInfo":{"remainingFraction":0.1}},{"label":"Gemini Pro","modelOrAlias":{"model":"gemini-pro"},"quotaInfo":{"remainingFraction":0.8}}]}"#).expect("models");
        let usage = snapshot.to_usage_snapshot().expect("usage");
        assert!((usage.primary.expect("Pro").used_percent - 20.0).abs() < 0.001);
    }

    #[test]
    fn identity_only_status_falls_back_to_model_configs() {
        let usage = fetch_quota_with(|path, _| match path {
            GET_USER_STATUS_PATH => Ok(r#"{"userStatus":{"email":"fixture@example.test"}}"#.into()),
            GET_COMMAND_MODEL_CONFIGS_PATH => Ok(r#"{"clientModelConfigs":[{"label":"Gemini Pro","modelOrAlias":{"model":"gemini-pro"},"quotaInfo":{"remainingFraction":0.5}}]}"#.into()),
            _ => Err(provider_error("summary unavailable")),
        }).expect("model fallback");
        assert_eq!(usage.primary.expect("Pro").used_percent, 50.0);
    }
}
