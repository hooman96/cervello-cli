use std::fs;
use std::path::Path;

/// A repository tool Cervello could run during verification (with consent).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedTool {
    pub name: String,
    pub command: Vec<String>,
}

fn tool(name: &str, cmd: &[&str]) -> DetectedTool {
    DetectedTool { name: name.into(), command: cmd.iter().map(|s| s.to_string()).collect() }
}

/// Detect supported tools from marker files only; nothing is executed.
pub fn detect_tools(root: &Path) -> Vec<DetectedTool> {
    let exists = |p: &str| root.join(p).exists();
    let read = |p: &str| fs::read_to_string(root.join(p)).unwrap_or_default();
    let pyproject = read("pyproject.toml");
    let mut out = Vec::new();

    let pytest = exists("pytest.ini")
        || exists("conftest.py")
        || pyproject.contains("[tool.pytest")
        || read("setup.cfg").contains("[tool:pytest]");
    let py_tests = fs::read_dir(root.join("tests"))
        .map(|d| d.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".py")))
        .unwrap_or(false);
    if pytest {
        out.push(tool("pytest", &["python3", "-m", "pytest", "-q"]));
    } else if py_tests {
        out.push(tool("unittest", &["python3", "-m", "unittest", "discover", "-q"]));
    }
    if exists("ruff.toml") || exists(".ruff.toml") || pyproject.contains("[tool.ruff") {
        out.push(tool("ruff", &["ruff", "check", "."]));
    }
    if exists("mypy.ini") || pyproject.contains("[tool.mypy") {
        out.push(tool("mypy", &["mypy", "."]));
    }
    if exists("tsconfig.json") {
        out.push(tool("tsc", &["npx", "--no-install", "tsc", "--noEmit"]));
    }
    let eslint =
        ["eslint.config.js", "eslint.config.mjs", "eslint.config.cjs", ".eslintrc", ".eslintrc.json", ".eslintrc.js"];
    if eslint.iter().any(|p| exists(p)) {
        out.push(tool("eslint", &["npx", "--no-install", "eslint", "."]));
    }
    out
}
