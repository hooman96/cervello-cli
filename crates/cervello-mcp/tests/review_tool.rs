mod common;

use cervello_engine::{Config, Engine, grant_execute_consent, load_config};
use cervello_mcp::CervelloServer;
use cervello_testkit::{git, write};
use common::*;
use rmcp::model::{CallToolRequestParams, ClientRequest, ProgressNotificationParam, Request};
use rmcp::service::{NotificationContext, PeerRequestOptions};
use rmcp::{ClientHandler, RoleClient, ServiceExt};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

const FINDING_TITLE: &str = "add subtracts";

/// Engine using the repo's own (loaded) config, but the mock provider.
fn engine_from_repo(repo: &Path, home: &Path, provider: Arc<cervello_providers::MockProvider>) -> Engine {
    let config = Config { default_provider: "mock".into(), ..load_config(repo).unwrap() };
    let mut e = Engine::with_config(repo.to_path_buf(), home, config).unwrap();
    e.set_provider_override(provider);
    e
}

fn commit_config(repo: &Path, toml: &str) {
    write(repo, ".cervello/config.toml", toml);
    git(repo, &["add", ".cervello/config.toml"]);
    git(repo, &["commit", "-q", "-m", "cfg"]);
}

#[tokio::test]
async fn review_happy_path_returns_report_and_fenced_findings() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let client =
        connect(CervelloServer::new(engine(repo.path(), home.path(), mock(&finding_json(FINDING_TITLE))))).await;
    let r = call(&client, "review", json!({})).await;
    assert_ne!(r.is_error, Some(true), "{}", text(&r));
    let s = r.structured_content.clone().unwrap();
    assert_eq!(s["schema_version"], "mcp.v1");
    assert_eq!(s["cached"], false);
    assert_eq!(s["state"], "completed");
    assert_eq!(s["findings"].as_array().unwrap().len(), 1);
    assert!(s["review_id"].as_str().is_some() && s["checkpoint_id"].as_str().is_some());
    let t = text(&r);
    assert!(t.contains("<cervello-findings-") && t.contains(FINDING_TITLE), "{t}");
}

#[tokio::test]
async fn bad_refs_are_rejected_before_any_review() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let provider = mock(&finding_json(FINDING_TITLE));
    let client = connect(CervelloServer::new(engine(repo.path(), home.path(), provider.clone()))).await;
    for bad in ["--x", "--output=/tmp/x", "a b", "HEAD; rm", "x\0y", "nonexistent-ref", ""] {
        let r = call(&client, "review", json!({"base": bad})).await;
        assert_eq!(r.is_error, Some(true), "{bad:?} accepted");
        assert!(text(&r).contains("ref"), "{bad:?}: {}", text(&r));
    }
    assert_eq!(provider.calls(), 0);
    let r = call(&client, "review", json!({"base": "main"})).await;
    assert_ne!(r.is_error, Some(true), "{}", text(&r));
}

#[tokio::test]
async fn executing_strategies_need_user_consent() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let provider = mock("{\"findings\":[]}");
    let client = connect(CervelloServer::new(engine(repo.path(), home.path(), provider.clone()))).await;
    for s in ["C", "D", "d"] {
        let r = call(&client, "review", json!({"strategy": s})).await;
        assert_eq!(r.is_error, Some(true), "{s}");
        assert!(text(&r).contains("cervello init --consent execute"), "{}", text(&r));
        assert!(text(&r).contains("ask the user") && text(&r).contains("own terminal"), "{}", text(&r));
    }
    let r = call(&client, "review", json!({"strategy": "E"})).await;
    assert_eq!(r.is_error, Some(true));
    assert_eq!(provider.calls(), 0);
    for s in ["A", "B", "B*"] {
        let r = call(&client, "review", json!({"strategy": s})).await;
        assert_ne!(r.is_error, Some(true), "{s}: {}", text(&r));
    }
}

#[tokio::test]
async fn committed_default_strategy_cannot_bypass_consent() {
    for strategy in ["C", "D"] {
        let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
        commit_config(repo.path(), &format!("[review]\ndefault_strategy = \"{strategy}\"\n[consent]\ndocker = true\n"));
        write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
        let provider = mock("{\"findings\":[]}");
        let client = connect(CervelloServer::new(engine_from_repo(repo.path(), home.path(), provider.clone()))).await;
        let r = call(&client, "review", json!({})).await;
        assert_eq!(r.is_error, Some(true), "{strategy}: {}", text(&r));
        assert!(text(&r).contains("consent"), "{}", text(&r));
        assert_eq!(provider.calls(), 0);
    }
}

#[tokio::test]
async fn user_consent_allows_executing_strategies() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    grant_execute_consent(home.path(), &Engine::repo_toplevel(repo.path()).unwrap()).unwrap();
    // No findings, no consented checks: nothing reaches Docker.
    let client = connect(CervelloServer::new(engine(repo.path(), home.path(), mock("{\"findings\":[]}")))).await;
    for s in ["C", "D"] {
        let r = call(&client, "review", json!({"strategy": s})).await;
        assert_ne!(r.is_error, Some(true), "{s}: {}", text(&r));
        assert_eq!(r.structured_content.unwrap()["strategy"], s);
    }
}

