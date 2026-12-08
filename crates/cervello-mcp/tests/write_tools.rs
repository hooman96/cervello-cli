mod common;

use cervello_contract::{FindingStatus, Lifecycle, now_rfc3339};
use cervello_engine::{Engine, InteractionAction, grant_docker_consent, grant_execute_consent};
use cervello_mcp::CervelloServer;
use cervello_providers::{MockProvider, MockRule};
use cervello_testkit::write;
use cervello_verify::{ExecResult, Limits, REPRO_PROMPT_VERSION, Sandbox, Workspace};
use common::*;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

const FAILING_TEST: &str = "```python\nimport unittest\nfrom app import add\n\n\nclass T(unittest.TestCase):\n    \
def test_add(self):\n        self.assertEqual(add(1, 1), 2, 'add(1, 1) expected 2')\n\n\nif __name__ == '__main__':\n    \
unittest.main()\n```";
const FAILED: &str = "FAIL: test_add\nAssertionError: 0 != 2 : add(1, 1) expected 2\n\n\
----------------------------------------------------------------------\nRan 1 test in 0.001s\n\nFAILED (failures=1)\n";

/// Docker stand-in: every run is a failing unittest.
struct Scripted;

impl Sandbox for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn run(&self, cmd: &[String], _: &Workspace, _: &Limits) -> ExecResult {
        ExecResult {
            command: cmd.to_vec(),
            sandbox: "scripted".into(),
            ran: true,
            exit_code: Some(1),
            timed_out: false,
            stdout: String::new(),
            stderr: FAILED.into(),
            ran_at: Some(now_rfc3339()),
            duration_ms: 1,
            error: None,
            image: Some("python@sha256:feed".into()),
        }
    }
}

fn provider() -> Arc<MockProvider> {
    Arc::new(MockProvider::new(
        vec![
            MockRule { kind: "review.v2".into(), contains: None, text: finding_json("add subtracts") },
            MockRule { kind: REPRO_PROMPT_VERSION.into(), contains: None, text: FAILING_TEST.into() },
        ],
        "{\"findings\":[]}".into(),
    ))
}

/// A server on `repo` (scripted sandbox) after one review; returns the finding id.
async fn server(repo: &Path, home: &Path) -> (CervelloServer, String) {
    let mut e = engine(repo, home, provider());
    e.set_sandbox_override(Arc::new(Scripted));
    let r = e.review(&Default::default(), &cervello_engine::NullSink).await.unwrap();
    let id = r.findings[0].id.clone();
    (CervelloServer::new(e), id)
}

fn actions(repo: &Path, home: &Path, id: &str) -> Vec<(InteractionAction, String, String)> {
    engine(repo, home, provider())
        .interactions_for(id)
        .unwrap()
        .into_iter()
        .map(|i| (i.action, i.client, i.detail_json))
        .collect()
}

#[tokio::test]
async fn every_tool_records_an_interaction_without_source_code() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    grant_execute_consent(home.path(), &Engine::repo_toplevel(repo.path()).unwrap()).unwrap();
    let (srv, id) = server(repo.path(), home.path()).await;
    let client = connect(srv).await;
    for (tool, args) in [
        ("findings", json!({})),
        ("explain", json!({"finding_id": id})),
        ("verify", json!({"finding_id": id})),
        ("confirm", json!({"finding_id": id, "reason": "real"})),
        ("dismiss", json!({"finding_id": id, "reason": "fixed"})),
        ("review", json!({})),
    ] {
        let r = call(&client, tool, args).await;
        assert_ne!(r.is_error, Some(true), "{tool}: {}", text(&r));
    }
    let got = actions(repo.path(), home.path(), &id);
    use InteractionAction::*;
    assert_eq!(
        got.iter().map(|(a, _, _)| *a).collect::<Vec<_>>(),
        [Shown, Explained, Verified, Confirmed, Dismissed, Shown]
    );
    for (_, client, detail) in &got {
        assert_eq!(client, "mcp");
        assert!(!detail.contains("def add") && !detail.contains("return a"), "{detail}");
    }
}

#[tokio::test]
async fn verify_updates_status_seen_by_findings_and_explain() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    grant_docker_consent(home.path()).unwrap();
    let (srv, id) = server(repo.path(), home.path()).await;
    let client = connect(srv).await;
    let r = call(&client, "verify", json!({"finding_id": id})).await;
    assert_ne!(r.is_error, Some(true), "{}", text(&r));
    assert_eq!(r.structured_content.unwrap()["finding"]["status"], "verified_defect");
    let r = call(&client, "findings", json!({"status": "verified"})).await;
    assert_eq!(r.structured_content.unwrap()["findings"][0]["id"], id.as_str());
    let r = call(&client, "explain", json!({"finding_id": id})).await;
    assert!(text(&r).contains("verified_defect"), "{}", text(&r));
    assert!(text(&r).contains("evidence (test, ran)"), "{}", text(&r));
}

