use crate::{Completion, CompletionRequest, MaxTokensParam, ModelProvider, ProviderError, status_error};
use async_trait::async_trait;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const MAX_ATTEMPTS: usize = 4;

/// Any server speaking the OpenAI chat-completions API: OpenAI, Gemini's
/// compatibility endpoint, xAI, Mistral, OpenRouter, vLLM, Ollama.
pub struct OpenAiCompatProvider {
    name: String,
    base_url: String,
    model: String,
    api_key: Option<String>,
    max_tokens_param: MaxTokensParam,
    client: reqwest::Client,
}

/// Request options that some servers reject; each can be dropped or swapped once.
#[derive(Clone, Copy)]
struct Shape {
    json: bool,
    temperature: bool,
    param: MaxTokensParam,
}

impl OpenAiCompatProvider {
    pub fn new(name: &str, base_url: &str, model: &str, api_key: Option<String>, timeout: Duration) -> Self {
        let client = reqwest::Client::builder().timeout(timeout).build().expect("reqwest client builds");
        Self {
            name: name.into(),
            base_url: base_url.trim_end_matches('/').into(),
            model: model.into(),
            api_key: api_key.filter(|k| !k.is_empty()),
            max_tokens_param: MaxTokensParam::MaxTokens,
            client,
        }
    }

    pub fn with_max_tokens_param(mut self, param: MaxTokensParam) -> Self {
        self.max_tokens_param = param;
        self
    }

    fn body(&self, req: &CompletionRequest, shape: Shape) -> Value {
        let mut body = json!({"model": self.model, "messages": req.messages});
        let key = match shape.param {
            MaxTokensParam::MaxTokens => "max_tokens",
            MaxTokensParam::MaxCompletionTokens => "max_completion_tokens",
        };
        body[key] = json!(req.max_tokens);
        if let (true, Some(t)) = (shape.temperature, req.temperature) {
            body["temperature"] = json!(t);
        }
        if let Some(seed) = req.seed {
            body["seed"] = json!(seed);
        }
        if shape.json {
            body["response_format"] = json!({"type": "json_object"});
        }
        body
    }

    fn authed(&self, rb: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => rb.bearer_auth(key),
            None => rb,
        }
    }

    async fn send(&self, rb: reqwest::RequestBuilder) -> Result<(u16, String), ProviderError> {
        let resp = self.authed(rb).send().await.map_err(|e| {
            if e.is_timeout() { ProviderError::Timeout } else { ProviderError::Unreachable(e.to_string()) }
        })?;
        let status = resp.status().as_u16();
        let text = resp.text().await.map_err(|e| ProviderError::BadResponse(e.to_string()))?;
        Ok((status, text))
    }
}

#[async_trait]
impl ModelProvider for OpenAiCompatProvider {
    fn name(&self) -> &str {
        &self.name
    }

    fn model(&self) -> &str {
        &self.model
    }

    async fn complete(&self, req: &CompletionRequest) -> Result<Completion, ProviderError> {
        let started = Instant::now();
        let url = format!("{}/chat/completions", self.base_url);
        let mut shape = Shape { json: req.json, temperature: req.temperature.is_some(), param: self.max_tokens_param };
        let mut last = ProviderError::BadResponse("no attempt made".into());
        for _ in 0..MAX_ATTEMPTS {
            let (status, text) = self.send(self.client.post(&url).json(&self.body(req, shape))).await?;
            if status == 400 {
                last = status_error(status, &text);
                // Adapt to servers that reject an option, naming it in the error.
                let lower = text.to_lowercase();
                if shape.temperature && lower.contains("temperature") {
                    shape.temperature = false;
                    continue;
                }
                if shape.param == MaxTokensParam::MaxTokens && lower.contains("max_tokens") {
                    shape.param = MaxTokensParam::MaxCompletionTokens;
                    continue;
                }
                if shape.json {
                    shape.json = false;
                    continue;
                }
            }
            if !(200..300).contains(&status) {
                last = status_error(status, &text);
                break;
            }
            let v: Value = serde_json::from_str(&text).map_err(|e| ProviderError::BadResponse(e.to_string()))?;
            let content = v["choices"][0]["message"]["content"]
                .as_str()
                .ok_or_else(|| ProviderError::BadResponse("missing choices[0].message.content".into()))?;
            return Ok(Completion {
                text: content.to_string(),
                prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
                completion_tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
                latency_ms: started.elapsed().as_millis() as u64,
                model_id: v["model"].as_str().unwrap_or(&self.model).to_string(),
            });
        }
        Err(last)
    }

    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let (status, text) = self.send(self.client.get(format!("{}/models", self.base_url))).await?;
        if !(200..300).contains(&status) {
            return Err(status_error(status, &text));
        }
        let v: Value = serde_json::from_str(&text).map_err(|e| ProviderError::BadResponse(e.to_string()))?;
        let mut ids: Vec<String> =
            v["data"].as_array().into_iter().flatten().filter_map(|m| m["id"].as_str().map(str::to_string)).collect();
        ids.sort();
        Ok(ids)
    }
}
