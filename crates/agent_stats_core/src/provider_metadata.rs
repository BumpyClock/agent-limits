use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderId {
    Codex,
    Claude,
    Cursor,
    #[serde(rename = "opencode")]
    OpenCode,
    Factory,
    Gemini,
    Antigravity,
    Copilot,
    #[serde(rename = "zai")]
    Zai,
    #[serde(rename = "minimax")]
    MiniMax,
    Kimi,
    Kiro,
    #[serde(rename = "vertexai")]
    VertexAI,
    Augment,
    #[serde(rename = "jetbrains")]
    JetBrains,
    #[serde(rename = "kimik2")]
    KimiK2,
    Amp,
    Synthetic,
    #[serde(rename = "abacus")]
    Abacus,
    #[serde(rename = "abliteration")]
    Abliteration,
    #[serde(rename = "aerostack")]
    Aerostack,
    #[serde(rename = "aiand")]
    AiAnd,
    #[serde(rename = "aixy")]
    Aixy,
    #[serde(rename = "alibaba")]
    Alibaba,
    #[serde(rename = "alibabatokenplan")]
    AlibabaTokenPlan,
    #[serde(rename = "atlascloud")]
    AtlasCloud,
    #[serde(rename = "azureopenai")]
    AzureOpenAI,
    #[serde(rename = "bedrock")]
    Bedrock,
    #[serde(rename = "bifrost")]
    Bifrost,
    #[serde(rename = "chatbox")]
    Chatbox,
    #[serde(rename = "chutes")]
    Chutes,
    #[serde(rename = "claudeplatform")]
    ClaudePlatform,
    #[serde(rename = "clawrouter")]
    ClawRouter,
    #[serde(rename = "clinepass")]
    ClinePass,
    #[serde(rename = "codebuff")]
    Codebuff,
    #[serde(rename = "coderabbit")]
    CodeRabbit,
    #[serde(rename = "commandcode")]
    CommandCode,
    #[serde(rename = "cosmic")]
    Cosmic,
    #[serde(rename = "deepgram")]
    Deepgram,
    #[serde(rename = "deepinfra")]
    DeepInfra,
    #[serde(rename = "deepseek")]
    DeepSeek,
    #[serde(rename = "devin")]
    Devin,
    #[serde(rename = "devpass")]
    DevPass,
    #[serde(rename = "doubao")]
    Doubao,
    #[serde(rename = "elevenlabs")]
    ElevenLabs,
    #[serde(rename = "exa")]
    Exa,
    #[serde(rename = "fal")]
    Fal,
    #[serde(rename = "fireworks")]
    Fireworks,
    #[serde(rename = "flora")]
    Flora,
    #[serde(rename = "futureagi")]
    FutureAGI,
    #[serde(rename = "gitkraken")]
    GitKraken,
    #[serde(rename = "grok")]
    Grok,
    #[serde(rename = "groq")]
    Groq,
    #[serde(rename = "helmcode")]
    Helmcode,
    #[serde(rename = "huggingface")]
    HuggingFace,
    #[serde(rename = "hyper")]
    Hyper,
    #[serde(rename = "ibmbob")]
    IBMBob,
    #[serde(rename = "kilo")]
    Kilo,
    #[serde(rename = "langdock")]
    Langdock,
    #[serde(rename = "linkup")]
    Linkup,
    #[serde(rename = "litellm")]
    LiteLLM,
    #[serde(rename = "lithosai")]
    LithosAI,
    #[serde(rename = "llmman")]
    LLMMan,
    #[serde(rename = "llmproxy")]
    LLMProxy,
    #[serde(rename = "longcat")]
    LongCat,
    #[serde(rename = "manus")]
    Manus,
    #[serde(rename = "mimo")]
    MiMo,
    #[serde(rename = "mistral")]
    Mistral,
    #[serde(rename = "moonshot")]
    Moonshot,
    #[serde(rename = "munito")]
    Munito,
    #[serde(rename = "muse")]
    Muse,
    #[serde(rename = "museai")]
    MuseAI,
    #[serde(rename = "neuralwatt")]
    NeuralWatt,
    #[serde(rename = "notion")]
    Notion,
    #[serde(rename = "nous")]
    Nous,
    #[serde(rename = "ollama")]
    Ollama,
    #[serde(rename = "openai")]
    OpenAI,
    #[serde(rename = "opencodego")]
    OpenCodeGo,
    #[serde(rename = "opendesign")]
    OpenDesign,
    #[serde(rename = "openrouter")]
    OpenRouter,
    #[serde(rename = "parallel")]
    Parallel,
    #[serde(rename = "perplexity")]
    Perplexity,
    #[serde(rename = "pi")]
    Pi,
    #[serde(rename = "poe")]
    Poe,
    #[serde(rename = "qoder")]
    Qoder,
    #[serde(rename = "qwencloud")]
    QwenCloud,
    #[serde(rename = "raycast")]
    Raycast,
    #[serde(rename = "replicate")]
    Replicate,
    #[serde(rename = "sailresearch")]
    SailResearch,
    #[serde(rename = "sakana")]
    Sakana,
    #[serde(rename = "siliconflow")]
    SiliconFlow,
    #[serde(rename = "sofya")]
    Sofya,
    #[serde(rename = "soniox")]
    Soniox,
    #[serde(rename = "stepfun")]
    StepFun,
    #[serde(rename = "sub2api")]
    Sub2API,
    #[serde(rename = "t3chat")]
    T3Chat,
    #[serde(rename = "tavily")]
    Tavily,
    #[serde(rename = "tinyapi")]
    TinyApi,
    #[serde(rename = "traecn")]
    TraeCN,
    #[serde(rename = "tripo")]
    Tripo,
    #[serde(rename = "typesafe")]
    TypeSafe,
    #[serde(rename = "v0")]
    V0,
    #[serde(rename = "venice")]
    Venice,
    #[serde(rename = "vercel")]
    Vercel,
    #[serde(rename = "warp")]
    Warp,
    #[serde(rename = "wayfinder")]
    Wayfinder,
    #[serde(rename = "windsurf")]
    Windsurf,
    #[serde(rename = "workbuddy")]
    WorkBuddy,
    #[serde(rename = "xai")]
    XAI,
    #[serde(rename = "xapi")]
    XAPI,
    #[serde(rename = "xkiro")]
    XKiro,
    #[serde(rename = "zed")]
    Zed,
    #[serde(rename = "zenmux")]
    ZenMux,
    #[serde(rename = "zoommate")]
    ZoomMate,
}

