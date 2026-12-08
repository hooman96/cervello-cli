use crate::{Completion, CompletionRequest, ModelProvider, ProviderError, status_error};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Ollama's native API. Unlike its OpenAI-compatible `/v1` endpoint, `/api/chat`
/// accepts `options.num_ctx` per request, so long review prompts are not
/// silently truncated to the server's default context window.
pub struct OllamaProvider {
    name: String,
    base_url: String,
    model: String,
    num_ctx: u32,
    think: Option<bool>,
    keep_alive: Option<Value>,
    client: reqwest::Client,
}

impl OllamaProvider {
    pub fn new(name: &str, base_url: &str, model: &str, num_ctx: u32, timeout: Duration) -> Self {
        let client = reqwest::Client::builder().timeout(timeout).build().expect("reqwest client builds");
        let base = base_url.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        Self {
            name: name.into(),
            base_url: base.into(),
            model: model.into(),
            num_ctx,
            think: None,
            keep_alive: None,
            client,
        }
    }

    /// `Some(false)` disables hidden reasoning on thinking models (faster on
    /// small hardware); `None` keeps the model default.
    pub fn with_think(mut self, think: Option<bool>) -> Self {
        self.think = think;
        self
    }

    /// How long Ollama keeps the model loaded after this request. A batch of
    /// reviews otherwise pays a model reload whenever the server's default
    /// (5 minutes) lapses between calls. Bare integers are seconds and are sent
    /// as numbers (Ollama reads `"-1"` as an invalid duration, `-1` as forever).
    pub fn with_keep_alive(mut self, keep_alive: Option<String>) -> Self {
        self.keep_alive = keep_alive.map(|k| match k.trim().parse::<i64>() {
            Ok(secs) => json!(secs),
            Err(_) => json!(k.trim()),
        });
        self
    }

    async fn send(&self, rb: reqwest::RequestBuilder) -> Result<Value, ProviderError> {
        let resp = rb.send().await.map_err(|e| {
            if e.is_timeout() { ProviderError::Timeout } else { ProviderError::Unreachable(e.to_string()) }
        })?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| ProviderError::BadResponse(e.to_string()))?;
        if !status.is_success() {
            return Err(status_error(status.as_u16(), &text));
        }
        serde_json::from_str(&text).map_err(|e| ProviderError::BadResponse(e.to_string()))
    }
}

#[async_trait]
impl ModelProvider for OllamaProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(&self, req: &CompletionRequest) -> Result<Completion, ProviderError> {
        let started = Instant::now();
        let mut options = json!({"num_ctx": self.num_ctx, "num_predict": req.max_tokens});
        if let Some(t) = req.temperature {
            options["temperature"] = json!(t);
        }
        if let Some(seed) = req.seed {
            options["seed"] = json!(seed);
        }
        let mut body = json!({"model": self.model, "messages": req.messages, "stream": false, "options": options});
        if req.json {
            body["format"] = json!("json");
        }
        if let Some(think) = self.think {
            body["think"] = json!(think);
        }
        if let Some(keep_alive) = &self.keep_alive {
            body["keep_alive"] = keep_alive.clone();
        }
        let v = self.send(self.client.post(format!("{}/api/chat", self.base_url)).json(&body)).await?;
        let text = v["message"]["content"]
            .as_str()
            .ok_or_else(|| ProviderError::BadResponse("missing message.content".into()))?;
        if text.trim().is_empty() && v["done_reason"] == "length" {
            return Err(ProviderError::BadResponse(format!(
                "the model spent its whole output budget ({} tokens) on hidden reasoning without answering; \
                 set think = false for this provider or raise max_tokens",
                v["eval_count"].as_u64().unwrap_or(0)
            )));
        }
        Ok(Completion {
            text: text.to_string(),
            prompt_tokens: v["prompt_eval_count"].as_u64().unwrap_or(0),
            completion_tokens: v["eval_count"].as_u64().unwrap_or(0),
            latency_ms: started.elapsed().as_millis() as u64,
            model_id: v["model"].as_str().unwrap_or(&self.model).to_string(),
        })
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let v = self.send(self.client.get(format!("{}/api/tags", self.base_url))).await?;
        let mut names: Vec<String> = v["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|m| m["name"].as_str().map(str::to_string))
            .collect();
        names.sort();
        Ok(names)
    }
}
