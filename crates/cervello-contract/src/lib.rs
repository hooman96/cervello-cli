//! Versioned JSON contract shared by the CLI, the MCP server and other
//! integrations. Types only, plus two helpers (hashing, timestamps) every crate
//! needs. Additive changes keep a schema version; breaking changes bump it.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;

mod util;
pub use util::{clean_text, fence_tag, now_rfc3339, sha256_hex};

pub const CHECKPOINT_V1: &str = "checkpoint.v1";
pub const FINDING_V1: &str = "finding.v1";
pub const REVIEW_REPORT_V1: &str = "review_report.v1";
pub const EVAL_CASE_V1: &str = "eval_case.v1";
pub const EVAL_RUN_V1: &str = "eval_run.v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChangedFile {
    pub path: String,
    pub status: FileStatus,
    /// sha256 of the snapshotted content; `None` for deleted files.
    pub content_sha256: Option<String>,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExclusionReason {
    Secret,
    Binary,
    TooLarge,
    Symlink,
    Unreadable,
    /// Lockfile, vendored/generated path, or a `review.exclude` pattern.
    Ignored,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExcludedFile {
    pub path: String,
    pub reason: ExclusionReason,
}

/// An immutable, content-addressed snapshot of a change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Checkpoint {
    pub schema_version: String,
    pub id: String,
    pub repo_root: String,
    pub head_commit: String,
    pub base_commit: String,
    pub base_ref: Option<String>,
    pub files: Vec<ChangedFile>,
    pub excluded: Vec<ExcludedFile>,
    pub diff: String,
    pub created_at: String,
}

/// Review strategy (ablation level): A diff only, B + repo context,
/// C + deterministic checks, D + executable evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub enum Strategy {
    A,
    B,
    C,
    D,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Logic,
    Boundary,
    Concurrency,
    Security,
    Authorization,
    ApiContract,
    Idempotency,
    Transaction,
    ErrorHandling,
    Integration,
    Other,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Category::Logic => "logic",
            Category::Boundary => "boundary",
            Category::Concurrency => "concurrency",
            Category::Security => "security",
            Category::Authorization => "authorization",
            Category::ApiContract => "api_contract",
            Category::Idempotency => "idempotency",
            Category::Transaction => "transaction",
            Category::ErrorHandling => "error_handling",
            Category::Integration => "integration",
            Category::Other => "other",
        }
    }
}

