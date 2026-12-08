//! What a repro run proves. Pure functions over `ExecResult`.
//!
//! Python's unittest writes its report and summary to **stderr**; stdout is
//! the test's own output and is never trusted. A finding is reproduced only
//! if the process exited exactly 1 and the last two non-empty stderr lines are
//! unittest's `Ran N tests in …` and `FAILED (failures=N)` with no errors.

use crate::ExecResult;
use cervello_contract::FindingStatus;

/// What one run says about a repro test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Ran and failed by assertion; carries the assertion line.
    Reproduced(String),
    /// Ran and passed.
    Passed,
    /// Could not run, or failed for a reason other than an assertion.
    CouldNotRun(String),
}

const LOAD_ERRORS: [&str; 5] = ["ModuleNotFoundError", "ImportError", "SyntaxError", "IndentationError", "NameError"];

/// Keys of a `FAILED (k=v, …)` / `OK (k=v, …)` summary.
fn counts(inner: &str) -> Option<Vec<(String, u32)>> {
    if inner.trim().is_empty() {
        return Some(vec![]);
    }
    inner.split(", ").map(|kv| kv.split_once('=').and_then(|(k, v)| Some((k.to_string(), v.parse().ok()?)))).collect()
}

/// `Ran N test(s) in X` → N.
fn ran_count(line: &str) -> Option<u32> {
    let rest = line.strip_prefix("Ran ")?;
    let (n, rest) = rest.split_once(' ')?;
    (rest.starts_with("test in ") || rest.starts_with("tests in ")).then(|| n.parse().ok())?
}

fn assertion_line(stderr: &str) -> String {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("AssertionError"))
        .unwrap_or("AssertionError")
        .chars()
        .take(300)
        .collect()
}

/// The last two non-empty stderr lines: (`Ran …` line, summary line).
fn tail2(stderr: &str) -> (Option<&str>, Option<&str>) {
    let mut it = stderr.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).rev();
    let last = it.next();
    (it.next(), last)
}

/// Pure: read one run's exit status and stderr.
pub fn assess(r: &ExecResult) -> Outcome {
    if !r.ran {
        return Outcome::CouldNotRun(r.error.clone().unwrap_or_else(|| "did not run".into()));
    }
    if r.timed_out {
        return Outcome::CouldNotRun(r.error.clone().unwrap_or_else(|| "timed out".into()));
    }
    let Some(code) = r.exit_code else {
        return Outcome::CouldNotRun("killed before it finished".into());
    };
    let (ran_line, summary) = tail2(&r.stderr);
    let ran = ran_line.and_then(ran_count);
    match code {
        0 => match (ran, summary) {
            (_, Some("NO TESTS RAN")) | (Some(0), _) => Outcome::CouldNotRun("no tests ran".into()),
            (Some(_), Some(s)) if s == "OK" || s.starts_with("OK (") => Outcome::Passed,
            _ => Outcome::CouldNotRun("exited 0 without a unittest summary on stderr".into()),
        },
        1 => {
            let parsed = summary.and_then(|s| s.strip_prefix("FAILED (")?.strip_suffix(')')).and_then(counts);
            match (ran, parsed) {
                (Some(n), Some(kv)) if n > 0 => {
                    let get = |k: &str| kv.iter().find(|(key, _)| key == k).map_or(0, |(_, v)| *v);
                    let known = ["failures", "errors", "skipped", "expected failures", "unexpected successes"];
                    if kv.iter().any(|(k, _)| !known.contains(&k.as_str())) {
                        Outcome::CouldNotRun("unrecognized unittest summary".into())
                    } else if get("errors") > 0 {
                        Outcome::CouldNotRun(format!(
                            "the test errored ({} error(s): import, collection or runtime error), not an assertion failure",
                            get("errors")
                        ))
                    } else if get("unexpected successes") > 0 {
                        Outcome::CouldNotRun("unexpected successes, not an assertion failure".into())
                    } else if get("failures") > 0 {
                        Outcome::Reproduced(assertion_line(&r.stderr))
                    } else {
                        Outcome::CouldNotRun("FAILED summary without failures".into())
                    }
                }
                _ => match LOAD_ERRORS.iter().find(|e| r.stderr.contains(*e)) {
                    Some(e) => Outcome::CouldNotRun(format!("{e}: the test could not load")),
                    None => Outcome::CouldNotRun("exited 1 without a unittest failure summary on stderr".into()),
                },
            }
        }
        126 | 127 => Outcome::CouldNotRun(format!("command not found in the sandbox image (exit {code})")),
        137 => Outcome::CouldNotRun("killed (time, memory or process limit)".into()),
        _ => Outcome::CouldNotRun(format!("exited {code} without a unittest failure summary")),
    }
}

/// Status from a finding's repro runs. `verified_defect` only if
/// every run completed and one failed by assertion; any run that could not
/// complete makes it a gap; all passing (or nothing attempted) stays suspected.
pub fn classify(results: &[ExecResult]) -> FindingStatus {
    let outcomes: Vec<Outcome> = results.iter().map(assess).collect();
    if outcomes.iter().any(|o| matches!(o, Outcome::CouldNotRun(_))) {
        FindingStatus::VerificationGap
    } else if outcomes.iter().any(|o| matches!(o, Outcome::Reproduced(_))) {
        FindingStatus::VerifiedDefect
    } else {
        FindingStatus::SuspectedDefect
    }
}
