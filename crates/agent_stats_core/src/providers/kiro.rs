use super::{Provider, ProviderFetchContext};
use crate::config::ProviderSourceMode;
use crate::models::{
    ProviderErrorPayload, ProviderIdentitySnapshot, ProviderPayload, RateWindow, UsageSnapshot,
};
use crate::provider_metadata::ProviderId;
use regex::Regex;
use std::process::Command;
use std::thread;
use std::time::{Duration as StdDuration, Instant};
use time::{Duration, OffsetDateTime};

pub struct KiroProvider;

impl Provider for KiroProvider {
    fn id(&self) -> ProviderId {
        ProviderId::Kiro
    }

    fn display_name(&self) -> &'static str {
        "Kiro"
    }

    fn fetch(
        &self,
        context: &ProviderFetchContext,
    ) -> Result<ProviderPayload, ProviderErrorPayload> {
        let source_mode = context.source_mode();
        match source_mode {
            ProviderSourceMode::Auto | ProviderSourceMode::Cli => {}
            _ => {
                return Err(provider_error("Kiro supports Auto/CLI source modes only."));
            }
        }

        let account = ensure_logged_in();
        let signed_out = account
            .as_ref()
            .err()
            .is_some_and(|error| error.kind.as_deref() == Some("notLoggedIn"));
        let mut snapshot = fetch_snapshot(
            signed_out,
            context.now,
            fetch_usage_limits,
            run_usage_command,
        )?;
        let email = account.ok().flatten();
        if let Some(identity) = &mut snapshot.identity {
            identity.account_email = email.clone();
        }

        Ok(ProviderPayload {
            provider: ProviderId::Kiro.to_string(),
            account: email,
            version: detect_version(),
            source: "cli".to_string(),
            status: None,
            usage: Some(snapshot),
            credits: None,
            antigravity_plan_info: None,
            openai_dashboard: None,
            error: None,
        })
    }
}

fn binary_candidates(
    home: &std::path::Path,
    explicit: Option<&str>,
    path: Option<&std::ffi::OsStr>,
) -> Vec<std::path::PathBuf> {
    let mut candidates: Vec<_> = explicit.map(std::path::PathBuf::from).into_iter().collect();
    if let Some(path) = path {
        candidates.extend(std::env::split_paths(path).map(|directory| directory.join("kiro-cli")));
    }
    candidates.extend([
        home.join(".local/bin/kiro-cli"),
        "/opt/homebrew/bin/kiro-cli".into(),
        "/usr/local/bin/kiro-cli".into(),
    ]);
    candidates
}

