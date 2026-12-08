//! L3: a generated reproduction test. The reviewer model writes a stdlib
//! `unittest` that should fail if the defect is real; it runs only in a fresh
//! container, and its output is never sent back to a model. The prompt is
//! built from the pristine in-memory checkpoint, never from anything a
//! sandboxed run produced.

use crate::classify::{Outcome, assess};
use crate::{ExecResult, Limits, Sandbox, Workspace, classify, evidence};
use async_trait::async_trait;
use cervello_contract::{Evidence, EvidenceKind, Finding, FindingStatus, Severity, Usage, fence_tag, sha256_hex};
use cervello_providers::{CompletionRequest, Message, ModelProvider};
use std::sync::atomic::{AtomicUsize, Ordering};

pub const REPRO_PROMPT_VERSION: &str = "repro.v2";
const REPRO_PROMPT: &str = include_str!("prompts/repro.v2.md");
/// Repository text sent with a repro request (cited file first, then its siblings).
const MAX_CONTEXT_CHARS: usize = 40_000;
const MAX_LISTED_FILES: usize = 300;

#[derive(Debug, Clone, Copy)]
pub struct ReproParams {
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub seed: Option<u64>,
}

/// The result of trying to produce executable evidence for one finding.
#[derive(Debug, Clone)]
pub struct Attempt {
    pub status: FindingStatus,
    pub evidence: Evidence,
    pub usage: Usage,
}

#[async_trait]
pub trait EvidenceStrategy: Send + Sync {
    fn name(&self) -> &str;
    fn applies(&self, finding: &Finding) -> bool;
    async fn attempt(&self, finding: &Finding, ws: &Workspace, sandbox: &dyn Sandbox, limits: &Limits) -> Attempt;
}

pub struct ReproStrategy<'a> {
    provider: &'a dyn ModelProvider,
    params: ReproParams,
    seq: AtomicUsize,
}

impl<'a> ReproStrategy<'a> {
    pub fn new(provider: &'a dyn ModelProvider, params: ReproParams) -> Self {
        Self { provider, params, seq: AtomicUsize::new(0) }
    }
}

fn gap(sandbox: &str, summary: String) -> Attempt {
    let r = ExecResult::not_run(&[], sandbox, &summary);
    let mut e = evidence(EvidenceKind::Test, summary, &r);
    e.command = None;
    Attempt { status: FindingStatus::VerificationGap, evidence: e, usage: Usage::default() }
}

fn strip_think(text: &str) -> String {
    let mut out = text.to_string();
    while let (Some(s), Some(e)) = (out.find("<think>"), out.find("</think>")) {
        if e < s {
            break;
        }
        out.replace_range(s..e + "</think>".len(), "");
    }
    out
}

/// The test file from model output: the first fenced block, or the whole
/// reply if it is bare code. `None` unless it is a `unittest` file.
pub fn extract_test(text: &str) -> Option<String> {
    let text = strip_think(text);
    let code = match text.find("```") {
        Some(open) => {
            let body = &text[open + 3..];
            let body = &body[body.find('\n')? + 1..];
            body[..body.find("```").unwrap_or(body.len())].to_string()
        }
        None => {
            let t = text.trim_start();
            if !(t.starts_with("import ") || t.starts_with("from ")) {
                return None;
            }
            t.to_string()
        }
    };
    (code.contains("import unittest") || code.contains("from unittest")).then_some(code)
}

fn python_files(ws: &Workspace) -> Vec<String> {
    ws.paths()
        .filter(|p| p.ends_with(".py") && !p.split('/').any(|c| c.starts_with('.')))
        .take(MAX_LISTED_FILES)
        .map(str::to_string)
        .collect()
}

/// Repository content for the prompt, read from the workspace (the checkpoint
/// with secrets already left out): the cited file, then same-directory files.
fn context(ws: &Workspace, cited: &str) -> String {
    let files = python_files(ws);
    let dir = cited.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    let siblings =
        files.iter().filter(|p| p.as_str() != cited && p.rsplit_once('/').map(|(d, _)| d).unwrap_or("") == dir);
    let mut out = format!("Python files: {}\n", files.join(", "));
    for (i, path) in std::iter::once(&cited.to_string()).chain(siblings).enumerate() {
        let Some(text) = ws.read(path) else { continue };
        let label = if i == 0 { " (cited)" } else { "" };
        let block = format!("=== {path}{label} ===\n{text}\n");
        if out.len() + block.len() > MAX_CONTEXT_CHARS {
            break;
        }
        out.push_str(&block);
    }
    out
}

