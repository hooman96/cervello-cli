//! The engine facade. CLI today, HTTP server or agent hooks later — every
//! consumer goes through `Engine`; pluggable parts sit behind small traits.

mod config;
mod detect;
mod eval;
mod findings;
mod state;
mod user;

use anyhow::anyhow;
use cervello_context::{ContextInput, FileView, build, estimate_tokens, sources_for, split_diff};
use cervello_contract::{
    Checkpoint, ContextSummary, Finding, ProviderInfo, REVIEW_REPORT_V1, ReviewReport, ReviewRequest, ReviewState,
    Strategy, Usage,
};
use cervello_git::{BlobStore, CheckpointOptions, CheckpointView, Git, create_checkpoint};
use cervello_providers::{ModelProvider, ProviderError, ProviderKind, build_provider};
use cervello_review::{
    REVIEW_PROMPT_VERSION, RawReview, ReviewError, ReviewParams, normalize, prompt_sha256, run_review,
};
use cervello_store::{ReviewKey, SqliteStore, Store};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use cervello_store::{FeedbackSource, FindingQuery, Interaction, InteractionAction};

/// Reject refs that are not plain names before git sees them: a leading `-`
/// would be parsed as an option, and whitespace, control characters or an
/// empty string are never part of a ref an agent should pass.
pub fn check_ref_syntax(r: &str) -> anyhow::Result<()> {
    anyhow::ensure!(!r.is_empty(), "invalid ref: empty");
    anyhow::ensure!(!r.starts_with('-'), "invalid ref '{}': must not start with '-'", r.escape_debug());
    anyhow::ensure!(
        !r.chars().any(|c| c.is_whitespace() || c.is_control()),
        "invalid ref '{}': whitespace and control characters are not allowed",
        r.escape_debug()
    );
    Ok(())
}
pub use config::{CONFIG_REL_PATH, Config, ReviewSettings, ToolConsent, VerifySettings, config_hash, load_config};
pub use detect::{DetectedTool, detect_tools};
pub use eval::{CASE_FILE, build_case_repo, find_cases, load_case, run_case, validate_case};
pub use findings::fingerprint;
pub use state::{EventSink, NullSink, can_transition};
pub use user::{
    Budgets, Consent, HookMode, HookSettings, USER_CONFIG_FILE, USER_OWNED_KEYS, UserConfig, grant_docker_consent,
    grant_execute_consent, load_user_config, repo_owned_keys, set_default_provider, set_hook_mode,
};
pub use user::{MAX_HOOK_SECS, UserVerify, apply_user_config, create_private_dir};

const PING_TIMEOUT: Duration = Duration::from_secs(15);

/// Share of the token budget a batch's diff may use; the rest is context.
const DIFF_SHARE_PCT: u64 = 60;

/// Group the diff's files into batches whose diffs fit the budget, in diff
/// order. Batches past `max` are skipped (and reported). A file too large on
/// its own gets a batch to itself, where the context builder truncates it.
fn plan_batches(cp: &Checkpoint, budget: u32, max: usize) -> (Vec<Vec<(String, String)>>, Vec<String>) {
    let cap = (u64::from(budget) * DIFF_SHARE_PCT / 100) as u32;
    let mut batches: Vec<Vec<(String, String)>> = Vec::new();
    let mut current: Vec<(String, String)> = Vec::new();
    let mut size = 0u32;
    for (path, text) in split_diff(&cp.diff) {
        let tokens = estimate_tokens(&text);
        if !current.is_empty() && size + tokens > cap {
            batches.push(std::mem::take(&mut current));
            size = 0;
        }
        size += tokens;
        current.push((path, text));
    }
    if !current.is_empty() || batches.is_empty() {
        batches.push(current);
    }
    let keep = max.max(1).min(batches.len());
    let skipped = batches.split_off(keep).into_iter().flatten().map(|(p, _)| p).collect();
    (batches, skipped)
}

/// The checkpoint narrowed to one batch's files and diff (an empty batch,
/// e.g. no diff text, means the whole checkpoint).
fn batch_checkpoint(cp: &Checkpoint, batch: &[(String, String)]) -> Checkpoint {
    if batch.is_empty() {
        return cp.clone();
    }
    let paths: HashSet<&str> = batch.iter().map(|(p, _)| p.as_str()).collect();
    Checkpoint {
        files: cp.files.iter().filter(|f| paths.contains(f.path.as_str())).cloned().collect(),
        diff: batch.iter().map(|(_, t)| t.as_str()).collect(),
        ..cp.clone()
    }
}

