//! The in-app AI assistant: what crosses between its panel and the backend. The API key is
//! never part of any of these.

use serde::{Deserialize, Serialize};

pub const ANTHROPIC: &str = "anthropic";
/// A server that speaks the OpenAI chat protocol, such as Ollama.
pub const COMPATIBLE: &str = "openai";

/// (id, name) of the Claude models offered; the first is the default.
pub const CLAUDE_MODELS: &[(&str, &str)] =
    &[("claude-opus-5-6", "Claude Opus 5.6"), ("claude-sonnet-5-6", "Claude Sonnet 5.6"), ("claude-haiku-5-5", "Claude Haiku 5.5")];

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct AiSettings {
    pub enabled: bool,
    /// `ANTHROPIC` or `COMPATIBLE`.
    pub provider: String,
    /// The Claude model.
    pub model: String,
    /// Base URL and model of the compatible server.
    pub compat_url: String,
    pub compat_model: String,
}

impl Default for AiSettings {
    fn default() -> Self {
        AiSettings {
            enabled: false,
            provider: ANTHROPIC.into(),
            model: CLAUDE_MODELS[0].0.into(),
            compat_url: "http://localhost:11434/v1".into(),
            compat_model: String::new(),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct AiStatus {
    pub settings: AiSettings,
    /// Where text is sent (host, with a port if there is one); empty while the address is not valid.
    pub host: String,
    /// The user has agreed to send text there.
    pub acknowledged: bool,
    /// Only filled in when the key was asked about.
    pub has_key: bool,
    /// The keyring would not take the key: it lasts until NoteDeck closes.
    pub key_for_session: bool,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AiAction {
    Summarize,
    Improve,
    Rewrite,
    Continue,
    Translate,
    Ask,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct AiRequest {
    /// Unique across windows; `ai_cancel` names it.
    pub id: String,
    pub action: AiAction,
    /// The note or the selection to work on. Empty for `Ask`.
    #[serde(default)]
    pub text: String,
    /// How to rewrite, or what to translate into.
    #[serde(default)]
    pub instruction: String,
    #[serde(default)]
    pub question: String,
    /// `Ask`: only search this library. None: every library the assistant may read.
    #[serde(default)]
    pub root: Option<u32>,
}

/// A note whose text was sent with a question.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AiSource {
    pub root: u32,
    pub library: String,
    pub path: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AiEvent {
    /// Sent before the answer starts.
    Sources { sources: Vec<AiSource> },
    Delta { text: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct AiAnswer {
    pub text: String,
    /// Something to say about the answer, such as that it was cut off.
    #[serde(default)]
    pub notice: String,
    #[serde(default)]
    pub cancelled: bool,
}
