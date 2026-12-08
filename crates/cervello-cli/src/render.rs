//! Terminal rendering. Presentation lives only here; the engine returns data.

use cervello_contract::{ExclusionReason, Finding, FindingStatus, ProviderInfo, ReviewReport, ReviewState};

struct Paint(bool);

impl Paint {
    fn wrap(&self, code: &str, s: &str) -> String {
        if self.0 { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }
    fn bold(&self, s: &str) -> String {
        self.wrap("1", s)
    }
    fn dim(&self, s: &str) -> String {
        self.wrap("2", s)
    }
    fn status(&self, s: FindingStatus) -> String {
        match s {
            FindingStatus::VerifiedDefect => self.wrap("1;31", "[VERIFIED]"),
            FindingStatus::SuspectedDefect => self.wrap("33", "[SUSPECTED]"),
            FindingStatus::VerificationGap => self.wrap("35", "[GAP]"),
        }
    }
}

/// Model-written text made safe to print (see `cervello_contract::clean_text`).
pub use cervello_contract::clean_text as clean;

fn tag<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

fn status_rank(s: FindingStatus) -> u8 {
    match s {
        FindingStatus::VerifiedDefect => 0,
        FindingStatus::SuspectedDefect => 1,
        FindingStatus::VerificationGap => 2,
    }
}

/// Verified first, then suspected, then gaps; most severe first within each.
pub fn sorted(findings: &[Finding]) -> Vec<&Finding> {
    let mut v: Vec<&Finding> = findings.iter().collect();
    v.sort_by(|a, b| status_rank(a.status).cmp(&status_rank(b.status)).then(b.severity.cmp(&a.severity)));
    v
}

fn is_local(host: &str) -> bool {
    let h = host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host);
    matches!(h, "localhost" | "[::1]" | "::1") || h.starts_with("127.")
}

fn short(s: &str) -> &str {
    &s[..s.len().min(8)]
}

fn thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn report(r: &ReviewReport, color: bool) -> String {
    let p = Paint(color);
    let cp = &r.checkpoint;
    let dest = match r.endpoint.as_deref() {
        Some(via) if via.contains(' ') => format!(" → {via}"),
        Some(host) if is_local(host) => format!(" → {host} (local)"),
        Some(host) => format!(" → {host} (remote)"),
        None => String::new(),
    };
    let mut out = format!(
        "{} {} · checkpoint {} · base {} · {} file{} · strategy {:?} · {}{dest}\n",
        p.bold("Cervello review"),
        short(&r.review_id),
        short(&cp.id),
        short(&cp.base_commit),
        cp.files.len(),
        if cp.files.len() == 1 { "" } else { "s" },
        r.strategy,
        r.model_id
    );
    if !cp.excluded.is_empty() {
        let list: Vec<String> = cp
            .excluded
            .iter()
            .map(|e| {
                let why = match e.reason {
                    ExclusionReason::Secret => "secret",
                    ExclusionReason::Binary => "binary",
                    ExclusionReason::TooLarge => "too large",
                    ExclusionReason::Symlink => "symlink",
                    ExclusionReason::Unreadable => "unreadable",
                    ExclusionReason::Ignored => "ignored",
                };
                format!("{} ({why})", e.path)
            })
            .collect();
        out.push_str(&p.dim(&format!("Excluded from review: {}\n", list.join(", "))));
    }
    out.push('\n');

    if r.state == ReviewState::Failed {
        out.push_str(
            &p.wrap("1;31", &format!("Review FAILED: {}\n", clean(r.error.as_deref().unwrap_or("unknown error")))),
        );
        out.push_str("Nothing was verified.\n");
        if r.endpoint.as_deref().is_some_and(|e| e.contains("localhost:11434")) {
            out.push_str(&p.dim(
                "No local model? Use your own API key instead: `cervello init --provider anthropic` (reads \
                 ANTHROPIC_API_KEY). `cervello models` lists every provider.\n",
            ));
        }
        return out;
    }
    if r.findings.is_empty() {
        out.push_str("No findings.\n");
    }
    for f in sorted(&r.findings) {
        out.push_str(&finding_block(f, &p));
        out.push('\n');
    }
    let n = r.findings.len();
    out.push_str(&format!(
        "{n} finding{} ({} verified, {} suspected, {} gaps) · {} ms · {} tokens",
        if n == 1 { "" } else { "s" },
        r.count(FindingStatus::VerifiedDefect),
        r.count(FindingStatus::SuspectedDefect),
        r.count(FindingStatus::VerificationGap),
        r.duration_ms,
        thousands(r.usage.prompt_tokens + r.usage.completion_tokens)
    ));
    if r.invalid_locations > 0 {
        out.push_str(&format!(" · {} dropped (invalid location)", r.invalid_locations));
    }
    out.push('\n');
    if r.count(FindingStatus::SuspectedDefect) > 0 {
        out.push_str(&p.dim("Suspected findings are model claims and have not been proven.\n"));
    }
    out
}