fn finding_text(f: &Finding) -> String {
    format!(
        "path: {}\nlines: {}-{}\ncategory: {}\nseverity: {:?}\ntitle: {}\nexplanation: {}\nrepro_hint: {}\n",
        f.location.path,
        f.location.start_line,
        f.location.end_line,
        f.category.as_str(),
        f.severity,
        f.title,
        f.explanation,
        f.repro_hint.as_deref().unwrap_or("-")
    )
}

#[async_trait]
impl EvidenceStrategy for ReproStrategy<'_> {
    fn name(&self) -> &str {
        "generated-repro-test"
    }

    fn applies(&self, f: &Finding) -> bool {
        f.reproducible && f.severity >= Severity::Medium
    }

    async fn attempt(&self, f: &Finding, ws: &Workspace, sandbox: &dyn Sandbox, limits: &Limits) -> Attempt {
        let path = &f.location.path;
        if !path.ends_with(".py") {
            return gap(sandbox.name(), format!("repro tests support Python only; {path} was not tested"));
        }
        // Before any tokens are spent: is there anywhere to run the test?
        if let Err(why) = sandbox.ready() {
            return gap(sandbox.name(), format!("repro not run: {why}"));
        }
        let (repo, claim) = (context(ws, path), finding_text(f));
        // Per-request tags derived from everything fenced, as in the review prompt.
        let all = format!("{repo}\0{claim}");
        let (repo_tag, finding_tag) = (fence_tag("repository", &all), fence_tag("finding", &all));
        let req = CompletionRequest {
            kind: REPRO_PROMPT_VERSION.into(),
            messages: vec![
                Message::system(
                    REPRO_PROMPT.replace("{{REPO_FENCE}}", &repo_tag).replace("{{FINDING_FENCE}}", &finding_tag),
                ),
                Message::user(format!(
                    "<{repo_tag}>\n{repo}</{repo_tag}>\n\n<{finding_tag}>\n{claim}</{finding_tag}>\n\nWrite the test."
                )),
            ],
            json: false,
            max_tokens: self.params.max_tokens,
            temperature: self.params.temperature,
            seed: self.params.seed,
        };
        let completion = match self.provider.complete(&req).await {
            Ok(c) => c,
            Err(e) => return gap(sandbox.name(), format!("could not generate a repro test: {e}")),
        };
        let usage = Usage { prompt_tokens: completion.prompt_tokens, completion_tokens: completion.completion_tokens };
        let Some(test) = extract_test(&completion.text) else {
            return Attempt { usage, ..gap(sandbox.name(), "the model returned no unittest file".into()) };
        };
        let module = format!("test_cervello_repro_{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1);
        let run_ws = match ws.with_file(&format!("{module}.py"), &test) {
            Ok(w) => w,
            Err(e) => return Attempt { usage, ..gap(sandbox.name(), format!("could not add the repro test: {e}")) },
        };
        let cmd: Vec<String> = ["python3", "-m", "unittest", "-v", &module].iter().map(|s| s.to_string()).collect();
        let result = sandbox.run(&cmd, &run_ws, limits);
        let status = classify(std::slice::from_ref(&result));
        let sha = &sha256_hex(test.as_bytes())[..12];
        let summary = match assess(&result) {
            Outcome::Reproduced(line) => {
                format!("repro test ran in {} and failed by assertion: {line} (test sha256 {sha})", result.sandbox)
            }
            Outcome::Passed => format!("repro passed; the defect was not reproduced (test sha256 {sha})"),
            Outcome::CouldNotRun(why) => format!("repro could not run: {why} (test sha256 {sha})"),
        };
        Attempt { status, evidence: evidence(EvidenceKind::Test, summary, &result), usage }
    }
}
