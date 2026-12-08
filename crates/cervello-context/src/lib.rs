//! Deterministic context retrieval within a token budget. Each `ContextSource`
//! contributes prioritized items; `build` packs them into the budget.

mod budget;
mod diff;
mod sources;
mod symbols;

use cervello_contract::Checkpoint;
use regex::Regex;

pub use budget::{ContextPackage, build, estimate_tokens};
pub use diff::{changed_lines, split_diff};
pub use sources::{
    CallersSource, DefinitionsSource, DiffSource, EnclosingSymbolSource, ImportsSource, RelatedTestsSource,
    RepoInstructionsSource, TaskSource, sources_for,
};
pub use symbols::{Lang, enclosing_block, numbered};

/// Read-only file access at the checkpoint being reviewed.
pub trait FileView {
    fn read(&self, path: &str) -> Option<String>;
    fn list(&self) -> Vec<String>;
    /// Whole-word search returning `(path, 1-based line)`. Default scans `list()`.
    fn grep_word(&self, word: &str) -> Vec<(String, u32)> {
        let re = Regex::new(&format!(r"\b{}\b", regex::escape(word))).expect("escaped word is a valid regex");
        let mut out = Vec::new();
        for path in self.list() {
            if let Some(text) = self.read(&path) {
                for (i, l) in text.lines().enumerate() {
                    if re.is_match(l) {
                        out.push((path.clone(), i as u32 + 1));
                    }
                }
            }
        }
        out
    }
}

pub struct ContextInput<'a> {
    pub checkpoint: &'a Checkpoint,
    pub files: &'a dyn FileView,
    pub task: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextItem {
    pub source: &'static str,
    pub path: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    pub text: String,
}

pub trait ContextSource: Send + Sync {
    fn name(&self) -> &'static str;
    fn priority(&self) -> u8;
    fn collect(&self, input: &ContextInput<'_>) -> Vec<ContextItem>;
}
