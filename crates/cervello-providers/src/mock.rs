use crate::{Completion, CompletionRequest, ModelProvider, ProviderError};
use async_trait::async_trait;
use serde::Deserialize;
use std::path::Path;
use std::sync::Mutex;

const EMPTY_FINDINGS: &str = "{\"findings\":[]}";

/// A scripted response: first rule whose `kind` matches ("*" = any) and whose
/// `contains` text appears in any message wins.
#[derive(Debug, Clone, Deserialize)]
pub struct MockRule {
    #[serde(default = "any_kind")]
    pub kind: String,
    #[serde(default)]
    pub contains: Option<String>,
    pub text: String,
}

fn any_kind() -> String {
    "*".into()
}

fn empty_findings() -> String {
    EMPTY_FINDINGS.into()
}

#[derive(Debug, Deserialize)]
struct Fixture {
    #[serde(default)]
    rules: Vec<MockRule>,
    #[serde(default = "empty_findings")]
    default: String,
}

/// Deterministic offline provider for tests, demos and evaluation dry runs.
pub struct MockProvider {
    rules: Vec<MockRule>,
    default: String,
    requests: Mutex<Vec<CompletionRequest>>,
}

impl MockProvider {
    pub fn new(rules: Vec<MockRule>, default: String) -> Self {
        Self { rules, default, requests: Mutex::new(Vec::new()) }
    }

    pub fn empty() -> Self {
        Self::new(vec![], empty_findings())
    }

    pub fn from_fixture(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| anyhow::anyhow!("reading mock fixture {}: {e}", path.display()))?;
        let f: Fixture = serde_json::from_str(&text)?;
        Ok(Self::new(f.rules, f.default))
    }

    pub fn calls(&self) -> usize {
        self.requests.lock().expect("mock lock").len()
    }

    pub fn requests(&self) -> Vec<CompletionRequest> {
        self.requests.lock().expect("mock lock").clone()
    }
}

#[async_trait]
impl ModelProvider for MockProvider {
    fn name(&self) -> &str {
        "mock"
    }

    fn model(&self) -> &str {
        "mock"
    }

    async fn complete(&self, req: &CompletionRequest) -> Result<Completion, ProviderError> {
        self.requests.lock().expect("mock lock").push(req.clone());
        let text = self
            .rules
            .iter()
            .find(|r| {
                (r.kind == "*" || r.kind == req.kind)
                    && r.contains.as_ref().is_none_or(|c| req.messages.iter().any(|m| m.content.contains(c.as_str())))
            })
            .map(|r| r.text.clone())
            .unwrap_or_else(|| self.default.clone());
        let prompt_chars: usize = req.messages.iter().map(|m| m.content.chars().count()).sum();
        Ok(Completion {
            prompt_tokens: prompt_chars.div_ceil(4) as u64,
            completion_tokens: text.chars().count().div_ceil(4) as u64,
            text,
            latency_ms: 0,
            model_id: "mock".into(),
        })
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec!["mock".into()])
    }
}
