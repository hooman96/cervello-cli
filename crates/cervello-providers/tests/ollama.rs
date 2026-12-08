//! Native Ollama API: per-request context window (num_ctx) so prompts are not
//! silently truncated to the server default (~2k tokens on /v1).
use cervello_providers::*;
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn req() -> CompletionRequest {
    CompletionRequest {
        kind: "review.v1".into(),
        messages: vec![Message::system("rules"), Message::user("review")],
        json: true,
        max_tokens: 4096,
        temperature: Some(0.0),
        seed: Some(7),
    }
}

fn ollama(server: &MockServer) -> OllamaProvider {
    OllamaProvider::new("mini", &server.uri(), "qwen3:8b", 20480, Duration::from_secs(5))
}

#[tokio::test]
async fn sends_num_ctx_and_parses_native_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/chat"))
        .and(body_partial_json(json!({
            "model": "qwen3:8b",
            "stream": false,
            "format": "json",
            "messages": [{"role": "system", "content": "rules"}, {"role": "user", "content": "review"}],
            "options": {"num_ctx": 20480, "num_predict": 4096, "temperature": 0.0, "seed": 7}
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "qwen3:8b", "done": true,
            "message": {"role": "assistant", "content": "{\"findings\":[]}", "thinking": "hmm"},
            "prompt_eval_count": 15000, "eval_count": 120
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = ollama(&server).complete(&req()).await.unwrap();
    assert_eq!(c.text, "{\"findings\":[]}");
    assert_eq!((c.prompt_tokens, c.completion_tokens), (15000, 120));
    assert_eq!(c.model_id, "qwen3:8b");
}

#[tokio::test]
async fn missing_model_is_http_error_with_body() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(404).set_body_string("{\"error\":\"model 'qwen3:8b' not found\"}"))
        .mount(&server)
        .await;
    let err = ollama(&server).complete(&req()).await.unwrap_err().to_string();
    assert!(err.contains("404") && err.contains("not found"), "{err}");
}

#[tokio::test]
async fn lists_local_models_from_tags() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"models": [{"name": "qwen3:8b"}, {"name": "gemma4:latest"}]})),
        )
        .mount(&server)
        .await;
    assert_eq!(ollama(&server).list_models().await.unwrap(), vec!["gemma4:latest", "qwen3:8b"]);
}

#[tokio::test]
async fn base_url_with_v1_suffix_is_tolerated() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": []})))
        .expect(1)
        .mount(&server)
        .await;
    let p = OllamaProvider::new("mini", &format!("{}/v1/", server.uri()), "m", 8192, Duration::from_secs(5));
    p.list_models().await.unwrap();
}

#[test]
fn build_provider_supports_ollama_kind() {
    let cfg: ProviderConfig = serde_json::from_value(json!({
        "kind": "ollama", "base_url": "http://localhost:11435", "model": "qwen3:8b", "context_tokens": 20480
    }))
    .unwrap();
    assert_eq!(build_provider("mini", &cfg, Path::new(".")).unwrap().model(), "qwen3:8b");
}

#[tokio::test]
async fn think_setting_is_sent_when_configured() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"think": false})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "qwen3:8b", "done": true, "done_reason": "stop",
            "message": {"role": "assistant", "content": "{\"findings\":[]}"}, "prompt_eval_count": 10, "eval_count": 5
        })))
        .expect(1)
        .mount(&server)
        .await;
    let p =
        OllamaProvider::new("mini", &server.uri(), "qwen3:8b", 8192, Duration::from_secs(5)).with_think(Some(false));
    p.complete(&req()).await.unwrap();
}

#[tokio::test]
async fn think_is_omitted_by_default() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "m", "done": true, "message": {"content": "ok"}, "prompt_eval_count": 1, "eval_count": 1
        })))
        .mount(&server)
        .await;
    ollama(&server).complete(&req()).await.unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert!(sent.get("think").is_none(), "{sent}");
}

#[tokio::test]
async fn budget_spent_thinking_is_an_explicit_provider_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "qwen3:8b", "done": true, "done_reason": "length",
            "message": {"role": "assistant", "content": "", "thinking": "long reasoning..."},
            "prompt_eval_count": 1600, "eval_count": 4096
        })))
        .mount(&server)
        .await;
    let err = ollama(&server).complete(&req()).await.unwrap_err();
    let msg = err.to_string();
    assert!(matches!(err, ProviderError::BadResponse(_)), "{msg}");
    assert!(msg.contains("think = false") && msg.contains("max_tokens") && msg.contains("4096"), "{msg}");
}

#[test]
fn config_think_reaches_the_provider() {
    let cfg: ProviderConfig = serde_json::from_value(json!({
        "kind": "ollama", "base_url": "http://localhost:11435", "model": "qwen3:8b", "think": false
    }))
    .unwrap();
    assert_eq!(cfg.think, Some(false));
}

fn ok_chat() -> Mock {
    Mock::given(method("POST")).and(path("/api/chat")).respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "model": "m", "done": true, "message": {"content": "ok"}, "prompt_eval_count": 1, "eval_count": 1
    })))
}

async fn sent_body(server: &MockServer, n: usize) -> serde_json::Value {
    serde_json::from_slice(&server.received_requests().await.unwrap()[n].body).unwrap()
}

#[tokio::test]
async fn keep_alive_is_sent_when_set_and_omitted_by_default() {
    let server = MockServer::start().await;
    ok_chat().mount(&server).await;
    ollama(&server).complete(&req()).await.unwrap();
    ollama(&server).with_keep_alive(Some("30m".into())).complete(&req()).await.unwrap();
    ollama(&server).with_keep_alive(Some("-1".into())).complete(&req()).await.unwrap();
    assert!(sent_body(&server, 0).await.get("keep_alive").is_none());
    assert_eq!(sent_body(&server, 1).await["keep_alive"], json!("30m"));
    assert_eq!(sent_body(&server, 2).await["keep_alive"], json!(-1), "bare numbers are seconds, sent as numbers");
}

#[tokio::test]
async fn config_keep_alive_reaches_the_request() {
    let server = MockServer::start().await;
    ok_chat().mount(&server).await;
    let cfg: ProviderConfig = serde_json::from_value(json!({
        "kind": "ollama", "base_url": server.uri(), "model": "qwen3:8b", "keep_alive": "1h"
    }))
    .unwrap();
    assert_eq!(cfg.keep_alive.as_deref(), Some("1h"));
    build_provider("mini", &cfg, Path::new(".")).unwrap().complete(&req()).await.unwrap();
    assert_eq!(sent_body(&server, 0).await["keep_alive"], json!("1h"));
}
