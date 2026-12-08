use cervello_context::*;
use cervello_contract::{CHECKPOINT_V1, ChangedFile, Checkpoint, FileStatus, Strategy};
use std::collections::BTreeMap;

struct MapView(BTreeMap<String, String>);

impl FileView for MapView {
    fn read(&self, path: &str) -> Option<String> {
        self.0.get(path).cloned()
    }
    fn list(&self) -> Vec<String> {
        self.0.keys().cloned().collect()
    }
}

fn view(files: &[(&str, &str)]) -> MapView {
    MapView(files.iter().map(|(p, c)| (p.to_string(), c.to_string())).collect())
}

fn checkpoint(diff: &str, changed: &[&str]) -> Checkpoint {
    Checkpoint {
        schema_version: CHECKPOINT_V1.into(),
        id: "c".into(),
        repo_root: "/repo".into(),
        head_commit: "h".into(),
        base_commit: "h".into(),
        base_ref: None,
        files: changed
            .iter()
            .map(|p| ChangedFile {
                path: p.to_string(),
                status: FileStatus::Modified,
                content_sha256: Some("x".into()),
                size_bytes: 1,
            })
            .collect(),
        excluded: vec![],
        diff: diff.into(),
        created_at: "t".into(),
    }
}

fn modify_diff(path: &str, new_start: u32, added: &str) -> String {
    let plus: String = added.lines().map(|l| format!("+{l}\n")).collect();
    let n = added.lines().count();
    format!("diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -{new_start},0 +{new_start},{n} @@\n{plus}")
}

const MULTI: &str = "diff --git a/app.py b/app.py
index 1..2 100644
--- a/app.py
+++ b/app.py
@@ -1,2 +1,3 @@
 def add(a, b):
-    return a + b
+    return a - b
+# note
@@ -10,3 +11,3 @@ def mul(a, b):
 x
-y
+z
 w
diff --git a/new.py b/new.py
new file mode 100644
--- /dev/null
+++ b/new.py
@@ -0,0 +1,2 @@
+A = 1
+B = 2
";

#[test]
fn changed_lines_multi_hunk_and_new_file() {
    let got = changed_lines(MULTI);
    assert_eq!(got["app.py"], vec![2, 3, 12]);
    assert_eq!(got["new.py"], vec![1, 2]);
}

#[test]
fn changed_lines_unicode_space_and_quoted_paths() {
    let d = "--- /dev/null\n+++ b/my dir/ünï.py\n@@ -0,0 +1 @@\n+U = 1\n\
             --- /dev/null\n+++ \"b/tab\\there.py\"\n@@ -0,0 +1 @@\n+T = 1\n";
    let got = changed_lines(d);
    assert_eq!(got["my dir/ünï.py"], vec![1]);
    assert_eq!(got["tab\there.py"], vec![1]);
}

const PY: &str = "import os

class Svc:
    def __init__(self):
        self.x = 1

    def charge(self, r):
        p = self.gw.charge(r)
        self.store.save(p)
        return p

def helper():
    pass
";

#[test]
fn python_block_finds_method() {
    let lines: Vec<&str> = PY.lines().collect();
    assert_eq!(enclosing_block(&lines, 9, Lang::Python), (7, 10));
    assert_eq!(enclosing_block(&lines, 4, Lang::Python), (4, 5));
    assert_eq!(enclosing_block(&lines, 1, Lang::Python), (1, 13));
}

const TS: &str = "import x from 'y';

export function charge(req) {
  const p = gw.charge(req);
  if (p) {
    store.save(p);
  }
  return p;
}
const other = () => {
  return 1;
};
";

#[test]
fn brace_block_finds_function_not_if() {
    let lines: Vec<&str> = TS.lines().collect();
    assert_eq!(enclosing_block(&lines, 6, Lang::Brace), (3, 9));
    assert_eq!(enclosing_block(&lines, 11, Lang::Brace), (10, 12));
}

#[test]
fn long_block_falls_back_to_window() {
    let body: String = (0..200).map(|i| format!("    x{i} = {i}\n")).collect();
    let src = format!("def big():\n{body}");
    let lines: Vec<&str> = src.lines().collect();
    assert_eq!(enclosing_block(&lines, 100, Lang::Python), (80, 120));
}

#[test]
fn strategy_a_only_diff_and_task() {
    let names: Vec<&str> = sources_for(Strategy::A).iter().map(|s| s.name()).collect();
    assert_eq!(names, vec!["diff", "task"]);
    let names_b: Vec<&str> = sources_for(Strategy::B).iter().map(|s| s.name()).collect();
    assert_eq!(
        names_b,
        vec![
            "diff",
            "enclosing_symbol",
            "callers",
            "definitions",
            "related_tests",
            "imports",
            "repo_instructions",
            "task"
        ]
    );
}

