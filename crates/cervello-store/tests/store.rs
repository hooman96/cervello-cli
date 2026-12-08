use cervello_contract::*;
use cervello_store::{FindingQuery, SqliteStore, Store};

fn checkpoint(id: &str) -> Checkpoint {
    Checkpoint {
        schema_version: CHECKPOINT_V1.into(),
        id: id.into(),
        repo_root: "/repo".into(),
        head_commit: "h".into(),
        base_commit: "h".into(),
        base_ref: None,
        files: vec![],
        excluded: vec![],
        diff: String::new(),
        created_at: "2026-10-15T00:00:00Z".into(),
    }
}

fn finding(id: &str, review_id: &str, created_at: &str) -> Finding {
    Finding {
        schema_version: FINDING_V1.into(),
        id: id.into(),
        fingerprint: format!("fp-{id}"),
        checkpoint_id: "cp1".into(),
        review_id: review_id.into(),
        category: Category::Logic,
        severity: Severity::High,
        confidence: 0.5,
        status: FindingStatus::SuspectedDefect,
        lifecycle: Lifecycle::Open,
        location: Location { path: "app.py".into(), start_line: 1, end_line: 2 },
        title: "t".into(),
        explanation: "e".into(),
        evidence: vec![],
        recommended_action: "a".into(),
        reproducible: false,
        repro_hint: None,
        model_id: "mock".into(),
        prompt_version: "review.v1".into(),
        feedback: None,
        created_at: created_at.into(),
    }
}

fn report(review_id: &str, cp: &str, findings: Vec<Finding>) -> ReviewReport {
    ReviewReport {
        schema_version: REVIEW_REPORT_V1.into(),
        review_id: review_id.into(),
        checkpoint: checkpoint(cp),
        strategy: Strategy::B,
        provider: "mock".into(),
        model_id: "mock".into(),
        endpoint: None,
        prompt_version: "review.v1".into(),
        prompt_sha256: "p".into(),
        config_hash: "c".into(),
        state: ReviewState::Completed,
        transitions: vec![],
        findings,
        context: ContextSummary::default(),
        usage: Usage { prompt_tokens: 10, completion_tokens: 2 },
        cost_usd: 0.0,
        duration_ms: 5,
        invalid_locations: 0,
        error: None,
    }
}

#[test]
fn round_trip_report() {
    let s = SqliteStore::open_in_memory().unwrap();
    let r = report("r1", "cp1", vec![finding("f1", "r1", "2026-10-15T00:00:01Z")]);
    s.save_report(&r).unwrap();
    assert_eq!(s.get_report("r1").unwrap().unwrap(), r);
    assert!(s.get_report("missing").unwrap().is_none());
    assert_eq!(s.get_finding("f1").unwrap().unwrap().id, "f1");
}

#[test]
fn checkpoint_deduped_across_reviews() {
    let s = SqliteStore::open_in_memory().unwrap();
    s.save_report(&report("r1", "cp1", vec![])).unwrap();
    s.save_report(&report("r2", "cp1", vec![])).unwrap();
    assert_eq!(s.checkpoint_count().unwrap(), 1);
    assert!(s.get_report("r2").unwrap().is_some());
}

#[test]
fn list_newest_first_and_filters_repo() {
    let s = SqliteStore::open_in_memory().unwrap();
    s.save_report(&report(
        "r1",
        "cp1",
        vec![finding("old", "r1", "2026-10-15T00:00:01Z"), finding("new", "r1", "2026-10-15T00:00:09Z")],
    ))
    .unwrap();
    let ids: Vec<String> = s.list_findings(&FindingQuery::default()).unwrap().into_iter().map(|f| f.id).collect();
    assert_eq!(ids, vec!["new", "old"]);
    let other = FindingQuery { repo_root: Some("/elsewhere".into()), ..Default::default() };
    assert!(s.list_findings(&other).unwrap().is_empty());
}

#[test]
fn list_excludes_dismissed_unless_all() {
    let s = SqliteStore::open_in_memory().unwrap();
    s.save_report(&report("r1", "cp1", vec![finding("f1", "r1", "2026-10-15T00:00:01Z")])).unwrap();
    assert!(s.dismiss_finding("f1", Some("false positive")).unwrap());
    assert!(s.list_findings(&FindingQuery::default()).unwrap().is_empty());
    let all = s.list_findings(&FindingQuery { include_inactive: true, ..Default::default() }).unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].lifecycle, Lifecycle::Dismissed);
}

#[test]
fn dismiss_records_feedback_and_unknown_is_false() {
    let s = SqliteStore::open_in_memory().unwrap();
    s.save_report(&report("r1", "cp1", vec![finding("f1", "r1", "2026-10-15T00:00:01Z")])).unwrap();
    s.dismiss_finding("f1", Some("not a bug")).unwrap();
    assert_eq!(s.feedback_for("f1").unwrap(), vec![("dismissed".to_string(), Some("not a bug".to_string()))]);
    assert!(!s.dismiss_finding("nope", None).unwrap());
}

