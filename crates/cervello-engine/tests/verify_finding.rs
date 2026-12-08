//! Engine::verify_finding: L3 for one stored finding, against the snapshot
//! the finding was reviewed in. Docker is replaced by a scripted sandbox.

use cervello_contract::*;
use cervello_engine::*;
use cervello_providers::{MockProvider, MockRule};
use cervello_testkit::{repo_with_commit, write};
use cervello_verify::{ExecResult, Limits, REPRO_PROMPT_VERSION, Sandbox, Workspace};
use std::path::Path;
use std::sync::{Arc, Mutex};

const APP_FINDING: &str = r#"{"findings":[{"category":"logic","severity":"high","confidence":0.7,"path":"app.py",
"start_line":1,"end_line":2,"title":"add subtracts","explanation":"returns a - b","evidence_quote":"return a - b",
"recommended_action":"use +","reproducible":true,"repro_hint":"assert add(1,1)==2"}]}"#;

const FAILING_TEST: &str = "```python\nimport unittest\nfrom app import add\n\n\nclass T(unittest.TestCase):\n    \
def test_add(self):\n        self.assertEqual(add(1, 1), 2, 'add(1, 1) expected 2')\n\n\nif __name__ == '__main__':\n    \
unittest.main()\n```";

const FAILED: &str = "FAIL: test_add\nAssertionError: 0 != 2 : add(1, 1) expected 2\n\n\
----------------------------------------------------------------------\nRan 1 test in 0.001s\n\nFAILED (failures=1)\n";

/// Records the workspace it was given and reports a failing unittest run.
#[derive(Default)]
struct Scripted(Mutex<Vec<Workspace>>);

impl Sandbox for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }
    fn run(&self, cmd: &[String], ws: &Workspace, _: &Limits) -> ExecResult {
        self.0.lock().unwrap().push(ws.clone());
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
            MockRule { kind: "review.v2".into(), contains: None, text: APP_FINDING.into() },
            MockRule { kind: REPRO_PROMPT_VERSION.into(), contains: None, text: FAILING_TEST.into() },
        ],
        "{\"findings\":[]}".into(),
    ))
}

fn engine(repo: &Path, home: &Path, sandbox: Option<Arc<Scripted>>) -> Engine {
    let config = Config { default_provider: "mock".into(), ..Default::default() };
    let mut e = Engine::with_config(repo.to_path_buf(), home, config).unwrap();
    e.set_provider_override(provider());
    if let Some(sb) = sandbox {
        e.set_sandbox_override(sb);
    }
    e
}

/// A repo with a reviewed finding, and a home with execute consent for it.
async fn reviewed() -> (tempfile::TempDir, tempfile::TempDir, String) {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    grant_execute_consent(home.path(), &Engine::repo_toplevel(repo.path()).unwrap()).unwrap();
    let r = engine(repo.path(), home.path(), None).review(&ReviewRequest::default(), &NullSink).await.unwrap();
    let id = r.findings[0].id.clone();
    (repo, home, id)
}

#[tokio::test]
async fn verify_persists_status_and_evidence_against_the_original_snapshot() {
    let (repo, home, id) = reviewed().await;
    // The working tree moves on after the review.
    write(repo.path(), "app.py", "def add(a, b):\n    return a * b\n");
    let sb = Arc::new(Scripted::default());
    let e = engine(repo.path(), home.path(), Some(sb.clone()));
    let (f, _) = e.verify_finding(&id, &NullSink).await.unwrap();
    assert_eq!(f.status, FindingStatus::VerifiedDefect);
    assert!(f.evidence.iter().any(|ev| ev.kind == EvidenceKind::Test && ev.ran));
    let seen = sb.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert!(seen[0].read("app.py").unwrap().contains("return a - b"), "the reviewed snapshot, not the tree");
    // Persisted: a fresh engine on the same store sees it.
    let again = engine(repo.path(), home.path(), None).finding(&id).unwrap().unwrap();
    assert_eq!(again.status, FindingStatus::VerifiedDefect);
    assert_eq!(again.evidence.len(), f.evidence.len());
    assert_eq!(again.lifecycle, Lifecycle::Open);
}

#[tokio::test]
async fn verify_keeps_a_dismissal() {
    let (repo, home, id) = reviewed().await;
    let e = engine(repo.path(), home.path(), Some(Arc::new(Scripted::default())));
    assert!(e.dismiss(&id, Some("fp")).unwrap());
    e.verify_finding(&id, &NullSink).await.unwrap();
    let f = e.finding(&id).unwrap().unwrap();
    assert_eq!(f.lifecycle, Lifecycle::Dismissed);
    assert_eq!(f.status, FindingStatus::VerifiedDefect);
}

#[tokio::test]
async fn verify_needs_execute_consent() {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    write(repo.path(), "app.py", "def add(a, b):\n    return a - b\n");
    let e = engine(repo.path(), home.path(), Some(Arc::new(Scripted::default())));
    let id = e.review(&ReviewRequest::default(), &NullSink).await.unwrap().findings[0].id.clone();
    let err = e.verify_finding(&id, &NullSink).await.unwrap_err().to_string();
    assert!(err.contains("cervello init --consent execute"), "{err}");
    assert_eq!(e.finding(&id).unwrap().unwrap().status, FindingStatus::SuspectedDefect);
}

#[tokio::test]
async fn verify_refuses_another_repos_finding() {
    let (_repo_a, home, id) = reviewed().await;
    let b = repo_with_commit();
    grant_docker_consent(home.path()).unwrap();
    let e = engine(b.path(), home.path(), Some(Arc::new(Scripted::default())));
    let err = e.verify_finding(&id, &NullSink).await.unwrap_err().to_string();
    assert!(err.contains("no finding"), "{err}");
}

#[tokio::test]
async fn verify_without_docker_is_a_gap_not_an_error() {
    let (repo, home, id) = reviewed().await;
    let mut config = Config { default_provider: "mock".into(), ..Default::default() };
    config.verify.docker_bin = "/nonexistent/docker".into();
    let mut e = Engine::with_config(repo.path().to_path_buf(), home.path(), config).unwrap();
    e.set_provider_override(provider());
    let (f, _) = e.verify_finding(&id, &NullSink).await.unwrap();
    assert_eq!(f.status, FindingStatus::VerificationGap);
}
