use std::io::BufRead;
use std::path::Path;

use anyhow::Result;
use serde_json::Value;
use time::OffsetDateTime;

use super::{UsageEvent, claude, codex};
use crate::provider_metadata::ProviderId;

pub(super) fn timestamp(object: &Value) -> Result<OffsetDateTime, ()> {
    object["timestamp"]
        .as_str()
        .and_then(|value| {
            OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339).ok()
        })
        .ok_or(())
}

pub(super) fn parse_file(
    provider: ProviderId,
    path: &Path,
    reader: impl BufRead,
    cutoff: OffsetDateTime,
) -> Result<(Vec<UsageEvent>, usize)> {
    match provider {
        ProviderId::Codex => {
            let mut parser = codex::CodexParser::new(path);
            read_records(reader, codex::RECORD_NAMES, cutoff, |object, ordinal| {
                parser.parse(object, ordinal)
            })
        }
        ProviderId::Claude => read_records(reader, &["assistant"], cutoff, |object, ordinal| {
            claude::parse(object, path, ordinal)
        }),
        _ => anyhow::bail!("Unsupported local history provider: {provider}"),
    }
}

fn read_records(
    mut reader: impl BufRead,
    names: &[&str],
    cutoff: OffsetDateTime,
    mut parse: impl FnMut(&Value, u64) -> Result<Option<UsageEvent>, ()>,
) -> Result<(Vec<UsageEvent>, usize)> {
    let mut events = Vec::new();
    let mut malformed = 0;
    let mut line = Vec::new();
    let mut ordinal = 0;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        ordinal += 1;
        let text = String::from_utf8_lossy(&line);
        if !names.iter().any(|name| text.contains(name)) {
            continue;
        }
        let object = match serde_json::from_slice::<Value>(&line) {
            Ok(object) => object,
            Err(_) => {
                malformed += usize::from(line.ends_with(b"\n"));
                continue;
            }
        };
        match parse(&object, ordinal) {
            Ok(Some(event)) if event.timestamp >= cutoff && event.tokens.total() > 0 => {
                events.push(event)
            }
            Ok(_) => {}
            Err(()) => malformed += 1,
        }
    }
    Ok((events, malformed))
}