/// One reviewer call plus the truncation guard; errors carry what was spent.
async fn review_once(
    provider: &dyn ModelProvider,
    rendered: &str,
    params: &ReviewParams,
    pcfg: &cervello_providers::ProviderConfig,
) -> Result<RawReview, (String, Usage)> {
    let sent_estimate = estimate_tokens(rendered);
    let raw = run_review(provider, rendered, params).await.map_err(|err| {
        let usage = match &err {
            ReviewError::InvalidOutput { usage, .. } => *usage,
            _ => Default::default(),
        };
        let msg = match &err {
            ReviewError::InvalidOutput { raw, error, .. } => {
                format!("model output invalid after repair: {error}; raw output: {raw}")
            }
            ReviewError::Provider(e @ ProviderError::Auth { .. }) => match pcfg.key_status() {
                Some((env, _)) => format!("{e} — check {env}"),
                None => e.to_string(),
            },
            other => other.to_string(),
        };
        (msg, usage)
    })?;
    match truncation(sent_estimate, raw.usage.prompt_tokens) {
        Some(msg) => Err((msg, raw.usage)),
        None => Ok(raw),
    }
}

/// Below this many estimated tokens, reported counts are too noisy to judge.
const TRUNCATION_MIN_TOKENS: u32 = 1000;

/// A provider that reports seeing under half of what was sent dropped part of
/// the prompt (e.g. Ollama's /v1 endpoint caps context at ~2k tokens). A review
/// of a fragment is not a review, so it fails rather than looking clean.
fn truncation(sent_estimate: u32, reported: u64) -> Option<String> {
    (sent_estimate >= TRUNCATION_MIN_TOKENS && reported > 0 && reported * 2 < u64::from(sent_estimate)).then(|| {
        format!(
            "provider truncated the prompt: sent ~{sent_estimate} tokens but the model saw {reported}; raise the \
             provider's context window (for Ollama use kind = \"ollama\" and set context_tokens)"
        )
    })
}

/// `host[:port]` of a base URL, for showing where code is sent.
fn endpoint_host(base_url: &str) -> String {
    let rest = base_url.split_once("://").map(|(_, r)| r).unwrap_or(base_url);
    rest.split('/').next().unwrap_or(rest).to_string()
}
const MAX_ERROR_CHARS: usize = 2000;

pub struct Engine {
    config: Config,
    /// `<home>/config.toml`: consent, hooks and budgets (never from the repo).
    user: UserConfig,
    git: Git,
    store: SqliteStore,
    blobs: BlobStore,
    provider_override: Option<Arc<dyn ModelProvider>>,
    sandbox_override: Option<Arc<dyn cervello_verify::Sandbox>>,
}

/// Adapts the git snapshot view to the context crate's `FileView` seam.
struct Files<'a>(&'a CheckpointView<'a>);

impl FileView for Files<'_> {
    fn read(&self, path: &str) -> Option<String> {
        self.0.read(path)
    }
    fn list(&self) -> Vec<String> {
        self.0.list()
    }
    fn grep_word(&self, word: &str) -> Vec<(String, u32)> {
        self.0.grep_word(word)
    }
}

impl Engine {
    /// Open the repository containing `repo` with its `.cervello/config.toml`.
    pub fn open(repo: &Path, home: &Path) -> anyhow::Result<Self> {
        let git = Git::open(repo)?;
        let config = load_config(git.root())?;
        Self::with_config(git.root().to_path_buf(), home, config)
    }

    /// `config` is overlaid with the user config under `home` (user-owned
    /// providers and Docker settings). `home` is made private (0700).
    pub fn with_config(repo: PathBuf, home: &Path, mut config: Config) -> anyhow::Result<Self> {
        let git = Git::open(&repo)?;
        create_private_dir(home)?;
        let user = load_user_config(home)?;
        apply_user_config(&mut config, &user);
        Ok(Self {
            config,
            user,
            git,
            store: SqliteStore::open(&home.join("cervello.db"))?,
            blobs: BlobStore::new(home.join("blobs"))?,
            provider_override: None,
            sandbox_override: None,
        })
    }

    /// Use this provider for every review regardless of config (tests, embedding).
    pub fn set_provider_override(&mut self, provider: Arc<dyn ModelProvider>) {
        self.provider_override = Some(provider);
    }