/// `verified_defect` only when an executed test reproduced the defect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum FindingStatus {
    VerifiedDefect,
    SuspectedDefect,
    VerificationGap,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    Open,
    Stale,
    Superseded,
    Dismissed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    Test,
    Trace,
    Check,
    ModelRationale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Location {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub summary: String,
    pub command: Option<String>,
    pub exit_code: Option<i32>,
    pub stdout_tail: Option<String>,
    pub stderr_tail: Option<String>,
    /// True only if something was actually executed to produce this evidence.
    pub ran: bool,
    pub sandbox: Option<String>,
    pub ran_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Finding {
    pub schema_version: String,
    pub id: String,
    pub fingerprint: String,
    pub checkpoint_id: String,
    pub review_id: String,
    pub category: Category,
    pub severity: Severity,
    /// Model-reported estimate in 0..=1. Never proof.
    pub confidence: f32,
    pub status: FindingStatus,
    pub lifecycle: Lifecycle,
    pub location: Location,
    pub title: String,
    pub explanation: String,
    pub evidence: Vec<Evidence>,
    pub recommended_action: String,
    pub reproducible: bool,
    pub repro_hint: Option<String>,
    pub model_id: String,
    pub prompt_version: String,
    /// The user's latest verdict on this finding, if any (ground truth for
    /// evaluation). Absent until someone confirms or dismisses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<Feedback>,
    pub created_at: String,
}

/// A user's judgement of a finding: `confirmed` (a real defect) or
/// `dismissed` (not one).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Confirmed,
    Dismissed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Feedback {
    pub verdict: Verdict,
    pub reason: Option<String>,
    pub at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Queued,
    Snapshotted,
    Analyzing,
    Verifying,
    Completed,
    Failed,
    Cancelled,
    Superseded,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct StateTransition {
    pub state: ReviewState,
    pub at: String,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UsedRange {
    pub source: String,
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ContextSummary {
    pub token_budget: u32,
    pub token_estimate: u32,
    pub used_ranges: Vec<UsedRange>,
    pub truncated: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: Usage) {
        self.prompt_tokens += other.prompt_tokens;
        self.completion_tokens += other.completion_tokens;
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewRequest {
    pub base: Option<String>,
    pub strategy: Option<Strategy>,
    pub provider: Option<String>,
    /// Override the provider's configured model id.
    pub model: Option<String>,
    /// Task specification text, if any.
    pub task: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ReviewReport {
    pub schema_version: String,
    pub review_id: String,
    pub checkpoint: Checkpoint,
    pub strategy: Strategy,
    pub provider: String,
    pub model_id: String,
    /// Host the code was sent to (`None` for the offline mock).
    pub endpoint: Option<String>,
    pub prompt_version: String,
    pub prompt_sha256: String,
    pub config_hash: String,
    pub state: ReviewState,
    pub transitions: Vec<StateTransition>,
    pub findings: Vec<Finding>,
    pub context: ContextSummary,
    pub usage: Usage,
    pub cost_usd: f64,
    pub duration_ms: u64,
    pub invalid_locations: u32,
    pub error: Option<String>,
}

impl ReviewReport {
    pub fn count(&self, status: FindingStatus) -> usize {
        self.findings.iter().filter(|f| f.status == status).count()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ProviderInfo {
    pub name: String,
    pub kind: String,
    pub model: String,
    pub base_url: Option<String>,
    /// Env var holding this provider's API key, if it uses one (never the key).
    pub key_env: Option<String>,
    pub key_set: Option<bool>,
    pub reachable: Option<bool>,
    pub latency_ms: Option<u64>,
    pub detail: Option<String>,
}

/// A review state transition, streamed to event sinks (terminal, future SSE).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Event {
    pub review_id: String,
    pub state: ReviewState,
    pub at: String,
    pub note: Option<String>,
}

/// Benchmark split. Prompt tuning may use only `dev` and `val`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Split {
    Dev,
    Val,
    Heldout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CaseSource {
    Synthetic,
    Historical,
}

/// One known defect a reviewer should find. Lines refer to the post-change file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TruthItem {
    pub path: String,
    pub start_line: u32,
    pub end_line: u32,
    pub category: Category,
    pub description: String,
}

/// A benchmark case: `case.toml` next to `pre/` (committed state) and
/// `change/` (uncommitted overlay under review). Empty `truth` = clean control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EvalCase {
    pub schema_version: String,
    pub id: String,
    pub split: Split,
    pub family: String,
    pub source: CaseSource,
    pub source_url: Option<String>,
    pub notes: Option<String>,
    pub truth: Vec<TruthItem>,
}

/// One review of one case, as emitted by `cervello eval run --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct EvalRunResult {
    pub schema_version: String,
    pub case: EvalCase,
    pub provider: String,
    pub strategy: Strategy,
    pub report: ReviewReport,
    pub started_at: String,
    pub wall_ms: u64,
}

pub fn all_schemas() -> Vec<(&'static str, schemars::schema::RootSchema)> {
    vec![
        ("checkpoint", schemars::schema_for!(Checkpoint)),
        ("finding", schemars::schema_for!(Finding)),
        ("review_request", schemars::schema_for!(ReviewRequest)),
        ("review_report", schemars::schema_for!(ReviewReport)),
        ("provider_info", schemars::schema_for!(ProviderInfo)),
        ("event", schemars::schema_for!(Event)),
        ("eval_case", schemars::schema_for!(EvalCase)),
        ("eval_run_result", schemars::schema_for!(EvalRunResult)),
    ]
}

pub fn write_schemas(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for (name, schema) in all_schemas() {
        let text = serde_json::to_string_pretty(&schema).expect("schema serializes") + "\n";
        std::fs::write(dir.join(format!("{name}.schema.json")), text)?;
    }
    Ok(())
}
