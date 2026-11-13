use agent_stats_core::backend::{FetchRequest, fetch_native_usage};
use agent_stats_core::config::AppConfig;
use agent_stats_core::models::{ProviderPayload, RateWindow, UsageSnapshot};
use agent_stats_core::provider_metadata::ProviderId;
use clap::{Parser, Subcommand};

const UNSUPPORTED: &str = "Reference parity gaps (not silently emulated):
Commands: cards, sessions (including focus), dashboard, serve, codex-accounts
(list/promote), plugins (list/fetch), cache, hooks, diagnose, cookie, guard.
Config: preferences export/import, login, set-source, set-api-key, set-cookie,
clear-credential. Config output flags are not yet implemented.
Usage: TOON, account/account-index/all-accounts, terminal color, verbose/JSONL
logging, web-timeout, web-debug-dump-html, antigravity-plan-debug, augment-debug.
Native --status is unsupported and fails before fetching usage.
Only providers registered in the Rust core are supported. Swift is never invoked.
Text output is a native summary, not yet a byte-for-byte reference renderer.";

#[derive(Parser)]
#[command(name = "agent-stats-cli", version, about = "Agent Stats CLI", after_help = UNSUPPORTED)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,
}

#[derive(Subcommand)]
enum Commands {
    /// Scan local Codex or Claude sessions for 31 days of tokens and estimated API cost.
    Cost {
        #[arg(long, default_value = "codex", value_parser = ["codex", "claude"])]
        provider: String,
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        pretty: bool,
    },
    Usage {
        #[arg(
            long,
            help = "Unsupported by the native backend; fails before fetching usage"
        )]
        status: bool,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        source: Option<String>,
        #[arg(long)]
        pretty: bool,
        #[arg(long, default_value = "text", value_parser = ["text", "json"])]
        format: String,
        #[arg(long, alias = "json-only")]
        json: bool,
        #[arg(long)]
        no_credits: bool,
        #[arg(long, default_value = "native", value_parser = ["native"])]
        backend: String,
    },
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
}

#[derive(Subcommand)]
enum ConfigCommand {
    Dump {
        #[arg(long)]
        show_secrets: bool,
    },
    Validate,
    Providers,
    Enable {
        #[arg(long)]
        provider: String,
    },
    Disable {
        #[arg(long)]
        provider: String,
    },
}

fn main() {
    let cli = Cli::parse();
    let command = cli.command.unwrap_or(Commands::Usage {
        status: false,
        provider: None,
        source: None,
        pretty: false,
        backend: "native".to_string(),
        format: "text".to_string(),
        json: false,
        no_credits: false,
    });

    match command {
        Commands::Cost {
            provider,
            format,
            json,
            pretty,
        } => {
            if let Err(error) = run_cost(&provider, if json { "json" } else { &format }, pretty) {
                eprintln!("Error: {error}");
                std::process::exit(1);
            }
        }
        Commands::Usage {
            status,
            provider,
            source,
            pretty,
            backend: _,
            format,
            json,
            no_credits,
        } => {
            if let Err(error) = run_usage(
                status,
                provider,
                source,
                pretty,
                if json { "json".into() } else { format },
                no_credits,
            ) {
                eprintln!("Error: {error}");
                std::process::exit(1);
            }
        }
        Commands::Config { command } => {
            if let Err(error) = run_config(command) {
                eprintln!("Error: {error}");
                std::process::exit(1);
            }
        }
    }
}

