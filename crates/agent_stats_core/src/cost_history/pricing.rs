use super::UsageEvent;

pub(super) const PRICING_DATE: &str = "2026-11-13";

#[derive(Clone, Copy)]
struct ContextPrice {
    threshold: u64,
    input: f64,
    output: f64,
}

#[derive(Clone, Copy)]
struct ModelPrice {
    input: f64,
    output: f64,
    cached: f64,
    long_context: Option<ContextPrice>,
    priority: Option<f64>,
    ultrafast: Option<f64>,
    long_write: f64,
}

const OPENAI_LONG_CONTEXT: ContextPrice = ContextPrice {
    threshold: 272_000,
    input: 2.0,
    output: 1.5,
};
const HAIKU_LONG_CONTEXT: ContextPrice = ContextPrice {
    threshold: 100_000,
    input: 5.0,
    output: 5.0,
};
const OPENAI: ModelPrice = ModelPrice {
    input: 0.0,
    output: 0.0,
    cached: 0.0,
    long_context: None,
    priority: None,
    ultrafast: None,
    long_write: 2.5,
};
const CLAUDE: ModelPrice = ModelPrice {
    long_write: 2.0,
    ..OPENAI
};

fn model_price(model: &str) -> Option<ModelPrice> {
    Some(match model {
        "gpt-6-astra" => ModelPrice {
            input: 10.0,
            output: 50.0,
            cached: 1.0,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ultrafast: Some(6.0),
            ..OPENAI
        },
        "gpt-6.1-sol" => ModelPrice {
            input: 2.0,
            output: 10.0,
            cached: 0.1,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ultrafast: Some(6.0),
            ..OPENAI
        },
        "gpt-6.1-terra" => ModelPrice {
            input: 1.0,
            output: 5.0,
            cached: 0.05,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-6-sol" => ModelPrice {
            input: 2.0,
            output: 10.0,
            cached: 0.2,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-6-luna" => ModelPrice {
            input: 0.1,
            output: 0.5,
            cached: 0.01,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-5.6-sol" => ModelPrice {
            input: 4.0,
            output: 20.0,
            cached: 0.4,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-5.6-terra" => ModelPrice {
            input: 2.0,
            output: 12.0,
            cached: 0.2,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-5.6-luna" => ModelPrice {
            input: 0.2,
            output: 1.2,
            cached: 0.02,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-5.5" => ModelPrice {
            input: 5.0,
            output: 30.0,
            cached: 0.5,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.5),
            ..OPENAI
        },
        "gpt-5.4" => ModelPrice {
            input: 2.5,
            output: 15.0,
            cached: 0.25,
            long_context: Some(OPENAI_LONG_CONTEXT),
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-5.4-pro" | "gpt-5.5-pro" => ModelPrice {
            input: 30.0,
            output: 180.0,
            cached: 30.0,
            long_context: Some(OPENAI_LONG_CONTEXT),
            ..OPENAI
        },
        "gpt-5.4-mini" => ModelPrice {
            input: 0.75,
            output: 4.5,
            cached: 0.075,
            priority: Some(2.0),
            ..OPENAI
        },
        "gpt-5.4-nano" => ModelPrice {
            input: 0.2,
            output: 1.25,
            cached: 0.02,
            ..OPENAI
        },
        "gpt-5.2" | "gpt-5.2-codex" | "gpt-5.3-codex" => ModelPrice {
            input: 1.75,
            output: 14.0,
            cached: 0.175,
            ..OPENAI
        },
        "gpt-5" | "gpt-5-codex" | "gpt-5.1" | "gpt-5.1-codex" | "gpt-5.1-codex-max" => ModelPrice {
            input: 1.25,
            output: 10.0,
            cached: 0.125,
            ..OPENAI
        },
        "gpt-5-mini" | "gpt-5.1-codex-mini" => ModelPrice {
            input: 0.25,
            output: 2.0,
            cached: 0.025,
            ..OPENAI
        },
        "gpt-5-nano" => ModelPrice {
            input: 0.05,
            output: 0.4,
            cached: 0.005,
            ..OPENAI
        },
        "claude-fable-5-2" | "claude-mythos-5-2" => ModelPrice {
            input: 8.0,
            output: 40.0,
            cached: 0.2,
            priority: Some(2.0),
            ..CLAUDE
        },
        "claude-fable-5-1" | "claude-mythos-5-1" => ModelPrice {
            input: 10.0,
            output: 50.0,
            cached: 0.25,
            ..CLAUDE
        },
        "claude-fable-5" | "claude-mythos-5" => ModelPrice {
            input: 10.0,
            output: 50.0,
            cached: 1.0,
            ..CLAUDE
        },
        "claude-opus-5-5" => ModelPrice {
            input: 4.0,
            output: 20.0,
            cached: 0.2,
            priority: Some(2.0),
            ..CLAUDE
        },
        "claude-opus-5" | "claude-opus-4-8" => ModelPrice {
            input: 5.0,
            output: 25.0,
            cached: 0.5,
            priority: Some(2.0),
            ..CLAUDE
        },
        "claude-opus-4-7" | "claude-opus-4-6" | "claude-opus-4-5" => ModelPrice {
            input: 5.0,
            output: 25.0,
            cached: 0.5,
            ..CLAUDE
        },
        "claude-opus-4-1" | "claude-opus-4" | "claude-3-opus" => ModelPrice {
            input: 15.0,
            output: 75.0,
            cached: 1.5,
            ..CLAUDE
        },
        "claude-sonnet-5-5" => ModelPrice {
            input: 2.0,
            output: 10.0,
            cached: 0.1,
            ..CLAUDE
        },
        "claude-sonnet-5" => ModelPrice {
            input: 2.0,
            output: 10.0,
            cached: 0.2,
            ..CLAUDE
        },
        "claude-sonnet-4-6" | "claude-sonnet-4-5" | "claude-sonnet-4" | "claude-3-7-sonnet"
        | "claude-3-5-sonnet" => ModelPrice {
            input: 3.0,
            output: 15.0,
            cached: 0.3,
            ..CLAUDE
        },
        "claude-haiku-5-5" => ModelPrice {
            input: 0.1,
            output: 0.5,
            cached: 0.01,
            long_context: Some(HAIKU_LONG_CONTEXT),
            ..CLAUDE
        },
        "claude-haiku-4-5" => ModelPrice {
            input: 1.0,
            output: 5.0,
            cached: 0.1,
            ..CLAUDE
        },
        "claude-3-5-haiku" => ModelPrice {
            input: 0.8,
            output: 4.0,
            cached: 0.08,
            ..CLAUDE
        },
        "claude-3-haiku" => ModelPrice {
            input: 0.25,
            output: 1.25,
            cached: 0.025,
            ..CLAUDE
        },
        _ => return None,
    })
}