impl ProviderId {
    pub fn display_name(self) -> &'static str {
        match self {
            ProviderId::Codex => "Codex",
            ProviderId::Claude => "Claude",
            ProviderId::Cursor => "Cursor",
            ProviderId::OpenCode => "OpenCode",
            ProviderId::Factory => "Factory",
            ProviderId::Gemini => "Gemini",
            ProviderId::Antigravity => "Antigravity",
            ProviderId::Copilot => "Copilot",
            ProviderId::Zai => "z.ai",
            ProviderId::MiniMax => "MiniMax",
            ProviderId::Kimi => "Kimi",
            ProviderId::Kiro => "Kiro",
            ProviderId::VertexAI => "Vertex AI",
            ProviderId::Augment => "Augment",
            ProviderId::JetBrains => "JetBrains AI",
            ProviderId::KimiK2 => "Kimi K2",
            ProviderId::Amp => "Amp",
            ProviderId::Synthetic => "Synthetic",
            ProviderId::Abacus => "Abacus AI",
            ProviderId::Abliteration => "abliteration.ai",
            ProviderId::Aerostack => "Aerostack",
            ProviderId::AiAnd => "ai&",
            ProviderId::Aixy => "Aixy",
            ProviderId::Alibaba => "Alibaba Coding Plan",
            ProviderId::AlibabaTokenPlan => "Alibaba Token Plan",
            ProviderId::AtlasCloud => "Atlas Cloud",
            ProviderId::AzureOpenAI => "Azure OpenAI",
            ProviderId::Bedrock => "AWS Bedrock",
            ProviderId::Bifrost => "Bifrost",
            ProviderId::Chatbox => "Chatbox AI",
            ProviderId::Chutes => "Chutes",
            ProviderId::ClaudePlatform => "Claude Platform",
            ProviderId::ClawRouter => "ClawRouter",
            ProviderId::ClinePass => "ClinePass",
            ProviderId::Codebuff => "Codebuff",
            ProviderId::CodeRabbit => "CodeRabbit",
            ProviderId::CommandCode => "Command Code",
            ProviderId::Cosmic => "Cosmic AI",
            ProviderId::Deepgram => "Deepgram",
            ProviderId::DeepInfra => "DeepInfra",
            ProviderId::DeepSeek => "DeepSeek",
            ProviderId::Devin => "Devin",
            ProviderId::DevPass => "DevPass",
            ProviderId::Doubao => "Doubao",
            ProviderId::ElevenLabs => "ElevenLabs",
            ProviderId::Exa => "Exa",
            ProviderId::Fal => "fal",
            ProviderId::Fireworks => "Fireworks",
            ProviderId::Flora => "FLORA",
            ProviderId::FutureAGI => "Future AGI",
            ProviderId::GitKraken => "GitKraken AI",
            ProviderId::Grok => "Grok",
            ProviderId::Groq => "Groq",
            ProviderId::Helmcode => "Helmcode",
            ProviderId::HuggingFace => "Hugging Face",
            ProviderId::Hyper => "Charm Hyper",
            ProviderId::IBMBob => "IBM Bob",
            ProviderId::Kilo => "Kilo",
            ProviderId::Langdock => "Langdock",
            ProviderId::Linkup => "Linkup",
            ProviderId::LiteLLM => "LiteLLM",
            ProviderId::LithosAI => "LithosAI",
            ProviderId::LLMMan => "llmman",
            ProviderId::LLMProxy => "LLM Proxy",
            ProviderId::LongCat => "LongCat",
            ProviderId::Manus => "Manus",
            ProviderId::MiMo => "Xiaomi MiMo",
            ProviderId::Mistral => "Mistral",
            ProviderId::Moonshot => "Moonshot",
            ProviderId::Munito => "Munito",
            ProviderId::Muse => "Muse Code",
            ProviderId::MuseAI => "Muse (muse.ai)",
            ProviderId::NeuralWatt => "Neuralwatt",
            ProviderId::Notion => "Notion AI",
            ProviderId::Nous => "Nous Portal",
            ProviderId::Ollama => "Ollama",
            ProviderId::OpenAI => "OpenAI",
            ProviderId::OpenCodeGo => "OpenCode Go",
            ProviderId::OpenDesign => "OpenDesign",
            ProviderId::OpenRouter => "OpenRouter",
            ProviderId::Parallel => "Parallel",
            ProviderId::Perplexity => "Perplexity",
            ProviderId::Pi => "Pi",
            ProviderId::Poe => "Poe",
            ProviderId::Qoder => "Qoder",
            ProviderId::QwenCloud => "Qwen Cloud",
            ProviderId::Raycast => "Raycast",
            ProviderId::Replicate => "Replicate",
            ProviderId::SailResearch => "Sail Research",
            ProviderId::Sakana => "Sakana AI",
            ProviderId::SiliconFlow => "SiliconFlow",
            ProviderId::Sofya => "Sofya",
            ProviderId::Soniox => "Soniox",
            ProviderId::StepFun => "StepFun",
            ProviderId::Sub2API => "sub2api",
            ProviderId::T3Chat => "T3 Chat",
            ProviderId::Tavily => "Tavily",
            ProviderId::TinyApi => "TinyApi",
            ProviderId::TraeCN => "Trae CN",
            ProviderId::Tripo => "Tripo",
            ProviderId::TypeSafe => "TypeSafe",
            ProviderId::V0 => "v0",
            ProviderId::Venice => "Venice",
            ProviderId::Vercel => "Vercel AI Gateway",
            ProviderId::Warp => "Warp",
            ProviderId::Wayfinder => "Wayfinder",
            ProviderId::Windsurf => "Windsurf",
            ProviderId::WorkBuddy => "WorkBuddy",
            ProviderId::XAI => "xAI",
            ProviderId::XAPI => "X API",
            ProviderId::XKiro => "xKiro",
            ProviderId::Zed => "Zed",
            ProviderId::ZenMux => "ZenMux",
            ProviderId::ZoomMate => "ZoomMate",
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = match self {
            ProviderId::Codex => "codex",
            ProviderId::Claude => "claude",
            ProviderId::Cursor => "cursor",
            ProviderId::OpenCode => "opencode",
            ProviderId::Factory => "factory",
            ProviderId::Gemini => "gemini",
            ProviderId::Antigravity => "antigravity",
            ProviderId::Copilot => "copilot",
            ProviderId::Zai => "zai",
            ProviderId::MiniMax => "minimax",
            ProviderId::Kimi => "kimi",
            ProviderId::Kiro => "kiro",
            ProviderId::VertexAI => "vertexai",
            ProviderId::Augment => "augment",
            ProviderId::JetBrains => "jetbrains",
            ProviderId::KimiK2 => "kimik2",
            ProviderId::Amp => "amp",
            ProviderId::Synthetic => "synthetic",
            ProviderId::Abacus => "abacus",
            ProviderId::Abliteration => "abliteration",
            ProviderId::Aerostack => "aerostack",
            ProviderId::AiAnd => "aiand",
            ProviderId::Aixy => "aixy",
            ProviderId::Alibaba => "alibaba",
            ProviderId::AlibabaTokenPlan => "alibabatokenplan",
            ProviderId::AtlasCloud => "atlascloud",
            ProviderId::AzureOpenAI => "azureopenai",
            ProviderId::Bedrock => "bedrock",
            ProviderId::Bifrost => "bifrost",
            ProviderId::Chatbox => "chatbox",
            ProviderId::Chutes => "chutes",
            ProviderId::ClaudePlatform => "claudeplatform",
            ProviderId::ClawRouter => "clawrouter",
            ProviderId::ClinePass => "clinepass",
            ProviderId::Codebuff => "codebuff",
            ProviderId::CodeRabbit => "coderabbit",
            ProviderId::CommandCode => "commandcode",
            ProviderId::Cosmic => "cosmic",
            ProviderId::Deepgram => "deepgram",
            ProviderId::DeepInfra => "deepinfra",
            ProviderId::DeepSeek => "deepseek",
            ProviderId::Devin => "devin",
            ProviderId::DevPass => "devpass",
            ProviderId::Doubao => "doubao",
            ProviderId::ElevenLabs => "elevenlabs",
            ProviderId::Exa => "exa",
            ProviderId::Fal => "fal",
            ProviderId::Fireworks => "fireworks",
            ProviderId::Flora => "flora",
            ProviderId::FutureAGI => "futureagi",
            ProviderId::GitKraken => "gitkraken",
            ProviderId::Grok => "grok",
            ProviderId::Groq => "groq",
            ProviderId::Helmcode => "helmcode",
            ProviderId::HuggingFace => "huggingface",
            ProviderId::Hyper => "hyper",
            ProviderId::IBMBob => "ibmbob",
            ProviderId::Kilo => "kilo",
            ProviderId::Langdock => "langdock",
            ProviderId::Linkup => "linkup",
            ProviderId::LiteLLM => "litellm",
            ProviderId::LithosAI => "lithosai",
            ProviderId::LLMMan => "llmman",
            ProviderId::LLMProxy => "llmproxy",
            ProviderId::LongCat => "longcat",
            ProviderId::Manus => "manus",
            ProviderId::MiMo => "mimo",
            ProviderId::Mistral => "mistral",
            ProviderId::Moonshot => "moonshot",
            ProviderId::Munito => "munito",
            ProviderId::Muse => "muse",
            ProviderId::MuseAI => "museai",
            ProviderId::NeuralWatt => "neuralwatt",
            ProviderId::Notion => "notion",
            ProviderId::Nous => "nous",
            ProviderId::Ollama => "ollama",
            ProviderId::OpenAI => "openai",
            ProviderId::OpenCodeGo => "opencodego",
            ProviderId::OpenDesign => "opendesign",
            ProviderId::OpenRouter => "openrouter",
            ProviderId::Parallel => "parallel",
            ProviderId::Perplexity => "perplexity",
            ProviderId::Pi => "pi",
            ProviderId::Poe => "poe",
            ProviderId::Qoder => "qoder",
            ProviderId::QwenCloud => "qwencloud",
            ProviderId::Raycast => "raycast",
            ProviderId::Replicate => "replicate",
            ProviderId::SailResearch => "sailresearch",
            ProviderId::Sakana => "sakana",
            ProviderId::SiliconFlow => "siliconflow",
            ProviderId::Sofya => "sofya",
            ProviderId::Soniox => "soniox",
            ProviderId::StepFun => "stepfun",
            ProviderId::Sub2API => "sub2api",
            ProviderId::T3Chat => "t3chat",
            ProviderId::Tavily => "tavily",
            ProviderId::TinyApi => "tinyapi",
            ProviderId::TraeCN => "traecn",
            ProviderId::Tripo => "tripo",
            ProviderId::TypeSafe => "typesafe",
            ProviderId::V0 => "v0",
            ProviderId::Venice => "venice",
            ProviderId::Vercel => "vercel",
            ProviderId::Warp => "warp",
            ProviderId::Wayfinder => "wayfinder",
            ProviderId::Windsurf => "windsurf",
            ProviderId::WorkBuddy => "workbuddy",
            ProviderId::XAI => "xai",
            ProviderId::XAPI => "xapi",
            ProviderId::XKiro => "xkiro",
            ProviderId::Zed => "zed",
            ProviderId::ZenMux => "zenmux",
            ProviderId::ZoomMate => "zoommate",
        };
        formatter.write_str(value)
    }
}

