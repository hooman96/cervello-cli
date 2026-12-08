//! Bring-your-own-key: presets, model selection, key handling, egress visibility.
use cervello_contract::*;
use cervello_engine::*;
use cervello_providers::{MaxTokensParam, ProviderConfig, ProviderKind};
use cervello_testkit::{repo_with_commit, write};
use serde_json::json;
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn changed_repo() -> tempfile::TempDir {
    let repo = repo_with_commit();
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    repo
}

/// An OpenAI-compatible "cloud" provider pointed at a local mock server.
/// `HOME` stands in for an API key env var that is always set.
fn cloud(server: &MockServer, model: &str, key_env: &str) -> ProviderConfig {
    ProviderConfig::cloud(
        ProviderKind::OpenaiCompat,
        &format!("{}/v1", server.uri()),
        model,
        key_env,
        MaxTokensParam::MaxTokens,
    )
}

fn engine_with(repo: &std::path::Path, home: &std::path::Path, name: &str, p: ProviderConfig) -> Engine {
    let mut config = Config::default();
    config.providers.insert(name.into(), p);
    Engine::with_config(repo.to_path_buf(), home, config).unwrap()
}

#[test]
fn cloud_presets_merged_with_user_providers() {
    // Endpoint-bearing providers are user-owned (I1): defined in <home>/config.toml.
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    write(
        home.path(),
        "config.toml",
        "[providers.mine]\nkind = \"openai_compat\"\nbase_url = \"http://localhost:8000/v1\"\nmodel = \"m\"\n",
    );
    let e = Engine::open(repo.path(), home.path()).unwrap();
    let c = e.config();
    for name in ["anthropic", "gemini", "glm", "mine", "mistral", "mock", "openai", "openrouter", "qwen", "xai"] {
        assert!(c.providers.contains_key(name), "missing {name}");
    }
    assert_eq!(c.providers["anthropic"].model, "claude-opus-5-5");
}

#[tokio::test]
async fn missing_model_is_actionable_error() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let e = Engine::with_config(repo.path().to_path_buf(), home.path(), Config::default()).unwrap();
    let req = ReviewRequest { provider: Some("openai".into()), ..Default::default() };
    let err = e.review(&req, &NullSink).await.unwrap_err().to_string();
    assert!(err.contains("--model") && err.contains("cervello models --remote openai"), "{err}");
}

#[tokio::test]
async fn missing_key_fails_before_any_request() {
    let server = MockServer::start().await;
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let e = engine_with(repo.path(), home.path(), "cloud", cloud(&server, "m", "CERVELLO_TEST_UNSET_KEY_42"));
    let req = ReviewRequest { provider: Some("cloud".into()), ..Default::default() };
    let err = e.review(&req, &NullSink).await.unwrap_err().to_string();
    assert!(err.contains("CERVELLO_TEST_UNSET_KEY_42"), "{err}");
    assert!(server.received_requests().await.unwrap().is_empty(), "no request may leave without a key");
    assert!(e.findings(FindingQuery { include_inactive: true, ..Default::default() }).unwrap().is_empty());
}

#[tokio::test]
async fn missing_key_fails_before_snapshot() {
    let server = MockServer::start().await;
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let e = engine_with(repo.path(), home.path(), "cloud", cloud(&server, "m", "CERVELLO_TEST_UNSET_KEY_42"));
    #[derive(Default)]
    struct Count(std::sync::Mutex<usize>);
    impl EventSink for Count {
        fn emit(&self, _: &Event) {
            *self.0.lock().unwrap() += 1;
        }
    }
    let sink = Count::default();
    let req = ReviewRequest { provider: Some("cloud".into()), ..Default::default() };
    assert!(e.review(&req, &sink).await.is_err());
    assert_eq!(*sink.0.lock().unwrap(), 0, "config errors must surface before the review starts");
}

