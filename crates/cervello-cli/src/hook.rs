//! `cervello hook claude-stop`: Claude Code's Stop hook. It fails open:
//! every error, timeout or unexpected input allows the stop (exit 0, empty
//! stdout) with one line on stderr, so a broken reviewer never traps a
//! session. stdout carries only the hook's JSON answer.

use cervello_contract::clean_text;
use cervello_contract::{Finding, FindingStatus, Lifecycle, ReviewRequest, ReviewState, Severity};
use cervello_engine::{Engine, HookMode, InteractionAction, NullSink, UserConfig, load_user_config};
use serde::Deserialize;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Hook input larger than this is not a Stop event we understand.
const MAX_STDIN: u64 = 1 << 20;
const CLIENT: &str = "claude-hook";

#[derive(Debug, Deserialize)]
struct StopInput {
    #[serde(default)]
    stop_hook_active: bool,
    cwd: Option<PathBuf>,
}

/// Read stdin, decide, and print the answer. Never fails.
pub async fn claude_stop(home: &Path, fallback_repo: &Path) {
    let mut raw = String::new();
    if let Err(e) = std::io::stdin().take(MAX_STDIN).read_to_string(&mut raw) {
        eprintln!("cervello hook: allowing stop: could not read stdin: {e}");
        return;
    }
    match decide(&raw, home, fallback_repo).await {
        Ok(Some(answer)) => println!("{answer}"),
        Ok(None) => {}
        Err(e) => eprintln!("cervello hook: allowing stop: {e:#}"),
    }
}

/// The JSON to print, or `None` to allow silently.
async fn decide(raw: &str, home: &Path, fallback_repo: &Path) -> anyhow::Result<Option<String>> {
    let input: StopInput = serde_json::from_str(raw).map_err(|e| anyhow::anyhow!("unreadable hook input: {e}"))?;
    // Claude is already continuing because of a stop hook: never loop.
    if input.stop_hook_active {
        return Ok(None);
    }
    let user = load_user_config(home)?;
    if user.hooks.mode == HookMode::Off {
        return Ok(None);
    }
    let cwd = input.cwd.unwrap_or_else(|| fallback_repo.to_path_buf());
    let Ok(root) = Engine::repo_toplevel(&cwd) else { return Ok(None) };
    // The hook is on, so a failure from here on still allows the stop but is
    // shown to the user: a silently inactive block-mode hook looks like a pass.
    match review_and_judge(&root, home, &user).await {
        Ok(answer) => Ok(answer),
        Err(e) => {
            eprintln!("cervello hook: allowing stop: {e:#}");
            let why: String = clean_text(&format!("{e:#}")).chars().take(FAILURE_REASON_CHARS).collect();
            Ok(Some(serde_json::json!({ "systemMessage": format!("{FAILURE_PREFIX}{why}") }).to_string()))
        }
    }
}

/// Characters of the failure reason shown to the user.
const FAILURE_REASON_CHARS: usize = 200;
const FAILURE_PREFIX: &str = "Cervello could not review this stop: ";

async fn review_and_judge(root: &Path, home: &Path, user: &UserConfig) -> anyhow::Result<Option<String>> {
    let engine = Engine::open(root, home)?;
    let strategy = user.hooks.strategy;
    anyhow::ensure!(
        engine.execution_consented(strategy),
        "hooks.strategy {strategy:?} runs code and needs `cervello init --consent execute`"
    );
    let req = ReviewRequest { strategy: Some(strategy), ..Default::default() };
    let budget = user.budgets.hook_timeout();
    // An unchanged tree reuses the earlier review, with findings read fresh
    // from the store (so a dismissal takes effect), and is judged again.
    let (report, _cached) = tokio::time::timeout(budget, engine.review_cached(&req, &NullSink))
        .await
        .map_err(|_| anyhow::anyhow!("review exceeded {}s", budget.as_secs()))??;
    anyhow::ensure!(
        report.state == ReviewState::Completed,
        "review {}: {}",
        serde_json::to_value(report.state)?,
        report.error.as_deref().unwrap_or("")
    );
    let open: Vec<Finding> = report.findings.into_iter().filter(|f| f.lifecycle == Lifecycle::Open).collect();
    let answer = match user.hooks.mode {
        HookMode::Off => None,
        // Shown to the user only; nothing enters Claude's context.
        HookMode::Advise if !open.is_empty() => Some(serde_json::json!({ "systemMessage": summary(&open) })),
        HookMode::Advise => None,
        HookMode::Block => {
            let blocking: Vec<Finding> = open.iter().filter(|f| blocks(f)).cloned().collect();
            (!blocking.is_empty()).then(|| {
                serde_json::json!({
                    "decision": "block",
                    "reason": format!(
                        "{}\nAddress or dismiss each finding via the cervello MCP tools (explain, verify, confirm, \
                         dismiss) before finishing.",
                        summary(&blocking)
                    ),
                })
            })
        }
    };
    let shown: &[Finding] = if answer.is_some() { &open } else { &[] };
    for f in shown {
        let detail = serde_json::json!({ "title": cervello_contract::clean_text(&f.title), "review_id": f.review_id });
        if let Err(e) = engine.record_interaction(CLIENT, &f.id, InteractionAction::Shown, detail) {
            eprintln!("cervello hook: could not record interaction: {e:#}");
        }
    }
    Ok(answer.map(|v| v.to_string()))
}

/// A verified defect, or a suspected one of high severity or worse.
fn blocks(f: &Finding) -> bool {
    f.status == FindingStatus::VerifiedDefect
        || (f.status == FindingStatus::SuspectedDefect && f.severity >= Severity::High)
}

fn summary(fs: &[Finding]) -> String {
    format!("Cervello review: {} open finding(s).\n{}", fs.len(), cervello_mcp::render_findings(fs))
}