impl FromStr for ProviderId {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "codex" => Ok(ProviderId::Codex),
            "claude" => Ok(ProviderId::Claude),
            "cursor" => Ok(ProviderId::Cursor),
            "opencode" => Ok(ProviderId::OpenCode),
            "factory" => Ok(ProviderId::Factory),
            "gemini" => Ok(ProviderId::Gemini),
            "antigravity" => Ok(ProviderId::Antigravity),
            "copilot" => Ok(ProviderId::Copilot),
            "zai" => Ok(ProviderId::Zai),
            "minimax" => Ok(ProviderId::MiniMax),
            "kimi" => Ok(ProviderId::Kimi),
            "kiro" => Ok(ProviderId::Kiro),
            "vertexai" => Ok(ProviderId::VertexAI),
            "augment" => Ok(ProviderId::Augment),
            "jetbrains" => Ok(ProviderId::JetBrains),
            "kimik2" => Ok(ProviderId::KimiK2),
            "amp" => Ok(ProviderId::Amp),
            "synthetic" => Ok(ProviderId::Synthetic),
            "abacus" => Ok(ProviderId::Abacus),
            "abliteration" => Ok(ProviderId::Abliteration),
            "aerostack" => Ok(ProviderId::Aerostack),
            "aiand" => Ok(ProviderId::AiAnd),
            "aixy" => Ok(ProviderId::Aixy),
            "alibaba" => Ok(ProviderId::Alibaba),
            "alibabatokenplan" => Ok(ProviderId::AlibabaTokenPlan),
            "atlascloud" => Ok(ProviderId::AtlasCloud),
            "azureopenai" => Ok(ProviderId::AzureOpenAI),
            "bedrock" => Ok(ProviderId::Bedrock),
            "bifrost" => Ok(ProviderId::Bifrost),
            "chatbox" => Ok(ProviderId::Chatbox),
            "chutes" => Ok(ProviderId::Chutes),
            "claudeplatform" => Ok(ProviderId::ClaudePlatform),
            "clawrouter" => Ok(ProviderId::ClawRouter),
            "clinepass" => Ok(ProviderId::ClinePass),
            "codebuff" => Ok(ProviderId::Codebuff),
            "coderabbit" => Ok(ProviderId::CodeRabbit),
            "commandcode" => Ok(ProviderId::CommandCode),
            "cosmic" => Ok(ProviderId::Cosmic),
            "deepgram" => Ok(ProviderId::Deepgram),
            "deepinfra" => Ok(ProviderId::DeepInfra),
            "deepseek" => Ok(ProviderId::DeepSeek),
            "devin" => Ok(ProviderId::Devin),
            "devpass" => Ok(ProviderId::DevPass),
            "doubao" => Ok(ProviderId::Doubao),
            "elevenlabs" => Ok(ProviderId::ElevenLabs),
            "exa" => Ok(ProviderId::Exa),
            "fal" => Ok(ProviderId::Fal),
            "fireworks" => Ok(ProviderId::Fireworks),
            "flora" => Ok(ProviderId::Flora),
            "futureagi" => Ok(ProviderId::FutureAGI),
            "gitkraken" => Ok(ProviderId::GitKraken),
            "grok" => Ok(ProviderId::Grok),
            "groq" => Ok(ProviderId::Groq),
            "helmcode" => Ok(ProviderId::Helmcode),
            "huggingface" => Ok(ProviderId::HuggingFace),
            "hyper" => Ok(ProviderId::Hyper),
            "ibmbob" => Ok(ProviderId::IBMBob),
            "kilo" => Ok(ProviderId::Kilo),
            "langdock" => Ok(ProviderId::Langdock),
            "linkup" => Ok(ProviderId::Linkup),
            "litellm" => Ok(ProviderId::LiteLLM),
            "lithosai" => Ok(ProviderId::LithosAI),
            "llmman" => Ok(ProviderId::LLMMan),
            "llmproxy" => Ok(ProviderId::LLMProxy),
            "longcat" => Ok(ProviderId::LongCat),
            "manus" => Ok(ProviderId::Manus),
            "mimo" => Ok(ProviderId::MiMo),
            "mistral" => Ok(ProviderId::Mistral),
            "moonshot" => Ok(ProviderId::Moonshot),
            "munito" => Ok(ProviderId::Munito),
            "muse" => Ok(ProviderId::Muse),
            "museai" => Ok(ProviderId::MuseAI),
            "neuralwatt" => Ok(ProviderId::NeuralWatt),
            "notion" => Ok(ProviderId::Notion),
            "nous" => Ok(ProviderId::Nous),
            "ollama" => Ok(ProviderId::Ollama),
            "openai" => Ok(ProviderId::OpenAI),
            "opencodego" => Ok(ProviderId::OpenCodeGo),
            "opendesign" => Ok(ProviderId::OpenDesign),
            "openrouter" => Ok(ProviderId::OpenRouter),
            "parallel" => Ok(ProviderId::Parallel),
            "perplexity" => Ok(ProviderId::Perplexity),
            "pi" => Ok(ProviderId::Pi),
            "poe" => Ok(ProviderId::Poe),
            "qoder" => Ok(ProviderId::Qoder),
            "qwencloud" => Ok(ProviderId::QwenCloud),
            "raycast" => Ok(ProviderId::Raycast),
            "replicate" => Ok(ProviderId::Replicate),
            "sailresearch" => Ok(ProviderId::SailResearch),
            "sakana" => Ok(ProviderId::Sakana),
            "siliconflow" => Ok(ProviderId::SiliconFlow),
            "sofya" => Ok(ProviderId::Sofya),
            "soniox" => Ok(ProviderId::Soniox),
            "stepfun" => Ok(ProviderId::StepFun),
            "sub2api" => Ok(ProviderId::Sub2API),
            "t3chat" => Ok(ProviderId::T3Chat),
            "tavily" => Ok(ProviderId::Tavily),
            "tinyapi" => Ok(ProviderId::TinyApi),
            "traecn" => Ok(ProviderId::TraeCN),
            "tripo" => Ok(ProviderId::Tripo),
            "typesafe" => Ok(ProviderId::TypeSafe),
            "v0" => Ok(ProviderId::V0),
            "venice" => Ok(ProviderId::Venice),
            "vercel" => Ok(ProviderId::Vercel),
            "warp" => Ok(ProviderId::Warp),
            "wayfinder" => Ok(ProviderId::Wayfinder),
            "windsurf" => Ok(ProviderId::Windsurf),
            "workbuddy" => Ok(ProviderId::WorkBuddy),
            "xai" => Ok(ProviderId::XAI),
            "xapi" => Ok(ProviderId::XAPI),
            "xkiro" => Ok(ProviderId::XKiro),
            "zed" => Ok(ProviderId::Zed),
            "zenmux" => Ok(ProviderId::ZenMux),
            "zoommate" => Ok(ProviderId::ZoomMate),
            other => Err(format!("Unknown provider id: {other}")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderMetadata {
    pub id: ProviderId,
    pub display_name: &'static str,
    pub default_enabled: bool,
}

static PROVIDERS: Lazy<Vec<ProviderMetadata>> = Lazy::new(|| {
    vec![
        ProviderMetadata {
            id: ProviderId::Codex,
            display_name: "Codex",
            default_enabled: true,
        },
        ProviderMetadata {
            id: ProviderId::Claude,
            display_name: "Claude",
            default_enabled: true,
        },
        ProviderMetadata {
            id: ProviderId::Cursor,
            display_name: "Cursor",
            default_enabled: true,
        },
        ProviderMetadata {
            id: ProviderId::OpenCode,
            display_name: "OpenCode",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Factory,
            display_name: "Factory",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Gemini,
            display_name: "Gemini",
            default_enabled: true,
        },
        ProviderMetadata {
            id: ProviderId::Antigravity,
            display_name: "Antigravity",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Copilot,
            display_name: "Copilot",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Zai,
            display_name: "z.ai",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::MiniMax,
            display_name: "MiniMax",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Kimi,
            display_name: "Kimi",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Kiro,
            display_name: "Kiro",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::VertexAI,
            display_name: "Vertex AI",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Augment,
            display_name: "Augment",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::JetBrains,
            display_name: "JetBrains AI",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::KimiK2,
            display_name: "Kimi K2",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Amp,
            display_name: "Amp",
            default_enabled: false,
        },
        ProviderMetadata {
            id: ProviderId::Synthetic,
            display_name: "Synthetic",
            default_enabled: false,
        },
    ]
});

pub fn provider_metadata() -> &'static [ProviderMetadata] {
    &PROVIDERS
}

pub fn provider_dashboard_url(provider_id: ProviderId) -> Option<&'static str> {
    match provider_id {
        ProviderId::Codex => Some("https://chatgpt.com/codex/settings/usage"),
        ProviderId::Claude => Some("https://console.anthropic.com/settings/billing"),
        ProviderId::Cursor => Some("https://cursor.com/dashboard?tab=usage"),
        ProviderId::OpenCode => Some("https://opencode.ai"),
        ProviderId::Factory => Some("https://app.factory.ai/settings/billing"),
        ProviderId::Gemini => Some("https://gemini.google.com"),
        ProviderId::Antigravity => None,
        ProviderId::Copilot => Some("https://github.com/settings/copilot"),
        ProviderId::Zai => Some("https://z.ai/manage-apikey/subscription"),
        ProviderId::MiniMax => {
            Some("https://platform.minimax.io/user-center/payment/coding-plan?cycle_type=3")
        }
        ProviderId::Kimi => Some("https://www.kimi.com/code/console"),
        ProviderId::Kiro => Some("https://app.kiro.dev/account/usage"),
        ProviderId::VertexAI => Some("https://console.cloud.google.com/vertex-ai"),
        ProviderId::Augment => Some("https://app.augmentcode.com/account/subscription"),
        ProviderId::JetBrains => None,
        ProviderId::KimiK2 => Some("https://kimi-k2.ai/my-credits"),
        ProviderId::Amp => Some("https://ampcode.com/settings"),
        ProviderId::Synthetic => None,
        ProviderId::Abacus => Some("https://apps.abacus.ai/chatllm/admin/compute-points-usage"),
        ProviderId::Abliteration => Some("https://abliteration.ai"),
        ProviderId::Aerostack => Some("https://app.aerostack.dev/settings/billing"),
        ProviderId::AiAnd => Some("https://console.aiand.com"),
        ProviderId::Aixy => Some("https://dash.aixy-gateway.com"),
        ProviderId::Alibaba => None,
        ProviderId::AlibabaTokenPlan => None,
        ProviderId::AtlasCloud => Some("https://www.atlascloud.ai/console"),
        ProviderId::AzureOpenAI => Some("https://ai.azure.com"),
        ProviderId::Bedrock => Some("https://console.aws.amazon.com/bedrock"),
        ProviderId::Bifrost => None,
        ProviderId::Chatbox => Some("https://chatboxai.app"),
        ProviderId::Chutes => Some("https://chutes.ai"),
        ProviderId::ClaudePlatform => Some("https://platform.claude.com/settings/billing"),
        ProviderId::ClawRouter => Some("https://clawrouter.openclaw.ai/dashboard/access"),
        ProviderId::ClinePass => Some("https://app.cline.bot/dashboard/subscription?personal=true"),
        ProviderId::Codebuff => Some("https://www.codebuff.com/usage"),
        ProviderId::CodeRabbit => Some("https://app.coderabbit.ai"),
        ProviderId::CommandCode => Some("https://commandcode.ai/studio"),
        ProviderId::Cosmic => Some("https://app.cosmicjs.com"),
        ProviderId::Deepgram => Some("https://console.deepgram.com/project/"),
        ProviderId::DeepInfra => Some("https://deepinfra.com/dash"),
        ProviderId::DeepSeek => Some("https://platform.deepseek.com/usage"),
        ProviderId::Devin => Some("https://app.devin.ai"),
        ProviderId::DevPass => Some("https://devpass.llmgateway.io/dashboard"),
        ProviderId::Doubao => Some(
            "https://console.volcengine.com/ark/region:ark+cn-beijing/openManagement?LLM=%7B%7D&advancedActiveKey=subscribe",
        ),
        ProviderId::ElevenLabs => Some("https://elevenlabs.io/app/developers/usage"),
        ProviderId::Exa => Some("https://dashboard.exa.ai/api-keys"),
        ProviderId::Fal => Some("https://fal.ai/dashboard/billing"),
        ProviderId::Fireworks => Some("https://app.fireworks.ai"),
        ProviderId::Flora => Some("https://app.flora.ai"),
        ProviderId::FutureAGI => Some("https://app.futureagi.com/dashboard/settings/usage-summary"),
        ProviderId::GitKraken => Some("https://gitkraken.dev/account#ai-usage"),
        ProviderId::Grok => Some("https://grok.com/?_s=usage"),
        ProviderId::Groq => Some("https://console.groq.com/dashboard/usage"),
        ProviderId::Helmcode => Some("https://cloud.helmcode.com/dashboard"),
        ProviderId::HuggingFace => Some("https://huggingface.co/settings/billing"),
        ProviderId::Hyper => Some("https://hyper.charm.land"),
        ProviderId::IBMBob => Some("https://bob.ibm.com"),
        ProviderId::Kilo => Some("https://app.kilo.ai/usage"),
        ProviderId::Langdock => Some("https://app.langdock.com/settings/account/usage"),
        ProviderId::Linkup => Some("https://app.linkup.so/organization/billing"),
        ProviderId::LiteLLM => None,
        ProviderId::LithosAI => Some("https://console.lithosai.cloud"),
        ProviderId::LLMMan => None,
        ProviderId::LLMProxy => None,
        ProviderId::LongCat => Some("https://longcat.chat/platform/"),
        ProviderId::Manus => Some("https://manus.im"),
        ProviderId::MiMo => Some("https://platform.xiaomimimo.com/#/console/balance"),
        ProviderId::Mistral => Some("https://admin.mistral.ai/organization/usage"),
        ProviderId::Moonshot => Some("https://platform.moonshot.ai/console/account"),
        ProviderId::Munito => Some("https://console.munito.ai"),
        ProviderId::Muse => Some("https://dev.meta.ai"),
        ProviderId::MuseAI => Some("https://muse.ai/?settings_tab=general"),
        ProviderId::NeuralWatt => Some("https://portal.neuralwatt.com/dashboard"),
        ProviderId::Notion => Some("https://app.notion.com/"),
        ProviderId::Nous => Some("https://portal.nousresearch.com/usage"),
        ProviderId::Ollama => Some("https://ollama.com/settings"),
        ProviderId::OpenAI => Some("https://platform.openai.com/usage"),
        ProviderId::OpenCodeGo => Some("https://opencode.ai/auth"),
        ProviderId::OpenDesign => Some("https://open-design.ai/cloud/dashboard"),
        ProviderId::OpenRouter => Some("https://openrouter.ai/activity"),
        ProviderId::Parallel => Some("https://platform.parallel.ai"),
        ProviderId::Perplexity => Some("https://www.perplexity.ai/account/usage"),
        ProviderId::Pi => Some("https://github.com/earendil-works/pi"),
        ProviderId::Poe => Some("https://poe.com/api/keys"),
        ProviderId::Qoder => None,
        ProviderId::QwenCloud => None,
        ProviderId::Raycast => Some("https://www.raycast.com/settings"),
        ProviderId::Replicate => Some("https://replicate.com/account/billing"),
        ProviderId::SailResearch => Some("https://app.sailresearch.com"),
        ProviderId::Sakana => Some("https://console.sakana.ai/billing"),
        ProviderId::SiliconFlow => Some("https://cloud.siliconflow.cn"),
        ProviderId::Sofya => Some("https://sofya.co/dashboard"),
        ProviderId::Soniox => Some("https://console.soniox.com"),
        ProviderId::StepFun => Some("https://platform.stepfun.com/plan-usage"),
        ProviderId::Sub2API => None,
        ProviderId::T3Chat => Some("https://t3.chat/settings/customization"),
        ProviderId::Tavily => Some("https://app.tavily.com"),
        ProviderId::TinyApi => Some("https://tinyapi.rest/dashboard"),
        ProviderId::TraeCN => Some("https://www.trae.cn/dashboard#usage"),
        ProviderId::Tripo => Some("https://developers.tripo3d.ai/en/billing"),
        ProviderId::TypeSafe => Some("https://console.typesafe.ai/usage"),
        ProviderId::V0 => Some("https://v0.app/settings/billing"),
        ProviderId::Venice => Some("https://venice.ai/settings/api"),
        ProviderId::Vercel => Some("https://vercel.com/d?to=%2F%5Bteam%5D%2F%7E%2Fai-gateway"),
        ProviderId::Warp => Some("https://docs.warp.dev/reference/cli/api-keys"),
        ProviderId::Wayfinder => None,
        ProviderId::Windsurf => Some("https://windsurf.com/subscription/usage"),
        ProviderId::WorkBuddy => Some("https://www.workbuddy.cn/profile/plans-usage"),
        ProviderId::XAI => Some("https://console.x.ai"),
        ProviderId::XAPI => Some("https://console.x.com"),
        ProviderId::XKiro => Some("https://xkiro.com"),
        ProviderId::Zed => None,
        ProviderId::ZenMux => Some("https://zenmux.ai/platform/management"),
        ProviderId::ZoomMate => Some("https://zoommate.zoom.us/#/?settings=credit-usage"),
    }
}

