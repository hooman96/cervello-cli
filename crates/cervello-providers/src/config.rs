use crate::{
    AnthropicProvider, CliAgentProvider, CliFlavor, MockProvider, ModelProvider, OllamaProvider, OpenAiCompatProvider,
};
use cervello_contract::Usage;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenaiCompat,
    /// Ollama's native API; sets the context window per request.
    Ollama,
    Anthropic,
    /// Personal route: the user's logged-in Claude Code CLI (subscription).
    ClaudeCli,
    /// Personal route: the user's logged-in Codex CLI (ChatGPT subscription).
    CodexCli,
    Mock,
}

impl ProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ProviderKind::OpenaiCompat => "openai_compat",
            ProviderKind::Ollama => "ollama",
            ProviderKind::Anthropic => "anthropic",
            ProviderKind::ClaudeCli => "claude_cli",
            ProviderKind::CodexCli => "codex_cli",
            ProviderKind::Mock => "mock",
        }
    }
}

/// Anthropic `output_config.effort`: how much work Claude puts into an answer
/// (tokens, thoroughness). Unset sends nothing, so the model default applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

/// Which request field carries the output-token cap (newer OpenAI models
/// accept only `max_completion_tokens`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaxTokensParam {
    #[default]
    MaxTokens,
    MaxCompletionTokens,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub kind: ProviderKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default)]
    pub model: String,
    /// Name of the env var holding the API key; the key itself is never stored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default = "default_context_tokens")]
    pub context_tokens: u32,
    /// `None` sends no temperature (provider default); some models reject one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// Output-token cap per request (thinking models count reasoning here too).
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
    #[serde(default)]
    pub max_tokens_param: MaxTokensParam,
    /// Ollama only: `false` disables hidden reasoning on thinking models.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub think: Option<bool>,
    /// Ollama only: how long the model stays loaded after a request (`"30m"`,
    /// `"1h"`, or seconds; `-1` = forever), so batch runs do not reload it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keep_alive: Option<String>,
    /// Anthropic only: `low|medium|high|xhigh|max`; unset = model default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    #[serde(default = "default_timeout_secs")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub price_per_mtok_in: f64,
    #[serde(default)]
    pub price_per_mtok_out: f64,
    /// CLI kinds only: the executable to run (default `claude` / `codex`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Mock only: JSON fixture with scripted responses (relative to the repo root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixture: Option<PathBuf>,
}

fn default_context_tokens() -> u32 {
    32768
}
fn default_max_tokens() -> u32 {
    4096
}
fn default_timeout_secs() -> u64 {
    300
}

const CLOUD_MAX_TOKENS: u32 = 16_000;

impl ProviderConfig {
    /// A local OpenAI-compatible server (Ollama, vLLM): deterministic sampling.
    pub fn openai_compat(base_url: &str, model: &str) -> Self {
        Self {
            kind: ProviderKind::OpenaiCompat,
            base_url: Some(base_url.into()),
            model: model.into(),
            api_key_env: None,
            context_tokens: default_context_tokens(),
            temperature: Some(0.0),
            max_tokens: default_max_tokens(),
            max_tokens_param: MaxTokensParam::MaxTokens,
            think: None,
            keep_alive: None,
            effort: None,
            timeout_secs: default_timeout_secs(),
            price_per_mtok_in: 0.0,
            price_per_mtok_out: 0.0,
            command: None,
            fixture: None,
        }
    }

    /// A local Ollama server via its native API (context window set per request).
    pub fn ollama(base_url: &str, model: &str, context_tokens: u32) -> Self {
        Self { kind: ProviderKind::Ollama, context_tokens, ..Self::openai_compat(base_url, model) }
    }

    pub fn mock(fixture: Option<PathBuf>) -> Self {
        Self { kind: ProviderKind::Mock, base_url: None, model: "mock".into(), fixture, ..Self::openai_compat("", "") }
    }

    /// A hosted API used with the user's own key from `key_env`.
    pub fn cloud(kind: ProviderKind, base_url: &str, model: &str, key_env: &str, param: MaxTokensParam) -> Self {
        Self {
            kind,
            api_key_env: Some(key_env.into()),
            temperature: None,
            max_tokens: CLOUD_MAX_TOKENS,
            max_tokens_param: param,
            context_tokens: 200_000,
            ..Self::openai_compat(base_url, model)
        }
    }

    /// `(env var name, is it set)` when this provider authenticates with a key.
    pub fn key_status(&self) -> Option<(String, bool)> {
        let name = self.api_key_env.as_deref().filter(|n| !n.is_empty())?;
        let set = std::env::var(name).map(|v| !v.trim().is_empty()).unwrap_or(false);
        Some((name.to_string(), set))
    }

    pub fn cost_usd(&self, usage: Usage) -> f64 {
        (usage.prompt_tokens as f64 * self.price_per_mtok_in + usage.completion_tokens as f64 * self.price_per_mtok_out)
            / 1_000_000.0
    }
}

