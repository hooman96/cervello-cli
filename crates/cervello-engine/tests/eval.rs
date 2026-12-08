//! Benchmark cases: load/validate `case.toml`, build a scratch repo, run a review.
use cervello_contract::*;
use cervello_engine::*;
use cervello_providers::{MockProvider, MockRule};
use cervello_testkit::{git, write};
use std::path::Path;
use std::sync::Arc;

const CASE: &str = r#"
id = "calc-sub-001"
split = "dev"
family = "calc"
source = "synthetic"
notes = "add() subtracts"

[[truth]]
path = "app.py"
start_line = 2
end_line = 2
category = "logic"
description = "add returns a - b"
"#;

fn case_dir(case_toml: &str) -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), "pre/app.py", "def add(a, b):\n    return a + b\n");
    write(d.path(), "change/app.py", "def add(a, b):\n    return a - b\n");
    write(d.path(), "case.toml", case_toml);
    d
}

#[test]
fn load_case_reads_metadata_and_truth() {
    let d = case_dir(CASE);
    let c = load_case(d.path()).unwrap();
    assert_eq!((c.id.as_str(), c.split, c.source), ("calc-sub-001", Split::Dev, CaseSource::Synthetic));
    assert_eq!(c.schema_version, EVAL_CASE_V1);
    assert_eq!(c.truth[0].category, Category::Logic);
}

#[test]
fn validate_accepts_a_good_case() {
    assert!(validate_case(case_dir(CASE).path()).is_ok());
}

#[test]
fn validate_rejects_bad_cases() {
    let cases = [
        (CASE.replace("split = \"dev\"", "split = \"test\""), "split"),
        (CASE.replace("path = \"app.py\"", "path = \"missing.py\""), "missing.py"),
        (CASE.replace("start_line = 2\nend_line = 2", "start_line = 2\nend_line = 9"), "line"),
        (CASE.replace("start_line = 2\nend_line = 2", "start_line = 0\nend_line = 1"), "line"),
        (CASE.replace("notes =", "nots ="), "nots"),
    ];
    for (toml, needle) in cases {
        let err = validate_case(case_dir(&toml).path()).unwrap_err();
        assert!(format!("{err:#}").contains(needle), "expected {needle:?} in: {err:#}");
    }
    let d = case_dir(CASE);
    std::fs::remove_dir_all(d.path().join("pre")).unwrap();
    assert!(format!("{:#}", validate_case(d.path()).unwrap_err()).contains("pre/"));
}

#[test]
fn clean_control_case_has_no_truth() {
    let toml = "id = \"clean-1\"\nsplit = \"val\"\nfamily = \"calc\"\nsource = \"synthetic\"\n";
    assert!(validate_case(case_dir(toml).path()).unwrap().truth.is_empty());
}

#[test]
fn find_cases_walks_a_suite_sorted() {
    let root = tempfile::tempdir().unwrap();
    for id in ["b-2", "a-1"] {
        write(root.path(), &format!("dev/{id}/case.toml"), CASE);
    }
    write(root.path(), "README.md", "not a case");
    let found: Vec<String> =
        find_cases(root.path()).iter().map(|p| p.strip_prefix(root.path()).unwrap().display().to_string()).collect();
    assert_eq!(found, vec!["dev/a-1", "dev/b-2"]);
}

#[test]
fn build_case_repo_commits_pre_and_overlays_change() {
    let d = case_dir(CASE);
    let repo = build_case_repo(d.path()).unwrap();
    assert_eq!(git(repo.path(), &["status", "--porcelain"]).trim(), "M app.py");
    assert!(git(repo.path(), &["show", "HEAD:app.py"]).contains("a + b"));
    assert!(std::fs::read_to_string(repo.path().join("app.py")).unwrap().contains("a - b"));
}

#[tokio::test]
async fn run_case_reviews_the_scratch_repo() {
    let d = case_dir(CASE);
    let home = tempfile::tempdir().unwrap();
    let mock = Arc::new(MockProvider::new(
        vec![MockRule {
            kind: "review.v2".into(),
            contains: None,
            text: r#"{"findings":[{"category":"logic","severity":"high","path":"app.py","start_line":2,"end_line":2,"title":"t","explanation":"e","evidence_quote":"return a - b","recommended_action":"r"}]}"#.into(),
        }],
        "{\"findings\":[]}".into(),
    ));
    let config = Config { default_provider: "mock".into(), ..Default::default() };
    let req = ReviewRequest { strategy: Some(Strategy::A), ..Default::default() };
    let r = run_case(d.path(), home.path(), config, &req, Some(mock)).await.unwrap();
    assert_eq!(r.schema_version, EVAL_RUN_V1);
    assert_eq!(r.case.id, "calc-sub-001");
    assert_eq!((r.provider.as_str(), r.strategy), ("mock", Strategy::A));
    assert_eq!(r.report.state, ReviewState::Completed);
    assert_eq!(r.report.findings.len(), 1);
    assert!(!r.started_at.is_empty());
    assert!(!Path::new(&r.report.checkpoint.repo_root).exists(), "scratch repo is removed afterwards");
}