pub fn provider_status_url(provider_id: ProviderId) -> Option<&'static str> {
    match provider_id {
        ProviderId::Codex => Some("https://status.openai.com/"),
        ProviderId::Claude => Some("https://status.claude.com/"),
        ProviderId::Cursor => Some("https://status.cursor.com"),
        ProviderId::Factory => Some("https://status.factory.ai"),
        ProviderId::Copilot => Some("https://www.githubstatus.com/"),
        ProviderId::Abacus => None,
        ProviderId::Abliteration => None,
        ProviderId::Aerostack => None,
        ProviderId::AiAnd => None,
        ProviderId::Aixy => None,
        ProviderId::Alibaba => Some("https://status.aliyun.com"),
        ProviderId::AlibabaTokenPlan => Some("https://status.aliyun.com"),
        ProviderId::AtlasCloud => None,
        ProviderId::AzureOpenAI => Some("https://azure.status.microsoft/en-us/status"),
        ProviderId::Bedrock => Some("https://health.aws.amazon.com/health/status"),
        ProviderId::Bifrost => None,
        ProviderId::Chatbox => None,
        ProviderId::Chutes => None,
        ProviderId::ClaudePlatform => Some("https://status.claude.com/"),
        ProviderId::ClawRouter => None,
        ProviderId::ClinePass => None,
        ProviderId::Codebuff => None,
        ProviderId::CodeRabbit => Some("https://status.coderabbit.ai"),
        ProviderId::CommandCode => None,
        ProviderId::Cosmic => None,
        ProviderId::Deepgram => Some("https://status.deepgram.com"),
        ProviderId::DeepInfra => Some("https://status.deepinfra.com"),
        ProviderId::DeepSeek => Some("https://status.deepseek.com"),
        ProviderId::Devin => None,
        ProviderId::DevPass => None,
        ProviderId::Doubao => None,
        ProviderId::ElevenLabs => Some("https://status.elevenlabs.io"),
        ProviderId::Exa => None,
        ProviderId::Fal => None,
        ProviderId::Fireworks => None,
        ProviderId::Flora => None,
        ProviderId::FutureAGI => None,
        ProviderId::GitKraken => None,
        ProviderId::Grok => Some("https://status.x.ai"),
        ProviderId::Groq => Some("https://status.groq.com"),
        ProviderId::Helmcode => None,
        ProviderId::HuggingFace => Some("https://status.huggingface.co"),
        ProviderId::Hyper => None,
        ProviderId::IBMBob => Some("https://status.bob.ibm.com"),
        ProviderId::Kilo => None,
        ProviderId::Langdock => None,
        ProviderId::Linkup => None,
        ProviderId::LiteLLM => None,
        ProviderId::LithosAI => None,
        ProviderId::LLMMan => None,
        ProviderId::LLMProxy => None,
        ProviderId::LongCat => None,
        ProviderId::Manus => None,
        ProviderId::MiMo => None,
        ProviderId::Mistral => Some("https://status.mistral.ai"),
        ProviderId::Moonshot => None,
        ProviderId::Munito => None,
        ProviderId::Muse => None,
        ProviderId::MuseAI => None,
        ProviderId::NeuralWatt => None,
        ProviderId::Notion => Some("https://status.notion.so/"),
        ProviderId::Nous => None,
        ProviderId::Ollama => None,
        ProviderId::OpenAI => Some("https://status.openai.com"),
        ProviderId::OpenCodeGo => None,
        ProviderId::OpenDesign => None,
        ProviderId::OpenRouter => Some("https://status.openrouter.ai"),
        ProviderId::Parallel => None,
        ProviderId::Perplexity => Some("https://status.perplexity.com/"),
        ProviderId::Pi => None,
        ProviderId::Poe => None,
        ProviderId::Qoder => None,
        ProviderId::QwenCloud => Some("https://status.alibabacloud.com"),
        ProviderId::Raycast => None,
        ProviderId::Replicate => None,
        ProviderId::SailResearch => None,
        ProviderId::Sakana => None,
        ProviderId::SiliconFlow => None,
        ProviderId::Sofya => None,
        ProviderId::Soniox => Some("https://status.soniox.com"),
        ProviderId::StepFun => None,
        ProviderId::Sub2API => None,
        ProviderId::T3Chat => None,
        ProviderId::Tavily => None,
        ProviderId::TinyApi => None,
        ProviderId::TraeCN => None,
        ProviderId::Tripo => Some("https://tripo3d.statuspage.io"),
        ProviderId::TypeSafe => None,
        ProviderId::V0 => None,
        ProviderId::Venice => None,
        ProviderId::Vercel => None,
        ProviderId::Warp => None,
        ProviderId::Wayfinder => None,
        ProviderId::Windsurf => None,
        ProviderId::WorkBuddy => None,
        ProviderId::XAI => Some("https://status.x.ai"),
        ProviderId::XAPI => None,
        ProviderId::XKiro => None,
        ProviderId::Zed => None,
        ProviderId::ZenMux => None,
        ProviderId::ZoomMate => Some("https://www.zoomstatus.com/"),
        _ => None,
    }
}

