//! Bring-your-own-key cloud providers: native Anthropic and OpenAI-compatible quirks.
use cervello_providers::*;
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn req(temperature: Option<f32>) -> CompletionRequest {
    CompletionRequest {
        kind: "review.v1".into(),
        messages: vec![Message::system("rules"), Message::user("review this")],
        json: true,
        max_tokens: 16000,
        temperature,
        seed: Some(7),
    }
}

fn anthropic(server: &MockServer) -> AnthropicProvider {
    AnthropicProvider::new(
        "anthropic",
        &format!("{}/v1", server.uri()),
        "claude-opus-5-5",
        "sk-ant-test".into(),
        Duration::from_secs(5),
    )
}

#[tokio::test]
async fn anthropic_sends_native_shape_and_reads_text_blocks() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", "sk-ant-test"))
        .and(header("anthropic-version", "2023-06-01"))
        .and(body_partial_json(json!({
            "model": "claude-opus-5-5",
            "max_tokens": 16000,
            "system": "rules",
            "messages": [{"role": "user", "content": "review this"}]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "claude-opus-5-5",
            "stop_reason": "end_turn",
            "content": [{"type": "thinking", "thinking": ""}, {"type": "text", "text": "{\"findings\":[]}"}],
            "usage": {"input_tokens": 900, "output_tokens": 40}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = anthropic(&server).complete(&req(None)).await.unwrap();
    assert_eq!(c.text, "{\"findings\":[]}");
    assert_eq!((c.prompt_tokens, c.completion_tokens), (900, 40));
    assert_eq!(c.model_id, "claude-opus-5-5");
    let sent: serde_json::Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    for absent in ["temperature", "response_format", "seed", "thinking", "output_config"] {
        assert!(sent.get(absent).is_none(), "{absent} must not be sent: {sent}");
    }
}

#[tokio::test]
async fn anthropic_sends_temperature_only_when_configured() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"temperature": 0.0})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "m", "stop_reason": "end_turn", "content": [{"type": "text", "text": "ok"}],
            "usage": {"input_tokens": 1, "output_tokens": 1}
        })))
        .expect(1)
        .mount(&server)
        .await;
    anthropic(&server).complete(&req(Some(0.0))).await.unwrap();
}

#[tokio::test]
async fn anthropic_refusal_is_an_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "claude-opus-5-5", "stop_reason": "refusal",
            "stop_details": {"type": "refusal", "category": "cyber", "explanation": "declined"},
            "content": [], "usage": {"input_tokens": 5, "output_tokens": 0}
        })))
        .mount(&server)
        .await;
    let err = anthropic(&server).complete(&req(None)).await.unwrap_err();
    assert!(matches!(err, ProviderError::Refused(ref d) if d.contains("cyber")), "{err}");
}

#[tokio::test]
async fn anthropic_401_is_auth_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string("{\"error\":{\"message\":\"invalid x-api-key\"}}"))
        .mount(&server)
        .await;
    let err = anthropic(&server).complete(&req(None)).await.unwrap_err();
    assert!(matches!(err, ProviderError::Auth { status: 401, .. }), "{err}");
}

#[tokio::test]
async fn anthropic_lists_models() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("x-api-key", "sk-ant-test"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"data": [{"id": "claude-opus-5-5"}, {"id": "claude-sonnet-5-5"}]})),
        )
        .mount(&server)
        .await;
    assert_eq!(anthropic(&server).list_models().await.unwrap(), vec!["claude-opus-5-5", "claude-sonnet-5-5"]);
}

fn openai(server: &MockServer, field: MaxTokensParam) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(
        "openai",
        &format!("{}/v1", server.uri()),
        "gpt-x",
        Some("sk-test".into()),
        Duration::from_secs(5),
    )
    .with_max_tokens_param(field)
}

fn ok() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "model": "gpt-x", "choices": [{"message": {"content": "{\"findings\":[]}"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 1}
    }))
}

#[tokio::test]
async fn openai_uses_max_completion_tokens_and_omits_unset_temperature() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"max_completion_tokens": 16000})))
        .respond_with(ok())
        .expect(1)
        .mount(&server)
        .await;
    openai(&server, MaxTokensParam::MaxCompletionTokens).complete(&req(None)).await.unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert!(sent.get("max_tokens").is_none() && sent.get("temperature").is_none(), "{sent}");
}

#[tokio::test]
async fn openai_400_on_temperature_retries_without_it() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"temperature": 0.0})))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_string("Unsupported value: 'temperature' does not support 0 with this model."),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST")).respond_with(ok()).mount(&server).await;
    openai(&server, MaxTokensParam::MaxTokens).complete(&req(Some(0.0))).await.unwrap();
    let reqs = server.received_requests().await.unwrap();
    let last: serde_json::Value = serde_json::from_slice(&reqs.last().unwrap().body).unwrap();
    assert!(last.get("temperature").is_none(), "{last}");
}

