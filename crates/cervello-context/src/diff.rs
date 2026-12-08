use std::collections::BTreeMap;

/// Lines still expected in the current hunk, from its `@@ -a,b +c,d @@`
/// header. While any remain, every line is content: a removed `-- comment`
/// shows as `--- comment` and an added `++x` as `+++x`, and neither is a file
/// header.
#[derive(Default)]
struct Hunk {
    old: u32,
    new: u32,
}

impl Hunk {
    fn start(header: &str) -> Hunk {
        let count = |sign: char| -> u32 {
            let Some(range) = header.split_whitespace().find_map(|t| t.strip_prefix(sign)) else { return 0 };
            match range.split_once(',') {
                Some((_, n)) => n.parse().unwrap_or(0),
                None => 1,
            }
        };
        Hunk { old: count('-'), new: count('+') }
    }

    fn active(&self) -> bool {
        self.old > 0 || self.new > 0
    }

    /// Account for one content line.
    fn consume(&mut self, line: &str) {
        match line.as_bytes().first() {
            Some(b'+') => self.new = self.new.saturating_sub(1),
            Some(b'-') => self.old = self.old.saturating_sub(1),
            Some(b'\\') => {}
            _ => {
                self.old = self.old.saturating_sub(1);
                self.new = self.new.saturating_sub(1);
            }
        }
    }
}

/// New-side line numbers touched by a unified diff, per file: every `+` line,
/// plus the position of each removal. Sorted and deduplicated.
pub fn changed_lines(diff: &str) -> BTreeMap<String, Vec<u32>> {
    let mut out: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut new_line = 0u32;
    let mut hunk = Hunk::default();
    for line in diff.lines() {
        if hunk.active() {
            hunk.consume(line);
            let Some(path) = &current else { continue };
            if line.starts_with('+') {
                out.entry(path.clone()).or_default().push(new_line);
                new_line += 1;
            } else if line.starts_with('-') {
                out.entry(path.clone()).or_default().push(new_line.max(1));
            } else if line.starts_with(' ') || line.is_empty() {
                new_line += 1;
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            current = parse_path(rest);
        } else if let Some(h) = line.strip_prefix("@@ ") {
            new_line = new_start(h).unwrap_or(1);
            hunk = Hunk::start(h);
        }
    }
    for lines in out.values_mut() {
        lines.sort_unstable();
        lines.dedup();
    }
    out
}

fn parse_path(raw: &str) -> Option<String> {
    let raw = raw.trim_end_matches('\t');
    if raw == "/dev/null" {
        return None;
    }
    let path = if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        unquote_c(&raw[1..raw.len() - 1])
    } else {
        raw.to_string()
    };
    Some(path.strip_prefix("b/").map(str::to_string).unwrap_or(path))
}

/// Undo git's C-style path quoting (`\t`, `\"`, `\\`, octal bytes).
fn unquote_c(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let c = bytes[i + 1];
            let simple = match c {
                b'n' => Some(b'\n'),
                b't' => Some(b'\t'),
                b'"' => Some(b'"'),
                b'\\' => Some(b'\\'),
                _ => None,
            };
            if let Some(b) = simple {
                out.push(b);
                i += 2;
                continue;
            }
            if i + 3 < bytes.len() && bytes[i + 1..i + 4].iter().all(|b| (b'0'..=b'7').contains(b)) {
                let v = (bytes[i + 1] - b'0') * 64 + (bytes[i + 2] - b'0') * 8 + (bytes[i + 3] - b'0');
                out.push(v);
                i += 4;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn new_start(hunk: &str) -> Option<u32> {
    let plus = hunk.split_whitespace().find(|t| t.starts_with('+'))?;
    plus[1..].split(',').next()?.parse().ok()
}

/// Split a unified diff into per-file sections, `(path, section text)`, in
/// order. Deleted files are named by their old path.
pub fn split_diff(diff: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut current: Option<(Option<String>, String)> = None;
    let mut hunk = Hunk::default();
    let finish = |cur: Option<(Option<String>, String)>, out: &mut Vec<(String, String)>| {
        if let Some((Some(path), text)) = cur {
            out.push((path, text));
        }
    };
    for line in diff.split_inclusive('\n') {
        let bare = line.trim_end_matches('\n');
        if hunk.active() {
            hunk.consume(bare);
        } else if line.starts_with("diff --git ") {
            finish(current.take(), &mut out);
            current = Some((None, String::new()));
        } else if let Some(h) = bare.strip_prefix("@@ ") {
            hunk = Hunk::start(h);
        } else if let Some((path, _)) = current.as_mut() {
            header_path(path, bare);
        }
        if let Some((_, text)) = current.as_mut() {
            text.push_str(line);
        }
    }
    finish(current, &mut out);
    out
}

/// Take the section's path from a `---`/`+++` header line outside any hunk.
fn header_path(path: &mut Option<String>, line: &str) {
    if let Some(rest) = line.strip_prefix("+++ ") {
        // A real new path replaces the old one taken from `---`.
        if let Some(new) = parse_path(rest) {
            *path = Some(new);
        }
    } else if let Some(rest) = line.strip_prefix("--- ")
        && path.is_none()
    {
        *path = parse_path(rest).map(|p| p.strip_prefix("a/").map(str::to_string).unwrap_or(p));
    }
}