fn run_cost(provider: &str, format: &str, pretty: bool) -> anyhow::Result<()> {
    let provider = provider.parse::<ProviderId>().map_err(anyhow::Error::msg)?;
    let history = agent_stats_core::cost_history::scan(provider, time::OffsetDateTime::now_utc())?;
    if format == "json" {
        println!(
            "{}",
            if pretty {
                serde_json::to_string_pretty(&history)?
            } else {
                serde_json::to_string(&history)?
            }
        );
        return Ok(());
    }
    println!("{} local history · Last 31 days", history.provider);
    println!(
        "API-equivalent token cost estimate, not subscription spend. Rates {}.",
        history.pricing_date
    );
    if history.is_partial() {
        println!(
            "Partial history: {} unreadable files, {} malformed records. Totals are lower bounds.",
            history.unreadable_files, history.malformed_records
        );
    }
    println!(
        "Today: {} tokens | {}",
        history.today.tokens.total(),
        history.today.cost_label()
    );
    println!(
        "Last 31 days: {} tokens | {}",
        history.total.tokens.total(),
        history.total.cost_label()
    );
    if let Some(session) = &history.latest_session {
        println!(
            "Latest session in range: {} tokens | {}",
            session.totals.tokens.total(),
            session.totals.cost_label()
        );
    }
    if history.total.unpriced_requests > 0 {
        println!(
            "{} requests have unknown pricing; their tokens remain included.",
            history.total.unpriced_requests
        );
    }
    for day in &history.days {
        println!(
            "{} | {} tokens | {}",
            day.date,
            day.totals.tokens.total(),
            day.totals.cost_label()
        );
    }
    Ok(())
}

fn run_usage(
    status: bool,
    provider: Option<String>,
    source: Option<String>,
    pretty: bool,
    format: String,
    no_credits: bool,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !status,
        "--status is unsupported by the native backend; no provider status was fetched. Run usage without --status."
    );
    let request = FetchRequest {
        runtime: agent_stats_core::providers::ProviderRuntime::Cli,
        include_credits: !no_credits,
        include_status: status,
        provider,
        source,
        pretty,
    };
    let mut result = fetch_native_usage(request)?;
    if no_credits {
        for payload in &mut result.payloads {
            payload.credits = None;
            if let Some(usage) = &mut payload.usage {
                usage.reset_credits = None;
            }
        }
    }
    let output = render_usage(&result.payloads, &format, pretty)?;
    println!("{output}");
    anyhow::ensure!(
        result
            .payloads
            .iter()
            .all(|payload| payload.error.is_none()),
        "one or more providers failed"
    );
    Ok(())
}

fn run_config(command: ConfigCommand) -> anyhow::Result<()> {
    match command {
        ConfigCommand::Providers => {
            let config = AppConfig::load_or_default()?;
            for metadata in agent_stats_core::provider_metadata::provider_metadata() {
                let enabled = config
                    .providers
                    .iter()
                    .find(|entry| entry.id == metadata.id)
                    .map_or(metadata.default_enabled, |entry| {
                        entry.is_enabled(metadata.default_enabled)
                    });
                println!(
                    "{}\t{}",
                    metadata.id,
                    if enabled { "enabled" } else { "disabled" }
                );
            }
        }
        ConfigCommand::Enable { ref provider } | ConfigCommand::Disable { ref provider } => {
            let provider = provider
                .to_lowercase()
                .parse::<agent_stats_core::provider_metadata::ProviderId>()
                .map_err(anyhow::Error::msg)?;
            let enabled = matches!(command, ConfigCommand::Enable { .. });
            let mut config = AppConfig::load_or_default()?;
            config.normalize();
            let entry = config
                .providers
                .iter_mut()
                .find(|entry| entry.id == provider)
                .ok_or_else(|| anyhow::anyhow!("provider missing from configuration"))?;
            entry.enabled = Some(enabled);
            config.save()?;
            println!(
                "{provider} {}",
                if enabled { "enabled" } else { "disabled" }
            );
        }
        ConfigCommand::Dump { show_secrets } => {
            let config = AppConfig::load_or_default()?;
            let config = if show_secrets {
                config
            } else {
                config.sanitized_for_dump()
            };
            let output = serde_json::to_string_pretty(&config)?;
            println!("{output}");
        }
        ConfigCommand::Validate => {
            let _config = AppConfig::load()?;
            println!("Config OK");
        }
    }
    Ok(())
}