pub fn provider_icon_path(provider_id: ProviderId) -> &'static str {
    match provider_id {
        ProviderId::Codex => "providers/ProviderIcon-codex.svg",
        ProviderId::Claude => "providers/ProviderIcon-claude.svg",
        ProviderId::Cursor => "providers/ProviderIcon-cursor.svg",
        ProviderId::OpenCode => "providers/ProviderIcon-opencode.svg",
        ProviderId::Factory => "providers/ProviderIcon-factory.svg",
        ProviderId::Gemini => "providers/ProviderIcon-gemini.svg",
        ProviderId::Antigravity => "providers/ProviderIcon-antigravity.svg",
        ProviderId::Copilot => "providers/ProviderIcon-copilot.svg",
        ProviderId::Zai => "providers/ProviderIcon-zai.svg",
        ProviderId::MiniMax => "providers/ProviderIcon-minimax.svg",
        ProviderId::Kimi => "providers/ProviderIcon-kimi.svg",
        ProviderId::Kiro => "providers/ProviderIcon-kiro.svg",
        ProviderId::VertexAI => "providers/ProviderIcon-vertexai.svg",
        ProviderId::Augment => "providers/ProviderIcon-augment.svg",
        ProviderId::JetBrains => "providers/ProviderIcon-jetbrains.svg",
        ProviderId::KimiK2 => "providers/ProviderIcon-kimi.svg",
        ProviderId::Amp => "providers/ProviderIcon-amp.svg",
        ProviderId::Synthetic => "providers/ProviderIcon-synthetic.svg",
        ProviderId::Abacus => "providers/ProviderIcon-abacus.svg",
        ProviderId::Abliteration => "providers/ProviderIcon-abliteration.svg",
        ProviderId::Aerostack => "providers/ProviderIcon-aerostack.svg",
        ProviderId::AiAnd => "providers/ProviderIcon-aiand.svg",
        ProviderId::Aixy => "providers/ProviderIcon-aixy.svg",
        ProviderId::Alibaba => "providers/ProviderIcon-alibaba.svg",
        ProviderId::AlibabaTokenPlan => "providers/ProviderIcon-alibaba.svg",
        ProviderId::AtlasCloud => "providers/ProviderIcon-atlascloud.svg",
        ProviderId::AzureOpenAI => "providers/ProviderIcon-codex.svg",
        ProviderId::Bedrock => "providers/ProviderIcon-bedrock.svg",
        ProviderId::Bifrost => "providers/ProviderIcon-bifrost.svg",
        ProviderId::Chatbox => "providers/ProviderIcon-chatbox.svg",
        ProviderId::Chutes => "providers/ProviderIcon-chutes.svg",
        ProviderId::ClaudePlatform => "providers/ProviderIcon-claudeplatform.svg",
        ProviderId::ClawRouter => "providers/ProviderIcon-clawrouter.svg",
        ProviderId::ClinePass => "providers/ProviderIcon-clinepass.svg",
        ProviderId::Codebuff => "providers/ProviderIcon-codebuff.svg",
        ProviderId::CodeRabbit => "providers/ProviderIcon-coderabbit.svg",
        ProviderId::CommandCode => "providers/ProviderIcon-commandcode.svg",
        ProviderId::Cosmic => "providers/ProviderIcon-cosmic.svg",
        ProviderId::Deepgram => "providers/ProviderIcon-deepgram.svg",
        ProviderId::DeepInfra => "providers/ProviderIcon-deepinfra.svg",
        ProviderId::DeepSeek => "providers/ProviderIcon-deepseek.svg",
        ProviderId::Devin => "providers/ProviderIcon-devin.svg",
        ProviderId::DevPass => "providers/ProviderIcon-devpass.svg",
        ProviderId::Doubao => "providers/ProviderIcon-doubao.svg",
        ProviderId::ElevenLabs => "providers/ProviderIcon-elevenlabs.svg",
        ProviderId::Exa => "providers/ProviderIcon-exa.svg",
        ProviderId::Fal => "providers/ProviderIcon-fal.svg",
        ProviderId::Fireworks => "providers/ProviderIcon-fireworks.svg",
        ProviderId::Flora => "providers/ProviderIcon-flora.svg",
        ProviderId::FutureAGI => "providers/ProviderIcon-futureagi.svg",
        ProviderId::GitKraken => "providers/ProviderIcon-gitkraken.svg",
        ProviderId::Grok => "providers/ProviderIcon-grok.svg",
        ProviderId::Groq => "providers/ProviderIcon-groq.svg",
        ProviderId::Helmcode => "providers/ProviderIcon-helmcode.svg",
        ProviderId::HuggingFace => "providers/ProviderIcon-huggingface.svg",
        ProviderId::Hyper => "providers/ProviderIcon-hyper.svg",
        ProviderId::IBMBob => "providers/ProviderIcon-ibmbob.svg",
        ProviderId::Kilo => "providers/ProviderIcon-kilo.svg",
        ProviderId::Langdock => "providers/ProviderIcon-langdock.svg",
        ProviderId::Linkup => "providers/ProviderIcon-linkup.svg",
        ProviderId::LiteLLM => "providers/ProviderIcon-litellm.svg",
        ProviderId::LithosAI => "providers/ProviderIcon-lithosai.svg",
        ProviderId::LLMMan => "providers/ProviderIcon-llmman.svg",
        ProviderId::LLMProxy => "providers/ProviderIcon-llmproxy.svg",
        ProviderId::LongCat => "providers/ProviderIcon-longcat.svg",
        ProviderId::Manus => "providers/ProviderIcon-manus.svg",
        ProviderId::MiMo => "providers/ProviderIcon-mimo.svg",
        ProviderId::Mistral => "providers/ProviderIcon-mistral.svg",
        ProviderId::Moonshot => "providers/ProviderIcon-kimi.svg",
        ProviderId::Munito => "providers/ProviderIcon-munito.svg",
        ProviderId::Muse => "providers/ProviderIcon-muse.svg",
        ProviderId::MuseAI => "providers/ProviderIcon-museai.svg",
        ProviderId::NeuralWatt => "providers/ProviderIcon-neuralwatt.svg",
        ProviderId::Notion => "providers/ProviderIcon-notion.svg",
        ProviderId::Nous => "providers/ProviderIcon-nous.svg",
        ProviderId::Ollama => "providers/ProviderIcon-ollama.svg",
        ProviderId::OpenAI => "providers/ProviderIcon-codex.svg",
        ProviderId::OpenCodeGo => "providers/ProviderIcon-opencodego.svg",
        ProviderId::OpenDesign => "providers/ProviderIcon-opendesign.svg",
        ProviderId::OpenRouter => "providers/ProviderIcon-openrouter.svg",
        ProviderId::Parallel => "providers/ProviderIcon-parallel.svg",
        ProviderId::Perplexity => "providers/ProviderIcon-perplexity.svg",
        ProviderId::Pi => "providers/ProviderIcon-pi.svg",
        ProviderId::Poe => "providers/ProviderIcon-poe.svg",
        ProviderId::Qoder => "providers/ProviderIcon-qoder.svg",
        ProviderId::QwenCloud => "providers/ProviderIcon-qwencloud.svg",
        ProviderId::Raycast => "providers/ProviderIcon-raycast.svg",
        ProviderId::Replicate => "providers/ProviderIcon-replicate.svg",
        ProviderId::SailResearch => "providers/ProviderIcon-sailresearch.svg",
        ProviderId::Sakana => "providers/ProviderIcon-sakana.svg",
        ProviderId::SiliconFlow => "providers/ProviderIcon-siliconflow.svg",
        ProviderId::Sofya => "providers/ProviderIcon-sofya.svg",
        ProviderId::Soniox => "providers/ProviderIcon-soniox.svg",
        ProviderId::StepFun => "providers/ProviderIcon-stepfun.svg",
        ProviderId::Sub2API => "providers/ProviderIcon-sub2api.svg",
        ProviderId::T3Chat => "providers/ProviderIcon-t3chat.svg",
        ProviderId::Tavily => "providers/ProviderIcon-tavily.svg",
        ProviderId::TinyApi => "providers/ProviderIcon-tinyapi.svg",
        ProviderId::TraeCN => "providers/ProviderIcon-traecn.svg",
        ProviderId::Tripo => "providers/ProviderIcon-tripo.svg",
        ProviderId::TypeSafe => "providers/ProviderIcon-typesafe.svg",
        ProviderId::V0 => "providers/ProviderIcon-v0.svg",
        ProviderId::Venice => "providers/ProviderIcon-venice.svg",
        ProviderId::Vercel => "providers/ProviderIcon-vercel.svg",
        ProviderId::Warp => "providers/ProviderIcon-warp.svg",
        ProviderId::Wayfinder => "providers/ProviderIcon-wayfinder.svg",
        ProviderId::Windsurf => "providers/ProviderIcon-windsurf.svg",
        ProviderId::WorkBuddy => "providers/ProviderIcon-workbuddy.svg",
        ProviderId::XAI => "providers/ProviderIcon-xai.svg",
        ProviderId::XAPI => "providers/ProviderIcon-xapi.svg",
        ProviderId::XKiro => "providers/ProviderIcon-xkiro.svg",
        ProviderId::Zed => "providers/ProviderIcon-zed.svg",
        ProviderId::ZenMux => "providers/ProviderIcon-zenmux.svg",
        ProviderId::ZoomMate => "providers/ProviderIcon-zoommate.svg",
    }
}

