//! A provider that silently drops most of the prompt must fail the review.
use cervello_contract::*;
use cervello_engine::*;
use cervello_providers::{ProviderConfig, ProviderKind};
use cervello_testkit::{repo_with_commit, write};
use serde_json::json;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn review_with_reported_prompt_tokens(prompt_tokens: u64) -> ReviewReport {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "m", "choices": [{"message": {"content": "{\"findings\":[]}"}}],
            "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": 3}
        })))
        .mount(&server)
        .await;
    let repo = repo_with_commit();
    let body: String = (0..400).map(|i| format!("VALUE_{i} = compute_something({i}) + other_value_{i}\n")).collect();
    write(repo.path(), "big.py", body);
    let home = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.providers.insert("local".into(), ProviderConfig::openai_compat(&format!("{}/v1", server.uri()), "m"));
    let e = Engine::with_config(repo.path().to_path_buf(), home.path(), config).unwrap();
    e.review(&ReviewRequest { provider: Some("local".into()), ..Default::default() }, &NullSink).await.unwrap()
}

#[tokio::test]
async fn truncated_prompt_fails_review() {
    let r = review_with_reported_prompt_tokens(2050).await;
    assert_eq!(r.state, ReviewState::Failed);
    let msg = r.error.unwrap();
    assert!(msg.contains("truncated") && msg.contains("2050"), "{msg}");
}

#[tokio::test]
async fn full_prompt_passes_guard() {
    let r = review_with_reported_prompt_tokens(9000).await;
    assert_eq!(r.state, ReviewState::Completed, "{:?}", r.error);
}

#[test]
fn local_presets_use_native_ollama_with_large_context() {
    let c = Config::default();
    for name in ["qwen", "glm"] {
        let p = &c.providers[name];
        assert_eq!(p.kind, ProviderKind::Ollama, "{name}");
        assert_eq!(p.base_url.as_deref(), Some("http://localhost:11434"));
        assert!(p.context_tokens >= 32768);
    }
}