fn finding_block(f: &Finding, p: &Paint) -> String {
    let loc = &f.location;
    let mut out = format!(
        "{} {} · {} · {}\n  {}:{}-{}\n",
        p.status(f.status),
        tag(&f.severity),
        tag(&f.category),
        p.bold(&clean(&f.title)),
        clean(&loc.path),
        loc.start_line,
        loc.end_line
    );
    for e in &f.evidence {
        let label = if e.ran { "Evidence (executed)" } else { "Evidence (model rationale, not executed)" };
        out.push_str(&format!("  {label}: {}\n", clean(&e.summary)));
    }
    if !f.explanation.is_empty() {
        out.push_str(&format!("  Why: {}\n", clean(&f.explanation)));
    }
    if !f.recommended_action.is_empty() {
        out.push_str(&format!("  Next: {}\n", clean(&f.recommended_action)));
    }
    out
}

pub fn findings_list(findings: &[Finding], color: bool) -> String {
    let p = Paint(color);
    if findings.is_empty() {
        return "No findings.\n".into();
    }
    let mut out = String::new();
    for f in sorted(findings) {
        let loc = &f.location;
        let lifecycle = match tag(&f.lifecycle).as_str() {
            "open" => String::new(),
            other => format!(" [{other}]"),
        };
        out.push_str(&format!(
            "{}  {} {:<8} {}:{}-{}  {}{}\n",
            clean(&f.id),
            p.status(f.status),
            tag(&f.severity),
            clean(&loc.path),
            loc.start_line,
            loc.end_line,
            clean(&f.title),
            lifecycle
        ));
    }
    out
}

pub fn finding_detail(f: &Finding, color: bool) -> String {
    let mut out = format!("{}  ({})\n{}", clean(&f.id), tag(&f.lifecycle), finding_block(f, &Paint(color)));
    if let Some(fb) = &f.feedback {
        let why = fb.reason.as_deref().map(|r| format!(" ({})", clean(r))).unwrap_or_default();
        out.push_str(&format!("  Verdict: {}{why} · {}\n", tag(&fb.verdict), fb.at));
    }
    out
}

