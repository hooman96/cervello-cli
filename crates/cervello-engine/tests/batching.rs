//! Diffs larger than the context budget are reviewed in batches of files.
use cervello_contract::*;
use cervello_engine::*;
use cervello_providers::{MockProvider, MockRule};
use cervello_testkit::{repo_with_commit, write};
use std::sync::Arc;

fn body(tag: &str) -> String {
    (1..=20).map(|i| format!("{tag}_value_{i} = {i}  # padding padding padding padding\n")).collect()
}

fn finding_for(file: &str, tag: &str) -> MockRule {
    MockRule {
        kind: "*".into(),
        contains: Some(format!("+{tag}_value_1 ")),
        text: format!(
            r#"{{"findings":[{{"category":"logic","severity":"high","path":"{file}","start_line":3,"end_line":3,"title":"bug in {file}","explanation":"e","evidence_quote":"{tag}_value_3 = 3","recommended_action":"r"}}]}}"#
        ),
    }
}

fn setup(
    max_batches: usize,
    rules: Vec<MockRule>,
) -> (tempfile::TempDir, tempfile::TempDir, Engine, Arc<MockProvider>) {
    let (repo, home) = (repo_with_commit(), tempfile::tempdir().unwrap());
    for (file, tag) in [("a.py", "alpha"), ("b.py", "beta"), ("c.py", "gamma")] {
        write(repo.path(), file, body(tag));
    }
    let mut config = Config { default_provider: "mock".into(), ..Default::default() };
    config.review.token_budget = 600;
    config.review.max_batches = max_batches;
    let mut e = Engine::with_config(repo.path().to_path_buf(), home.path(), config).unwrap();
    let m = Arc::new(MockProvider::new(rules, "{\"findings\":[]}".into()));
    e.set_provider_override(m.clone());
    (repo, home, e, m)
}

fn rules() -> Vec<MockRule> {
    vec![finding_for("a.py", "alpha"), finding_for("b.py", "beta"), finding_for("c.py", "gamma")]
}

#[tokio::test]
async fn big_diff_is_reviewed_in_batches() {
    let (_r, _h, e, m) = setup(8, rules());
    let r = e.review(&ReviewRequest::default(), &NullSink).await.unwrap();
    assert_eq!(r.state, ReviewState::Completed, "{:?}", r.error);
    assert_eq!(m.calls(), 3, "one model call per batch");
    for req in m.requests() {
        let n = ["alpha_value_1 ", "beta_value_1 ", "gamma_value_1 "]
            .iter()
            .filter(|t| req.messages[1].content.contains(&format!("+{t}")))
            .count();
        assert_eq!(n, 1, "each batch carries exactly one file's diff");
    }
    let mut paths: Vec<&str> = r.findings.iter().map(|f| f.location.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, vec!["a.py", "b.py", "c.py"]);
    let note = r.transitions.iter().find(|t| t.state == ReviewState::Analyzing).unwrap().note.clone().unwrap();
    assert!(note.contains("3 batches"), "{note}");
    assert!(r.context.token_estimate > r.context.token_budget, "summary covers all batches");
}

#[tokio::test]
async fn batch_limit_skips_the_rest_and_says_so() {
    let (_r, _h, e, m) = setup(2, rules());
    let r = e.review(&ReviewRequest::default(), &NullSink).await.unwrap();
    assert_eq!(m.calls(), 2);
    assert_eq!(r.findings.len(), 2);
    assert!(r.context.truncated.iter().any(|t| t == "batch limit: c.py"), "{:?}", r.context.truncated);
}

#[tokio::test]
async fn a_failing_batch_fails_the_review() {
    let mut rs = rules();
    rs[1] = MockRule { kind: "*".into(), contains: Some("+beta_value_1 ".into()), text: "not json".into() };
    let (_r, _h, e, _m) = setup(8, rs);
    let r = e.review(&ReviewRequest::default(), &NullSink).await.unwrap();
    assert_eq!(r.state, ReviewState::Failed);
    assert!(r.error.as_deref().unwrap().starts_with("batch 2/3:"), "{:?}", r.error);
}
