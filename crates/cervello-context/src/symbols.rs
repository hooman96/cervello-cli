use regex::Regex;
use std::sync::LazyLock;

const MAX_BLOCK_LINES: u32 = 150;
const WINDOW: u32 = 20;
const MAX_LOOKBACK: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    Python,
    Brace,
    Other,
}

impl Lang {
    pub fn from_path(path: &str) -> Lang {
        match path.rsplit('.').next() {
            Some("py") => Lang::Python,
            Some(
                "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "rs" | "go" | "java" | "kt" | "c" | "cc" | "cpp" | "h"
                | "cs" | "swift",
            ) => Lang::Brace,
            _ => Lang::Other,
        }
    }
}

/// Render 1-based inclusive lines as `"{n:>5} | {line}\n"`.
pub fn numbered(lines: &[&str], start: u32, end: u32) -> String {
    (start..=end).filter_map(|n| lines.get(n as usize - 1).map(|l| format!("{n:>5} | {l}\n"))).collect()
}

/// The function/class block enclosing `line` (1-based, inclusive range).
/// Falls back to a ±20 line window when no block is found or it is too long.
pub fn enclosing_block(lines: &[&str], line: u32, lang: Lang) -> (u32, u32) {
    let n = lines.len() as u32;
    if n == 0 {
        return (1, 1);
    }
    let line = line.clamp(1, n);
    let found = match lang {
        Lang::Python => python_block(lines, line),
        Lang::Brace => brace_block(lines, line),
        Lang::Other => None,
    };
    match found {
        Some((s, e)) if e - s < MAX_BLOCK_LINES => (s, e),
        _ => (line.saturating_sub(WINDOW).max(1), (line + WINDOW).min(n)),
    }
}

fn indent(s: &str) -> usize {
    s.len() - s.trim_start().len()
}

fn is_py_def(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("def ") || t.starts_with("async def ") || t.starts_with("class ")
}

fn python_block(lines: &[&str], line: u32) -> Option<(u32, u32)> {
    let idx = (line - 1) as usize;
    let target = if lines[idx].trim().is_empty() { usize::MAX } else { indent(lines[idx]) };
    let mut s = idx;
    loop {
        if is_py_def(lines[s]) && (s == idx || indent(lines[s]) < target) {
            break;
        }
        if s == 0 {
            return None;
        }
        s -= 1;
    }
    let def_indent = indent(lines[s]);
    let mut e = s + 1;
    while e < lines.len() && (lines[e].trim().is_empty() || indent(lines[e]) > def_indent) {
        e += 1;
    }
    while e > s + 1 && lines[e - 1].trim().is_empty() {
        e -= 1;
    }
    Some((s as u32 + 1, e as u32))
}

static BRACE_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(function|class|fn|func)\b|=>\s*\{|\)\s*(:\s*[^={]+)?\{\s*$").unwrap());
static CONTROL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(\}\s*)?(if|else|for|while|switch|catch|try|do)\b").unwrap());

fn brace_block(lines: &[&str], line: u32) -> Option<(u32, u32)> {
    let idx = (line - 1) as usize;
    let floor = idx.saturating_sub(MAX_LOOKBACK);
    for s in (floor..=idx).rev() {
        let l = lines[s];
        if !l.contains('{') || CONTROL.is_match(l) || !BRACE_HEADER.is_match(l) {
            continue;
        }
        if let Some(end) = match_brace(lines, s)
            && end >= idx
        {
            return Some((s as u32 + 1, end as u32 + 1));
        }
    }
    None
}

fn match_brace(lines: &[&str], start: usize) -> Option<usize> {
    let mut depth = 0i32;
    let mut opened = false;
    for (i, l) in lines.iter().enumerate().skip(start) {
        for c in l.chars() {
            match c {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if opened && depth <= 0 {
            return Some(i);
        }
    }
    None
}

/// Definition headers across Python, JS/TS and Rust; the name is the first
/// non-empty capture group.
pub(crate) static DEF_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^\s*(?:async\s+)?def\s+([A-Za-z_]\w*)|^\s*class\s+([A-Za-z_]\w*)|\bfunction\s+([A-Za-z_$][\w$]*)|\b(?:const|let|var)\s+([A-Za-z_$][\w$]*)\s*=\s*(?:async\s*)?(?:\([^)]*\)|[A-Za-z_$][\w$]*)\s*=>|^\s*(?:pub\s+)?(?:async\s+)?fn\s+([A-Za-z_]\w*)",
    )
    .unwrap()
});

pub(crate) fn def_name(line: &str) -> Option<String> {
    let caps = DEF_RE.captures(line)?;
    caps.iter().skip(1).flatten().next().map(|m| m.as_str().to_string())
}