#[tokio::test]
async fn model_override_is_sent_and_endpoint_recorded() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(body_partial_json(json!({"model": "picked-model"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "picked-model-2026", "choices": [{"message": {"content": "{\"findings\":[]}"}}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2}
        })))
        .expect(1)
        .mount(&server)
        .await;
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let e = engine_with(repo.path(), home.path(), "cloud", cloud(&server, "", "HOME"));
    let req =
        ReviewRequest { provider: Some("cloud".into()), model: Some("picked-model".into()), ..Default::default() };
    let r = e.review(&req, &NullSink).await.unwrap();
    assert_eq!(r.state, ReviewState::Completed, "{:?}", r.error);
    assert_eq!(r.model_id, "picked-model-2026");
    let host = server.uri().trim_start_matches("http://").to_string();
    assert_eq!(r.endpoint.as_deref(), Some(host.as_str()));
}

#[tokio::test]
async fn auth_failure_names_the_key_env() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_string("invalid key"))
        .mount(&server)
        .await;
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let e = engine_with(repo.path(), home.path(), "cloud", cloud(&server, "m", "HOME"));
    let r = e.review(&ReviewRequest { provider: Some("cloud".into()), ..Default::default() }, &NullSink).await.unwrap();
    assert_eq!(r.state, ReviewState::Failed);
    let msg = r.error.unwrap();
    assert!(msg.contains("rejected the API key") && msg.contains("check HOME"), "{msg}");
}

#[tokio::test]
async fn remote_models_lists_ids() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "m2"}, {"id": "m1"}]})))
        .mount(&server)
        .await;
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    let e = engine_with(repo.path(), home.path(), "cloud", cloud(&server, "", "HOME"));
    assert_eq!(e.remote_models("cloud").await.unwrap(), vec!["m1", "m2"]);
    assert!(e.remote_models("nope").await.unwrap_err().to_string().contains("unknown provider"));
}

#[tokio::test]
async fn check_providers_reports_key_status_without_network() {
    let server = MockServer::start().await;
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    let e = engine_with(repo.path(), home.path(), "cloud", cloud(&server, "m", "CERVELLO_TEST_UNSET_KEY_42"));
    let infos = e.check_providers(true).await;
    let info = infos.iter().find(|i| i.name == "cloud").unwrap();
    assert_eq!(info.key_env.as_deref(), Some("CERVELLO_TEST_UNSET_KEY_42"));
    assert_eq!(info.key_set, Some(false));
    assert_eq!(info.reachable, Some(false));
    assert!(info.detail.as_deref().unwrap().contains("CERVELLO_TEST_UNSET_KEY_42"));
    assert!(server.received_requests().await.unwrap().is_empty());
    let local = infos.iter().find(|i| i.name == "mock").unwrap();
    assert_eq!((local.key_env.as_deref(), local.key_set), (None, None));
}

#[tokio::test]
async fn subscription_cli_route_reviews_without_key_or_model() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    assert!(Config::default().providers.contains_key("claude-sub"));
    assert!(Config::default().providers.contains_key("codex-sub"));
    let bin = tempfile::tempdir().unwrap();
    let fake = bin.path().join("claude");
    std::fs::write(
        &fake,
        "#!/bin/sh\ncat >/dev/null\necho '{\"type\":\"result\",\"is_error\":false,\"result\":\"{\\\"findings\\\":[]}\",\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let mut sub = Config::default().providers["claude-sub"].clone();
    sub.command = Some(fake.display().to_string());
    let e = engine_with(repo.path(), home.path(), "claude-sub", sub);
    let r = e
        .review(&ReviewRequest { provider: Some("claude-sub".into()), ..Default::default() }, &NullSink)
        .await
        .unwrap();
    assert_eq!(r.state, ReviewState::Completed, "{:?}", r.error);
    assert_eq!(r.endpoint.as_deref(), Some("claude CLI · your subscription"));
    assert_eq!(r.usage.prompt_tokens, 5);
    let info = e.check_providers(true).await.into_iter().find(|i| i.name == "claude-sub").unwrap();
    assert_eq!(info.reachable, Some(true));
    assert_eq!(info.detail.as_deref(), Some("CLI ready; uses its default model"));
}
