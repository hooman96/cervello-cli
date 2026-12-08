use crate::{Completion, CompletionRequest, Effort, ModelProvider, ProviderError, Role, status_error};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub const ANTHROPIC_VERSION: &str = "2023-06-01";

/// Claude via the native Messages API (raw HTTP; Rust has no official SDK).
/// Thinking is left at the model default and only `text` blocks are read.
pub struct AnthropicProvider {
    name: String,
    base_url: String,
    model: String,
    api_key: String,
    effort: Option<Effort>,
    client: reqwest::Client,
}

impl AnthropicProvider {
    pub fn new(name: &str, base_url: &str, model: &str, api_key: String, timeout: Duration) -> Self {
        let client = reqwest::Client::builder().timeout(timeout).build().expect("reqwest client builds");
        Self {
            name: name.into(),
            base_url: base_url.trim_end_matches('/').into(),
            model: model.into(),
            api_key,
            effort: None,
            client,
        }
    }

    /// `Some` sends `output_config.effort`; `None` leaves the model default.
    pub fn with_effort(mut self, effort: Option<Effort>) -> Self {
        self.effort = effort;
        self
    }

    fn body(&self, req: &CompletionRequest) -> Value {
        let system: Vec<&str> =
            req.messages.iter().filter(|m| m.role == Role::System).map(|m| m.content.as_str()).collect();
        let messages: Vec<Value> = req
            .messages
            .iter()
            .filter(|m| m.role != Role::System)
            .map(|m| json!({"role": m.role, "content": m.content}))
            .collect();
        let mut body = json!({"model": self.model, "max_tokens": req.max_tokens, "messages": messages});
        if !system.is_empty() {
            body["system"] = json!(system.join("\n\n"));
        }
        // Current Claude models reject sampling parameters; send only when configured.
        if let Some(t) = req.temperature {
            body["temperature"] = json!(t);
        }
        if let Some(effort) = self.effort {
            body["output_config"] = json!({"effort": effort});
        }
        body
    }

    fn request(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        rb.header("x-api-key", &self.api_key).header("anthropic-version", ANTHROPIC_VERSION)
    }
}

async fn read(resp: Result<reqwest::Response, reqwest::Error>) -> Result<Value, ProviderError> {
    let resp = resp
        .map_err(|e| if e.is_timeout() { ProviderError::Timeout } else { ProviderError::Unreachable(e.to_string()) })?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| ProviderError::BadResponse(e.to_string()))?;
    if !status.is_success() {
        return Err(status_error(status.as_u16(), &text));
    }
    serde_json::from_str(&text).map_err(|e| ProviderError::BadResponse(e.to_string()))
}

#[async_trait]
impl ModelProvider for AnthropicProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(&self, req: &CompletionRequest) -> Result<Completion, ProviderError> {
        let started = Instant::now();
        let url = format!("{}/messages", self.base_url);
        let v = read(self.request(self.client.post(url)).json(&self.body(req)).send().await).await?;
        let stop = v["stop_reason"].as_str().unwrap_or_default();
        if stop == "refusal" {
            let d = &v["stop_details"];
            return Err(ProviderError::Refused(format!(
                "{}: {}",
                d["category"].as_str().unwrap_or("unspecified"),
                d["explanation"].as_str().unwrap_or("the model declined this request")
            )));
        }
        let text: String = v["content"]
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b["type"] == "text")
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            })
            .unwrap_or_default();
        if text.is_empty() && stop == "max_tokens" {
            return Err(ProviderError::BadResponse(
                "hit max_tokens before any text was produced; raise max_tokens for this provider".into(),
            ));
        }
        Ok(Completion {
            text,
            prompt_tokens: v["usage"]["input_tokens"].as_u64().unwrap_or(0),
            completion_tokens: v["usage"]["output_tokens"].as_u64().unwrap_or(0),
            latency_ms: started.elapsed().as_millis() as u64,
            model_id: v["model"].as_str().unwrap_or(&self.model).to_string(),
        })
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let v = read(self.request(self.client.get(format!("{}/models", self.base_url))).send().await).await?;
        Ok(v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(str::to_string)).collect())
    }
}