#[tokio::test]
async fn openai_400_on_max_tokens_switches_param() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"max_tokens": 16000})))
        .respond_with(ResponseTemplate::new(400).set_body_string("Unsupported parameter: 'max_tokens' is not supported with this model. Use 'max_completion_tokens' instead."))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(body_partial_json(json!({"max_completion_tokens": 16000})))
        .respond_with(ok())
        .expect(1)
        .mount(&server)
        .await;
    openai(&server, MaxTokensParam::MaxTokens).complete(&req(None)).await.unwrap();
}

#[tokio::test]
async fn openai_401_is_auth_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
        .mount(&server)
        .await;
    let err = openai(&server, MaxTokensParam::MaxTokens).complete(&req(None)).await.unwrap_err();
    assert!(matches!(err, ProviderError::Auth { status: 401, .. }), "{err}");
}

#[tokio::test]
async fn openai_lists_models() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("authorization", "Bearer sk-test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "b-model"}, {"id": "a-model"}]})))
        .mount(&server)
        .await;
    assert_eq!(openai(&server, MaxTokensParam::MaxTokens).list_models().await.unwrap(), vec!["a-model", "b-model"]);
}

#[test]
fn build_provider_errors_when_key_env_unset() {
    let cfg: ProviderConfig = serde_json::from_value(json!({
        "kind": "anthropic", "base_url": "https://api.anthropic.com/v1", "model": "claude-opus-5-5",
        "api_key_env": "CERVELLO_TEST_DEFINITELY_UNSET_KEY"
    }))
    .unwrap();
    let err = build_provider("anthropic", &cfg, Path::new(".")).err().unwrap().to_string();
    assert!(err.contains("CERVELLO_TEST_DEFINITELY_UNSET_KEY") && err.contains("anthropic"), "{err}");
    assert_eq!(cfg.key_status(), Some(("CERVELLO_TEST_DEFINITELY_UNSET_KEY".to_string(), false)));
}

#[test]
fn build_anthropic_requires_a_key_env() {
    let cfg: ProviderConfig =
        serde_json::from_value(json!({"kind": "anthropic", "base_url": "https://api.anthropic.com/v1", "model": "m"}))
            .unwrap();
    assert!(build_provider("anthropic", &cfg, Path::new(".")).is_err());
}

#[test]
fn presets_cover_major_cloud_providers() {
    let names: Vec<&str> = cloud_presets().iter().map(|(n, _)| *n).collect();
    assert_eq!(names, vec!["anthropic", "gemini", "mistral", "openai", "openrouter", "xai"]);
    let all = cloud_presets();
    let get = |n: &str| all.iter().find(|(k, _)| *k == n).unwrap().1.clone();
    assert_eq!(get("anthropic").kind, ProviderKind::Anthropic);
    assert_eq!(get("anthropic").model, "claude-opus-5-5");
    assert_eq!(get("openai").api_key_env.as_deref(), Some("OPENAI_API_KEY"));
    assert_eq!(get("openai").max_tokens_param, MaxTokensParam::MaxCompletionTokens);
    assert_eq!(get("xai").base_url.as_deref(), Some("https://api.x.ai/v1"));
    for (n, c) in &all {
        assert!(c.temperature.is_none(), "{n}: cloud presets must not force a temperature");
        assert!(c.base_url.as_deref().unwrap().starts_with("https://"), "{n}");
    }
}

fn ok_messages() -> Mock {
    Mock::given(method("POST")).and(path("/v1/messages")).respond_with(ResponseTemplate::new(200).set_body_json(
        json!({
            "model": "claude-opus-5-5", "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "{}"}], "usage": {"input_tokens": 1, "output_tokens": 1}
        }),
    ))
}

#[tokio::test]
async fn anthropic_effort_is_sent_as_output_config() {
    let server = MockServer::start().await;
    ok_messages().mount(&server).await;
    anthropic(&server).with_effort(Some(Effort::Xhigh)).complete(&req(None)).await.unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert_eq!(sent["output_config"], json!({"effort": "xhigh"}), "{sent}");
}

#[tokio::test]
async fn config_effort_reaches_the_anthropic_request() {
    let server = MockServer::start().await;
    ok_messages().mount(&server).await;
    let cfg: ProviderConfig = serde_json::from_value(json!({
        "kind": "anthropic", "base_url": format!("{}/v1", server.uri()), "model": "claude-opus-5-5",
        "api_key_env": "HOME", "effort": "low"
    }))
    .unwrap();
    assert_eq!(cfg.effort, Some(Effort::Low));
    build_provider("anthropic", &cfg, Path::new(".")).unwrap().complete(&req(None)).await.unwrap();
    let sent: serde_json::Value = serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
    assert_eq!(sent["output_config"]["effort"], "low");
    for level in ["low", "medium", "high", "xhigh", "max"] {
        let e: Effort = serde_json::from_value(json!(level)).unwrap();
        assert_eq!(serde_json::to_value(e).unwrap(), level);
    }
    assert!(serde_json::from_value::<Effort>(json!("extreme")).is_err());
}

#[test]
fn effort_is_omitted_from_config_when_unset() {
    for (n, c) in cloud_presets() {
        let v = serde_json::to_value(&c).unwrap();
        assert!(v.get("effort").is_none() && v.get("keep_alive").is_none(), "{n}: {v}");
    }
}
