//! The reviewer: proposes suspected defects. It never verifies anything;
//! every finding it produces is a claim for the verifier to test.

use cervello_contract::{Category, Location, Severity, Usage, sha256_hex};
use cervello_providers::{CompletionRequest, Message, ModelProvider, ProviderError};
use serde::Deserialize;

pub const REVIEW_PROMPT_VERSION: &str = "review.v2";
const REVIEW_PROMPT: &str = include_str!("prompts/review.v2.md");
const REPAIR_KIND: &str = "review.v2.repair";
/// Placeholder in the prompt template for the per-request fence tag.
const FENCE_PLACEHOLDER: &str = "{{FENCE}}";

/// Hash of the prompt template (before the per-request fence tag is filled in).
pub fn prompt_sha256() -> String {
    sha256_hex(REVIEW_PROMPT.as_bytes())
}

/// The tag that fences repository content for this request, e.g.
/// `repository-3f2a9c01`. Repository text can contain `</repository>`; a tag
/// derived from the content itself is unknown to whoever wrote that content,
/// so it cannot be closed early. Deterministic, so identical requests stay
/// identical; if the content happens to contain the tag, the next candidate
/// is used.
pub fn fence_tag(context: &str) -> String {
    cervello_contract::fence_tag("repository", context)
}

/// A finding exactly as the model wrote it; parsed leniently.
#[derive(Debug, Clone, Deserialize)]
pub struct RawFinding {
    #[serde(default)]
    pub category: String,
    #[serde(default)]
    pub severity: String,
    #[serde(default = "half")]
    pub confidence: f64,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub start_line: u32,
    #[serde(default)]
    pub end_line: u32,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub explanation: String,
    #[serde(default)]
    pub evidence_quote: String,
    #[serde(default)]
    pub recommended_action: String,
    #[serde(default)]
    pub reproducible: bool,
    #[serde(default)]
    pub repro_hint: Option<String>,
    /// Set when this entry could not be read as a finding (e.g. a negative
    /// line). `normalize` drops it and counts it invalid, so one bad entry
    /// costs one finding rather than the whole review.
    #[serde(skip)]
    pub malformed: bool,
}

fn half() -> f64 {
    0.5
}

impl RawFinding {
    fn malformed() -> Self {
        let mut f: RawFinding = serde_json::from_value(serde_json::json!({})).expect("all fields have defaults");
        f.malformed = true;
        f
    }
}

#[derive(Debug, Deserialize)]
struct ReviewOutput {
    /// Required; `null` is read as "no findings"; each entry is parsed on its own.
    findings: serde_json::Value,
}

/// A line number as models actually write it: `12` or `"12"`. Missing or
/// null is 0 (unknown; `normalize` decides). Negative, fractional or
/// non-numeric is `None`.
fn lenient_line(v: Option<&serde_json::Value>) -> Option<u32> {
    use serde_json::Value;
    match v {
        None | Some(Value::Null) => Some(0),
        Some(Value::Number(n)) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Some(Value::String(s)) => s.trim().parse().ok(),
        Some(_) => None,
    }
}

/// Parse one entry of `findings`, coercing string line numbers.
fn parse_finding(mut v: serde_json::Value) -> RawFinding {
    let Some(obj) = v.as_object_mut() else { return RawFinding::malformed() };
    for key in ["start_line", "end_line"] {
        match lenient_line(obj.get(key)) {
            Some(n) => {
                obj.insert(key.into(), n.into());
            }
            None => return RawFinding::malformed(),
        }
    }
    serde_json::from_value(v).unwrap_or_else(|_| RawFinding::malformed())
}