fn render_usage(
    payloads: &[ProviderPayload],
    format: &str,
    pretty: bool,
) -> anyhow::Result<String> {
    if format == "json" {
        return Ok(if pretty {
            serde_json::to_string_pretty(payloads)?
        } else {
            serde_json::to_string(payloads)?
        });
    }
    let mut lines = Vec::new();
    for payload in payloads {
        lines.push(format!("{} ({})", payload.provider, payload.source));
        if let Some(error) = &payload.error {
            lines.push(format!("Error: {}", error.message));
        }
        if let Some(usage) = &payload.usage {
            let provider = payload.provider.parse::<ProviderId>().ok();
            let (primary, secondary, tertiary) = rate_labels(provider, usage);
            for (label, window) in [
                (primary, &usage.primary),
                (secondary, &usage.secondary),
                (tertiary, &usage.tertiary),
            ] {
                if let Some(window) = window {
                    let label = if provider == Some(ProviderId::Codex) {
                        match window.window_minutes {
                            Some(300) => "Session",
                            Some(10080) => "Weekly",
                            Some(43200) => "Monthly",
                            _ => label,
                        }
                    } else {
                        label
                    };
                    append_window(&mut lines, label, window, true);
                }
            }
            for named in usage.extra_rate_windows.iter().flatten() {
                append_window(&mut lines, &named.title, &named.window, named.usage_known);
            }
            if let Some(snapshot) = &usage.reset_credits {
                let available = snapshot.available_credits(time::OffsetDateTime::now_utc());
                lines.push(format!(
                    "Limit Reset Credits: {} available",
                    available.len()
                ));
                for credit in available {
                    let expiry = credit
                        .expires_at
                        .map(|expiry| expiry.format(&time::format_description::well_known::Rfc3339))
                        .transpose()?
                        .map(|expiry| format!("Expires {expiry}"))
                        .unwrap_or_else(|| "No expiry".to_string());
                    lines.push(format!("  {expiry}"));
                }
            }
            for section in &usage.details {
                if let Some(title) = &section.title {
                    lines.push(title.clone());
                }
                for row in &section.rows {
                    let secondary = row
                        .secondary_value
                        .as_ref()
                        .map(|value| format!(" | {value}"))
                        .unwrap_or_default();
                    lines.push(format!("{}: {}{secondary}", row.label, row.value));
                }
                if let Some(chart) = &section.chart {
                    let unit = chart
                        .unit
                        .as_ref()
                        .map(|unit| format!(" {unit}"))
                        .unwrap_or_default();
                    for point in &chart.points {
                        let title = chart
                            .title
                            .as_ref()
                            .map(|title| format!("{title} | "))
                            .unwrap_or_default();
                        lines.push(format!("{title}{}: {}{unit}", point.label, point.value));
                    }
                }
            }
            if let Some(cost) = &usage.provider_cost {
                let label = if cost.currency_code == "Quota" {
                    "Quota"
                } else {
                    "Cost"
                };
                let limit = if cost.limit > 0.0 {
                    format!(" / {:.2}", cost.limit)
                } else {
                    String::new()
                };
                let period = cost
                    .period
                    .as_ref()
                    .map(|period| format!(" ({period})"))
                    .unwrap_or_default();
                lines.push(format!(
                    "{label}: {:.2}{limit} {}{period}",
                    cost.used, cost.currency_code
                ));
                if let Some(reset) = reset_line(None, cost.resets_at) {
                    lines.push(reset);
                }
            }
        }
        let identity = payload
            .usage
            .as_ref()
            .and_then(|usage| usage.identity.as_ref());
        let account = identity
            .and_then(|identity| identity.account_email.as_deref())
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                payload
                    .account
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            });
        for (label, value) in [
            ("Account", account),
            (
                "Organization",
                identity.and_then(|identity| identity.account_organization.as_deref()),
            ),
            (
                "Plan",
                identity.and_then(|identity| identity.login_method.as_deref()),
            ),
        ] {
            if let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) {
                lines.push(format!("{label}: {value}"));
            }
        }
        if let Some(credits) = &payload.credits {
            lines.push(format!("Credits: {}", credits.remaining));
        }
        if let Some(status) = &payload.status {
            lines.push(format!("Status: {:?}", status));
        }
    }
    Ok(lines.join("\n"))
}

