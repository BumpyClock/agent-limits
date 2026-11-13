use super::parser::timestamp;
use super::{Tokens, UsageEvent};
use serde_json::Value;
use std::path::Path;

pub(super) const RECORD_NAMES: &[&str] = &[
    "token_count",
    "token_usage_record",
    "turn_context",
    "session_meta",
    "thread_settings_applied",
    "response.completed",
    "turn.completed",
];

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub(super) struct CounterBoundary {
    generation: u64,
    total: CodexTotals,
}

enum CodexRecord<'a> {
    Session(&'a str),
    Context {
        model: Option<&'a str>,
        tier: Option<&'a str>,
    },
    Settings(&'a str),
    Request {
        usage: CodexTotals,
        total: Option<CodexTotals>,
        response: Option<&'a str>,
        session: Option<&'a str>,
        model: Option<&'a str>,
    },
    Counter {
        total: Option<CodexTotals>,
        last: Option<CodexTotals>,
        model: Option<&'a str>,
    },
    Ignored,
}

impl<'a> CodexRecord<'a> {
    fn decode(object: &'a Value) -> Result<Self, ()> {
        let payload = &object["payload"];
        Ok(match object["type"].as_str().unwrap_or("") {
            "session_meta" => payload["id"]
                .as_str()
                .map(Self::Session)
                .unwrap_or(Self::Ignored),
            "turn_context" => Self::Context {
                model: payload
                    .get("model")
                    .or_else(|| payload.get("model_name"))
                    .and_then(Value::as_str),
                tier: payload["service_tier"].as_str(),
            },
            "event_msg" if payload["type"] == "thread_settings_applied" => Self::Settings(
                payload
                    .pointer("/thread_settings/service_tier")
                    .and_then(Value::as_str)
                    .unwrap_or("standard"),
            ),
            "event_msg" if payload["type"] == "token_count" && payload["info"].is_object() => {
                let info = &payload["info"];
                Self::Counter {
                    total: CodexTotals::parse(&info["total_token_usage"]),
                    last: CodexTotals::parse(&info["last_token_usage"]),
                    model: payload
                        .get("model")
                        .or_else(|| info.get("model"))
                        .and_then(Value::as_str),
                }
            }
            "token_usage_record" => Self::Request {
                usage: CodexTotals::parse(&payload["usage"]).ok_or(())?,
                total: CodexTotals::parse(&payload["thread_token_usage"]),
                response: Some(payload["response_id"].as_str().ok_or(())?),
                session: payload["thread_id"].as_str(),
                model: payload["model"].as_str(),
            },
            "response.completed" | "turn.completed" => {
                let response = if object["type"] == "response.completed" {
                    &object["response"]
                } else {
                    object
                };
                Self::Request {
                    usage: CodexTotals::parse(&response["usage"]).ok_or(())?,
                    total: None,
                    response: response["id"].as_str(),
                    session: None,
                    model: response["model"].as_str(),
                }
            }
            _ => Self::Ignored,
        })
    }
}

pub(super) struct CodexParser {
    session: String,
    model: String,
    tier: String,
    previous: CodexTotals,
    generation: u64,
}

impl CodexParser {
    pub(super) fn new(path: &Path) -> Self {
        Self {
            session: path.to_string_lossy().into_owned(),
            model: "unknown".into(),
            tier: "standard".into(),
            previous: CodexTotals::default(),
            generation: 0,
        }
    }

    fn advance(&mut self, total: Option<CodexTotals>) -> Option<CounterBoundary> {
        total.map(|total| {
            if total.input < self.previous.input || total.output < self.previous.output {
                self.generation += 1;
            }
            self.previous = total;
            CounterBoundary {
                generation: self.generation,
                total,
            }
        })
    }

    pub(super) fn parse(&mut self, object: &Value, ordinal: u64) -> Result<Option<UsageEvent>, ()> {
        let (usage, boundary, key, session, model, authoritative, timestamp) =
            match CodexRecord::decode(object)? {
                CodexRecord::Ignored => return Ok(None),
                CodexRecord::Session(session) => {
                    self.session = session.to_owned();
                    return Ok(None);
                }
                CodexRecord::Context { model, tier } => {
                    if let Some(model) = model {
                        self.model = model.to_owned();
                    }
                    if let Some(tier) = tier {
                        self.tier = tier.to_owned();
                    }
                    return Ok(None);
                }
                CodexRecord::Settings(tier) => {
                    self.tier = tier.to_owned();
                    return Ok(None);
                }
                CodexRecord::Request {
                    usage,
                    total,
                    response,
                    session,
                    model,
                } => {
                    let timestamp = timestamp(object)?;
                    let boundary = self.advance(total);
                    let session = session.unwrap_or(&self.session).to_owned();
                    let key = response
                        .map(|response| format!("codex:{session}:{response}"))
                        .unwrap_or_else(|| {
                            format!("codex:{session}:{}:{ordinal}", object["timestamp"])
                        });
                    (usage, boundary, key, session, model, true, timestamp)
                }
                CodexRecord::Counter { total, last, model } => {
                    let usage = total
                        .map(|total| {
                            if total.input < self.previous.input
                                || total.output < self.previous.output
                            {
                                last.unwrap_or(total)
                            } else {
                                total.delta(self.previous)
                            }
                        })
                        .or(last)
                        .ok_or(())?;
                    let timestamp = timestamp(object)?;
                    let boundary = self.advance(total);
                    let key = match &boundary {
                        Some(boundary) => format!(
                            "codex:{}:counter:{}:{}:{}:{}:{}",
                            self.session,
                            boundary.generation,
                            boundary.total.input,
                            boundary.total.cached,
                            boundary.total.write,
                            boundary.total.output
                        ),
                        None => format!("codex:{}:{}:{ordinal}", self.session, object["timestamp"]),
                    };
                    (
                        usage,
                        boundary,
                        key,
                        self.session.clone(),
                        model,
                        false,
                        timestamp,
                    )
                }
            };
        Ok(Some(UsageEvent {
            key,
            session,
            timestamp,
            model: model.unwrap_or(&self.model).to_owned(),
            tier: self.tier.clone(),
            us_only: false,
            tokens: usage.tokens(),
            authoritative,
            boundary,
        }))
    }
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
struct CodexTotals {
    input: u64,
    cached: u64,
    write: u64,
    output: u64,
}

impl CodexTotals {
    fn parse(value: &Value) -> Option<Self> {
        let input = value
            .get("input_tokens")
            .or_else(|| value.get("prompt_tokens"))?
            .as_u64()?;
        let output = value
            .get("output_tokens")
            .or_else(|| value.get("completion_tokens"))?
            .as_u64()?;
        let cached = value
            .get("cached_input_tokens")
            .or_else(|| value.get("cache_read_input_tokens"))
            .or_else(|| value.pointer("/input_tokens_details/cached_tokens"))
            .or_else(|| value.pointer("/prompt_tokens_details/cached_tokens"))
            .map(Value::as_u64)
            .unwrap_or(Some(0))?;
        let write = value
            .get("cache_write_input_tokens")
            .map(Value::as_u64)
            .unwrap_or(Some(0))?;
        if cached.checked_add(write)? > input {
            return None;
        }
        input.checked_add(output)?;
        Some(Self {
            input,
            cached,
            write,
            output,
        })
    }

    fn delta(self, previous: Self) -> Self {
        Self {
            input: self.input.saturating_sub(previous.input),
            cached: self.cached.saturating_sub(previous.cached),
            write: self.write.saturating_sub(previous.write),
            output: self.output.saturating_sub(previous.output),
        }
    }

    fn tokens(self) -> Tokens {
        Tokens {
            input: self
                .input
                .saturating_sub(self.cached)
                .saturating_sub(self.write),
            cache_read: self.cached,
            cache_write: self.write,
            cache_write_long: 0,
            output: self.output,
        }
    }
}
