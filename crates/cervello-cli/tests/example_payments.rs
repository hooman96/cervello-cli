use assert_cmd::Command;
use cervello_contract::{Category, FindingStatus, Location, ReviewReport, ReviewState};
use cervello_testkit::{repo_from, state_fingerprint, write};
use predicates::prelude::*;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/payments-idempotency")
}

fn demo() -> (TempDir, TempDir) {
    let ex = example();
    let repo = repo_from(&ex.join("pre"), Some(&ex.join("change")));
    let home = tempfile::tempdir().unwrap();
    // Config lives in home so the reviewed repo contains only the example.
    let config = format!(
        "default_provider = \"mock\"\n\n[providers.mock]\nkind = \"mock\"\nfixture = \"{}\"\n",
        ex.join("mock.json").canonicalize().unwrap().display()
    );
    write(repo.path(), ".cervello/config.toml", config);
    (repo, home)
}

fn cervello(repo: &Path, home: &Path) -> Command {
    let mut c = Command::cargo_bin("cervello").unwrap();
    c.arg("--home").arg(home).arg("--repo").arg(repo);
    c
}

#[test]
fn payments_example_reports_suspected_idempotency_defect() {
    let (repo, home) = demo();
    let before = state_fingerprint(repo.path());
    let out = cervello(repo.path(), home.path()).args(["review", "--json"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(before, state_fingerprint(repo.path()), "review must not modify the repository");

    let r: ReviewReport = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(r.state, ReviewState::Completed);
    assert_eq!(r.findings.len(), 1);
    let f = &r.findings[0];
    assert_eq!(f.location, Location { path: "payments/service.py".into(), start_line: 13, end_line: 18 });
    assert_eq!(f.category, Category::Idempotency);
    assert_eq!(f.status, FindingStatus::SuspectedDefect, "nothing ran, so nothing is verified");
    assert!(!f.evidence.iter().any(|e| e.ran));
    // Repo context (strategy B) carried the CLAUDE.md idempotency rule to the reviewer.
    assert!(r.context.used_ranges.iter().any(|u| u.source == "repo_instructions" && u.path == "CLAUDE.md"));
}

#[test]
fn payments_example_human_output() {
    let (repo, home) = demo();
    cervello(repo.path(), home.path())
        .arg("review")
        .assert()
        .code(0)
        .stdout(predicate::str::contains(
            "[SUSPECTED] critical · idempotency · Retried charge() charges the customer twice",
        ))
        .stdout(predicate::str::contains("payments/service.py:13-18"));
}