fn resolve_binary() -> Option<std::path::PathBuf> {
    let home = dirs::home_dir()?;
    binary_candidates(
        &home,
        std::env::var("KIRO_CLI_PATH").ok().as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
    .into_iter()
    .find(|path| which::which(path).is_ok())
    .or_else(|| {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        let cancelled = std::sync::atomic::AtomicBool::new(false);
        let activity = std::sync::atomic::AtomicBool::new(false);
        let result = run_transport(
            std::path::Path::new(&shell),
            &["-lic", "command -v kiro-cli"],
            Instant::now() + StdDuration::from_secs(2),
            false,
            &cancelled,
            &activity,
        )
        .ok()?;
        if result.status_code != 0 || result.timed_out {
            return None;
        }
        result.stdout.lines().rev().map(str::trim).find_map(|line| {
            if line.starts_with('/') {
                which::which(line).ok()
            } else {
                None
            }
        })
    })
}

fn detect_version() -> Option<String> {
    let binary = resolve_binary()?;
    let output = run_transport(
        &binary,
        &["--version"],
        Instant::now() + StdDuration::from_secs(3),
        false,
        &std::sync::atomic::AtomicBool::new(false),
        &std::sync::atomic::AtomicBool::new(false),
    )
    .ok()?;
    if output.status_code != 0 || output.timed_out {
        return None;
    }
    let combined = combine_output(&output.stdout, &output.stderr);
    let text = combined.trim().to_string();
    if let Some(stripped) = text.strip_prefix("kiro-cli ") {
        Some(stripped.trim().to_string())
    } else if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn is_login_required(output: &str) -> bool {
    let output = strip_ansi(output).to_ascii_lowercase();
    [
        "not logged in",
        "login required",
        "failed to initialize auth portal",
        "kiro-cli login",
        "oauth error",
    ]
    .iter()
    .any(|marker| output.contains(marker))
}

fn ensure_logged_in() -> Result<Option<String>, ProviderErrorPayload> {
    let output = run_command(&["whoami"], StdDuration::from_secs(3))?;
    let combined = combine_output(&output.stdout, &output.stderr);
    let lowered = combined.to_lowercase();

    if is_login_required(&lowered) {
        return Err(provider_error(
            "Not logged in to Kiro. Run 'kiro-cli login' first.",
        ));
    }

    if output.timed_out {
        return Err(provider_error("Kiro CLI timed out."));
    }
    if output.status_code != 0 && !output.timed_out {
        let message = if combined.is_empty() {
            format!("Kiro CLI failed with status {}.", output.status_code)
        } else {
            combined
        };
        return Err(provider_error(&message));
    }

    if combined.trim().is_empty() {
        return Err(provider_error("Kiro CLI whoami returned no output."));
    }

    let email = combined.lines().find_map(|line| {
        let line = line.trim();
        if line.to_ascii_lowercase().starts_with("email:") {
            Some(line.get(6..)?.trim().to_owned())
        } else if !line.contains(' ') && line.contains('@') {
            Some(line.to_owned())
        } else {
            None
        }
    });
    Ok(email)
}

fn fetch_snapshot(
    signed_out: bool,
    now: OffsetDateTime,
    mut limits: impl FnMut() -> Result<serde_json::Value, ProviderErrorPayload>,
    mut usage: impl FnMut() -> Result<String, ProviderErrorPayload>,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let mut response = if signed_out { None } else { limits().ok() };
    if let Some(snapshot) = response
        .as_ref()
        .and_then(|response| api_snapshot(response, now))
    {
        return Ok(snapshot);
    }
    let parsed = usage().and_then(|output| parse_usage_output(&output, now));
    if parsed
        .as_ref()
        .err()
        .is_some_and(|error| error.kind.as_deref() == Some("notLoggedIn"))
    {
        return parsed;
    }
    if signed_out && parsed.is_err() {
        return Err(provider_error(
            "Not logged in to Kiro. Run 'kiro-cli login' first.",
        ));
    }
    if response.is_none() {
        response = limits().ok();
    }
    match parsed {
        Ok(mut snapshot) => {
            if let Some(response) = response
                && let Err(error) = apply_usage_limits(&mut snapshot, &response)
            {
                log::debug!("{}", error.message);
            }
            Ok(snapshot)
        }
        Err(error) => response
            .as_ref()
            .and_then(|response| api_snapshot(response, now))
            .ok_or(error),
    }
}

fn api_snapshot(response: &serde_json::Value, now: OffsetDateTime) -> Option<UsageSnapshot> {
    let mut snapshot = UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        primary: None,
        secondary: None,
        tertiary: None,
        extra_rate_windows: None,
        provider_cost: None,
        updated_at: now,
        identity: Some(ProviderIdentitySnapshot {
            provider_id: Some(ProviderId::Kiro.to_string()),
            account_email: None,
            account_organization: None,
            login_method: Some("Kiro".into()),
        }),
    };
    apply_usage_limits(&mut snapshot, response).ok()?;
    snapshot.primary.as_ref()?;
    Some(snapshot)
}

fn run_usage_command() -> Result<String, ProviderErrorPayload> {
    let mut output = run_command(
        &["chat", "--no-interactive", "/usage", "--v2"],
        StdDuration::from_secs(20),
    )?;
    let unsupported = Regex::new(r#"(?m)^error: (?:unexpected argument|unrecognized option|unknown option) ['"]?--v2(?:['"\s]|$)"#)
        .map_err(|_| provider_error("Invalid Kiro compatibility pattern."))?;
    if output.status_code != 0
        && unsupported.is_match(&strip_ansi(&combine_output(&output.stdout, &output.stderr)))
    {
        output = run_command(
            &["chat", "--no-interactive", "/usage"],
            StdDuration::from_secs(20),
        )?;
    }
    let combined = combine_output(&output.stdout, &output.stderr);
    let stripped = strip_ansi(&combined);
    let lowered = stripped.to_lowercase();

    if lowered.contains("not logged in")
        || lowered.contains("login required")
        || lowered.contains("failed to initialize auth portal")
        || lowered.contains("kiro-cli login")
        || lowered.contains("oauth error")
    {
        return Err(provider_error(
            "Not logged in to Kiro. Run 'kiro-cli login' first.",
        ));
    }

    if output.timed_out && parse_usage_output(&stripped, OffsetDateTime::now_utc()).is_err() {
        return Err(provider_error("Kiro CLI timed out."));
    }

    if output.status_code != 0 && !output.timed_out {
        let message = if combined.is_empty() {
            format!("Kiro CLI failed with status {}.", output.status_code)
        } else {
            combined
        };
        return Err(provider_error(&message));
    }

    Ok(combined)
}

struct CommandResult {
    stdout: String,
    stderr: String,
    status_code: i32,
    timed_out: bool,
}

fn run_command(args: &[&str], timeout: StdDuration) -> Result<CommandResult, ProviderErrorPayload> {
    let binary = resolve_binary()
        .ok_or_else(|| provider_error("kiro-cli not found. Install it from https://kiro.dev"))?;
    run_transports(&binary, args, timeout)
}

fn accepts_output(result: &CommandResult, whoami: bool) -> bool {
    let output = combine_output(&result.stdout, &result.stderr);
    if is_login_required(&output) {
        return true;
    }
    if whoami {
        output.lines().any(|line| {
            let line = line.trim();
            line.to_ascii_lowercase().contains("logged in with")
                || line.to_ascii_lowercase().contains("email:")
                || (!line.contains(' ') && line.contains('@'))
        })
    } else {
        parse_usage_output(&output, OffsetDateTime::now_utc()).is_ok()
    }
}

fn run_transports(
    binary: &std::path::Path,
    args: &[&str],
    timeout: StdDuration,
) -> Result<CommandResult, ProviderErrorPayload> {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    let activity = Arc::new(AtomicBool::new(false));
    let deadline = Instant::now() + timeout;
    let fallback = Instant::now() + StdDuration::from_secs(5).min(timeout / 2);
    let whoami = args.first() == Some(&"whoami");
    let (sender, receiver) = mpsc::channel();
    thread::scope(|scope| {
        let launch = |pty, sender: mpsc::Sender<_>| {
            let cancelled = Arc::clone(&cancelled);
            let activity = Arc::clone(&activity);
            scope.spawn(move || {
                let result = run_transport(binary, args, deadline, pty, &cancelled, &activity);
                if sender.send((pty, result)).is_err() {
                    cancelled.store(true, Ordering::Relaxed);
                }
            });
        };
        launch(false, sender.clone());
        let mut pty_started = false;
        let mut pipe_finished = false;
        let mut pending = None;
        let result = loop {
            if Instant::now() >= deadline {
                break Err(provider_error("Kiro CLI timed out."));
            }
            if !pty_started
                && (pipe_finished
                    || (Instant::now() >= fallback && !activity.load(Ordering::Relaxed)))
            {
                pty_started = true;
                launch(true, sender.clone());
            }
            match receiver.recv_timeout(StdDuration::from_millis(10)) {
                Ok((pty, result)) => {
                    let accepted = result.as_ref().is_ok_and(|result| {
                        accepts_output(result, whoami)
                            && (!pty
                                || result.status_code == 0
                                || is_login_required(&combine_output(
                                    &result.stdout,
                                    &result.stderr,
                                )))
                    });
                    if accepted {
                        break result;
                    }
                    if !pty {
                        pipe_finished = true;
                        if let Some(pending) = pending.take() {
                            break pending;
                        }
                    } else if pipe_finished {
                        break result;
                    } else {
                        pending = Some(result);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    break Err(provider_error("Kiro CLI output unavailable."));
                }
            }
        };
        cancelled.store(true, Ordering::Relaxed);
        result
    })
}

fn run_transport(
    binary: &std::path::Path,
    args: &[&str],
    deadline: Instant,
    pty: bool,
    cancelled: &std::sync::atomic::AtomicBool,
    activity: &std::sync::atomic::AtomicBool,
) -> Result<CommandResult, ProviderErrorPayload> {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let idle_timeout = if args.first() == Some(&"whoami") {
        StdDuration::from_secs(1)
    } else {
        StdDuration::from_secs(4)
    };
    if !pty {
        let mut command = Command::new(binary);
        command.args(args).env("TERM", "xterm-256color");
        let output = super::process::capture_until(
            command,
            None,
            deadline,
            |stdout, stderr, last_output| {
                if !stdout.is_empty() || !stderr.is_empty() {
                    activity.store(true, Ordering::Relaxed);
                }
                cancelled.load(Ordering::Relaxed)
                    || ((!stdout.is_empty() || !stderr.is_empty())
                        && last_output.elapsed() >= idle_timeout)
            },
        )
        .map_err(|error| provider_error(&format!("Kiro CLI: {error}")))?;
        return Ok(CommandResult {
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            status_code: output
                .status
                .map(|status| status.code().unwrap_or(-1))
                .unwrap_or(0),
            timed_out: output.stopped,
        });
    }
    let pair = portable_pty::native_pty_system()
        .openpty(portable_pty::PtySize {
            rows: 50,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|_| provider_error("Could not open Kiro terminal."))?;
    super::process::prepare_pty_reader(&*pair.master).map_err(|error| provider_error(&error))?;
    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|_| provider_error("Could not read Kiro terminal."))?;
    let mut command = portable_pty::CommandBuilder::new(binary);
    command.args(args);
    command.env("TERM", "xterm-256color");
    let child = pair
        .slave
        .spawn_command(command)
        .map_err(|_| provider_error("Could not start Kiro terminal."))?;
    let mut child = super::process::OwnedPtyChild::new(child);
    drop(pair.slave);
    let output = Arc::new(Mutex::new((Vec::new(), Instant::now())));
    let stopped = Arc::new(AtomicBool::new(false));
    let reader = thread::Builder::new()
        .spawn({
            let output = output.clone();
            let stopped = stopped.clone();
            move || {
                super::process::read_pty(&mut reader, &stopped, |chunk| match output.lock() {
                    Ok(mut output) => {
                        output.0.extend_from_slice(chunk);
                        output.1 = Instant::now();
                        Ok(true)
                    }
                    Err(_) => Err(std::io::Error::other("kiro output capture poisoned")),
                })
            }
        })
        .map_err(|error| provider_error(&format!("Could not start terminal reader: {error}")))?;
    let result = (|| {
        loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|_| provider_error("Could not wait for Kiro terminal."))?
            {
                return Ok((status.exit_code() as i32, false));
            }
            let idle = output
                .lock()
                .map_err(|_| provider_error("Kiro output unavailable."))?;
            let idle = !idle.0.is_empty() && idle.1.elapsed() >= idle_timeout;
            if cancelled.load(Ordering::Relaxed) || Instant::now() >= deadline || idle {
                return Ok((0, true));
            }
            thread::sleep(StdDuration::from_millis(10));
        }
    })();
    let cleanup = child.stop();
    drop(pair.master);
    let reader_result = super::process::finish_pty_reader(&stopped, reader);
    cleanup.map_err(|error| provider_error(&error))?;
    reader_result.map_err(|error| provider_error(&error))?;
    let (status_code, timed_out) = result?;
    let output = output
        .lock()
        .map_err(|_| provider_error("Kiro output unavailable."))?;
    Ok(CommandResult {
        stdout: String::from_utf8_lossy(&output.0).into_owned(),
        stderr: String::new(),
        status_code,
        timed_out,
    })
}

fn parse_usage_output(
    output: &str,
    now: OffsetDateTime,
) -> Result<UsageSnapshot, ProviderErrorPayload> {
    let stripped = strip_ansi(output);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return Err(provider_error("Empty output from kiro-cli."));
    }

    let lowered = stripped.to_lowercase();
    if lowered.contains("could not retrieve usage information") {
        return Err(provider_error(
            "Kiro CLI could not retrieve usage information.",
        ));
    }

    if lowered.contains("not logged in")
        || lowered.contains("login required")
        || lowered.contains("failed to initialize auth portal")
        || lowered.contains("kiro-cli login")
        || lowered.contains("oauth error")
    {
        return Err(provider_error(
            "Not logged in to Kiro. Run 'kiro-cli login' first.",
        ));
    }

    let mut matched_percent = false;
    let mut matched_credits = false;

    let capture = |pattern: &str| {
        Regex::new(pattern).ok().and_then(|regex| {
            regex.captures(&stripped).and_then(|captures| {
                captures
                    .get(1)
                    .map(|value| value.as_str().trim().to_owned())
            })
        })
    };
    let summary = capture(
        r"(?m)^[ \t]*Plan:[ \t]*([^|\r\n]+?)[ \t]*\|[ \t]*[0-9]+[ \t]+usage breakdowns?[ \t]*$",
    );
    let new_plan = capture(r"Plan:[ \t]*(.+)");
    let metrics_optional = summary.is_some()
        || (new_plan.is_some()
            && (lowered.contains("managed by admin")
                || lowered.contains("managed by organization")));
    let plan_name = summary
        .or(new_plan)
        .or_else(|| capture(r"\|[ \t]*(KIRO[ \t]+[\w+]+)"))
        .unwrap_or_else(|| "Kiro".into());

    let resets_at = if let Some(capture) = Regex::new(r"resets on (\d{4}-\d{2}-\d{2}|\d{2}/\d{2})")
        .ok()
        .and_then(|regex| regex.captures(&stripped))
        .and_then(|captures| captures.get(1))
    {
        parse_reset_date(capture.as_str(), now)
    } else {
        None
    };

    let mut credits_percent = 0.0;
    if let Some(capture) = Regex::new(r"█+\s*(\d+)%")
        .ok()
        .and_then(|regex| regex.captures(&stripped))
        .and_then(|captures| captures.get(1))
    {
        credits_percent = capture.as_str().parse::<f64>().unwrap_or(0.0);
        matched_percent = true;
    }

    let mut credits_used = 0.0;
    let mut credits_total = 50.0;
    if let Some(captures) = Regex::new(r"\((\d+\.?\d*)\s+of\s+(\d+)\s+covered")
        .ok()
        .and_then(|regex| regex.captures(&stripped))
        && let (Some(used), Some(total)) = (captures.get(1), captures.get(2))
    {
        credits_used = used.as_str().parse::<f64>().unwrap_or(0.0);
        credits_total = total.as_str().parse::<f64>().unwrap_or(50.0);
        matched_credits = true;
    }

    if !matched_percent && matched_credits && credits_total > 0.0 {
        credits_percent = (credits_used / credits_total) * 100.0;
    }

    let mut bonus_used: Option<f64> = None;
    let mut bonus_total: Option<f64> = None;
    if let Some(captures) = Regex::new(r"Bonus credits:\s*(\d+\.?\d*)/(\d+)")
        .ok()
        .and_then(|regex| regex.captures(&stripped))
    {
        bonus_used = captures
            .get(1)
            .and_then(|value| value.as_str().parse::<f64>().ok());
        bonus_total = captures
            .get(2)
            .and_then(|value| value.as_str().parse::<f64>().ok());
    }

    let bonus_expiry_days = Regex::new(r"expires in (\d+) days?")
        .ok()
        .and_then(|regex| regex.captures(&stripped))
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<i64>().ok());

    if !matched_percent && !matched_credits && !metrics_optional {
        return Err(provider_error(
            "No recognizable usage patterns found. Kiro CLI output format may have changed.",
        ));
    }

    let primary = RateWindow {
        next_regen_percent: None,
        used_percent: credits_percent.clamp(0.0, 100.0),
        window_minutes: None,
        resets_at,
        reset_description: None,
    };

    let secondary = if let (Some(bonus_used), Some(bonus_total)) = (bonus_used, bonus_total) {
        if bonus_total > 0.0 {
            let bonus_percent = (bonus_used / bonus_total) * 100.0;
            let expiry = bonus_expiry_days.and_then(|days| now.checked_add(Duration::days(days)));
            Some(RateWindow {
                next_regen_percent: None,
                used_percent: bonus_percent.clamp(0.0, 100.0),
                window_minutes: None,
                resets_at: expiry,
                reset_description: bonus_expiry_days.map(|days| format!("expires in {days}d")),
            })
        } else {
            None
        }
    } else {
        None
    };

    let identity = ProviderIdentitySnapshot {
        provider_id: Some(ProviderId::Kiro.to_string()),
        account_email: None,
        account_organization: Some(plan_name.clone()),
        login_method: Some(plan_name),
    };

    Ok(UsageSnapshot {
        details: Vec::new(),
        data_confidence: Default::default(),
        extra_rate_windows: None,
        primary: (matched_percent || (matched_credits && credits_total > 0.0)).then_some(primary),
        secondary,
        tertiary: None,
        provider_cost: None,
        updated_at: now,
        identity: Some(identity),
    })
}

