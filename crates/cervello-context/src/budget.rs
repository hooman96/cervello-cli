use crate::{ContextInput, ContextItem, ContextSource};
use cervello_contract::{ContextSummary, UsedRange};

const ITEM_OVERHEAD: u32 = 16;
const TRUNCATION_MARKER: &str = "\n[... truncated to fit the token budget ...]\n";

pub fn estimate_tokens(s: &str) -> u32 {
    (s.chars().count() as u32).div_ceil(4)
}

#[derive(Debug, Clone)]
pub struct ContextPackage {
    pub items: Vec<ContextItem>,
    pub summary: ContextSummary,
}

impl ContextPackage {
    pub fn render(&self) -> String {
        let mut out = String::new();
        for it in &self.items {
            match &it.path {
                Some(p) => out.push_str(&format!("=== [{}] {p}:{}-{} ===\n", it.source, it.start_line, it.end_line)),
                None => out.push_str(&format!("=== [{}] ===\n", it.source)),
            }
            out.push_str(&it.text);
            if !it.text.ends_with('\n') {
                out.push('\n');
            }
        }
        out
    }
}

fn label(it: &ContextItem) -> String {
    match &it.path {
        Some(p) => format!("{}:{p}:{}-{}", it.source, it.start_line, it.end_line),
        None => it.source.to_string(),
    }
}

/// Collect items in priority order until the token budget is spent. The first
/// item (the diff) is truncated rather than dropped; later items that do not
/// fit are skipped and recorded in `summary.truncated`.
pub fn build(sources: &[Box<dyn ContextSource>], input: &ContextInput<'_>, budget: u32) -> ContextPackage {
    let mut ordered: Vec<&dyn ContextSource> = sources.iter().map(|s| s.as_ref()).collect();
    ordered.sort_by_key(|s| s.priority());
    let mut items: Vec<ContextItem> = Vec::new();
    let mut used = 0u32;
    let mut truncated = Vec::new();
    for source in ordered {
        for mut item in source.collect(input) {
            let cost = estimate_tokens(&item.text) + ITEM_OVERHEAD;
            if used + cost <= budget {
                used += cost;
                items.push(item);
            } else if items.is_empty() {
                let marker = estimate_tokens(TRUNCATION_MARKER);
                let room = budget.saturating_sub(used + ITEM_OVERHEAD + marker) as usize * 4;
                item.text = item.text.chars().take(room).collect::<String>() + TRUNCATION_MARKER;
                used += estimate_tokens(&item.text) + ITEM_OVERHEAD;
                truncated.push(label(&item));
                items.push(item);
            } else {
                truncated.push(label(&item));
            }
        }
    }
    let used_ranges = items
        .iter()
        .map(|it| UsedRange {
            source: it.source.to_string(),
            path: it.path.clone().unwrap_or_else(|| format!("({})", it.source)),
            start_line: it.start_line,
            end_line: it.end_line,
        })
        .collect();
    ContextPackage {
        items,
        summary: ContextSummary { token_budget: budget, token_estimate: used, used_ranges, truncated },
    }
}