#[cfg(test)]
mod expansion_contract_tests {
    use super::*;

    #[test]
    fn expansion_identities_round_trip_without_advertising_fetchers()
    -> Result<(), Box<dyn std::error::Error>> {
        let contract: serde_json::Value =
            serde_json::from_str(include_str!("../tests/fixtures/provider-identities.json"))?;
        let records = contract["providers"]
            .as_array()
            .ok_or("missing providers")?;
        assert_eq!(records.len(), 96);
        for record in records {
            let identifier = record["id"].as_str().ok_or("missing id")?;
            let provider: ProviderId = identifier.parse()?;
            assert_eq!(provider.to_string(), identifier);
            assert_eq!(serde_json::to_value(provider)?, record["id"]);
            assert_eq!(
                serde_json::from_value::<ProviderId>(record["id"].clone())?,
                provider
            );
            assert_eq!(
                provider.display_name(),
                record["display_name"]
                    .as_str()
                    .ok_or("missing display name")?
            );
            assert_eq!(
                provider_dashboard_url(provider),
                record["dashboard_url"].as_str()
            );
            assert_eq!(provider_status_url(provider), record["status_url"].as_str());
            assert_eq!(
                provider_icon_path(provider),
                record["icon_path"].as_str().ok_or("missing icon")?
            );
            assert!(
                !provider_metadata()
                    .iter()
                    .any(|metadata| metadata.id == provider)
            );
        }
        Ok(())
    }
}
