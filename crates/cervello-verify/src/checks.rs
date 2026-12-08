//! L1: deterministic checks (tests, linters, type checkers) run over the
//! whole checkpoint, each in its own fresh container.

use crate::{ExecResult, Limits, Sandbox, Workspace};
use cervello_contract::{Evidence, EvidenceKind};

pub trait Check: Send + Sync {
    fn name(&self) -> &str;
    fn run(&self, ws: &Workspace, sandbox: &dyn Sandbox, limits: &Limits) -> ExecResult;
}

/// A repository tool the user consented to at `cervello init`.
pub struct ToolCheck {
    pub name: String,
    pub command: Vec<String>,
}

impl Check for ToolCheck {
    fn name(&self) -> &str {
        &self.name
    }
    fn run(&self, ws: &Workspace, sandbox: &dyn Sandbox, limits: &Limits) -> ExecResult {
        sandbox.run(&self.command, ws, limits)
    }
}

/// The registry: one `ToolCheck` per consented `(name, command)`. Callers
/// pass only tools whose consent has `allowed = true`.
pub fn consented_checks(tools: impl IntoIterator<Item = (String, Vec<String>)>) -> Vec<Box<dyn Check>> {
    tools
        .into_iter()
        .filter(|(_, cmd)| !cmd.is_empty())
        .map(|(name, command)| Box::new(ToolCheck { name, command }) as Box<dyn Check>)
        .collect()
}

/// One-line result, also used in the review's transition note.
pub(crate) fn check_summary(name: &str, r: &ExecResult) -> String {
    match (r.ran, r.timed_out, r.exit_code) {
        (false, _, _) => format!("{name} did not run: {}", r.error.as_deref().unwrap_or("unknown reason")),
        (_, true, _) => format!("{name} timed out"),
        (_, _, Some(0)) => format!("{name} passed (exit 0)"),
        (_, _, Some(code @ (126 | 127))) => {
            format!("{name} is not available in the sandbox image (exit {code}); not counted as a failure")
        }
        (_, _, Some(code)) => format!("{name} failed (exit {code})"),
        (_, _, None) => format!("{name} was killed"),
    }
}

pub(crate) fn check_evidence(name: &str, r: &ExecResult) -> Evidence {
    let summary = format!("{} over the whole change; checks inform, they do not set status", check_summary(name, r));
    crate::evidence(EvidenceKind::Check, summary, r)
}