    /// Run executable verification in this sandbox instead of Docker (tests).
    pub fn set_sandbox_override(&mut self, sandbox: Arc<dyn cervello_verify::Sandbox>) {
        self.sandbox_override = Some(sandbox);
    }

    fn sandbox(&self) -> Arc<dyn cervello_verify::Sandbox> {
        if let Some(s) = &self.sandbox_override {
            return s.clone();
        }
        let v = &self.config.verify;
        Arc::from(cervello_verify::sandbox_for(
            &cervello_verify::DockerConfig {
                docker_bin: v.docker_bin.clone(),
                docker_host: v.docker_host.clone(),
                image: v.image.clone(),
            },
            self.git.root(),
        ))
    }

    /// Sandbox limits from `[verify]`, clamped to sane ceilings.
    fn limits(&self) -> cervello_verify::Limits {
        let v = &self.config.verify;
        cervello_verify::Limits {
            wall: std::time::Duration::from_secs(v.timeout_secs.min(3600)),
            memory_bytes: v.memory_mb.min(1 << 20) << 20,
            pids: v.pids_limit,
            cpus: v.cpus,
            ..Default::default()
        }
        .clamped()
    }

    /// Try to reproduce one finding of this repository (L3: a generated test
    /// run in the sandbox) against the checkpoint it was reviewed in, not the
    /// current working tree. The new status and evidence are stored; the
    /// lifecycle and verdicts are kept. Needs the user's execute consent.
    /// Returns the stored finding and a one-line note on what ran.
    pub async fn verify_finding(&self, id: &str, sink: &dyn EventSink) -> anyhow::Result<(Finding, String)> {
        let f = self.finding(id)?.ok_or_else(|| anyhow!("no finding with id {id} in this repository"))?;
        anyhow::ensure!(
            self.execution_consented(Strategy::D),
            "verifying runs a generated test in Docker and needs the user's consent: ask the user to run `cervello \
             init --consent execute` in this repository in their own terminal (a repository config cannot grant it)"
        );
        let report = self.store.get_report(&f.review_id)?.ok_or_else(|| anyhow!("review {} not found", f.review_id))?;
        let provider_name = if self.config.providers.contains_key(&report.provider) {
            report.provider.clone()
        } else {
            self.config.default_provider.clone()
        };
        let pcfg = self
            .config
            .providers
            .get(&provider_name)
            .cloned()
            .ok_or_else(|| anyhow!("unknown provider '{provider_name}' (see `cervello models`)"))?;
        let provider = match &self.provider_override {
            Some(p) => p.clone(),
            None => build_provider(&provider_name, &pcfg, self.git.root())?,
        };
        let emit = |state, note: Option<String>| {
            sink.emit(&cervello_contract::Event {
                review_id: f.review_id.clone(),
                state,
                at: cervello_contract::now_rfc3339(),
                note,
            })
        };
        emit(ReviewState::Verifying, Some(format!("reproducing {id} in its checkpoint")));
        let sandbox = self.sandbox();
        let repro = cervello_verify::ReproStrategy::new(
            provider.as_ref(),
            cervello_verify::ReproParams {
                max_tokens: pcfg.max_tokens,
                temperature: pcfg.temperature,
                seed: self.config.review.seed,
            },
        );
        let mut one = vec![f.clone()];
        let outcome = cervello_verify::verify(
            cervello_verify::VerifyRequest {
                git: &self.git,
                blobs: &self.blobs,
                checkpoint: &report.checkpoint,
                checks: vec![],
                repro: Some(&repro as _),
                sandbox: sandbox.as_ref(),
                limits: self.limits(),
                max_repro: 1,
            },
            &mut one,
        )
        .await;
        let verified = one.remove(0);
        self.store.record_verification(&self.repo_id(), &verified)?;
        emit(ReviewState::Completed, Some(outcome.note.clone()));
        let stored = self.finding(id)?.unwrap_or(verified);
        Ok((stored, outcome.note))
    }

    /// Resolve the toplevel of the repository containing `path`.
    pub fn repo_toplevel(path: &Path) -> anyhow::Result<PathBuf> {
        Ok(Git::open(path)?.root().to_path_buf())
    }