fn parse_reset_date(raw: &str, now: OffsetDateTime) -> Option<OffsetDateTime> {
    use chrono::{Datelike, TimeZone};
    let local_midnight = |date: chrono::NaiveDate| {
        let local = chrono::Local
            .from_local_datetime(&date.and_hms_opt(0, 0, 0)?)
            .earliest()?;
        OffsetDateTime::from_unix_timestamp(local.timestamp()).ok()
    };
    if raw.contains('-') {
        return local_midnight(chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?);
    }
    let (month, day) = raw.split_once('/')?;
    let month = month.parse::<u32>().ok()?;
    let day = day.parse::<u32>().ok()?;
    let year = chrono::Local
        .timestamp_opt(now.unix_timestamp(), 0)
        .single()?
        .year();
    let candidate = local_midnight(chrono::NaiveDate::from_ymd_opt(year, month, day)?)?;
    if candidate > now {
        Some(candidate)
    } else {
        local_midnight(chrono::NaiveDate::from_ymd_opt(year + 1, month, day)?)
    }
}

fn strip_ansi(text: &str) -> String {
    let pattern = r"\x1B\[[0-9;?]*[A-Za-z]|\x1B\].*?\x07";
    if let Ok(regex) = Regex::new(pattern) {
        regex.replace_all(text, "").to_string()
    } else {
        text.to_string()
    }
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    let trimmed_stdout = stdout.trim();
    let trimmed_stderr = stderr.trim();
    if trimmed_stderr.is_empty() {
        trimmed_stdout.to_string()
    } else if trimmed_stdout.is_empty() {
        trimmed_stderr.to_string()
    } else {
        format!("{trimmed_stdout}\n{trimmed_stderr}")
    }
}