fn rate_labels(
    provider: Option<ProviderId>,
    usage: &UsageSnapshot,
) -> (&'static str, &'static str, &'static str) {
    match provider {
        Some(ProviderId::Codex | ProviderId::Claude) => ("Session", "Weekly", "Sonnet"),
        Some(ProviderId::Cursor) => ("Total", "Cursor", "Third Party"),
        Some(ProviderId::Gemini) => ("Pro", "Flash", "Flash Lite"),
        Some(ProviderId::Copilot) => ("Premium", "Chat", "Additional"),
        Some(ProviderId::Factory) if usage.tertiary.is_some() => ("5-hour", "Weekly", "Monthly"),
        Some(ProviderId::Factory) => ("Standard", "Premium", "Additional"),
        Some(ProviderId::Zai | ProviderId::OpenCode) => ("5-hour", "Weekly", "Additional"),
        Some(ProviderId::Kiro) => ("Credits", "Bonus", "Additional"),
        Some(ProviderId::Antigravity) => ("Gemini Models", "Claude and GPT", "Additional"),
        Some(ProviderId::Augment) => ("Credits", "Usage", "Additional"),
        Some(ProviderId::Amp) => ("Amp Free", "Balance", "Additional"),
        Some(ProviderId::Kimi) => ("7-day usage", "5-hour usage", "Additional"),
        Some(ProviderId::JetBrains) => ("Current", "Refill", "Additional"),
        Some(ProviderId::MiniMax) => ("Prompts", "Window", "Additional"),
        Some(ProviderId::Synthetic) => ("Five-hour quota", "Weekly quota", "Search hourly"),
        Some(ProviderId::VertexAI) => ("Requests", "Tokens", "Additional"),
        Some(ProviderId::KimiK2) => ("Credits", "Credits", "Additional"),
        _ => ("Primary", "Secondary", "Additional"),
    }
}

fn append_window(lines: &mut Vec<String>, title: &str, window: &RateWindow, usage_known: bool) {
    let value = if usage_known {
        format!("{:.0}% remaining", window.remaining_percent())
    } else {
        "Unavailable".to_string()
    };
    lines.push(format!("{title}: {value}"));
    if let Some(reset) = reset_line(window.reset_description.as_deref(), window.resets_at) {
        lines.push(reset);
    }
}