    pub fn repo_root(&self) -> &Path {
        self.git.root()
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn user(&self) -> &UserConfig {
        &self.user
    }

    /// The strategy a review of `req` runs: the request's, else the config default.
    pub fn effective_strategy(&self, req: &ReviewRequest) -> Strategy {
        req.strategy.unwrap_or(self.config.review.default_strategy)
    }

    /// Whether the user consented to `strategy` running in this repository
    /// (C and D execute code; consent comes only from the user config).
    pub fn execution_consented(&self, strategy: Strategy) -> bool {
        self.user.consents(self.git.root(), strategy)
    }

    pub async fn review(&self, req: &ReviewRequest, sink: &dyn EventSink) -> anyhow::Result<ReviewReport> {
        Ok(self.review_inner(req, sink, false).await?.0)
    }

    /// Like `review`, but an earlier successful review of the same
    /// repository, checkpoint, effective strategy, config and provider/model
    /// is returned instead (`true`), with its findings read fresh from the
    /// store (lifecycle, feedback, verification). Failed reviews never count.
    pub async fn review_cached(
        &self,
        req: &ReviewRequest,
        sink: &dyn EventSink,
    ) -> anyhow::Result<(ReviewReport, bool)> {
        self.review_inner(req, sink, true).await
    }

    /// Fail unless `r` is a plain ref naming a commit: no leading `-` (it
    /// would be read as an option), no whitespace or control characters.
    pub fn check_ref(&self, r: &str) -> anyhow::Result<()> {
        check_ref_syntax(r)?;
        self.git.resolve(r).map_err(|_| anyhow!("unknown ref '{}': it does not name a commit", r.escape_debug()))?;
        Ok(())
    }

    async fn review_inner(
        &self,
        req: &ReviewRequest,
        sink: &dyn EventSink,
        reuse: bool,
    ) -> anyhow::Result<(ReviewReport, bool)> {
        let started = Instant::now();
        if let Some(base) = &req.base {
            check_ref_syntax(base)?;
        }
        let review_id = uuid::Uuid::new_v4().simple().to_string();
        let strategy = self.effective_strategy(req);
        let provider_name = req.provider.clone().unwrap_or_else(|| self.config.default_provider.clone());
        let pcfg = self
            .config
            .providers
            .get(&provider_name)
            .cloned()
            .ok_or_else(|| anyhow!("unknown provider '{provider_name}' (see `cervello models`)"))?;
        let mut pcfg = pcfg;
        if let Some(model) = req.model.as_deref().filter(|m| !m.trim().is_empty()) {
            pcfg.model = model.trim().to_string();
        }
        anyhow::ensure!(
            matches!(pcfg.kind, ProviderKind::Mock | ProviderKind::ClaudeCli | ProviderKind::CodexCli)
                || !pcfg.model.trim().is_empty(),
            "provider '{provider_name}' has no model set; pass --model <id> or set providers.{provider_name}.model \
             (list available ids with `cervello models --remote {provider_name}`)"
        );

        // Resolve the provider (and its API key) before any work starts.
        let provider = match &self.provider_override {
            Some(p) => p.clone(),
            None => build_provider(&provider_name, &pcfg, self.git.root())?,
        };

        let opts = CheckpointOptions {
            base: req.base.clone(),
            max_file_bytes: self.config.review.max_file_bytes,
            exclude: self.config.review.exclude.clone(),
        };
        let checkpoint = create_checkpoint(&self.git, &self.blobs, &opts)?;
        if reuse && let Some(cached) = self.cached_review(&checkpoint.id, strategy, &provider_name, &pcfg.model)? {
            return Ok((cached, true));
        }
        let mut run = state::Run::new(&review_id, sink);
        run.advance(
            ReviewState::Snapshotted,
            Some(format!("{} changed, {} excluded", checkpoint.files.len(), checkpoint.excluded.len())),
        )?;

        let mut report = ReviewReport {
            schema_version: REVIEW_REPORT_V1.into(),
            review_id: review_id.clone(),
            checkpoint: checkpoint.clone(),
            strategy,
            provider: provider_name.clone(),
            model_id: pcfg.model.clone(),
            endpoint: match pcfg.kind {
                ProviderKind::Mock => None,
                ProviderKind::ClaudeCli => Some("claude CLI · your subscription".into()),
                ProviderKind::CodexCli => Some("codex CLI · your subscription".into()),
                _ => pcfg.base_url.as_deref().map(endpoint_host),
            },
            prompt_version: REVIEW_PROMPT_VERSION.into(),
            prompt_sha256: prompt_sha256(),
            config_hash: config_hash(&self.config),
            state: run.state,
            transitions: vec![],
            findings: vec![],
            context: ContextSummary::default(),
            usage: Usage::default(),
            cost_usd: 0.0,
            duration_ms: 0,
            invalid_locations: 0,
            error: None,
        };

        if checkpoint.files.is_empty() {
            run.advance(ReviewState::Analyzing, Some("no changes; model not called".into()))?;
            run.advance(ReviewState::Verifying, None)?;
            run.advance(ReviewState::Completed, None)?;
            return Ok((self.finish(report, run, started, &pcfg, &provider_name)?, false));
        }

        let view = CheckpointView::new(&self.git, &self.blobs, &checkpoint);
        let files = Files(&view);
        let budget = self.config.review.token_budget;
        let (batches, skipped) = plan_batches(&checkpoint, budget, self.config.review.max_batches);
        let n = batches.len();
        let mut note = match strategy {
            Strategy::C => "strategy C: repo context, then L1 checks".to_string(),
            Strategy::D => "strategy D: repo context, then L1 checks and L3 repro tests".to_string(),
            _ => format!("strategy {strategy:?}"),
        };
        if n > 1 {
            note.push_str(&format!(", {n} batches"));
        }
        run.advance(ReviewState::Analyzing, Some(note))?;

        let params =
            ReviewParams { max_tokens: pcfg.max_tokens, temperature: pcfg.temperature, seed: self.config.review.seed };
        let mut summary = ContextSummary { token_budget: budget, ..Default::default() };
        summary.truncated.extend(skipped.iter().map(|p| format!("batch limit: {p}")));
        let mut usage = Usage::default();
        let mut raw_findings = Vec::new();
        let mut failure = None;
        for (i, batch) in batches.iter().enumerate() {
            let part = batch_checkpoint(&checkpoint, batch);
            let pkg = build(
                &sources_for(strategy),
                &ContextInput { checkpoint: &part, files: &files, task: req.task.as_deref() },
                budget,
            );
            summary.token_estimate += pkg.summary.token_estimate;
            summary.used_ranges.extend(pkg.summary.used_ranges.iter().cloned());
            summary.truncated.extend(pkg.summary.truncated.iter().cloned());
            match review_once(provider.as_ref(), &pkg.render(), &params, &pcfg).await {
                Ok(raw) => {
                    usage.add(raw.usage);
                    report.model_id = raw.model_id;
                    raw_findings.extend(raw.findings);
                }
                Err((msg, spent)) => {
                    usage.add(spent);
                    failure = Some(if n > 1 { format!("batch {}/{n}: {msg}", i + 1) } else { msg });
                    break;
                }
            }
        }
        report.context = summary;
        report.usage = usage;
        match failure {
            None => {
                let executes = matches!(strategy, Strategy::C | Strategy::D);
                run.advance(
                    ReviewState::Verifying,
                    Some(if executes {
                        "running checks in disposable containers built from the checkpoint".into()
                    } else {
                        format!("strategy {strategy:?} executes nothing; findings stay suspected")
                    }),
                )?;
                let (proposed, invalid) = normalize(raw_findings, &|p| view.read(p));
                report.invalid_locations = invalid;
                let ctx = findings::FindingCtx {
                    review_id: &review_id,
                    checkpoint_id: &checkpoint.id,
                    model_id: &report.model_id.clone(),
                };
                report.findings = findings::to_findings(proposed, &ctx, &|p| view.read(p));
                // L1 checks (C, D) and L3 repro tests (D) in the sandbox.
                let mut done_note = None;
                if executes {
                    let sandbox = self.sandbox();
                    let limits = self.limits();
                    let repro = cervello_verify::ReproStrategy::new(
                        provider.as_ref(),
                        cervello_verify::ReproParams {
                            max_tokens: params.max_tokens,
                            temperature: params.temperature,
                            seed: params.seed,
                        },
                    );
                    let consented = self.config.checks.iter().filter(|(_, c)| c.allowed);
                    let outcome = cervello_verify::verify(
                        cervello_verify::VerifyRequest {
                            git: &self.git,
                            blobs: &self.blobs,
                            checkpoint: &checkpoint,
                            checks: cervello_verify::consented_checks(
                                consented.map(|(n, c)| (n.clone(), c.command.clone())),
                            ),
                            repro: (strategy == Strategy::D).then_some(&repro as _),
                            sandbox: sandbox.as_ref(),
                            limits,
                            max_repro: cervello_verify::MAX_REPRO_ATTEMPTS,
                        },
                        &mut report.findings,
                    )
                    .await;
                    report.usage.add(outcome.usage);
                    done_note = Some(outcome.note);
                }
                run.advance(ReviewState::Completed, done_note)?;
            }
            Some(msg) => {
                let msg: String = msg.chars().take(MAX_ERROR_CHARS).collect();
                report.error = Some(msg.clone());
                run.advance(ReviewState::Failed, Some(msg))?;
            }
        }
        Ok((self.finish(report, run, started, &pcfg, &provider_name)?, false))
    }

    fn finish(
        &self,
        mut report: ReviewReport,
        run: state::Run<'_>,
        started: Instant,
        pcfg: &cervello_providers::ProviderConfig,
        provider_name: &str,
    ) -> anyhow::Result<ReviewReport> {
        report.state = run.state;
        report.transitions = run.transitions;
        report.cost_usd = pcfg.cost_usd(report.usage);
        report.duration_ms = started.elapsed().as_millis() as u64;
        self.store.save_report(&report)?;
        if report.state == ReviewState::Completed && report.error.is_none() {
            let key = self.cache_key(&report.checkpoint.id, report.strategy, provider_name, &pcfg.model);
            self.store.cache_review(&key, &report.review_id)?;
        }
        Ok(report)
    }

    fn cache_key(&self, checkpoint_id: &str, strategy: Strategy, provider: &str, model: &str) -> ReviewKey {
        ReviewKey {
            repo_root: self.repo_id(),
            checkpoint_id: checkpoint_id.into(),
            strategy: serde_json::to_value(strategy)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_default(),
            config_hash: config_hash(&self.config),
            provider: provider.into(),
            model: model.into(),
        }
    }

    /// The latest successful review under the cache key, with its findings
    /// replaced by their current rows (lifecycle, feedback, status).
    fn cached_review(
        &self,
        checkpoint_id: &str,
        strategy: Strategy,
        provider: &str,
        model: &str,
    ) -> anyhow::Result<Option<ReviewReport>> {
        let key = self.cache_key(checkpoint_id, strategy, provider, model);
        let Some(id) = self.store.cached_review(&key)? else { return Ok(None) };
        let Some(mut report) = self.store.get_report(&id)? else { return Ok(None) };
        let mut current = Vec::with_capacity(report.findings.len());
        for f in &report.findings {
            if let Some(now) = self.store.get_repo_finding(&key.repo_root, &f.id)? {
                current.push(now);
            }
        }
        report.findings = current;
        Ok(Some(report))
    }

    /// Findings for this repository (open only unless `include_inactive`).
    pub fn findings(&self, mut q: FindingQuery) -> anyhow::Result<Vec<Finding>> {
        q.repo_root.get_or_insert_with(|| self.repo_id());
        self.store.list_findings(&q)
    }

    fn repo_id(&self) -> String {
        self.git.root().display().to_string()
    }

    /// A finding of this repository (one store serves every repo under
    /// `home`, so ids are always looked up together with the repo).
    pub fn finding(&self, id: &str) -> anyhow::Result<Option<Finding>> {
        self.store.get_repo_finding(&self.repo_id(), id)
    }

    /// Log what `client` did with a finding of this repository. `detail`
    /// holds ids and titles only, never source code.
    pub fn record_interaction(
        &self,
        client: &str,
        finding_id: &str,
        action: InteractionAction,
        detail: serde_json::Value,
    ) -> anyhow::Result<()> {
        self.store.record_interaction(&Interaction::new(client, &self.repo_id(), finding_id, action, detail))
    }

    /// A finding's interactions in this repository, oldest first.
    pub fn interactions_for(&self, finding_id: &str) -> anyhow::Result<Vec<Interaction>> {
        self.store.interactions_for(&self.repo_id(), finding_id)
    }

    /// The finding's lines, padded by `pad` on each side, numbered from 1, as
    /// they were in the finding's checkpoint (not the working tree).
    pub fn code_window(&self, f: &Finding, pad: u32) -> anyhow::Result<Vec<(u32, String)>> {
        let report = self.store.get_report(&f.review_id)?.ok_or_else(|| anyhow!("review {} not found", f.review_id))?;
        let view = CheckpointView::new(&self.git, &self.blobs, &report.checkpoint);
        let Some(text) = view.read(&f.location.path) else { return Ok(vec![]) };
        let from = f.location.start_line.saturating_sub(pad).max(1);
        let to = f.location.end_line.saturating_add(pad);
        Ok(text.lines().zip(1u32..).filter(|(_, n)| (from..=to).contains(n)).map(|(l, n)| (n, l.to_string())).collect())
    }

    pub fn report(&self, review_id: &str) -> anyhow::Result<Option<ReviewReport>> {
        self.store.get_report(review_id)
    }

    /// Dismiss a finding of this repository (a person at the CLI). False if unknown here.
    pub fn dismiss(&self, id: &str, reason: Option<&str>) -> anyhow::Result<bool> {
        self.dismiss_by(id, reason, FeedbackSource::HumanCli)
    }

    /// `dismiss`, recording who gave the verdict.
    pub fn dismiss_by(&self, id: &str, reason: Option<&str>, source: FeedbackSource) -> anyhow::Result<bool> {
        self.store.dismiss_repo_finding(&self.repo_id(), id, reason, source)
    }

    /// `confirm`, recording who gave the verdict.
    pub fn confirm_by(&self, id: &str, reason: Option<&str>, source: FeedbackSource) -> anyhow::Result<bool> {
        self.store.confirm_repo_finding(&self.repo_id(), id, reason, source)
    }

    /// Every verdict on a finding of this repository, oldest first:
    /// (verdict, reason, source).
    pub fn feedback_history(&self, id: &str) -> anyhow::Result<Vec<(String, Option<String>, String)>> {
        if self.finding(id)?.is_none() {
            return Ok(vec![]);
        }
        self.store.feedback_rows(id)
    }

    /// Record that the user confirmed a finding of this repository as a real
    /// defect (ground truth for evaluation); its lifecycle is unchanged.
    /// False if unknown here.
    pub fn confirm(&self, id: &str, reason: Option<&str>) -> anyhow::Result<bool> {
        self.confirm_by(id, reason, FeedbackSource::HumanCli)
    }

    /// List configured providers; with `check`, verify reachability and the
    /// key by listing the provider's models (no tokens are spent).
    pub async fn check_providers(&self, check: bool) -> Vec<ProviderInfo> {
        let mut out = Vec::new();
        for (name, cfg) in &self.config.providers {
            let key = cfg.key_status();
            let mut info = ProviderInfo {
                name: name.clone(),
                kind: cfg.kind.as_str().into(),
                model: cfg.model.clone(),
                base_url: cfg.base_url.clone(),
                key_env: key.as_ref().map(|(env, _)| env.clone()),
                key_set: key.as_ref().map(|(_, set)| *set),
                reachable: None,
                latency_ms: None,
                detail: None,
            };
            if check {
                let started = Instant::now();
                let result = match build_provider(name, cfg, self.git.root()) {
                    Err(e) => Err(e.to_string()),
                    Ok(p) => match tokio::time::timeout(PING_TIMEOUT, p.list_models()).await {
                        Err(_) => Err("timed out".to_string()),
                        Ok(r) => r.map_err(|e| e.to_string()),
                    },
                };
                match result {
                    Ok(models) => {
                        info.reachable = Some(true);
                        info.latency_ms = Some(started.elapsed().as_millis() as u64);
                        let cli = matches!(cfg.kind, ProviderKind::ClaudeCli | ProviderKind::CodexCli);
                        info.detail = Some(if cli && cfg.model.is_empty() {
                            "CLI ready; uses its default model".to_string()
                        } else if cli {
                            "CLI ready".to_string()
                        } else if cfg.model.is_empty() {
                            format!("no model set; pick one from `cervello models --remote {name}`")
                        } else if models.iter().any(|m| m == &cfg.model) {
                            "model available".to_string()
                        } else {
                            format!("model '{}' not in the provider's model list", cfg.model)
                        });
                    }
                    Err(e) => {
                        info.reachable = Some(false);
                        info.detail = Some(e);
                    }
                }
            }
            out.push(info);
        }
        out
    }

    /// Model ids the provider's credentials can use.
    pub async fn remote_models(&self, provider: &str) -> anyhow::Result<Vec<String>> {
        let cfg = self
            .config
            .providers
            .get(provider)
            .ok_or_else(|| anyhow!("unknown provider '{provider}' (see `cervello models`)"))?;
        Ok(build_provider(provider, cfg, self.git.root())?.list_models().await?)
    }
}
