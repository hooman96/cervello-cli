use crate::symbols::{DEF_RE, def_name};
use crate::{ContextInput, ContextItem, ContextSource, Lang, changed_lines, enclosing_block, numbered};
use cervello_contract::{FileStatus, Strategy};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

const SMALL_FILE_LINES: usize = 200;
const MAX_HITS_PER_SYMBOL: usize = 5;
const MAX_RELATED_TESTS: usize = 2;
const MAX_IMPORTS: usize = 8;
/// Definitions are a tie-breaker for what a call means, not the whole picture:
/// a handful of blocks is enough to tell same-named functions apart.
const MAX_DEFINITIONS: usize = 5;
/// Bounds the `grep_word` scans per review (each one may read every file).
const MAX_CALLED_NAMES: usize = 20;

pub fn sources_for(strategy: Strategy) -> Vec<Box<dyn ContextSource>> {
    match strategy {
        Strategy::A => vec![Box::new(DiffSource), Box::new(TaskSource)],
        _ => vec![
            Box::new(DiffSource),
            Box::new(EnclosingSymbolSource),
            Box::new(CallersSource),
            Box::new(DefinitionsSource),
            Box::new(RelatedTestsSource),
            Box::new(ImportsSource),
            Box::new(RepoInstructionsSource),
            Box::new(TaskSource),
        ],
    }
}

fn head_item(source: &'static str, path: &str, content: &str, max_lines: usize, number: bool) -> Option<ContextItem> {
    let lines: Vec<&str> = content.lines().take(max_lines).collect();
    if lines.is_empty() {
        return None;
    }
    let end = lines.len() as u32;
    let text = if number { numbered(&lines, 1, end) } else { lines.join("\n") + "\n" };
    Some(ContextItem { source, path: Some(path.to_string()), start_line: 1, end_line: end, text })
}

fn live_changed(i: &ContextInput<'_>) -> Vec<String> {
    i.checkpoint.files.iter().filter(|f| f.status != FileStatus::Deleted).map(|f| f.path.clone()).collect()
}

pub struct DiffSource;
impl ContextSource for DiffSource {
    fn name(&self) -> &'static str {
        "diff"
    }
    fn priority(&self) -> u8 {
        1
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        if i.checkpoint.diff.trim().is_empty() {
            return vec![];
        }
        vec![ContextItem { source: "diff", path: None, start_line: 0, end_line: 0, text: i.checkpoint.diff.clone() }]
    }
}

/// Whole changed file when small, otherwise the blocks around changed lines.
pub struct EnclosingSymbolSource;
impl ContextSource for EnclosingSymbolSource {
    fn name(&self) -> &'static str {
        "enclosing_symbol"
    }
    fn priority(&self) -> u8 {
        2
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        let mut out = Vec::new();
        for (path, changed) in changed_lines(&i.checkpoint.diff) {
            let Some(content) = i.files.read(&path) else { continue };
            let lines: Vec<&str> = content.lines().collect();
            if lines.is_empty() {
                continue;
            }
            if lines.len() <= SMALL_FILE_LINES {
                let end = lines.len() as u32;
                let text = numbered(&lines, 1, end);
                out.push(ContextItem { source: "changed_file", path: Some(path), start_line: 1, end_line: end, text });
                continue;
            }
            let lang = Lang::from_path(&path);
            let mut ranges: Vec<(u32, u32)> = changed.iter().map(|&l| enclosing_block(&lines, l, lang)).collect();
            ranges.sort_unstable();
            let mut merged: Vec<(u32, u32)> = Vec::new();
            for (s, e) in ranges {
                match merged.last_mut() {
                    Some(last) if s <= last.1 + 1 => last.1 = last.1.max(e),
                    _ => merged.push((s, e)),
                }
            }
            for (s, e) in merged {
                let text = numbered(&lines, s, e);
                out.push(ContextItem {
                    source: "enclosing_symbol",
                    path: Some(path.clone()),
                    start_line: s,
                    end_line: e,
                    text,
                });
            }
        }
        out
    }
}

/// Call sites, in other files, of symbols defined in the changed blocks.
pub struct CallersSource;