pub fn providers(infos: &[ProviderInfo]) -> String {
    let mut out = String::new();
    for i in infos {
        let reach = match i.reachable {
            Some(true) => format!("reachable ({} ms)", i.latency_ms.unwrap_or(0)),
            Some(false) => "UNREACHABLE".into(),
            None => String::new(),
        };
        let key = match (&i.key_env, i.key_set) {
            (Some(env), Some(true)) => format!("{env} ✓"),
            (Some(env), _) => format!("{env} ✗"),
            _ => "-".into(),
        };
        let model = match (i.kind.as_str(), i.model.is_empty()) {
            ("mock", _) => "mock",
            ("claude_cli" | "codex_cli", true) => "(CLI default)",
            (_, true) => "(choose: --model)",
            _ => i.model.as_str(),
        };
        out.push_str(&format!(
            "{:<11} {:<14} {:<20} {:<22} {:<55} {}{}\n",
            i.name,
            i.kind,
            model,
            key,
            i.base_url.as_deref().unwrap_or("-"),
            reach,
            i.detail.as_ref().map(|d| format!(" — {d}")).unwrap_or_default()
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cervello_contract::*;

    fn finding(status: FindingStatus, severity: Severity, title: &str) -> Finding {
        Finding {
            schema_version: FINDING_V1.into(),
            id: format!("id-{title}"),
            fingerprint: "f".into(),
            checkpoint_id: "c".into(),
            review_id: "r".into(),
            category: Category::Idempotency,
            severity,
            confidence: 0.5,
            status,
            lifecycle: Lifecycle::Open,
            location: Location { path: "p.py".into(), start_line: 3, end_line: 4 },
            title: title.into(),
            explanation: "why".into(),
            evidence: vec![],
            recommended_action: "next".into(),
            reproducible: false,
            repro_hint: None,
            model_id: "m".into(),
            prompt_version: "review.v1".into(),
            feedback: None,
            created_at: "t".into(),
        }
    }

    #[test]
    fn sorts_verified_first_then_severity() {
        let fs = vec![
            finding(FindingStatus::SuspectedDefect, Severity::Low, "a"),
            finding(FindingStatus::VerifiedDefect, Severity::Low, "b"),
            finding(FindingStatus::SuspectedDefect, Severity::Critical, "c"),
        ];
        let titles: Vec<&str> = sorted(&fs).iter().map(|f| f.title.as_str()).collect();
        assert_eq!(titles, vec!["b", "c", "a"]);
    }

    #[test]
    fn plain_output_has_no_ansi() {
        let text = findings_list(&[finding(FindingStatus::VerificationGap, Severity::High, "t")], false);
        assert!(!text.contains('\x1b'));
        assert!(text.contains("[GAP] high"));
        assert!(text.contains("p.py:3-4  t"));
    }

    #[test]
    fn header_pluralizes_files() {
        let cp = Checkpoint {
            schema_version: CHECKPOINT_V1.into(),
            id: "c".repeat(64),
            repo_root: "/r".into(),
            head_commit: "h".repeat(40),
            base_commit: "b".repeat(40),
            base_ref: None,
            files: vec![ChangedFile {
                path: "a.py".into(),
                status: FileStatus::Added,
                content_sha256: None,
                size_bytes: 1,
            }],
            excluded: vec![],
            diff: String::new(),
            created_at: "t".into(),
        };
        let r = ReviewReport {
            schema_version: REVIEW_REPORT_V1.into(),
            review_id: "r".repeat(32),
            checkpoint: cp,
            strategy: Strategy::B,
            provider: "mock".into(),
            model_id: "mock".into(),
            endpoint: None,
            prompt_version: "review.v1".into(),
            prompt_sha256: String::new(),
            config_hash: String::new(),
            state: ReviewState::Completed,
            transitions: vec![],
            findings: vec![],
            context: ContextSummary::default(),
            usage: Usage::default(),
            cost_usd: 0.0,
            duration_ms: 1,
            invalid_locations: 0,
            error: None,
        };
        let text = report(&r, false);
        assert!(text.contains(" · 1 file · "), "{text}");
        assert!(text.contains("No findings."));
        assert!(!text.contains('→'), "mock reviews send nothing anywhere");
        let mut remote = r.clone();
        remote.endpoint = Some("api.anthropic.com".into());
        assert!(report(&remote, false).contains("· mock → api.anthropic.com (remote)\n"));
        let mut local = r;
        local.endpoint = Some("localhost:11434".into());
        assert!(report(&local, false).contains("→ localhost:11434 (local)"));
        let mut sub = local.clone();
        sub.endpoint = Some("claude CLI · your subscription".into());
        assert!(report(&sub, false).contains("→ claude CLI · your subscription\n"));
    }

    #[test]
    fn providers_table_mock_needs_no_model() {
        let info = ProviderInfo {
            name: "mock".into(),
            kind: "mock".into(),
            model: String::new(),
            base_url: None,
            key_env: None,
            key_set: None,
            reachable: None,
            latency_ms: None,
            detail: None,
        };
        let text = providers(std::slice::from_ref(&info));
        assert!(!text.contains("choose"), "{text}");
        let cli = ProviderInfo { name: "claude-sub".into(), kind: "claude_cli".into(), ..info };
        let text = providers(&[cli]);
        assert!(text.contains("(CLI default)") && !text.contains("choose"), "{text}");
    }

    #[test]
    fn model_text_cannot_drive_the_terminal() {
        let evil = "a\x1b[2J\x1b]8;;http://x\x07link\x1b]0;title\x1b\\b\u{9b}31mc\x07\x08\rd\te\nf";
        assert_eq!(clean(evil), "alinkbcd\te\nf");
        let mut f = finding(FindingStatus::SuspectedDefect, Severity::High, "t\x1b[31mred");
        f.explanation = "why\x1b]52;c;cGF3bmVk\x07".into();
        f.recommended_action = "next\x1b[1A".into();
        f.evidence = vec![Evidence {
            kind: EvidenceKind::ModelRationale,
            ran: false,
            summary: "ev\x1b[0m".into(),
            command: None,
            exit_code: None,
            stdout_tail: None,
            stderr_tail: None,
            sandbox: None,
            ran_at: None,
        }];
        for text in [finding_detail(&f, false), findings_list(std::slice::from_ref(&f), false)] {
            assert!(!text.contains('\x1b') && !text.contains('\x07'), "{text:?}");
        }
        let detail = finding_detail(&f, false);
        assert!(detail.contains("tred") && detail.contains("Why: why\n") && detail.contains(": ev\n"), "{detail}");
    }

    #[test]
    fn thousands_separator() {
        assert_eq!(thousands(1234567), "1,234,567");
        assert_eq!(thousands(12), "12");
    }
}