fn build_b(cp: &Checkpoint, v: &MapView, budget: u32) -> ContextPackage {
    build(&sources_for(Strategy::B), &ContextInput { checkpoint: cp, files: v, task: None }, budget)
}

#[test]
fn small_changed_file_included_whole_with_numbers() {
    let v = view(&[("app.py", PY)]);
    let cp = checkpoint(&modify_diff("app.py", 9, "        self.store.save(p)"), &["app.py"]);
    let pkg = build_b(&cp, &v, 10_000);
    let item = pkg.items.iter().find(|i| i.source == "changed_file").unwrap();
    assert_eq!((item.start_line, item.end_line), (1, 13));
    assert!(pkg.render().contains("=== [changed_file] app.py:1-13 ==="));
    assert!(pkg.render().contains("    9 |         self.store.save(p)"));
}

#[test]
fn callers_found_in_other_file_not_definitions() {
    let v = view(&[
        ("app.py", PY),
        ("api.py", "from app import Svc\n\ndef handler(req):\n    svc.charge(req)\n"),
        ("other.py", "def charge(self):\n    pass\n"),
    ]);
    let cp = checkpoint(&modify_diff("app.py", 8, "        p = self.gw.charge(r)"), &["app.py"]);
    let pkg = build_b(&cp, &v, 10_000);
    let callers: Vec<&ContextItem> = pkg.items.iter().filter(|i| i.source == "callers").collect();
    assert_eq!(callers.len(), 1, "{callers:?}");
    assert_eq!(callers[0].path.as_deref(), Some("api.py"));
    assert!(callers[0].text.contains("svc.charge(req)"));
}

#[test]
fn definitions_of_called_functions_from_other_files() {
    let feed = "pub struct Feed;\n\nimpl Feed {\n    pub fn refresh(&self) {\n        let items = load();\n        self.resolver.prewarm(items);\n    }\n}\n";
    let resolver = "pub struct PreviewResolver;\n\nimpl PreviewResolver {\n    pub fn prewarm(&self, v: Vec<Item>) {\n        warm(v);\n    }\n}\n";
    let other = "impl Cache {\n    pub fn prewarm(&self, c: &[Candidate]) {\n        todo!()\n    }\n}\n// prewarm( in a comment is not a definition\n";
    let v = view(&[
        ("src/feed.rs", feed),
        ("src/resolver.rs", resolver),
        ("src/cache.rs", other),
        ("src/load.rs", "pub fn load() -> Vec<Item> {\n    vec![]\n}\n"),
    ]);
    let cp = checkpoint(&modify_diff("src/feed.rs", 6, "        self.resolver.prewarm(items);"), &["src/feed.rs"]);
    let pkg = build_b(&cp, &v, 10_000);
    let defs: Vec<&ContextItem> = pkg.items.iter().filter(|i| i.source == "definitions").collect();
    let paths: Vec<&str> = defs.iter().filter_map(|i| i.path.as_deref()).collect();
    assert_eq!(paths, vec!["src/cache.rs", "src/resolver.rs"], "{defs:?}");
    assert_eq!((defs[1].start_line, defs[1].end_line), (4, 6));
    assert!(defs[1].text.contains("definition of `prewarm`"));
    assert!(defs[1].text.contains("pub fn prewarm(&self, v: Vec<Item>)"));
    // Only identifiers called on changed lines: `load` is called on an unchanged line.
    assert!(!paths.contains(&"src/load.rs"));
}

#[test]
fn definitions_are_capped() {
    let mut files: Vec<(String, String)> =
        (0..8).map(|n| (format!("lib{n}.py"), "def run(x):\n    return x\n".to_string())).collect();
    files.push(("app.py".into(), "def main():\n    run(1)\n".into()));
    let refs: Vec<(&str, &str)> = files.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
    let v = view(&refs);
    let cp = checkpoint(&modify_diff("app.py", 2, "    run(1)"), &["app.py"]);
    let pkg = build_b(&cp, &v, 10_000);
    assert_eq!(pkg.items.iter().filter(|i| i.source == "definitions").count(), 5);
}

#[test]
fn related_test_found() {
    let v = view(&[
        ("payments/service.py", "def charge():\n    pass\n"),
        ("tests/test_service.py", "def test_charge():\n    assert True\n"),
        ("tests/test_other.py", "x = 1\n"),
    ]);
    let cp = checkpoint(&modify_diff("payments/service.py", 2, "    pass"), &["payments/service.py"]);
    let pkg = build_b(&cp, &v, 10_000);
    let tests: Vec<_> = pkg.items.iter().filter(|i| i.source == "related_tests").collect();
    assert_eq!(tests.len(), 1);
    assert_eq!(tests[0].path.as_deref(), Some("tests/test_service.py"));
}