fn provider_error(message: &str) -> ProviderErrorPayload {
    ProviderErrorPayload {
        retry_after_seconds: None,
        code: 1,
        message: message.to_string(),
        kind: Some(
            if message.starts_with("Not logged in to Kiro") {
                "notLoggedIn"
            } else {
                "provider"
            }
            .to_string(),
        ),
    }
}

fn state_database_path(
    home: &std::path::Path,
    override_path: Option<&str>,
    xdg: Option<&str>,
    macos: bool,
) -> std::path::PathBuf {
    let clean = |raw: Option<&str>| {
        raw.map(str::trim).filter(|raw| !raw.is_empty()).map(|raw| {
            if raw == "~" {
                home.to_path_buf()
            } else if let Some(relative) = raw.strip_prefix("~/") {
                home.join(relative)
            } else {
                raw.into()
            }
        })
    };
    let directory = clean(override_path).unwrap_or_else(|| {
        if macos {
            home.join("Library/Application Support/kiro-cli")
        } else {
            clean(xdg)
                .unwrap_or_else(|| home.join(".local/share"))
                .join("kiro-cli")
        }
    });
    directory.join("data.sqlite3")
}

fn fetch_usage_limits() -> Result<serde_json::Value, ProviderErrorPayload> {
    let home = dirs::home_dir().ok_or_else(|| provider_error("Kiro home unavailable."))?;
    let database = state_database_path(
        &home,
        std::env::var("KIRO_DATA_DIR").ok().as_deref(),
        std::env::var("XDG_DATA_HOME").ok().as_deref(),
        cfg!(target_os = "macos"),
    );
    let read = |query: &str| -> Result<Option<serde_json::Value>, ProviderErrorPayload> {
        let output = Command::new("sqlite3")
            .arg("-readonly")
            .arg(&database)
            .arg(query)
            .output()
            .map_err(|_| provider_error("Kiro state requires sqlite3."))?;
        if !output.status.success() {
            return Err(provider_error("Kiro state database unreadable."));
        }
        if output.stdout.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(&output.stdout)
            .map(Some)
            .map_err(|_| provider_error("Kiro state invalid."))
    };
    let token = read("SELECT value FROM auth_kv WHERE key = 'kirocli:odic:token'")?
        .ok_or_else(|| provider_error("Kiro token missing."))?;
    let token = token
        .get("access_token")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| provider_error("Kiro token missing."))?;
    let profile = read("SELECT value FROM state WHERE key = 'api.codewhisperer.profile'")?;
    let arn = match &profile {
        Some(profile) => Some(
            profile
                .get("arn")
                .and_then(|value| value.as_str())
                .ok_or_else(|| provider_error("Kiro profile invalid."))?,
        ),
        None => None,
    };
    let endpoint = usage_endpoint(arn)?;
    let body = arn
        .map(|arn| serde_json::json!({"profileArn": arn}))
        .unwrap_or_else(|| serde_json::json!({}));
    let response = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout(StdDuration::from_secs(10))
        .build()
        .post(endpoint)
        .set("Content-Type", "application/x-amz-json-1.0")
        .set("X-Amz-Target", "AmazonCodeWhispererService.GetUsageLimits")
        .set("Authorization", &format!("Bearer {token}"))
        .send_string(&body.to_string())
        .map_err(|_| provider_error("Kiro usage API request failed."))?;
    let body = response
        .into_string()
        .map_err(|_| provider_error("Kiro usage API unreadable."))?;
    serde_json::from_str(&body).map_err(|_| provider_error("Kiro usage API invalid JSON."))
}