#[tokio::test]
async fn verify_without_consent_is_refused() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let (srv, id) = server(repo.path(), home.path()).await;
    let client = connect(srv).await;
    let r = call(&client, "verify", json!({"finding_id": id})).await;
    assert_eq!(r.is_error, Some(true));
    assert!(text(&r).contains("cervello init --consent execute"), "{}", text(&r));
    assert!(text(&r).contains("own terminal"), "{}", text(&r));
    let f = engine(repo.path(), home.path(), provider()).finding(&id).unwrap().unwrap();
    assert_eq!(f.status, FindingStatus::SuspectedDefect);
}

/// R1: two repos share one home; A's server cannot touch B's finding.
#[tokio::test]
async fn id_tools_refuse_another_repos_finding() {
    let (a, b, home) = (changed_repo(), changed_repo(), tempfile::tempdir().unwrap());
    grant_docker_consent(home.path()).unwrap();
    let (_srv_b, id_b) = server(b.path(), home.path()).await;
    let (srv_a, _) = server(a.path(), home.path()).await;
    let client = connect(srv_a).await;
    for tool in ["explain", "verify", "confirm", "dismiss"] {
        let r = call(&client, tool, json!({"finding_id": id_b, "reason": "x"})).await;
        assert_eq!(r.is_error, Some(true), "{tool}");
        assert!(text(&r).contains("no finding"), "{tool}: {}", text(&r));
    }
    let f = engine(b.path(), home.path(), provider()).finding(&id_b).unwrap().unwrap();
    assert_eq!((f.status, f.lifecycle), (FindingStatus::SuspectedDefect, Lifecycle::Open));
    assert!(f.feedback.is_none());
    assert!(actions(b.path(), home.path(), &id_b).is_empty());
}

/// Real Docker, only when a test daemon is configured (P4b convention).
#[tokio::test]
async fn verify_in_real_docker_when_configured() {
    let Some(host) = std::env::var("CERVELLO_TEST_DOCKER_HOST").ok().filter(|s| !s.is_empty()) else {
        eprintln!("skipping: CERVELLO_TEST_DOCKER_HOST not set");
        return;
    };
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    grant_docker_consent(home.path()).unwrap();
    let mut config = cervello_engine::Config { default_provider: "mock".into(), ..Default::default() };
    config.verify.docker_host = Some(host);
    let mut e = Engine::with_config(repo.path().to_path_buf(), home.path(), config).unwrap();
    e.set_provider_override(provider());
    let id = e.review(&Default::default(), &cervello_engine::NullSink).await.unwrap().findings[0].id.clone();
    let client = connect(CervelloServer::new(e)).await;
    let r = call(&client, "verify", json!({"finding_id": id})).await;
    assert_eq!(r.structured_content.clone().unwrap()["finding"]["status"], "verified_defect", "{}", text(&r));
}

/// Verdicts given through MCP are marked as the agent's, not a human's.
#[tokio::test]
async fn mcp_verdicts_are_recorded_as_agent_feedback() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let (srv, id) = server(repo.path(), home.path()).await;
    let client = connect(srv).await;
    call(&client, "confirm", json!({"finding_id": id})).await;
    let e = engine(repo.path(), home.path(), provider());
    e.dismiss(&id, Some("by hand")).unwrap();
    let sources: Vec<String> = e.feedback_history(&id).unwrap().into_iter().map(|f| f.2).collect();
    assert_eq!(sources, ["mcp-agent", "human-cli"]);
}

/// M4: over-long arguments are refused before they are used.
#[tokio::test]
async fn over_long_arguments_are_refused() {
    let (repo, home) = (changed_repo(), tempfile::tempdir().unwrap());
    let (srv, id) = server(repo.path(), home.path()).await;
    let client = connect(srv).await;
    let long_id = "a".repeat(129);
    for (tool, args) in [
        ("explain", json!({"finding_id": long_id})),
        ("verify", json!({"finding_id": long_id})),
        ("dismiss", json!({"finding_id": id, "reason": "r".repeat(2001)})),
        ("confirm", json!({"finding_id": id, "reason": "r".repeat(2001)})),
        ("review", json!({"base": "b".repeat(257)})),
    ] {
        let r = call(&client, tool, args).await;
        assert_eq!(r.is_error, Some(true), "{tool}");
        assert!(text(&r).contains("too long"), "{tool}: {}", text(&r));
    }
    let f = engine(repo.path(), home.path(), provider()).finding(&id).unwrap().unwrap();
    assert!(f.feedback.is_none(), "nothing was recorded");
}
