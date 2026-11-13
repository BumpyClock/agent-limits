use std::path::Path;

use serde_json::Value;

use super::parser::timestamp;
use super::{Tokens, UsageEvent};

pub(super) fn parse(object: &Value, path: &Path, ordinal: u64) -> Result<Option<UsageEvent>, ()> {
    if object["type"] != "assistant"
        || !object
            .pointer("/message/usage")
            .is_some_and(Value::is_object)
    {
        return Ok(None);
    }
    let message = &object["message"];
    let usage = &message["usage"];
    let number = |key: &str| {
        usage
            .get(key)
            .map(Value::as_u64)
            .unwrap_or(Some(0))
            .ok_or(())
    };
    let input = number("input_tokens")?;
    let output = number("output_tokens")?;
    let cache_read = number("cache_read_input_tokens")?;
    let cache_write = number("cache_creation_input_tokens")?;
    let cache_write_long = usage
        .pointer("/cache_creation/ephemeral_1h_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(cache_write);
    let fallback_session = path.to_string_lossy();
    let session = object["sessionId"].as_str().unwrap_or(&fallback_session);
    let request = object
        .get("requestId")
        .or_else(|| object.get("request_id"))
        .and_then(Value::as_str)
        .unwrap_or(session);
    let message_id = message["id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{}:{ordinal}", path.display()));
    Ok(Some(UsageEvent {
        key: format!("claude:{request}:{message_id}"),
        session: session.to_owned(),
        timestamp: timestamp(object)?,
        model: message["model"].as_str().unwrap_or("unknown").to_owned(),
        tier: usage
            .get("speed")
            .or_else(|| usage.get("service_tier"))
            .and_then(Value::as_str)
            .unwrap_or("standard")
            .to_owned(),
        us_only: usage["inference_geo"].as_str() == Some("us"),
        tokens: Tokens {
            input,
            output,
            cache_read,
            cache_write: cache_write - cache_write_long,
            cache_write_long,
        },
        authoritative: true,
        boundary: None,
    }))
}
