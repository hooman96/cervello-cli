use cervello_contract::*;
use std::path::Path;

fn sample_finding() -> Finding {
    Finding {
        schema_version: FINDING_V1.into(),
        id: "abcd1234-ef567890".into(),
        fingerprint: "f".repeat(64),
        checkpoint_id: "c".repeat(64),
        review_id: "r1".into(),
        category: Category::Idempotency,
        severity: Severity::Critical,
        confidence: 0.8,
        status: FindingStatus::SuspectedDefect,
        lifecycle: Lifecycle::Open,
        location: Location { path: "payments/service.py".into(), start_line: 13, end_line: 18 },
        title: "Duplicate charge on retry".into(),
        explanation: "No idempotency check before charging.".into(),
        evidence: vec![Evidence {
            kind: EvidenceKind::ModelRationale,
            summary: "payment = self.gateway.charge(".into(),
            command: None,
            exit_code: None,
            stdout_tail: None,
            stderr_tail: None,
            ran: false,
            sandbox: None,
            ran_at: None,
        }],
        recommended_action: "Look up the idempotency key first.".into(),
        reproducible: true,
        repro_hint: Some("charge twice with one key".into()),
        model_id: "mock".into(),
        prompt_version: "review.v1".into(),
        feedback: None,
        created_at: "2026-10-15T00:00:00Z".into(),
    }
}

#[test]
fn finding_feedback_is_optional_and_round_trips() {
    let f = sample_finding();
    let json = serde_json::to_value(&f).unwrap();
    assert!(json.get("feedback").is_none(), "absent when there is no verdict");
    let mut confirmed = f.clone();
    confirmed.feedback =
        Some(Feedback { verdict: Verdict::Confirmed, reason: Some("real".into()), at: "2026-10-15T00:00:00Z".into() });
    let json = serde_json::to_value(&confirmed).unwrap();
    assert_eq!(json["feedback"]["verdict"], "confirmed");
    assert_eq!(serde_json::from_value::<Finding>(json).unwrap(), confirmed);
}

#[test]
fn finding_round_trips_json() {
    let f = sample_finding();
    let text = serde_json::to_string(&f).unwrap();
    let back: Finding = serde_json::from_str(&text).unwrap();
    assert_eq!(back, f);
}

#[test]
fn enums_serialize_snake_case() {
    let s = |v: serde_json::Value| v.as_str().unwrap().to_string();
    assert_eq!(s(serde_json::to_value(FindingStatus::VerifiedDefect).unwrap()), "verified_defect");
    assert_eq!(s(serde_json::to_value(Category::ApiContract).unwrap()), "api_contract");
    assert_eq!(s(serde_json::to_value(Strategy::B).unwrap()), "B");
    assert_eq!(s(serde_json::to_value(ReviewState::Snapshotted).unwrap()), "snapshotted");
}

#[test]
fn severity_orders_low_to_critical() {
    assert!(Severity::Low < Severity::Medium);
    assert!(Severity::Medium < Severity::High);
    assert!(Severity::High < Severity::Critical);
}

#[test]
fn sha256_hex_known_vector() {
    assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

#[test]
fn now_rfc3339_is_parseable_shape() {
    let t = now_rfc3339();
    assert!(t.contains('T') && t.ends_with('Z'), "{t}");
}

#[test]
fn committed_schemas_match_types() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schema");
    if std::env::var_os("CERVELLO_UPDATE_SCHEMA").is_some() {
        write_schemas(&dir).unwrap();
    }
    let schemas = all_schemas();
    assert_eq!(schemas.len(), 8);
    for (name, schema) in schemas {
        let want = serde_json::to_string_pretty(&schema).unwrap() + "\n";
        let got = std::fs::read_to_string(dir.join(format!("{name}.schema.json"))).unwrap_or_default();
        assert!(
            got == want,
            "schema `{name}` drifted from the Rust types; regenerate with \
             `CERVELLO_UPDATE_SCHEMA=1 cargo test -p cervello-contract` and commit verify/schema/"
        );
    }
}

#[test]
fn eval_case_and_run_round_trip() {
    let case = EvalCase {
        schema_version: EVAL_CASE_V1.into(),
        id: "payments-idempotency-001".into(),
        split: Split::Dev,
        family: "payments".into(),
        source: CaseSource::Synthetic,
        source_url: None,
        notes: None,
        truth: vec![TruthItem {
            path: "payments/service.py".into(),
            start_line: 13,
            end_line: 18,
            category: Category::Idempotency,
            description: "double charge on retry".into(),
        }],
    };
    let back: EvalCase = serde_json::from_str(&serde_json::to_string(&case).unwrap()).unwrap();
    assert_eq!(back, case);
    assert_eq!(serde_json::to_value(Split::Heldout).unwrap(), "heldout");
    assert_eq!(serde_json::to_value(CaseSource::Historical).unwrap(), "historical");
}

#[test]
fn clean_text_drops_bidi_and_zero_width_characters() {
    let evil = "if access \u{202e}nimda\u{202c} ok\u{200b}\u{200c}\u{200d}\u{200e}\u{200f}\u{202a}\u{202b}\u{202d}\u{2066}\u{2067}\u{2068}\u{2069}\u{feff}!";
    assert_eq!(cervello_contract::clean_text(evil), "if access nimda ok!");
    assert_eq!(
        cervello_contract::clean_text("caf\u{e9} \u{2014} \u{4e2d}\n"),
        "caf\u{e9} \u{2014} \u{4e2d}\n",
        "ordinary text is kept"
    );
}