/// Built-in bring-your-own-key presets, sorted by name. Only Anthropic ships a
/// default model; for the others the user picks one (`--model`, config, or
/// `cervello models --remote NAME`) because hosted model ids change often.
pub fn cloud_presets() -> Vec<(&'static str, ProviderConfig)> {
    use MaxTokensParam::*;
    use ProviderKind::*;
    vec![
        (
            "anthropic",
            ProviderConfig::cloud(
                Anthropic,
                "https://api.anthropic.com/v1",
                "claude-opus-5-5",
                "ANTHROPIC_API_KEY",
                MaxTokens,
            ),
        ),
        (
            "gemini",
            ProviderConfig::cloud(
                OpenaiCompat,
                "https://generativelanguage.googleapis.com/v1beta/openai",
                "",
                "GEMINI_API_KEY",
                MaxTokens,
            ),
        ),
        ("mistral", ProviderConfig::cloud(OpenaiCompat, "https://api.mistral.ai/v1", "", "MISTRAL_API_KEY", MaxTokens)),
        (
            "openai",
            ProviderConfig::cloud(OpenaiCompat, "https://api.openai.com/v1", "", "OPENAI_API_KEY", MaxCompletionTokens),
        ),
        (
            "openrouter",
            ProviderConfig::cloud(OpenaiCompat, "https://openrouter.ai/api/v1", "", "OPENROUTER_API_KEY", MaxTokens),
        ),
        ("xai", ProviderConfig::cloud(OpenaiCompat, "https://api.x.ai/v1", "", "XAI_API_KEY", MaxTokens)),
    ]
}

/// Personal, self-hosted presets that drive the user's own logged-in CLI and
/// so use their subscription. Empty model = the CLI's default.
pub fn subscription_presets() -> Vec<(&'static str, ProviderConfig)> {
    let cli = |kind| ProviderConfig {
        kind,
        base_url: None,
        model: String::new(),
        temperature: None,
        max_tokens: CLOUD_MAX_TOKENS,
        timeout_secs: 600,
        ..ProviderConfig::openai_compat("", "")
    };
    vec![("claude-sub", cli(ProviderKind::ClaudeCli)), ("codex-sub", cli(ProviderKind::CodexCli))]
}

fn resolve_key(name: &str, cfg: &ProviderConfig) -> anyhow::Result<Option<String>> {
    match cfg.key_status() {
        None => Ok(None),
        Some((env, true)) => Ok(std::env::var(env).ok().map(|k| k.trim().to_string())),
        Some((env, false)) => anyhow::bail!(
            "provider '{name}' needs {env} to be set (export it in your shell; keys are never stored in config)"
        ),
    }
}

/// The provider registry: one match arm per `ProviderKind`.
pub fn build_provider(name: &str, cfg: &ProviderConfig, base_dir: &Path) -> anyhow::Result<Arc<dyn ModelProvider>> {
    let base_url = || {
        cfg.base_url
            .as_deref()
            .filter(|u| !u.is_empty())
            .ok_or_else(|| anyhow::anyhow!("provider '{name}' needs a base_url"))
    };
    let timeout = Duration::from_secs(cfg.timeout_secs);
    match cfg.kind {
        ProviderKind::OpenaiCompat => {
            let key = resolve_key(name, cfg)?;
            Ok(Arc::new(
                OpenAiCompatProvider::new(name, base_url()?, &cfg.model, key, timeout)
                    .with_max_tokens_param(cfg.max_tokens_param),
            ))
        }
        ProviderKind::Ollama => Ok(Arc::new(
            OllamaProvider::new(name, base_url()?, &cfg.model, cfg.context_tokens, timeout)
                .with_think(cfg.think)
                .with_keep_alive(cfg.keep_alive.clone()),
        )),
        ProviderKind::Anthropic => {
            let key = resolve_key(name, cfg)?.ok_or_else(|| {
                anyhow::anyhow!(
                    "provider '{name}' (anthropic) needs api_key_env, e.g. api_key_env = \"ANTHROPIC_API_KEY\""
                )
            })?;
            Ok(Arc::new(AnthropicProvider::new(name, base_url()?, &cfg.model, key, timeout).with_effort(cfg.effort)))
        }
        ProviderKind::ClaudeCli | ProviderKind::CodexCli => {
            let (flavor, default_cmd) = match cfg.kind {
                ProviderKind::ClaudeCli => (CliFlavor::Claude, "claude"),
                _ => (CliFlavor::Codex, "codex"),
            };
            let command = cfg.command.as_deref().filter(|c| !c.is_empty()).unwrap_or(default_cmd);
            Ok(Arc::new(CliAgentProvider::new(name, flavor, command, &cfg.model, timeout)))
        }
        ProviderKind::Mock => match &cfg.fixture {
            Some(f) => Ok(Arc::new(MockProvider::from_fixture(&base_dir.join(f))?)),
            None => Ok(Arc::new(MockProvider::empty())),
        },
    }
}
