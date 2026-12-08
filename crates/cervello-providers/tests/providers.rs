use cervello_contract::Usage;
use cervello_providers::*;
use serde_json::json;
use std::path::Path;
use std::time::Duration;
use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn req(json: bool) -> CompletionRequest {
    CompletionRequest {
        kind: "review.v1".into(),
        messages: vec![Message::system("be careful"), Message::user("review payments/service.py")],
        json,
        max_tokens: 64,
        temperature: Some(0.0),
        seed: Some(7),
    }
}

fn ok_body() -> serde_json::Value {
    json!({
        "model": "qwen3-coder-next:q4",
        "choices": [{"message": {"role": "assistant", "content": "{\"findings\":[]}"}}],
        "usage": {"prompt_tokens": 120, "completion_tokens": 7}
    })
}

fn provider(server: &MockServer, key: Option<&str>) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(
        "qwen",
        &format!("{}/v1", server.uri()),
        "qwen3-coder-next",
        key.map(str::to_string),
        Duration::from_secs(5),
    )
}

#[tokio::test]
async fn sends_model_and_json_mode_parses_usage() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(json!({
            "model": "qwen3-coder-next",
            "response_format": {"type": "json_object"},
            "seed": 7,
            "messages": [{"role": "system", "content": "be careful"}, {"role": "user", "content": "review payments/service.py"}]
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_body()))
        .expect(1)
        .mount(&server)
        .await;
    let c = provider(&server, None).complete(&req(true)).await.unwrap();
    assert_eq!(c.text, "{\"findings\":[]}");
    assert_eq!((c.prompt_tokens, c.completion_tokens), (120, 7));
    assert_eq!(c.model_id, "qwen3-coder-next:q4");
}

#[tokio::test]
async fn bearer_only_when_key_set() {
    let server = MockServer::start().await;
    Mock::given(header("authorization", "Bearer sk-test"))
        .respond_with(ResponseTemplate::new(200).set_body_json(ok_body()))
        .expect(1)
        .mount(&server)
        .await;
    provider(&server, Some("sk-test")).complete(&req(false)).await.unwrap();

    let plain = MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(ok_body())).mount(&plain).await;
    provider(&plain, None).complete(&req(false)).await.unwrap();
    let reqs = plain.received_requests().await.unwrap();
    assert!(reqs[0].headers.get("authorization").is_none());
}

#[tokio::test]
async fn json_mode_400_retries_plain() {
    let server = MockServer::start().await;
    Mock::given(body_partial_json(json!({"response_format": {"type": "json_object"}})))
        .respond_with(ResponseTemplate::new(400).set_body_string("response_format unsupported"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200).set_body_json(ok_body())).mount(&server).await;
    let c = provider(&server, None).complete(&req(true)).await.unwrap();
    assert_eq!(c.text, "{\"findings\":[]}");
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2);
    let second: serde_json::Value = serde_json::from_slice(&reqs[1].body).unwrap();
    assert!(second.get("response_format").is_none());
}

#[tokio::test]
async fn http_500_is_http_error() {
    let server = MockServer::start().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(500).set_body_string("boom")).mount(&server).await;
    let err = provider(&server, None).complete(&req(false)).await.unwrap_err();
    assert!(matches!(err, ProviderError::Http { status: 500, .. }), "{err}");
}

#[tokio::test]
async fn missing_content_is_bad_response() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"choices": []})))
        .mount(&server)
        .await;
    let err = provider(&server, None).complete(&req(false)).await.unwrap_err();
    assert!(matches!(err, ProviderError::BadResponse(_)), "{err}");
}

#[tokio::test]
async fn connection_refused_is_unreachable() {
    let p = OpenAiCompatProvider::new("x", "http://127.0.0.1:1/v1", "m", None, Duration::from_secs(2));
    let err = p.complete(&req(false)).await.unwrap_err();
    assert!(matches!(err, ProviderError::Unreachable(_)), "{err}");
    assert!(err.to_string().starts_with("provider unreachable"));
}

#[tokio::test]
async fn mock_matches_kind_and_contains_and_records() {
    let mock = MockProvider::new(
        vec![
            MockRule { kind: "review.v1".into(), contains: Some("other.py".into()), text: "A".into() },
            MockRule { kind: "review.v1".into(), contains: Some("payments/service.py".into()), text: "B".into() },
            MockRule { kind: "*".into(), contains: None, text: "C".into() },
        ],
        "{\"findings\":[]}".into(),
    );
    assert_eq!(mock.complete(&req(true)).await.unwrap().text, "B");
    let mut ping = req(false);
    ping.kind = "ping".into();
    assert_eq!(mock.complete(&ping).await.unwrap().text, "C");
    assert_eq!(mock.calls(), 2);
    assert_eq!(mock.requests()[1].kind, "ping");
}

#[tokio::test]
async fn mock_default_when_no_rule_matches() {
    let mock = MockProvider::new(vec![], "{\"findings\":[]}".into());
    let c = mock.complete(&req(true)).await.unwrap();
    assert_eq!(c.text, "{\"findings\":[]}");
    assert_eq!(c.model_id, "mock");
    assert!(c.prompt_tokens > 0);
}

#[tokio::test]
async fn mock_fixture_loads() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("mock.json");
    std::fs::write(&fixture, r#"{"rules":[{"kind":"review.v1","text":"X"}]}"#).unwrap();
    let mock = MockProvider::from_fixture(&fixture).unwrap();
    assert_eq!(mock.complete(&req(true)).await.unwrap().text, "X");
}

#[test]
fn build_provider_requires_base_url() {
    let cfg: ProviderConfig = serde_json::from_value(json!({"kind": "openai_compat", "model": "m"})).unwrap();
    let err = build_provider("qwen", &cfg, Path::new(".")).err().unwrap();
    assert!(err.to_string().contains("base_url"), "{err}");
}

#[test]
fn build_mock_without_fixture_is_empty_default() {
    let cfg: ProviderConfig = serde_json::from_value(json!({"kind": "mock"})).unwrap();
    let p = build_provider("mock", &cfg, Path::new(".")).unwrap();
    assert_eq!(p.name(), "mock");
}

#[test]
fn config_defaults_and_cost() {
    let cfg: ProviderConfig = serde_json::from_value(json!({
        "kind": "openai_compat", "base_url": "http://x/v1", "model": "m",
        "price_per_mtok_in": 1.0, "price_per_mtok_out": 2.0
    }))
    .unwrap();
    assert_eq!((cfg.context_tokens, cfg.max_tokens, cfg.timeout_secs), (32768, 4096, 300));
    let cost = cfg.cost_usd(Usage { prompt_tokens: 1_000_000, completion_tokens: 500_000 });
    assert!((cost - 2.0).abs() < 1e-9);
}