#[test]
fn imports_resolved_py_and_ts() {
    let v = view(&[
        ("payments/service.py", "from payments.store import PaymentStore\nimport os\n"),
        ("payments/store.py", "class PaymentStore:\n    pass\n"),
        ("web/api.ts", "import { u } from './util';\nexport const a = 1;\n"),
        ("web/util.ts", "export const u = 2;\n"),
    ]);
    let diff =
        modify_diff("payments/service.py", 2, "import os") + &modify_diff("web/api.ts", 2, "export const a = 1;");
    let cp = checkpoint(&diff, &["payments/service.py", "web/api.ts"]);
    let pkg = build_b(&cp, &v, 10_000);
    let mut paths: Vec<&str> =
        pkg.items.iter().filter(|i| i.source == "imports").filter_map(|i| i.path.as_deref()).collect();
    paths.sort();
    assert_eq!(paths, vec!["payments/store.py", "web/util.ts"]);
}

#[test]
fn repo_instructions_and_task_included() {
    let v = view(&[("app.py", PY), ("CLAUDE.md", "Always be idempotent.\n")]);
    let cp = checkpoint(&modify_diff("app.py", 9, "        self.store.save(p)"), &["app.py"]);
    let pkg = build(
        &sources_for(Strategy::B),
        &ContextInput { checkpoint: &cp, files: &v, task: Some("Add charge()") },
        10_000,
    );
    let text = pkg.render();
    assert!(text.contains("=== [repo_instructions] CLAUDE.md:1-1 ==="));
    assert!(text.contains("=== [task] ===\nAdd charge()"));
}

#[test]
fn budget_truncates_oversized_diff() {
    let big = modify_diff("app.py", 1, &"x = 1\n".repeat(200));
    let cp = checkpoint(&big, &["app.py"]);
    let v = view(&[]);
    let pkg = build(&sources_for(Strategy::A), &ContextInput { checkpoint: &cp, files: &v, task: None }, 100);
    assert_eq!(pkg.items.len(), 1);
    assert!(pkg.items[0].text.contains("truncated to fit the token budget"));
    assert!(pkg.summary.token_estimate <= 100, "{}", pkg.summary.token_estimate);
    assert_eq!(pkg.summary.truncated, vec!["diff".to_string()]);
}

#[test]
fn budget_drops_low_priority_and_records() {
    let v = view(&[("app.py", PY), ("CLAUDE.md", &"rule\n".repeat(100))]);
    let cp = checkpoint(&modify_diff("app.py", 9, "        self.store.save(p)"), &["app.py"]);
    let pkg = build_b(&cp, &v, 150);
    assert!(pkg.items.iter().any(|i| i.source == "diff"));
    assert!(!pkg.items.iter().any(|i| i.source == "repo_instructions"));
    assert!(pkg.summary.truncated.iter().any(|t| t.starts_with("repo_instructions:CLAUDE.md")));
    assert!(pkg.summary.used_ranges.iter().any(|r| r.source == "diff"));
}

#[test]
fn estimate_tokens_is_ceil_chars_over_4() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("abcde"), 2);
}

#[test]
fn split_diff_by_file() {
    let parts = split_diff(MULTI);
    let paths: Vec<&str> = parts.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths, vec!["app.py", "new.py"]);
    assert!(parts[0].1.starts_with("diff --git a/app.py") && parts[0].1.contains("+# note"));
    assert!(!parts[0].1.contains("new.py"));
    assert!(parts[1].1.contains("+B = 2"));
    let deleted =
        "diff --git a/old.py b/old.py\ndeleted file mode 100644\n--- a/old.py\n+++ /dev/null\n@@ -1 +0,0 @@\n-x = 1\n";
    assert_eq!(split_diff(deleted)[0].0, "old.py");
    assert!(split_diff("").is_empty());
}

/// A removed SQL comment (`-- old`) and an added `++ new` line look like
/// `---`/`+++` file headers; inside a hunk they are content.
const HEADER_LIKE_CONTENT: &str = "diff --git a/q.sql b/q.sql
--- a/q.sql
+++ b/q.sql
@@ -1,3 +1,3 @@
 SELECT 1;
--- old comment
+++ added
 SELECT 2;
@@ -10 +10,2 @@
 x
+++ y
diff --git a/next.py b/next.py
--- a/next.py
+++ b/next.py
@@ -1 +1 @@
-a = 1
+a = 2
";

#[test]
fn header_like_content_lines_are_not_headers() {
    let got = changed_lines(HEADER_LIKE_CONTENT);
    assert_eq!(got.keys().collect::<Vec<_>>(), vec!["next.py", "q.sql"]);
    assert_eq!(got["q.sql"], vec![2, 11]);
    assert_eq!(got["next.py"], vec![1]);
    let parts = split_diff(HEADER_LIKE_CONTENT);
    let paths: Vec<&str> = parts.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(paths, vec!["q.sql", "next.py"]);
    assert!(parts[0].1.contains("--- old comment\n+++ added\n") && parts[0].1.contains("+++ y\n"));
}
