//! Success criterion: strategy D on the payments example verifies the
//! duplicate charge with a repro test that actually ran in a Docker container.
//! Uses `CERVELLO_TEST_DOCKER_HOST` (e.g. `ssh://user@host`) when set, else
//! the local daemon; skipped with the reason when Docker is unreachable.

use cervello_contract::*;
use cervello_engine::*;
use cervello_providers::MockProvider;
use cervello_testkit::{repo_from, state_fingerprint};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/payments-idempotency")
}

#[tokio::test]
async fn strategy_d_verifies_the_duplicate_charge_in_the_sandbox() {
    let host = std::env::var("CERVELLO_TEST_DOCKER_HOST").ok().filter(|s| !s.is_empty());
    let docker = cervello_verify::DockerConfig { docker_host: host.clone(), ..Default::default() };
    let sandbox = cervello_verify::sandbox_for(&docker, Path::new("/nonexistent-repo"));
    if let Err(why) = sandbox.ready() {
        eprintln!("SKIPPED: {why}");
        return;
    }
    let ex = example();
    let repo = repo_from(&ex.join("pre"), Some(&ex.join("change")));
    let home = tempfile::tempdir().unwrap();
    let mut config = Config { default_provider: "mock".into(), ..Default::default() };
    config.checks.insert(
        "unittest".into(),
        ToolConsent {
            detected: true,
            allowed: true,
            command: ["python3", "-m", "unittest", "tests/test_service.py"].map(String::from).to_vec(),
        },
    );
    config
        .checks
        .insert("not-consented".into(), ToolConsent { detected: true, allowed: false, command: vec!["false".into()] });
    config.verify.docker_host = host;
    let mut e = Engine::with_config(repo.path().to_path_buf(), home.path(), config).unwrap();
    let mock = Arc::new(MockProvider::from_fixture(&ex.join("mock.json")).unwrap());
    e.set_provider_override(mock.clone());

    let before = state_fingerprint(repo.path());
    let started = std::time::Instant::now();
    let r = e.review(&ReviewRequest { strategy: Some(Strategy::D), ..Default::default() }, &NullSink).await.unwrap();
    eprintln!("TIMING strategy D review (1 L1 check + 1 repro container): {} ms", started.elapsed().as_millis());
    assert_eq!(before, state_fingerprint(repo.path()), "verification must not modify the repository");

    assert_eq!(r.state, ReviewState::Completed, "{:?}", r.error);
    assert_eq!(r.findings.len(), 1);
    let f = &r.findings[0];
    assert_eq!(f.status, FindingStatus::VerifiedDefect, "{:#?}", f.evidence);

    let test = f.evidence.iter().find(|e| e.kind == EvidenceKind::Test).expect("repro evidence");
    assert!(test.ran);
    assert_eq!(test.sandbox.as_deref(), Some("docker"));
    assert!(test.summary.contains("@sha256:"), "image digest recorded: {}", test.summary);
    assert_eq!(test.exit_code, Some(1));
    assert!(test.ran_at.is_some());
    assert!(test.command.as_deref().unwrap().starts_with("python3 -m unittest"));
    assert!(test.summary.contains("gateway calls expected 1, actual 2"), "{}", test.summary);
    assert!(test.stderr_tail.as_deref().unwrap().contains("AssertionError: 2 != 1"));

    // L1: the consented check ran and is attached; the unconsented one never ran.
    let checks: Vec<&Evidence> = f.evidence.iter().filter(|e| e.kind == EvidenceKind::Check).collect();
    assert_eq!(checks.len(), 1, "{checks:#?}");
    assert!(checks[0].summary.starts_with("unittest passed"), "{:#?}", checks[0]);
    assert!(checks[0].ran);

    let done = r.transitions.iter().find(|t| t.state == ReviewState::Completed).unwrap().note.clone().unwrap();
    assert!(done.contains("1 verified"), "{done}");
    assert!(!done.contains("not-consented"), "{done}");
    // Repro tokens are counted; the repro prompt was sent once.
    assert_eq!(mock.requests().iter().filter(|q| q.kind == "repro.v2").count(), 1);
    assert!(r.usage.completion_tokens > 0);

    // The stored report matches what was returned.
    assert_eq!(e.report(&r.review_id).unwrap().unwrap().findings[0].status, FindingStatus::VerifiedDefect);
}