pub(super) fn estimate_cost(event: &UsageEvent) -> Option<f64> {
    let model = event.model.to_ascii_lowercase();
    let model = model
        .rsplit_once('-')
        .filter(|(_, suffix)| suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_digit()))
        .map(|(prefix, _)| prefix)
        .unwrap_or(&model);
    let price = model_price(model)?;
    let tokens = &event.tokens;
    let prompt = tokens.total() - tokens.output;
    let context = price
        .long_context
        .filter(|context| prompt > context.threshold);
    let input_scale = context.map_or(1.0, |context| context.input);
    let output_scale = context.map_or(1.0, |context| context.output);
    let tier = match event.tier.as_str() {
        "standard" | "default" | "auto" => 1.0,
        "flex" | "batch" => 0.5,
        "priority" | "fast" => price.priority?,
        "ultrafast" => price.ultrafast?,
        _ => return None,
    };
    let cost = (tokens.input as f64 * price.input
        + tokens.cache_read as f64 * price.cached
        + tokens.cache_write as f64 * price.input * 1.25
        + tokens.cache_write_long as f64 * price.input * price.long_write)
        * input_scale
        + tokens.output as f64 * price.output * output_scale;
    Some(cost * tier * if event.us_only { 1.1 } else { 1.0 } / 1_000_000.0)
}