fn usage_endpoint(arn: Option<&str>) -> Result<&'static str, ProviderErrorPayload> {
    let region = if let Some(arn) = arn {
        let parts: Vec<_> = arn.splitn(6, ':').collect();
        if parts.len() != 6
            || parts.first() != Some(&"arn")
            || parts.get(1) != Some(&"aws")
            || parts.get(2) != Some(&"codewhisperer")
            || !parts
                .get(5)
                .is_some_and(|part| part.starts_with("profile/") && part.len() > 8)
            || arn
                .chars()
                .any(|character| character.is_whitespace() || character.is_control())
        {
            return Err(provider_error("Kiro profile ARN unsupported."));
        }
        parts.get(3).copied().unwrap_or_default()
    } else {
        "us-east-1"
    };
    match region {
        "us-east-1" => Ok("https://codewhisperer.us-east-1.amazonaws.com/"),
        "eu-central-1" => Ok("https://q.eu-central-1.amazonaws.com/"),
        _ => Err(provider_error("Kiro profile region unsupported.")),
    }
}

fn apply_usage_limits(
    snapshot: &mut UsageSnapshot,
    response: &serde_json::Value,
) -> Result<(), ProviderErrorPayload> {
    let invalid = || provider_error("Kiro usage API has invalid credit balances.");
    let credits: Vec<_> = response["usageBreakdownList"]
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .filter(|entry| entry["resourceType"] == "CREDIT")
        .collect();
    if credits.len() != 1 {
        return Err(invalid());
    }
    let credit = credits.first().ok_or_else(invalid)?;
    let number = |key: &str| {
        credit[key]
            .as_f64()
            .filter(|value| value.is_finite() && *value >= 0.0)
            .ok_or_else(invalid)
    };
    let limit = number("usageLimitWithPrecision")?;
    let total = number("currentUsageWithPrecision")?;
    let overage = if credit.get("currentOveragesWithPrecision").is_some() {
        number("currentOveragesWithPrecision")?
    } else {
        0.0
    };
    let bonus = credit["bonuses"]
        .as_array()
        .is_some_and(|values| !values.is_empty());
    if overage > total || (!bonus && total - overage > limit) {
        return Err(invalid());
    }
    let reset = credit
        .get("nextDateReset")
        .or_else(|| response.get("nextDateReset"))
        .and_then(|value| value.as_f64())
        .filter(|value| (1_000_000_000.0..=4_102_444_800.0).contains(value))
        .ok_or_else(invalid)?;
    let reset = OffsetDateTime::from_unix_timestamp(reset as i64).map_err(|_| invalid())?;
    let enabled = response["overageConfiguration"]["overageStatus"]
        .as_str()
        .map(str::to_ascii_uppercase);
    let cap = if enabled.as_deref() == Some("ENABLED")
        && credit.get("overageCapWithPrecision").is_some()
    {
        Some(number("overageCapWithPrecision")?)
    } else {
        None
    };
    if !bonus && limit > 0.0 {
        snapshot.primary = Some(RateWindow {
            next_regen_percent: None,
            used_percent: (total - overage) / limit * 100.0,
            window_minutes: None,
            resets_at: Some(reset),
            reset_description: None,
        });
    }
    if let Some(primary) = &mut snapshot.primary {
        primary.resets_at = Some(reset);
    }
    if enabled.as_deref() == Some("DISABLED") {
        snapshot.tertiary = None;
    }
    if let Some(cap) = cap.filter(|cap| *cap > 0.0) {
        snapshot.tertiary = Some(RateWindow {
            next_regen_percent: None,
            used_percent: overage / cap * 100.0,
            window_minutes: None,
            resets_at: Some(reset),
            reset_description: None,
        });
        if let (Some(charges), Some(rate)) = (
            credit["overageCharges"]
                .as_f64()
                .filter(|value| *value >= 0.0),
            credit["overageRate"].as_f64().filter(|value| *value > 0.0),
        ) {
            snapshot.provider_cost = Some(crate::models::ProviderCostSnapshot {
                next_regen_amount: None,
                used: charges,
                limit: cap * rate,
                currency_code: credit["currency"].as_str().unwrap_or("USD").into(),
                period: None,
                resets_at: Some(reset),
                updated_at: snapshot.updated_at,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod api_tests {
    use super::*;
    #[test]
    fn regions_are_allowlisted() {
        assert!(usage_endpoint(None).is_ok());
        assert_eq!(
            usage_endpoint(Some("arn:aws:codewhisperer:eu-central-1:123:profile/test"))
                .expect("region"),
            "https://q.eu-central-1.amazonaws.com/"
        );
        assert!(usage_endpoint(Some("arn:aws:codewhisperer:unknown:123:profile/test")).is_err());
        assert!(usage_endpoint(Some("garbage")).is_err());
    }
    #[test]
    fn api_separates_plan_and_overage_and_rejects_impossible_usage() {
        let mut snapshot = UsageSnapshot {
            details: Vec::new(),
            data_confidence: Default::default(),
            extra_rate_windows: None,
            primary: None,
            secondary: None,
            tertiary: None,
            provider_cost: None,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            identity: None,
        };
        let mut fixture = serde_json::json!({"nextDateReset": 1800000000, "overageConfiguration": {"overageStatus":"ENABLED"}, "usageBreakdownList":[{"resourceType":"CREDIT", "usageLimitWithPrecision":100, "currentUsageWithPrecision":120, "currentOveragesWithPrecision":20, "overageCapWithPrecision":50}]});
        apply_usage_limits(&mut snapshot, &fixture).expect("fixture");
        assert_eq!(snapshot.primary.as_ref().expect("plan").used_percent, 100.0);
        assert_eq!(
            snapshot.tertiary.as_ref().expect("overage").used_percent,
            40.0
        );
        fixture["usageBreakdownList"][0]["currentOveragesWithPrecision"] = serde_json::json!(121);
        let previous = snapshot.clone();
        assert!(apply_usage_limits(&mut snapshot, &fixture).is_err());
        assert_eq!(snapshot, previous);
    }
}

#[cfg(test)]
mod detection_parity_tests {
    use super::*;
    use serde_json::json;

    fn limits() -> serde_json::Value {
        json!({"nextDateReset":1800000000,"usageBreakdownList":[{"resourceType":"CREDIT","usageLimitWithPrecision":100,"currentUsageWithPrecision":40}]})
    }

    #[test]
    fn api_first_does_not_launch_chat_for_complete_limits() {
        let snapshot = fetch_snapshot(
            false,
            OffsetDateTime::UNIX_EPOCH,
            || Ok(limits()),
            || panic!("complete API quota must skip chat"),
        )
        .expect("API usage");
        assert_eq!(snapshot.primary.expect("plan").used_percent, 40.0);
    }

    #[test]
    fn cli_refresh_can_recover_api_after_initial_failure() {
        let calls = std::cell::RefCell::new(Vec::new());
        let snapshot = fetch_snapshot(
            false,
            OffsetDateTime::UNIX_EPOCH,
            || {
                let mut calls = calls.borrow_mut();
                calls.push("api");
                if calls.len() == 1 {
                    Err(provider_error("expired"))
                } else {
                    Ok(limits())
                }
            },
            || {
                calls.borrow_mut().push("cli");
                Err(provider_error("unrecognized CLI output"))
            },
        )
        .expect("recovery");
        assert_eq!(*calls.borrow(), vec!["api", "cli", "api"]);
        assert_eq!(snapshot.primary.expect("plan").used_percent, 40.0);
    }

    #[test]
    fn signed_out_report_cannot_be_replaced_by_cached_api_account() {
        let result = fetch_snapshot(
            true,
            OffsetDateTime::UNIX_EPOCH,
            || panic!("signed-out account must not use API"),
            || {
                Err(provider_error(
                    "Not logged in to Kiro. Run 'kiro-cli login' first.",
                ))
            },
        );
        assert_eq!(
            result.expect_err("signed out").kind.as_deref(),
            Some("notLoggedIn")
        );
    }

    #[test]
    fn bonus_inclusive_api_does_not_overwrite_cli_plan() {
        let mut response = limits();
        response["usageBreakdownList"][0]["bonuses"] = json!([{"usageLimit":20}]);
        let snapshot = fetch_snapshot(
            false,
            OffsetDateTime::UNIX_EPOCH,
            || Ok(response.clone()),
            || Ok("| KIRO PRO\n(10 of 100 covered in plan)".into()),
        )
        .expect("CLI plan");
        assert_eq!(snapshot.primary.expect("plan").used_percent, 10.0);
    }

    #[test]
    fn managed_and_summary_reports_preserve_missing_metrics() {
        for output in [
            "Plan: Q Developer Pro\nUsage managed by organization",
            "Plan: KIRO PRO | 0 usage breakdowns",
        ] {
            let snapshot =
                parse_usage_output(output, OffsetDateTime::UNIX_EPOCH).expect("recognized report");
            assert!(snapshot.primary.is_none());
            assert!(snapshot.secondary.is_none());
        }
        assert!(parse_usage_output("Plan: KIRO PRO", OffsetDateTime::UNIX_EPOCH).is_err());
        assert!(
            parse_usage_output("(0 of 0 covered in plan)", OffsetDateTime::UNIX_EPOCH)
                .expect("zero limit")
                .primary
                .is_none()
        );
    }

    #[test]
    fn state_database_precedence_trims_and_expands_paths() {
        let home = std::path::Path::new("/home/test");
        assert_eq!(
            state_database_path(home, Some(" ~/profile "), Some("/xdg"), true),
            home.join("profile/data.sqlite3")
        );
        assert_eq!(
            state_database_path(home, Some(" "), Some(" /xdg "), false),
            std::path::PathBuf::from("/xdg/kiro-cli/data.sqlite3")
        );
        assert_eq!(
            state_database_path(home, None, Some(" "), false),
            home.join(".local/share/kiro-cli/data.sqlite3")
        );
        assert_eq!(
            state_database_path(home, None, Some("/xdg"), true),
            home.join("Library/Application Support/kiro-cli/data.sqlite3")
        );
    }

    #[test]
    fn cli_discovery_prefers_override_then_path_then_known_installs() {
        let paths = binary_candidates(
            std::path::Path::new("/home/test"),
            Some("/explicit/kiro-cli"),
            Some(std::ffi::OsStr::new("/first:/second")),
        );
        assert_eq!(
            paths.first(),
            Some(&std::path::PathBuf::from("/explicit/kiro-cli"))
        );
        assert_eq!(
            paths.get(1),
            Some(&std::path::PathBuf::from("/first/kiro-cli"))
        );
        assert_eq!(
            paths.get(3),
            Some(&std::path::PathBuf::from("/home/test/.local/bin/kiro-cli"))
        );
    }

    #[test]
    fn current_cli_iso_reset_and_pro_plus_are_recognized() {
        let snapshot = parse_usage_output(
            "Estimated Usage | resets on 2026-06-01 | KIRO PRO+\n(25 of 100 covered in plan)",
            OffsetDateTime::UNIX_EPOCH,
        )
        .expect("report");
        assert_eq!(
            snapshot.identity.expect("identity").login_method.as_deref(),
            Some("KIRO PRO+")
        );
        assert_eq!(
            snapshot
                .primary
                .expect("plan")
                .resets_at
                .expect("reset")
                .year(),
            2026
        );
    }

    #[cfg(unix)]
    #[test]
    fn descendant_held_pipe_does_not_hold_the_transport_scope_open() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().expect("directory");
        let binary = directory.path().join("kiro-fixture");
        std::fs::write(
            &binary,
            "#!/bin/sh\nsleep 1 &\nprintf '(25 of 100 covered in plan)\\n'\nexit 0\n",
        )
        .expect("fixture");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700))
            .expect("executable");
        let started = Instant::now();
        let output = run_transport(
            &binary,
            &["chat"],
            Instant::now() + StdDuration::from_millis(150),
            false,
            &std::sync::atomic::AtomicBool::new(false),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .expect("bounded partial result");
        assert!(started.elapsed() < StdDuration::from_secs(1));
        assert!(output.timed_out);
        assert_eq!(
            parse_usage_output(&output.stdout, OffsetDateTime::UNIX_EPOCH)
                .expect("usage")
                .primary
                .expect("quota")
                .used_percent,
            25.0
        );
        let started = Instant::now();
        let result = run_transports(&binary, &["chat"], StdDuration::from_millis(150));
        assert!(started.elapsed() < StdDuration::from_secs(1));
        assert!(result.is_err() || result.is_ok_and(|output| output.timed_out));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_only_cli_is_detected_after_empty_pipe_exit() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().expect("directory");
        let binary = directory.path().join("kiro-cli");
        std::fs::write(
            &binary,
            "#!/bin/sh\nif [ -t 1 ]; then printf '(25 of 100 covered in plan)\\n'; fi\n",
        )
        .expect("fixture");
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700))
            .expect("executable");
        let result = run_transports(
            &binary,
            &["chat", "--no-interactive", "/usage", "--v2"],
            StdDuration::from_secs(3),
        )
        .expect("terminal fallback");
        assert_eq!(
            parse_usage_output(&result.stdout, OffsetDateTime::UNIX_EPOCH)
                .expect("report")
                .primary
                .expect("quota")
                .used_percent,
            25.0
        );
    }
}
