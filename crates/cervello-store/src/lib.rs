//! Local persistence of checkpoints, reviews, findings and feedback.
//! `Store` is the seam; `SqliteStore` is the default implementation.

use anyhow::Context;
use cervello_contract::{Feedback, Finding, Lifecycle, ReviewReport, Verdict, now_rfc3339};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::path::Path;
use std::sync::Mutex;

const MIGRATIONS: &[&str] = &[
    include_str!("../migrations/001_init.sql"),
    include_str!("../migrations/002_review_cache.sql"),
    include_str!("../migrations/003_interactions.sql"),
    include_str!("../migrations/004_feedback_source.sql"),
];

/// Who recorded a verdict (stored on each feedback row).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackSource {
    /// A person at the CLI.
    HumanCli,
    /// An agent through the MCP tools.
    McpAgent,
    /// The Claude Code Stop hook.
    Hook,
}

impl FeedbackSource {
    pub fn as_str(self) -> &'static str {
        match self {
            FeedbackSource::HumanCli => "human-cli",
            FeedbackSource::McpAgent => "mcp-agent",
            FeedbackSource::Hook => "hook",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InteractionAction {
    Shown,
    Explained,
    Verified,
    Confirmed,
    Dismissed,
}

/// One thing a client did with a finding (the interaction log).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interaction {
    pub id: String,
    pub ts: String,
    /// `mcp`, `claude-hook`, ...
    pub client: String,
    pub repo_id: String,
    pub finding_id: String,
    pub action: InteractionAction,
    /// Ids and titles only; never source code.
    pub detail_json: String,
}

impl Interaction {
    pub fn new(
        client: &str,
        repo_id: &str,
        finding_id: &str,
        action: InteractionAction,
        detail: serde_json::Value,
    ) -> Self {
        Self {
            id: uuid::Uuid::new_v4().simple().to_string(),
            ts: now_rfc3339(),
            client: client.into(),
            repo_id: repo_id.into(),
            finding_id: finding_id.into(),
            action,
            detail_json: detail.to_string(),
        }
    }
}

/// What makes two reviews interchangeable: same repository, checkpoint,
/// effective strategy, effective config and provider/model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewKey {
    pub repo_root: String,
    pub checkpoint_id: String,
    pub strategy: String,
    pub config_hash: String,
    pub provider: String,
    pub model: String,
}

#[derive(Debug, Clone, Default)]
pub struct FindingQuery {
    pub repo_root: Option<String>,
    /// Include stale, superseded and dismissed findings.
    pub include_inactive: bool,
    pub limit: Option<u32>,
}

pub trait Store: Send + Sync {
    fn save_report(&self, report: &ReviewReport) -> anyhow::Result<()>;
    fn get_report(&self, review_id: &str) -> anyhow::Result<Option<ReviewReport>>;
    fn list_findings(&self, q: &FindingQuery) -> anyhow::Result<Vec<Finding>>;
    fn get_finding(&self, id: &str) -> anyhow::Result<Option<Finding>>;
    /// Mark a finding dismissed and record the user's verdict. False if unknown.
    fn dismiss_finding(&self, id: &str, reason: Option<&str>) -> anyhow::Result<bool>;
    /// Record that the user confirmed a finding as a real defect; its
    /// lifecycle is unchanged. False if unknown.
    fn confirm_finding(&self, id: &str, reason: Option<&str>) -> anyhow::Result<bool>;
    /// `get_finding` limited to findings reviewed in `repo_root`: ids are
    /// unique per store, but one store serves every repo under `home`.
    fn get_repo_finding(&self, repo_root: &str, id: &str) -> anyhow::Result<Option<Finding>>;
    fn dismiss_repo_finding(
        &self,
        repo_root: &str,
        id: &str,
        reason: Option<&str>,
        source: FeedbackSource,
    ) -> anyhow::Result<bool>;
    fn confirm_repo_finding(
        &self,
        repo_root: &str,
        id: &str,
        reason: Option<&str>,
        source: FeedbackSource,
    ) -> anyhow::Result<bool>;
    /// Store a finding's new status and evidence after verification, keeping
    /// its lifecycle and verdicts. False if unknown in `repo_root`.
    fn record_verification(&self, repo_root: &str, f: &Finding) -> anyhow::Result<bool>;
    fn record_interaction(&self, i: &Interaction) -> anyhow::Result<()>;
    /// A finding's interactions in `repo_id`, oldest first.
    fn interactions_for(&self, repo_id: &str, finding_id: &str) -> anyhow::Result<Vec<Interaction>>;
    /// Mark a saved review as reusable under `key` (successful reviews only).
    fn cache_review(&self, key: &ReviewKey, review_id: &str) -> anyhow::Result<()>;
    /// The newest review cached under `key` whose state is still completed.
    fn cached_review(&self, key: &ReviewKey) -> anyhow::Result<Option<String>>;
}

pub struct SqliteStore {
    conn: Mutex<Connection>,
}

/// Serialize a unit enum to its bare JSON string (e.g. `suspected_defect`).
fn tag<T: Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

