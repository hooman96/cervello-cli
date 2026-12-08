//! Benchmark cases: `case.toml` + `pre/` (committed state) + `change/`
//! (uncommitted overlay under review). Each run reviews a throwaway scratch
//! repository built from the case; the user's repositories are never touched.

use crate::{Config, Engine, NullSink};
use anyhow::{Context, bail, ensure};
use cervello_contract::{
    CaseSource, EVAL_CASE_V1, EVAL_RUN_V1, EvalCase, EvalRunResult, ReviewRequest, Split, TruthItem, now_rfc3339,
};
use cervello_providers::ModelProvider;
use serde::Deserialize;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;

pub const CASE_FILE: &str = "case.toml";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CaseFile {
    id: String,
    split: Split,
    family: String,
    source: CaseSource,
    #[serde(default)]
    source_url: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    truth: Vec<TruthItem>,
}

pub fn load_case(dir: &Path) -> anyhow::Result<EvalCase> {
    let path = dir.join(CASE_FILE);
    let text = fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let c: CaseFile = toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    Ok(EvalCase {
        schema_version: EVAL_CASE_V1.into(),
        id: c.id,
        split: c.split,
        family: c.family,
        source: c.source,
        source_url: c.source_url.filter(|u| !u.is_empty()),
        notes: c.notes,
        truth: c.truth,
    })
}

/// Load a case and check it is well formed: `pre/` and `change/` exist and
/// every truth item cites existing lines of the post-change file.
pub fn validate_case(dir: &Path) -> anyhow::Result<EvalCase> {
    let case = load_case(dir)?;
    for sub in ["pre", "change"] {
        ensure!(dir.join(sub).is_dir(), "{}: missing {sub}/ directory", case.id);
    }
    ensure!(!case.id.trim().is_empty(), "case id is empty");
    for t in &case.truth {
        let file = [dir.join("change").join(&t.path), dir.join("pre").join(&t.path)]
            .into_iter()
            .find(|p| p.is_file())
            .with_context(|| format!("{}: truth path {} exists in neither change/ nor pre/", case.id, t.path))?;
        let lines = fs::read_to_string(&file).map(|s| s.lines().count() as u32).unwrap_or(0);
        ensure!(
            t.start_line >= 1 && t.start_line <= t.end_line && t.end_line <= lines,
            "{}: truth {}:{}-{} is outside the file's line range 1-{lines}",
            case.id,
            t.path,
            t.start_line,
            t.end_line
        );
    }
    Ok(case)
}

/// Directories under `root` that contain a `case.toml`, sorted.
pub fn find_cases(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        if dir.join(CASE_FILE).is_file() {
            out.push(dir.to_path_buf());
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                walk(&e.path(), out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}

/// Copy by rewriting bytes (fresh mtimes; see testkit note on fs::copy).
fn copy_tree(src: &Path, dest: &Path) -> anyhow::Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let to = dest.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir_all(&to)?;
            copy_tree(&entry.path(), &to)?;
        } else {
            fs::write(&to, fs::read(entry.path())?)?;
        }
    }
    Ok(())
}

/// Git for scratch repositories Cervello creates itself. Never used on a
/// user repository (those go through the read-only `GitCmd`).
fn scratch_git(dir: &Path, args: &[&str]) -> anyhow::Result<()> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["-c", "user.name=cervello-eval", "-c", "user.email=eval@cervello.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .context("running git")?;
    if !out.status.success() {
        bail!("git {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// A temporary repository: `pre/` committed on `main`, `change/` overlaid
/// uncommitted. Removed when the returned handle is dropped.
pub fn build_case_repo(dir: &Path) -> anyhow::Result<tempfile::TempDir> {
    let repo = tempfile::tempdir()?;
    copy_tree(&dir.join("pre"), repo.path()).context("copying pre/")?;
    scratch_git(repo.path(), &["init", "-q", "-b", "main"])?;
    scratch_git(repo.path(), &["add", "-A"])?;
    scratch_git(repo.path(), &["commit", "-q", "--allow-empty", "-m", "pre-change state"])?;
    copy_tree(&dir.join("change"), repo.path()).context("copying change/")?;
    Ok(repo)
}

/// Review one case in a scratch repo. `provider_override` is for tests.
pub async fn run_case(
    dir: &Path,
    home: &Path,
    config: Config,
    req: &ReviewRequest,
    provider_override: Option<Arc<dyn ModelProvider>>,
) -> anyhow::Result<EvalRunResult> {
    let case = validate_case(dir)?;
    let repo = build_case_repo(dir)?;
    let mut engine = Engine::with_config(repo.path().to_path_buf(), home, config)?;
    if let Some(p) = provider_override {
        engine.set_provider_override(p);
    }
    let started_at = now_rfc3339();
    let clock = Instant::now();
    let report = engine.review(req, &NullSink).await?;
    Ok(EvalRunResult {
        schema_version: EVAL_RUN_V1.into(),
        case,
        provider: report.provider.clone(),
        strategy: report.strategy,
        report,
        started_at,
        wall_ms: clock.elapsed().as_millis() as u64,
    })
}