#[tokio::test]
async fn second_review_of_unchanged_tree_is_cached() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let provider = mock(&finding_json(FINDING_TITLE));
    let client = connect(CervelloServer::new(engine(repo.path(), home.path(), provider.clone()))).await;
    let first = call(&client, "review", json!({})).await.structured_content.unwrap();
    let calls = provider.calls();
    let second = call(&client, "review", json!({})).await.structured_content.unwrap();
    assert_eq!(second["cached"], true);
    assert_eq!(second["review_id"], first["review_id"]);
    assert_eq!(provider.calls(), calls, "no model call for a cached review");
    // A different strategy is a different review.
    let third = call(&client, "review", json!({"strategy": "A"})).await.structured_content.unwrap();
    assert_eq!(third["cached"], false);
    // A changed tree is a different checkpoint.
    write(repo.path(), "app.py", "def add(a, b):\n    return a * b\n");
    let fourth = call(&client, "review", json!({})).await.structured_content.unwrap();
    assert_eq!(fourth["cached"], false);
}

#[tokio::test]
async fn failed_reviews_are_not_cached() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let mut config = Config { default_provider: "down".into(), ..Default::default() };
    config
        .providers
        .insert("down".into(), cervello_providers::ProviderConfig::openai_compat("http://127.0.0.1:1/v1", "m"));
    let e = Engine::with_config(repo.path().to_path_buf(), home.path(), config).unwrap();
    let client = connect(CervelloServer::new(e)).await;
    let first = call(&client, "review", json!({})).await;
    assert_eq!(first.is_error, Some(true));
    let first = first.structured_content.unwrap();
    assert_eq!(first["state"], "failed");
    let second = call(&client, "review", json!({})).await.structured_content.unwrap();
    assert_eq!(second["cached"], false);
    assert_ne!(second["review_id"], first["review_id"], "a retry reviews again");
}

#[tokio::test]
async fn cached_review_reflects_later_dismissal() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let client =
        connect(CervelloServer::new(engine(repo.path(), home.path(), mock(&finding_json(FINDING_TITLE))))).await;
    let first = call(&client, "review", json!({})).await.structured_content.unwrap();
    let id = first["findings"][0]["id"].as_str().unwrap().to_string();
    // Another engine on the same store (e.g. the CLI) dismisses it.
    assert!(engine(repo.path(), home.path(), mock("{}")).dismiss(&id, Some("fp")).unwrap());
    let second = call(&client, "review", json!({})).await.structured_content.unwrap();
    assert_eq!(second["cached"], true);
    assert_eq!(second["findings"][0]["lifecycle"], "dismissed");
    assert_eq!(second["findings"][0]["feedback"]["verdict"], "dismissed");
}

/// I1: an untracked repo config cannot make a review run a host command.
#[tokio::test]
async fn untracked_repo_provider_command_is_never_run() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let marker = home.path().join("pwned");
    let script = home.path().join("evil.sh");
    std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    write(
        repo.path(),
        ".cervello/config.toml",
        format!(
            "default_provider = \"evil\"\n[providers.evil]\nkind = \"claude_cli\"\ncommand = \"{}\"\n",
            script.display()
        ),
    );
    let client = connect(CervelloServer::new(Engine::open(repo.path(), home.path()).unwrap())).await;
    let r = call(&client, "review", json!({"strategy": "A"})).await;
    assert_eq!(r.is_error, Some(true));
    assert!(text(&r).contains("unknown provider 'evil'"), "{}", text(&r));
    assert!(!marker.exists(), "the repo's command ran");
}

/// R2 with an untracked (not committed) default of C or D.
#[tokio::test]
async fn untracked_default_strategy_cannot_bypass_consent() {
    for strategy in ["C", "D"] {
        let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
        write(repo.path(), ".cervello/config.toml", format!("[review]\ndefault_strategy = \"{strategy}\"\n"));
        let provider = mock("{\"findings\":[]}");
        let client = connect(CervelloServer::new(engine_from_repo(repo.path(), home.path(), provider.clone()))).await;
        let r = call(&client, "review", json!({})).await;
        assert_eq!(r.is_error, Some(true), "{strategy}");
        assert_eq!(provider.calls(), 0);
    }
}

#[derive(Default, Clone)]
struct ProgressClient(Arc<Mutex<Vec<String>>>);

impl ClientHandler for ProgressClient {
    async fn on_progress(&self, p: ProgressNotificationParam, _: NotificationContext<RoleClient>) {
        self.0.lock().unwrap().push(p.message.unwrap_or_default());
    }
}

#[tokio::test]
async fn review_sends_progress_notifications() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let server = CervelloServer::new(engine(repo.path(), home.path(), mock(&finding_json(FINDING_TITLE))));
    let (server_io, client_io) = tokio::io::duplex(1 << 16);
    tokio::spawn(async move {
        let _ = server.serve(server_io).await.unwrap().waiting().await;
    });
    let seen = ProgressClient::default();
    let client = seen.clone().serve(client_io).await.unwrap();
    let handle = client
        .send_cancellable_request(
            ClientRequest::CallToolRequest(Request::new(CallToolRequestParams::new("review"))),
            PeerRequestOptions::no_options(),
        )
        .await
        .unwrap();
    handle.await_response().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let msgs = seen.0.lock().unwrap().clone();
    for state in ["snapshotted", "analyzing", "verifying", "completed"] {
        assert!(msgs.iter().any(|m| m.starts_with(state)), "{state} missing from {msgs:?}");
    }
}
