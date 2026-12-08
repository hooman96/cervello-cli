//! Executable verification. Runs L1 checks and L3 generated repro tests
//! in disposable Docker containers that receive an in-memory copy of the
//! checkpoint, and turns what actually ran into evidence and a status.
//! Seams: `Sandbox`, `Check`, `EvidenceStrategy`.

mod checks;
mod classify;
mod repro;
mod sandbox;
mod workspace;

use cervello_contract::{Checkpoint, Evidence, EvidenceKind, Finding, FindingStatus, Usage};
use cervello_git::{BlobStore, Git};
use std::collections::HashSet;

pub use checks::{Check, ToolCheck, consented_checks};
pub use classify::{Outcome, assess, classify};
pub use repro::{Attempt, EvidenceStrategy, REPRO_PROMPT_VERSION, ReproParams, ReproStrategy, extract_test};
pub use sandbox::{
    CLEARED_PROXY_ENV, CONTAINER_ENV, CONTAINER_USER, DEFAULT_IMAGE, DockerConfig, DockerSandbox, Limits, MAX_CAPTURE,
    MAX_CONCURRENT_CONTAINERS, MAX_CPUS, MAX_MEMORY_BYTES, MAX_PIDS, MAX_WALL, NoSandbox, Sandbox, WORKDIR,
    check_image_name, check_pinned, docker_run_args, pick_digest, resolve_docker_bin, sandbox_for,
};
pub use workspace::{MAX_WORKSPACE_BYTES, Workspace, materialize, tar_listing};

/// Default cap on generated repro tests per review.
pub const MAX_REPRO_ATTEMPTS: usize = 3;
/// Characters of stdout/stderr kept on evidence.
const EVIDENCE_TAIL_CHARS: usize = 2000;

/// What a sandbox run did. `ran` is false when nothing was started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub command: Vec<String>,
    pub sandbox: String,
    pub ran: bool,
    /// `None` when it did not run, timed out or was killed.
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub ran_at: Option<String>,
    pub duration_ms: u64,
    /// Why it did not run or did not finish.
    pub error: Option<String>,
    /// The container image, pinned by digest, when one was used.
    pub image: Option<String>,
}

impl ExecResult {
    pub fn not_run(command: &[String], sandbox: &str, reason: &str) -> Self {
        Self {
            command: command.to_vec(),
            sandbox: sandbox.into(),
            ran: false,
            exit_code: None,
            timed_out: false,
            stdout: String::new(),
            stderr: String::new(),
            ran_at: None,
            duration_ms: 0,
            error: Some(cervello_contract::clean_text(reason)),
            image: None,
        }
    }
}

fn tail(s: &str) -> Option<String> {
    let n = s.chars().count();
    (n > 0).then(|| s.chars().skip(n.saturating_sub(EVIDENCE_TAIL_CHARS)).collect())
}

/// Evidence from a run. Everything sandbox-derived is sanitized (control,
/// ANSI and OSC sequences stripped) before it is stored.
pub(crate) fn evidence(kind: EvidenceKind, summary: String, r: &ExecResult) -> Evidence {
    let mut summary = cervello_contract::clean_text(&summary);
    if let Some(image) = &r.image {
        summary.push_str(&format!(" [image {image}]"));
    }
    let tail = |s: &str| tail(&cervello_contract::clean_text(s));
    Evidence {
        kind,
        summary,
        command: (!r.command.is_empty()).then(|| r.command.join(" ")),
        exit_code: r.exit_code,
        stdout_tail: tail(&r.stdout),
        stderr_tail: tail(&r.stderr),
        ran: r.ran,
        sandbox: Some(r.sandbox.clone()),
        ran_at: r.ran_at.clone(),
    }
}

pub struct VerifyRequest<'a> {
    pub git: &'a Git,
    pub blobs: &'a BlobStore,
    pub checkpoint: &'a Checkpoint,
    /// L1 checks (only consented tools); empty for none.
    pub checks: Vec<Box<dyn Check>>,
    /// L3 strategy; `None` runs L1 only (strategy C).
    pub repro: Option<&'a dyn EvidenceStrategy>,
    pub sandbox: &'a dyn Sandbox,
    pub limits: Limits,
    pub max_repro: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct VerifyOutcome {
    /// One line for the review's transition log.
    pub note: String,
    /// Model tokens spent writing repro tests.
    pub usage: Usage,
}

/// Run L1 checks and (if given) L3 repros, attaching evidence to `findings`
/// and setting the status of each finding a repro was attempted for.
///
/// L1 evidence goes on every finding located in a changed file: the contract
/// has no report-level evidence slot, and a check over the whole workspace
/// speaks to the change, not to one line. Checks never change a status.
pub async fn verify(req: VerifyRequest<'_>, findings: &mut [Finding]) -> VerifyOutcome {
    let mut out = VerifyOutcome::default();
    let mut notes = Vec::new();
    let mut candidates: Vec<usize> = match req.repro {
        Some(s) => (0..findings.len()).filter(|&i| s.applies(&findings[i])).collect(),
        None => vec![],
    };
    candidates.sort_by_key(|&i| std::cmp::Reverse(findings[i].severity));
    if req.checks.is_empty() {
        notes.push("L1: no consented checks".to_string());
    }
    if req.checks.is_empty() && candidates.is_empty() {
        if req.repro.is_some() {
            notes.push("L3: no reproducible finding of medium+ severity".into());
        }
        out.note = notes.join("; ");
        return out;
    }
    let ws = match materialize(req.git, req.blobs, req.checkpoint) {
        Ok(ws) => ws,
        Err(e) => {
            let why = format!("workspace could not be materialized: {e:#}");
            for &i in &candidates {
                let r = ExecResult::not_run(&[], req.sandbox.name(), &why);
                findings[i].evidence.push(evidence(EvidenceKind::Test, format!("repro not run: {why}"), &r));
                findings[i].status = FindingStatus::VerificationGap;
            }
            notes.push(why);
            out.note = notes.join("; ");
            return out;
        }
    };

    if !req.checks.is_empty() {
        let changed: HashSet<&str> = req.checkpoint.files.iter().map(|f| f.path.as_str()).collect();
        let mut parts = Vec::new();
        for c in &req.checks {
            let r = c.run(&ws, req.sandbox, &req.limits);
            parts.push(checks::check_summary(c.name(), &r));
            let e = checks::check_evidence(c.name(), &r);
            for f in findings.iter_mut().filter(|f| changed.contains(f.location.path.as_str())) {
                f.evidence.push(e.clone());
            }
        }
        notes.push(format!("L1 in {}: {}", req.sandbox.name(), parts.join("; ")));
    }

    if let Some(strategy) = req.repro {
        let take = candidates.len().min(req.max_repro);
        let (mut verified, mut passed, mut gaps) = (0, 0, 0);
        for &i in &candidates[..take] {
            let a = strategy.attempt(&findings[i], &ws, req.sandbox, &req.limits).await;
            out.usage.add(a.usage);
            match a.status {
                FindingStatus::VerifiedDefect => verified += 1,
                FindingStatus::SuspectedDefect => passed += 1,
                FindingStatus::VerificationGap => gaps += 1,
            }
            findings[i].status = a.status;
            findings[i].evidence.push(a.evidence);
        }
        let mut note = format!("L3 in {}: {verified} verified, {passed} repro passed, {gaps} gap", req.sandbox.name());
        if candidates.len() > take {
            note.push_str(&format!(", {} over the cap of {}", candidates.len() - take, req.max_repro));
        }
        notes.push(note);
    }
    out.note = notes.join("; ");
    out
}