fn reset_line(
    description: Option<&str>,
    timestamp: Option<impl std::fmt::Display>,
) -> Option<String> {
    let description = description.map(str::trim).filter(|value| !value.is_empty());
    if let Some(description) = description {
        let (first, rest) = description
            .split_once(char::is_whitespace)
            .unwrap_or((description, ""));
        let description =
            if first.eq_ignore_ascii_case("resets") || first.eq_ignore_ascii_case("reset") {
                rest.trim()
            } else {
                description
            };
        if !description.is_empty() {
            return Some(format!("Resets {description}"));
        }
    }
    timestamp.map(|timestamp| format!("Resets at {timestamp}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(value: serde_json::Value) -> anyhow::Result<Vec<agent_stats_core::ProviderPayload>> {
        Ok(serde_json::from_value(value)?)
    }

    #[test]
    fn gemini_windows_and_identity_golden() -> anyhow::Result<()> {
        let payloads = fixture(serde_json::json!([{
            "provider": "gemini", "source": "oauth", "account": "fallback@example.com",
            "usage": {
                "updatedAt": "2026-01-01T00:00:00Z",
                "primary": {"usedPercent": 25, "resetDescription": "Resets in 5h 30m"},
                "secondary": {"usedPercent": 40, "resetDescription": "in 3h 10m"},
                "tertiary": {"usedPercent": 10},
                "identity": {"accountEmail": "user@example.com", "accountOrganization": "Example", "loginMethod": "Paid"}
            }
        }]))?;
        assert_eq!(
            render_usage(&payloads, "text", false)?,
            concat!(
                "gemini (oauth)\nPro: 75% remaining\nResets in 5h 30m\n",
                "Flash: 60% remaining\nResets in 3h 10m\nFlash Lite: 90% remaining\n",
                "Account: user@example.com\nOrganization: Example\nPlan: Paid"
            )
        );
        Ok(())
    }

    #[test]
    fn copilot_windows_and_timestamp_fallback() -> anyhow::Result<()> {
        let payloads = fixture(serde_json::json!([{
            "provider": "copilot", "source": "api", "account": "octocat",
            "usage": {
                "updatedAt": "2026-01-01T00:00:00Z",
                "primary": {"usedPercent": 125, "resetsAt": "2026-02-01T00:00:00Z"},
                "secondary": {"usedPercent": 20, "resetDescription": "  "},
                "identity": {"loginMethod": "Business"}
            }
        }]))?;
        let text = render_usage(&payloads, "text", false)?;
        assert!(
            text.contains("Premium: 0% remaining\nResets at 2026-02-01"),
            "{text}"
        );
        assert!(
            text.contains("Chat: 80% remaining\nAccount: octocat\nPlan: Business"),
            "{text}"
        );
        assert!(!text.contains("Weekly") && !text.contains("Session"));
        assert_eq!(text.matches("Resets").count(), 1);
        Ok(())
    }

    #[test]
    fn costs_details_and_named_unknown_usage_golden() -> anyhow::Result<()> {
        let payloads = fixture(serde_json::json!([{
            "provider": "future-provider", "source": "fixture",
            "usage": {
                "updatedAt": "2026-01-01T00:00:00Z", "dataConfidence": "unknown",
                "extraRateWindows": [
                    {"id": "daily", "title": "Daily requests", "window": {"usedPercent": 35}},
                    {"id": "unknown", "title": "Routines", "usageKnown": false,
                     "window": {"usedPercent": 0, "resetDescription": "Reset in 1h"}}
                ],
                "providerCost": {"used": 12.5, "limit": 50, "currencyCode": "EUR", "period": "monthly",
                    "updatedAt": "2026-01-01T00:00:00Z"},
                "details": [{"title": "Billing", "rows": [
                    {"label": "Balance", "value": "37.50 EUR", "secondaryValue": "prepaid"}
                ], "chart": {"kind": "bars", "title": "Requests", "unit": "calls",
                    "points": [{"label": "Monday", "value": 3}]}}]
            },
            "credits": {"remaining": 17, "events": [], "updatedAt": "2026-01-01T00:00:00Z"}
        }]))?;
        assert_eq!(
            render_usage(&payloads, "text", false)?,
            concat!(
                "future-provider (fixture)\nDaily requests: 65% remaining\nRoutines: Unavailable\nResets in 1h\n",
                "Billing\nBalance: 37.50 EUR | prepaid\nRequests | Monday: 3 calls\n",
                "Cost: 12.50 / 50.00 EUR (monthly)\nCredits: 17"
            )
        );
        for pretty in [false, true] {
            let expected = if pretty {
                serde_json::to_string_pretty(&payloads)?
            } else {
                serde_json::to_string(&payloads)?
            };
            assert_eq!(render_usage(&payloads, "json", pretty)?, expected);
        }
        Ok(())
    }

    #[test]
    fn status_is_rejected_before_account_access() {
        let error = run_usage(true, None, None, false, "json".into(), false)
            .expect_err("native status must not silently succeed");
        assert!(
            error.to_string().contains("--status is unsupported"),
            "{error}"
        );
    }

    #[test]
    fn reset_wording_is_normalized_at_the_text_boundary() -> anyhow::Result<()> {
        for description in ["in 2h", "Resets in 2h", " reset in 2h ", "RESETS\tin 2h"] {
            let payloads = fixture(serde_json::json!([{
                "provider": "gemini", "source": "fixture", "usage": {
                    "updatedAt": "2026-01-01T00:00:00Z",
                    "primary": {"usedPercent": 0, "resetDescription": description,
                        "resetsAt": "2026-02-01T00:00:00Z"}
                }
            }]))?;
            assert_eq!(
                render_usage(&payloads, "text", false)?,
                "gemini (fixture)\nPro: 100% remaining\nResets in 2h"
            );
        }
        Ok(())
    }

    #[test]
    fn cost_only_and_partial_results_do_not_invent_limits() -> anyhow::Result<()> {
        let payloads = fixture(serde_json::json!([{
            "provider": "future-provider", "source": "fixture",
            "account": " fallback@example.com ",
            "error": {"code": 1, "message": "partial result"},
            "usage": {
                "updatedAt": "2026-01-01T00:00:00Z", "identity": {"accountEmail": " "},
                "providerCost": {"used": 1.25, "limit": 0, "currencyCode": "USD",
                    "resetsAt": "2026-02-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z"}
            }
        }, {
            "provider": "unknown", "source": "fixture"
        }]))?;
        let text = render_usage(&payloads, "text", false)?;
        assert!(text.starts_with("future-provider (fixture)\nError: partial result\nCost: 1.25 USD\nResets at 2026-02-01"), "{text}");
        assert!(
            text.ends_with("Account: fallback@example.com\nunknown (fixture)"),
            "{text}"
        );
        assert!(!text.contains("remaining") && !text.contains(" / 0"));
        assert_eq!(render_usage(&[], "text", false)?, "");
        assert_eq!(render_usage(&[], "json", false)?, "[]");
        Ok(())
    }

    #[test]
    fn metadata_labels_follow_snapshot_shape_without_dropping_windows() -> anyhow::Result<()> {
        for (provider, minutes, expected) in [
            ("codex", 43200, "Monthly: 75% remaining"),
            ("factory", 300, "5-hour: 75% remaining"),
            ("future-provider", 300, "Primary: 75% remaining"),
        ] {
            let payloads = fixture(serde_json::json!([{
                "provider": provider, "source": "fixture", "usage": {
                    "updatedAt": "2026-01-01T00:00:00Z",
                    "primary": {"usedPercent": 25, "windowMinutes": minutes},
                    "tertiary": {"usedPercent": 50}
                }
            }]))?;
            let text = render_usage(&payloads, "text", false)?;
            assert!(text.contains(expected), "{text}");
            assert!(text.contains("50% remaining"), "{text}");
        }
        Ok(())
    }

    #[test]
    fn output_options_and_unsupported_commands() -> anyhow::Result<()> {
        let cli = Cli::try_parse_from(["agent-stats-cli", "usage", "--json-only", "--pretty"])?;
        assert!(matches!(
            cli.command,
            Some(Commands::Usage {
                json: true,
                pretty: true,
                ..
            })
        ));
        assert!(Cli::try_parse_from(["agent-stats-cli", "usage", "--format", "yaml"]).is_err());
        assert!(Cli::try_parse_from(["agent-stats-cli", "cost"]).is_ok());
        assert!(Cli::try_parse_from(["agent-stats-cli", "cost", "--provider", "gemini"]).is_err());
        assert!(
            Cli::try_parse_from(["agent-stats-cli", "usage", "--backend", "codexbar"]).is_err()
        );
        Ok(())
    }

    #[test]
    fn renders_errors_and_json_without_fetching_accounts() -> anyhow::Result<()> {
        let payload = serde_json::from_value(serde_json::json!({
            "provider": "codex", "source": "cli",
            "error": {"code": 1, "message": "not signed in"}
        }))?;
        let payloads = vec![payload];
        assert_eq!(
            render_usage(&payloads, "text", false)?,
            "codex (cli)\nError: not signed in"
        );
        let json: serde_json::Value =
            serde_json::from_str(&render_usage(&payloads, "json", true)?)?;
        assert_eq!(json[0]["error"]["message"], "not signed in");
        Ok(())
    }

    #[test]
    fn unknown_backend_is_rejected() {
        assert!(Cli::try_parse_from(["agent-stats-cli", "usage", "--backend", "typo"]).is_err());
    }

    #[test]
    fn secrets_require_explicit_opt_in() -> anyhow::Result<()> {
        let cli = Cli::try_parse_from(["agent-stats-cli", "config", "dump"])?;
        assert!(matches!(
            cli.command,
            Some(Commands::Config {
                command: ConfigCommand::Dump {
                    show_secrets: false
                }
            })
        ));
        let cli = Cli::try_parse_from(["agent-stats-cli", "config", "dump", "--show-secrets"])?;
        assert!(matches!(
            cli.command,
            Some(Commands::Config {
                command: ConfigCommand::Dump { show_secrets: true }
            })
        ));
        Ok(())
    }
}
