use cervello_contract::{
    Category, Evidence, EvidenceKind, FINDING_V1, Finding, FindingStatus, Lifecycle, now_rfc3339, sha256_hex,
};
use cervello_review::{ProposedFinding, REVIEW_PROMPT_VERSION};
use std::collections::HashSet;

/// Stable identity of a defect across checkpoints: path, category and the
/// cited code with whitespace, blank lines and comment-only lines removed.
pub fn fingerprint(path: &str, category: Category, code: &str) -> String {
    let normalized: Vec<&str> =
        code.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("//")).collect();
    sha256_hex(format!("{path}\0{}\0{}", category.as_str(), normalized.join("\n")).as_bytes())
}

pub(crate) struct FindingCtx<'a> {
    pub review_id: &'a str,
    pub checkpoint_id: &'a str,
    pub model_id: &'a str,
}

/// Turn reviewer proposals into contract findings. Every one is a suspected
/// defect backed only by the model's rationale (nothing was executed).
pub(crate) fn to_findings(
    proposed: Vec<ProposedFinding>,
    ctx: &FindingCtx<'_>,
    read: &dyn Fn(&str) -> Option<String>,
) -> Vec<Finding> {
    let now = now_rfc3339();
    let mut seen = HashSet::new();
    let mut seen_claims = HashSet::new();
    proposed
        .into_iter()
        .filter_map(|p| {
            let loc = &p.location;
            let code = read(&loc.path)
                .map(|text| {
                    text.lines()
                        .skip(loc.start_line as usize - 1)
                        .take((loc.end_line - loc.start_line + 1) as usize)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default();
            let fp = fingerprint(&loc.path, p.category, &code);
            if !seen.insert(fp.clone()) {
                return None;
            }
            // The same quoted code is one claim, whatever category or lines the model gave it.
            let quote = p.evidence_quote.split_whitespace().collect::<Vec<_>>().join(" ");
            if !quote.is_empty() && !seen_claims.insert((loc.path.clone(), quote)) {
                return None;
            }
            let summary = if p.evidence_quote.trim().is_empty() {
                "model rationale only; nothing was executed".to_string()
            } else {
                p.evidence_quote.clone()
            };
            Some(Finding {
                schema_version: FINDING_V1.into(),
                id: format!("{}-{}", &ctx.review_id[..8], &fp[..8]),
                fingerprint: fp,
                checkpoint_id: ctx.checkpoint_id.into(),
                review_id: ctx.review_id.into(),
                category: p.category,
                severity: p.severity,
                confidence: p.confidence,
                status: FindingStatus::SuspectedDefect,
                lifecycle: Lifecycle::Open,
                location: p.location,
                title: p.title,
                explanation: p.explanation,
                evidence: vec![Evidence {
                    kind: EvidenceKind::ModelRationale,
                    summary,
                    command: None,
                    exit_code: None,
                    stdout_tail: None,
                    stderr_tail: None,
                    ran: false,
                    sandbox: None,
                    ran_at: None,
                }],
                recommended_action: p.recommended_action,
                reproducible: p.reproducible,
                repro_hint: p.repro_hint,
                model_id: ctx.model_id.into(),
                prompt_version: REVIEW_PROMPT_VERSION.into(),
                feedback: None,
                created_at: now.clone(),
            })
        })
        .collect()
}