impl SqliteStore {
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).with_context(|| format!("opening {}", path.display()))?;
        // Findings, verdicts and consent-adjacent state: owner-only.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .with_context(|| format!("making {} private", path.display()))?;
        }
        Self::init(conn)
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> anyhow::Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let current: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
            conn.execute_batch(sql)?;
            conn.pragma_update(None, "user_version", i + 1)?;
        }
        Ok(Self { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("store mutex poisoned")
    }

    pub fn checkpoint_count(&self) -> anyhow::Result<u64> {
        Ok(self.conn().query_row("SELECT COUNT(*) FROM checkpoints", [], |r| r.get(0))?)
    }

    /// Every verdict on a finding, oldest first: (verdict, reason, source).
    pub fn feedback_rows(&self, finding_id: &str) -> anyhow::Result<Vec<(String, Option<String>, String)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT verdict, reason, source FROM feedback WHERE finding_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map([finding_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn feedback_for(&self, finding_id: &str) -> anyhow::Result<Vec<(String, Option<String>)>> {
        let conn = self.conn();
        let mut stmt = conn.prepare("SELECT verdict, reason FROM feedback WHERE finding_id = ?1 ORDER BY id")?;
        let rows = stmt.query_map([finding_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }
}

impl SqliteStore {
    /// The finding (in `repo_root`, if given) with its latest verdict attached.
    fn find(&self, repo_root: Option<&str>, id: &str) -> anyhow::Result<Option<Finding>> {
        let conn = self.conn();
        let json: Option<String> = conn
            .query_row(
                "SELECT json FROM findings WHERE id = ?1 AND (?2 IS NULL OR repo_root = ?2)",
                params![id, repo_root],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = json else { return Ok(None) };
        let mut finding: Finding = serde_json::from_str(&json)?;
        finding.feedback = latest_feedback(&conn, id)?;
        Ok(Some(finding))
    }

    /// Append a verdict to `feedback`; dismissing also moves the finding's
    /// lifecycle to `dismissed`. False if the finding is unknown.
    /// `repo_root` (if given) must match the finding's.
    fn record_verdict(
        &self,
        repo_root: Option<&str>,
        id: &str,
        verdict: Verdict,
        reason: Option<&str>,
        source: FeedbackSource,
    ) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let json: Option<String> = tx
            .query_row(
                "SELECT json FROM findings WHERE id = ?1 AND (?2 IS NULL OR repo_root = ?2)",
                params![id, repo_root],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = json else { return Ok(false) };
        if verdict == Verdict::Dismissed {
            let mut finding: Finding = serde_json::from_str(&json)?;
            finding.lifecycle = Lifecycle::Dismissed;
            tx.execute(
                "UPDATE findings SET lifecycle = ?2, json = ?3 WHERE id = ?1",
                params![id, tag(&finding.lifecycle), serde_json::to_string(&finding)?],
            )?;
        }
        tx.execute(
            "INSERT INTO feedback (finding_id, verdict, reason, created_at, source) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, tag(&verdict), reason, now_rfc3339(), source.as_str()],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

/// The most recent verdict recorded for a finding.
fn latest_feedback(conn: &Connection, id: &str) -> anyhow::Result<Option<Feedback>> {
    let row: Option<(String, Option<String>, String)> = conn
        .query_row(
            "SELECT verdict, reason, created_at FROM feedback WHERE finding_id = ?1 ORDER BY id DESC LIMIT 1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    row.map(|(verdict, reason, at)| {
        let verdict = serde_json::from_value(serde_json::Value::String(verdict))?;
        Ok(Feedback { verdict, reason, at })
    })
    .transpose()
}

impl Store for SqliteStore {
    fn save_report(&self, r: &ReviewReport) -> anyhow::Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let cp = &r.checkpoint;
        tx.execute(
            "INSERT OR IGNORE INTO checkpoints (id, repo_root, base_commit, head_commit, created_at, json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![cp.id, cp.repo_root, cp.base_commit, cp.head_commit, cp.created_at, serde_json::to_string(cp)?],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO reviews (id, checkpoint_id, repo_root, strategy, provider, model_id, prompt_version,
             config_hash, state, prompt_tokens, completion_tokens, cost_usd, duration_ms, json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                r.review_id,
                cp.id,
                cp.repo_root,
                tag(&r.strategy),
                r.provider,
                r.model_id,
                r.prompt_version,
                r.config_hash,
                tag(&r.state),
                r.usage.prompt_tokens as i64,
                r.usage.completion_tokens as i64,
                r.cost_usd,
                r.duration_ms as i64,
                serde_json::to_string(r)?
            ],
        )?;
        for f in &r.findings {
            tx.execute(
                "INSERT OR REPLACE INTO findings (id, review_id, checkpoint_id, repo_root, fingerprint, status, lifecycle,
                 severity, path, start_line, end_line, created_at, json)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                params![
                    f.id,
                    r.review_id,
                    f.checkpoint_id,
                    cp.repo_root,
                    f.fingerprint,
                    tag(&f.status),
                    tag(&f.lifecycle),
                    tag(&f.severity),
                    f.location.path,
                    f.location.start_line,
                    f.location.end_line,
                    f.created_at,
                    serde_json::to_string(f)?
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn get_report(&self, review_id: &str) -> anyhow::Result<Option<ReviewReport>> {
        let json: Option<String> =
            self.conn().query_row("SELECT json FROM reviews WHERE id = ?1", [review_id], |r| r.get(0)).optional()?;
        json.map(|j| serde_json::from_str(&j).map_err(Into::into)).transpose()
    }

    fn list_findings(&self, q: &FindingQuery) -> anyhow::Result<Vec<Finding>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT json FROM findings
             WHERE (?1 IS NULL OR repo_root = ?1) AND (?2 OR lifecycle = 'open')
             ORDER BY created_at DESC, id LIMIT ?3",
        )?;
        let limit = q.limit.map(i64::from).unwrap_or(-1);
        let rows = stmt.query_map(params![q.repo_root, q.include_inactive, limit], |r| r.get::<_, String>(0))?;
        rows.map(|j| Ok(serde_json::from_str(&j?)?)).collect()
    }

    /// The finding with its latest verdict from `feedback` attached.
    fn get_finding(&self, id: &str) -> anyhow::Result<Option<Finding>> {
        self.find(None, id)
    }

    fn get_repo_finding(&self, repo_root: &str, id: &str) -> anyhow::Result<Option<Finding>> {
        self.find(Some(repo_root), id)
    }

    fn dismiss_repo_finding(
        &self,
        repo_root: &str,
        id: &str,
        reason: Option<&str>,
        source: FeedbackSource,
    ) -> anyhow::Result<bool> {
        self.record_verdict(Some(repo_root), id, Verdict::Dismissed, reason, source)
    }

    fn confirm_repo_finding(
        &self,
        repo_root: &str,
        id: &str,
        reason: Option<&str>,
        source: FeedbackSource,
    ) -> anyhow::Result<bool> {
        self.record_verdict(Some(repo_root), id, Verdict::Confirmed, reason, source)
    }

    fn record_verification(&self, repo_root: &str, f: &Finding) -> anyhow::Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let json: Option<String> = tx
            .query_row("SELECT json FROM findings WHERE id = ?1 AND repo_root = ?2", params![f.id, repo_root], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(json) = json else { return Ok(false) };
        let mut stored: Finding = serde_json::from_str(&json)?;
        stored.status = f.status;
        stored.evidence = f.evidence.clone();
        tx.execute(
            "UPDATE findings SET status = ?2, json = ?3 WHERE id = ?1",
            params![f.id, tag(&stored.status), serde_json::to_string(&stored)?],
        )?;
        tx.commit()?;
        Ok(true)
    }

    fn record_interaction(&self, i: &Interaction) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT INTO interactions (id, ts, client, repo_id, finding_id, action, detail_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![i.id, i.ts, i.client, i.repo_id, i.finding_id, tag(&i.action), i.detail_json],
        )?;
        Ok(())
    }

    fn interactions_for(&self, repo_id: &str, finding_id: &str) -> anyhow::Result<Vec<Interaction>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, ts, client, repo_id, finding_id, action, detail_json FROM interactions
             WHERE repo_id = ?1 AND finding_id = ?2 ORDER BY ts, rowid",
        )?;
        let rows = stmt.query_map(params![repo_id, finding_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get::<_, String>(5)?, r.get(6)?))
        })?;
        rows.map(|row| {
            let (id, ts, client, repo_id, finding_id, action, detail_json) = row?;
            let action = serde_json::from_value(serde_json::Value::String(action))?;
            Ok(Interaction { id, ts, client, repo_id, finding_id, action, detail_json })
        })
        .collect()
    }

    fn cache_review(&self, k: &ReviewKey, review_id: &str) -> anyhow::Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO review_cache (review_id, repo_root, checkpoint_id, strategy, config_hash, provider,
             model, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                review_id,
                k.repo_root,
                k.checkpoint_id,
                k.strategy,
                k.config_hash,
                k.provider,
                k.model,
                now_rfc3339()
            ],
        )?;
        Ok(())
    }

    fn cached_review(&self, k: &ReviewKey) -> anyhow::Result<Option<String>> {
        Ok(self
            .conn()
            .query_row(
                "SELECT c.review_id FROM review_cache c JOIN reviews r ON r.id = c.review_id
                 WHERE c.repo_root = ?1 AND c.checkpoint_id = ?2 AND c.strategy = ?3 AND c.config_hash = ?4
                   AND c.provider = ?5 AND c.model = ?6 AND r.state = 'completed'
                 ORDER BY c.created_at DESC, c.rowid DESC LIMIT 1",
                params![k.repo_root, k.checkpoint_id, k.strategy, k.config_hash, k.provider, k.model],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn dismiss_finding(&self, id: &str, reason: Option<&str>) -> anyhow::Result<bool> {
        self.record_verdict(None, id, Verdict::Dismissed, reason, FeedbackSource::HumanCli)
    }

    fn confirm_finding(&self, id: &str, reason: Option<&str>) -> anyhow::Result<bool> {
        self.record_verdict(None, id, Verdict::Confirmed, reason, FeedbackSource::HumanCli)
    }
}