#[test]
fn confirm_records_verdict_keeps_lifecycle_and_latest_verdict_is_shown() {
    let s = SqliteStore::open_in_memory().unwrap();
    s.save_report(&report("r1", "cp1", vec![finding("f1", "r1", "2026-10-15T00:00:01Z")])).unwrap();
    assert!(s.get_finding("f1").unwrap().unwrap().feedback.is_none());
    assert!(s.confirm_finding("f1", Some("real bug")).unwrap());
    let f = s.get_finding("f1").unwrap().unwrap();
    assert_eq!(f.lifecycle, Lifecycle::Open, "confirming does not change the lifecycle");
    let fb = f.feedback.unwrap();
    assert_eq!((fb.verdict, fb.reason.as_deref()), (Verdict::Confirmed, Some("real bug")));
    assert_eq!(s.list_findings(&FindingQuery::default()).unwrap().len(), 1);
    assert_eq!(s.feedback_for("f1").unwrap(), vec![("confirmed".to_string(), Some("real bug".to_string()))]);
    s.dismiss_finding("f1", None).unwrap();
    let fb = s.get_finding("f1").unwrap().unwrap().feedback.unwrap();
    assert_eq!((fb.verdict, fb.reason), (Verdict::Dismissed, None), "the latest verdict wins");
    assert!(!s.confirm_finding("nope", None).unwrap());
}

#[test]
fn migrations_idempotent_on_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cervello.db");
    {
        let s = SqliteStore::open(&path).unwrap();
        s.save_report(&report("r1", "cp1", vec![])).unwrap();
    }
    let s = SqliteStore::open(&path).unwrap();
    assert!(s.get_report("r1").unwrap().is_some());
}

#[test]
fn repo_scoped_lookups_and_verdicts_ignore_other_repos() {
    let s = SqliteStore::open_in_memory().unwrap();
    s.save_report(&report("r1", "cp1", vec![finding("f1", "r1", "2026-10-15T00:00:01Z")])).unwrap();
    assert_eq!(s.get_repo_finding("/repo", "f1").unwrap().unwrap().id, "f1");
    assert!(s.get_repo_finding("/other", "f1").unwrap().is_none());
    assert!(!s.dismiss_repo_finding("/other", "f1", None, cervello_store::FeedbackSource::HumanCli).unwrap());
    assert!(!s.confirm_repo_finding("/other", "f1", None, cervello_store::FeedbackSource::HumanCli).unwrap());
    let f = s.get_finding("f1").unwrap().unwrap();
    assert_eq!(f.lifecycle, Lifecycle::Open);
    assert!(f.feedback.is_none(), "another repo's verdict left no trace");
    assert!(s.dismiss_repo_finding("/repo", "f1", Some("nope"), cervello_store::FeedbackSource::HumanCli).unwrap());
    assert_eq!(s.get_repo_finding("/repo", "f1").unwrap().unwrap().lifecycle, Lifecycle::Dismissed);
    assert!(s.confirm_repo_finding("/repo", "f1", None, cervello_store::FeedbackSource::HumanCli).unwrap());
}

#[test]
fn interactions_are_recorded_in_order_per_finding() {
    use cervello_store::{Interaction, InteractionAction};
    let s = SqliteStore::open_in_memory().unwrap();
    for (finding, action) in
        [("f1", InteractionAction::Shown), ("f2", InteractionAction::Shown), ("f1", InteractionAction::Dismissed)]
    {
        s.record_interaction(&Interaction::new("mcp", "/repo", finding, action, serde_json::json!({"title": "t"})))
            .unwrap();
    }
    let got = s.interactions_for("/repo", "f1").unwrap();
    assert_eq!(
        got.iter().map(|i| i.action).collect::<Vec<_>>(),
        [InteractionAction::Shown, InteractionAction::Dismissed]
    );
    assert_eq!(got[0].client, "mcp");
    assert_eq!(got[0].detail_json, r#"{"title":"t"}"#);
    assert!(s.interactions_for("/other", "f1").unwrap().is_empty());
}

#[test]
fn interactions_migration_applies_to_an_existing_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cervello.db");
    {
        // A store created before interactions existed (schema version 1).
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(include_str!("../migrations/001_init.sql")).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }
    let s = SqliteStore::open(&path).unwrap();
    s.save_report(&report("r1", "cp1", vec![finding("f1", "r1", "2026-10-15T00:00:01Z")])).unwrap();
    s.record_interaction(&cervello_store::Interaction::new(
        "claude-hook",
        "/repo",
        "f1",
        cervello_store::InteractionAction::Shown,
        serde_json::json!({}),
    ))
    .unwrap();
    assert_eq!(s.interactions_for("/repo", "f1").unwrap().len(), 1);
}

/// Each verdict records who gave it; rows from before the column existed read as human.
#[test]
fn feedback_records_its_source() {
    use cervello_store::FeedbackSource;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cervello.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(include_str!("../migrations/001_init.sql")).unwrap();
        // An old verdict row; its finding is saved after the upgrade below.
        conn.pragma_update(None, "foreign_keys", "OFF").unwrap();
        conn.execute(
            "INSERT INTO feedback (finding_id, verdict, reason, created_at) VALUES ('f1', 'confirmed', NULL, 't')",
            [],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
    }
    let s = SqliteStore::open(&path).unwrap();
    s.save_report(&report("r1", "cp1", vec![finding("f1", "r1", "2026-10-15T00:00:01Z")])).unwrap();
    assert!(s.dismiss_repo_finding("/repo", "f1", None, FeedbackSource::McpAgent).unwrap());
    assert!(s.dismiss_finding("f1", None).unwrap());
    let sources: Vec<String> = s.feedback_rows("f1").unwrap().into_iter().map(|r| r.2).collect();
    assert_eq!(sources, ["human-cli", "mcp-agent", "human-cli"]);
}