fn changed_symbols(i: &ContextInput<'_>) -> Vec<(String, String)> {
    let mut out: BTreeSet<(String, String)> = BTreeSet::new();
    for (path, changed) in changed_lines(&i.checkpoint.diff) {
        let Some(content) = i.files.read(&path) else { continue };
        let lines: Vec<&str> = content.lines().collect();
        let lang = Lang::from_path(&path);
        if lines.is_empty() || lang == Lang::Other {
            continue;
        }
        for l in changed {
            let (s, _) = enclosing_block(&lines, l, lang);
            let header = lines.get(s as usize - 1).copied().unwrap_or("");
            if let Some(name) = def_name(header)
                && name.len() >= 3
                && !name.starts_with("__")
            {
                out.insert((path.clone(), name));
            }
        }
    }
    out.into_iter().collect()
}

impl ContextSource for CallersSource {
    fn name(&self) -> &'static str {
        "callers"
    }
    fn priority(&self) -> u8 {
        3
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        let mut out = Vec::new();
        for (def_path, name) in changed_symbols(i) {
            let call = Regex::new(&format!(r"\b{}\s*\(", regex::escape(&name))).expect("escaped name is valid");
            let mut by_file: BTreeMap<String, Vec<u32>> = BTreeMap::new();
            for (p, l) in i.files.grep_word(&name) {
                if p != def_path && Lang::from_path(&p) != Lang::Other {
                    by_file.entry(p).or_default().push(l);
                }
            }
            let mut hits = 0;
            'files: for (p, found) in by_file {
                let Some(content) = i.files.read(&p) else { continue };
                let lines: Vec<&str> = content.lines().collect();
                for l in found {
                    let Some(text) = lines.get(l as usize - 1) else { continue };
                    if !call.is_match(text) || DEF_RE.is_match(text) {
                        continue;
                    }
                    let (s, e) = (l.saturating_sub(3).max(1), (l + 3).min(lines.len() as u32));
                    out.push(ContextItem {
                        source: "callers",
                        path: Some(p.clone()),
                        start_line: s,
                        end_line: e,
                        text: format!("call site of `{name}`:\n{}", numbered(&lines, s, e)),
                    });
                    hits += 1;
                    if hits >= MAX_HITS_PER_SYMBOL {
                        break 'files;
                    }
                }
            }
        }
        out
    }
}

/// `name(` or `.name(`: an identifier immediately called.
static CALL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"([A-Za-z_]\w*)\s*\(").unwrap());

/// Call-like words that are never user-defined functions worth looking up.
const NOT_CALLS: &str = "if for while match switch catch return fn def function print println format assert super \
                         self len str int Some Ok Err Box Vec new await typeof sizeof elif and not isinstance range \
                         list dict set";

/// Identifiers called on the changed lines of every changed file, in order of
/// first appearance, with the file they are called from.
fn called_names(i: &ContextInput<'_>) -> Vec<(String, String)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (path, changed) in changed_lines(&i.checkpoint.diff) {
        let Some(content) = i.files.read(&path) else { continue };
        let lines: Vec<&str> = content.lines().collect();
        for l in changed {
            let Some(text) = lines.get(l as usize - 1) else { continue };
            for caps in CALL_RE.captures_iter(text) {
                let name = caps[1].to_string();
                if name.len() >= 3 && !NOT_CALLS.split_whitespace().any(|w| w == name) && seen.insert(name.clone()) {
                    out.push((path.clone(), name));
                }
            }
        }
    }
    out.truncate(MAX_CALLED_NAMES);
    out
}

/// Definitions, in other files, of functions called on changed lines. A model
/// that only sees the call guesses the callee's signature; with two same-named
/// methods (`Feed::prewarm(&[Candidate])` vs `PreviewResolver::prewarm(Vec<…>)`)
/// it guesses wrong. Showing every candidate definition lets it check.
pub struct DefinitionsSource;
impl ContextSource for DefinitionsSource {
    fn name(&self) -> &'static str {
        "definitions"
    }
    fn priority(&self) -> u8 {
        4
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        let mut out = Vec::new();
        for (call_path, name) in called_names(i) {
            let mut hits = i.files.grep_word(&name);
            hits.sort();
            for (p, l) in hits {
                if out.len() >= MAX_DEFINITIONS {
                    return out;
                }
                let lang = Lang::from_path(&p);
                if p == call_path || lang == Lang::Other {
                    continue;
                }
                let Some(content) = i.files.read(&p) else { continue };
                let lines: Vec<&str> = content.lines().collect();
                let Some(header) = lines.get(l as usize - 1) else { continue };
                if def_name(header).as_deref() != Some(name.as_str()) {
                    continue;
                }
                let (s, e) = enclosing_block(&lines, l, lang);
                out.push(ContextItem {
                    source: "definitions",
                    path: Some(p.clone()),
                    start_line: s,
                    end_line: e,
                    text: format!("definition of `{name}`:\n{}", numbered(&lines, s, e)),
                });
            }
        }
        out
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

pub struct RelatedTestsSource;
impl ContextSource for RelatedTestsSource {
    fn name(&self) -> &'static str {
        "related_tests"
    }
    fn priority(&self) -> u8 {
        5
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        let changed = live_changed(i);
        let all = i.files.list();
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for path in &changed {
            let name = file_name(path);
            let stem = name.split('.').next().unwrap_or(name);
            if stem.len() < 2 || name.contains("test") || name.contains("spec") {
                continue;
            }
            let wanted = |candidate: &str| {
                let n = file_name(candidate);
                n == format!("test_{stem}.py")
                    || n.starts_with(&format!("{stem}_test."))
                    || n.starts_with(&format!("{stem}.test."))
                    || n.starts_with(&format!("{stem}.spec."))
            };
            for candidate in all.iter().filter(|c| wanted(c) && !changed.contains(c)).take(MAX_RELATED_TESTS) {
                if !seen.insert(candidate.clone()) {
                    continue;
                }
                if let Some(item) =
                    i.files.read(candidate).and_then(|c| head_item("related_tests", candidate, &c, 200, true))
                {
                    out.push(item);
                }
            }
        }
        out
    }
}