/// A finding with validated location and normalized enums.
#[derive(Debug, Clone, PartialEq)]
pub struct ProposedFinding {
    pub category: Category,
    pub severity: Severity,
    pub confidence: f32,
    pub location: Location,
    pub title: String,
    pub explanation: String,
    pub evidence_quote: String,
    pub recommended_action: String,
    pub reproducible: bool,
    pub repro_hint: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct ReviewParams {
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub seed: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct RawReview {
    pub findings: Vec<RawFinding>,
    pub usage: Usage,
    pub model_id: String,
    pub attempts: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum ReviewError {
    #[error(transparent)]
    Provider(#[from] ProviderError),
    #[error("model output invalid after repair: {error}")]
    InvalidOutput { raw: String, error: String, usage: Usage },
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

/// Extract the JSON object from model output (tolerates prose, fences, <think>).
pub fn parse_output(text: &str) -> Result<Vec<RawFinding>, String> {
    let cleaned = strip_think(text);
    let (Some(start), Some(end)) = (cleaned.find('{'), cleaned.rfind('}')) else {
        return Err("no JSON object in output".into());
    };
    if end < start {
        return Err("no JSON object in output".into());
    }
    let out =
        serde_json::from_str::<ReviewOutput>(&cleaned[start..=end]).map_err(|e| format!("invalid review JSON: {e}"))?;
    match out.findings {
        serde_json::Value::Null => Ok(vec![]),
        serde_json::Value::Array(items) => Ok(items.into_iter().map(parse_finding).collect()),
        _ => Err("invalid review JSON: `findings` must be an array".into()),
    }
}

fn key(s: &str) -> String {
    s.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

pub fn parse_category(s: &str) -> Category {
    match key(s).as_str() {
        "logic" | "logic_error" | "correctness" => Category::Logic,
        "boundary" | "edge_case" | "off_by_one" => Category::Boundary,
        "concurrency" | "race" | "race_condition" => Category::Concurrency,
        "security" | "injection" => Category::Security,
        "authorization" | "authz" | "auth" | "access_control" => Category::Authorization,
        "api_contract" | "api" | "contract" => Category::ApiContract,
        "idempotency" | "retry" => Category::Idempotency,
        "transaction" | "atomicity" => Category::Transaction,
        "error_handling" | "errors" | "exception_handling" => Category::ErrorHandling,
        "integration" | "cross_file" => Category::Integration,
        _ => Category::Other,
    }
}

pub fn parse_severity(s: &str) -> Severity {
    match key(s).as_str() {
        "low" | "info" | "minor" | "trivial" => Severity::Low,
        "high" | "major" | "severe" => Severity::High,
        "critical" | "blocker" => Severity::Critical,
        _ => Severity::Medium,
    }
}

/// Lines of slack around a cited range within which the quote must appear.
const LOCATION_SLACK: u32 = 3;

fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first substantive line of a quote, whitespace-normalized.
fn quote_key(quote: &str) -> Option<String> {
    quote.lines().map(squash).find(|l| l.chars().count() >= 4)
}

/// Validate each finding's location against the file it cites.
///
/// With an evidence quote, the quote must actually appear in the file: kept
/// as cited when it appears within a few lines of the cited range, relocated
/// to the nearest occurrence when the model got the lines wrong, and dropped
/// (counted invalid) when it appears nowhere, i.e. it was invented. Without a
/// quote only the line bounds are checked.
pub fn normalize(raw: Vec<RawFinding>, read: &dyn Fn(&str) -> Option<String>) -> (Vec<ProposedFinding>, u32) {
    let mut ok = Vec::new();
    let mut invalid = 0;
    for r in raw {
        if r.malformed {
            invalid += 1;
            continue;
        }
        let Some(text) = read(&r.path) else {
            invalid += 1;
            continue;
        };
        let lines: Vec<&str> = text.lines().collect();
        let len = lines.len() as u32;
        let (mut start, mut end) = (r.start_line, r.end_line);
        match quote_key(&r.evidence_quote) {
            Some(key) => {
                let hits: Vec<u32> = lines
                    .iter()
                    .enumerate()
                    .filter(|(_, l)| squash(l).contains(&key))
                    .map(|(i, _)| i as u32 + 1)
                    .collect();
                let Some(&nearest) = hits.iter().min_by_key(|&&h| (i64::from(h) - i64::from(start)).abs()) else {
                    invalid += 1;
                    continue;
                };
                let (lo, hi) = (start.saturating_sub(LOCATION_SLACK), end.max(start) + LOCATION_SLACK);
                if start == 0 || start > len || !hits.iter().any(|&h| h >= lo && h <= hi) {
                    let span = r.evidence_quote.lines().filter(|l| !l.trim().is_empty()).count().max(1) as u32;
                    start = nearest;
                    end = nearest + span - 1;
                }
            }
            None if r.start_line == 0 || r.start_line > len => {
                invalid += 1;
                continue;
            }
            None => {}
        }
        let end = end.clamp(start, len);
        ok.push(ProposedFinding {
            category: parse_category(&r.category),
            severity: parse_severity(&r.severity),
            confidence: r.confidence.clamp(0.0, 1.0) as f32,
            location: Location { path: r.path, start_line: start, end_line: end },
            title: r.title,
            explanation: r.explanation,
            evidence_quote: r.evidence_quote,
            recommended_action: r.recommended_action,
            reproducible: r.reproducible,
            repro_hint: r.repro_hint.filter(|h| !h.trim().is_empty()),
        });
    }
    (ok, invalid)
}

/// One review attempt plus at most one repair attempt.
pub async fn run_review(
    provider: &dyn ModelProvider,
    context: &str,
    params: &ReviewParams,
) -> Result<RawReview, ReviewError> {
    let tag = fence_tag(context);
    let mut messages = vec![
        Message::system(REVIEW_PROMPT.replace(FENCE_PLACEHOLDER, &tag)),
        Message::user(format!("<{tag}>\n{context}\n</{tag}>\n\nReview the change above.")),
    ];
    let mut usage = Usage::default();
    let mut last = (String::new(), String::new());
    for (attempt, kind) in [REVIEW_PROMPT_VERSION, REPAIR_KIND].into_iter().enumerate() {
        let req = CompletionRequest {
            kind: kind.into(),
            messages: messages.clone(),
            json: true,
            max_tokens: params.max_tokens,
            temperature: params.temperature,
            seed: params.seed,
        };
        let c = provider.complete(&req).await?;
        usage.add(Usage { prompt_tokens: c.prompt_tokens, completion_tokens: c.completion_tokens });
        match parse_output(&c.text) {
            Ok(findings) => {
                return Ok(RawReview { findings, usage, model_id: c.model_id, attempts: attempt as u32 + 1 });
            }
            Err(error) => {
                messages.push(Message::assistant(c.text.clone()));
                messages.push(Message::user(format!(
                    "Your previous reply was not valid: {error}. Reply with ONLY the JSON object described in the instructions."
                )));
                last = (c.text, error);
            }
        }
    }
    Err(ReviewError::InvalidOutput { raw: last.0, error: last.1, usage })
}
