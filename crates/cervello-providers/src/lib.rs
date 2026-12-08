//! Model-agnostic inference. `ModelProvider` is the only seam the rest of the
//! engine sees; `build_provider` is the registry mapping config to impls.
//! Users bring their own API keys via environment variables.

mod anthropic;
mod cli_agents;
mod config;
mod mock;
mod ollama;
mod openai_compat;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub use anthropic::{ANTHROPIC_VERSION, AnthropicProvider};
pub use cli_agents::{CliAgentProvider, CliFlavor};
pub use config::{
    Effort, MaxTokensParam, ProviderConfig, ProviderKind, build_provider, cloud_presets, subscription_presets,
};
pub use mock::{MockProvider, MockRule};
pub use ollama::OllamaProvider;
pub use openai_compat::OpenAiCompatProvider;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self { role: Role::System, content: content.into() }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self { role: Role::User, content: content.into() }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self { role: Role::Assistant, content: content.into() }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompletionRequest {
    /// Prompt kind, e.g. "review.v2", "review.v2.repair", "ping".
    pub kind: String,
    pub messages: Vec<Message>,
    /// Ask for a JSON object response where the server supports it.
    pub json: bool,
    pub max_tokens: u32,
    /// `None` leaves sampling at the provider default (required by some models).
    pub temperature: Option<f32>,
    pub seed: Option<u64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub text: String,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub latency_ms: u64,
    pub model_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("provider unreachable: {0}")]
    Unreachable(String),
    #[error("provider timed out")]
    Timeout,
    #[error("provider rejected the API key (HTTP {status}): {body}")]
    Auth { status: u16, body: String },
    #[error("provider returned HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("model declined the request ({0})")]
    Refused(String),
    #[error("provider returned an unusable response: {0}")]
    BadResponse(String),
}

/// Map a non-success HTTP status to an error, separating auth failures.
pub(crate) fn status_error(status: u16, body: &str) -> ProviderError {
    let body: String = body.chars().take(500).collect();
    match status {
        401 | 403 => ProviderError::Auth { status, body },
        _ => ProviderError::Http { status, body },
    }
}

#[async_trait]
pub trait ModelProvider: Send + Sync {
    fn name(&self) -> &str;
    fn model(&self) -> &str;
    async fn complete(&self, req: &CompletionRequest) -> Result<Completion, ProviderError>;
    /// Model ids this provider's credentials can use.
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Err(ProviderError::BadResponse(format!("provider '{}' cannot list models", self.name())))
    }
}