static PY_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*(?:from\s+([\w.]+)\s+import|import\s+([\w.]+))").unwrap());
static JS_IMPORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:from\s+|require\(\s*)['"](\.{1,2}/[^'"]+)['"]"#).unwrap());

fn join_rel(dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if dir.is_empty() { vec![] } else { dir.split('/').collect() };
    for seg in rel.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                parts.pop()?;
            }
            s => parts.push(s),
        }
    }
    Some(parts.join("/"))
}

fn import_candidates(path: &str, content: &str) -> Vec<String> {
    let mut out = Vec::new();
    match Lang::from_path(path) {
        Lang::Python => {
            for caps in PY_IMPORT.captures_iter(content) {
                let Some(m) = caps.get(1).or_else(|| caps.get(2)) else { continue };
                let module = m.as_str();
                if module.starts_with('.') {
                    continue;
                }
                let base = module.replace('.', "/");
                out.push(format!("{base}.py"));
                out.push(format!("{base}/__init__.py"));
            }
        }
        Lang::Brace => {
            let dir = path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
            for caps in JS_IMPORT.captures_iter(content) {
                let Some(base) = join_rel(dir, &caps[1]) else { continue };
                for ext in ["", ".ts", ".tsx", ".js", ".jsx", "/index.ts", "/index.js"] {
                    out.push(format!("{base}{ext}"));
                }
            }
        }
        Lang::Other => {}
    }
    out
}

pub struct ImportsSource;
impl ContextSource for ImportsSource {
    fn name(&self) -> &'static str {
        "imports"
    }
    fn priority(&self) -> u8 {
        6
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        let changed = live_changed(i);
        let all: BTreeSet<String> = i.files.list().into_iter().collect();
        let mut chosen = BTreeSet::new();
        for path in &changed {
            let Some(content) = i.files.read(path) else { continue };
            for candidate in import_candidates(path, &content) {
                if all.contains(&candidate) && !changed.contains(&candidate) {
                    chosen.insert(candidate);
                }
            }
        }
        chosen
            .into_iter()
            .take(MAX_IMPORTS)
            .filter_map(|p| i.files.read(&p).and_then(|c| head_item("imports", &p, &c, 80, true)))
            .collect()
    }
}

pub struct RepoInstructionsSource;
impl ContextSource for RepoInstructionsSource {
    fn name(&self) -> &'static str {
        "repo_instructions"
    }
    fn priority(&self) -> u8 {
        7
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        ["CLAUDE.md", "AGENTS.md", "CONTRIBUTING.md", ".cursorrules"]
            .iter()
            .filter_map(|p| i.files.read(p).and_then(|c| head_item("repo_instructions", p, &c, 120, false)))
            .collect()
    }
}

pub struct TaskSource;
impl ContextSource for TaskSource {
    fn name(&self) -> &'static str {
        "task"
    }
    fn priority(&self) -> u8 {
        8
    }
    fn collect(&self, i: &ContextInput<'_>) -> Vec<ContextItem> {
        i.task
            .filter(|t| !t.trim().is_empty())
            .map(|t| ContextItem { source: "task", path: None, start_line: 0, end_line: 0, text: t.to_string() })
            .into_iter()
            .collect()
    }
}
