use anyhow::bail;
use cervello_engine::{CONFIG_REL_PATH, Config, ToolConsent, detect_tools};
use std::io::{BufRead, Write};
use std::path::Path;

const HEADER: &str = "# Cervello configuration. Edit `base_url` to point at your inference server\n\
# (e.g. a machine running Ollama or vLLM). API keys are read from the env var\n\
# named in `api_key_env` at call time and are never stored here.\n\n";

/// A cloned repository can ship `.cervello` or `.cervello/config.toml` as a
/// symlink (even a dangling one), so writing the config would create or
/// overwrite a file anywhere the user can write. `--force` does not override
/// this: the user removes the link themselves.
fn refuse_symlinks(root: &Path, config: &Path) -> anyhow::Result<()> {
    let dir = config.parent().unwrap_or(root);
    for p in [dir, config] {
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
            bail!("{} is a symlink; refusing to write through it (remove it and run init again)", p.display());
        }
    }
    Ok(())
}

/// Ask a human to confirm a grant by typing `expected`. Refuses outright
/// without a terminal: an agent with shell access must not grant itself
/// consent or switch the Stop hook off.
pub fn confirm(tty: bool, prompt: &str, expected: &str, command: &str) -> anyhow::Result<()> {
    let typed = if tty {
        eprint!("{prompt}");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Some(line)
    } else {
        None
    };
    check_confirmation(typed.as_deref(), expected, command)
}

/// `typed` is `None` without a terminal.
pub fn check_confirmation(typed: Option<&str>, expected: &str, command: &str) -> anyhow::Result<()> {
    match typed {
        None => bail!(
            "this needs a person at a terminal; ask the user to run `{command}` in their own terminal (an agent cannot \
             confirm it)"
        ),
        Some(t) if !expected.is_empty() && t.trim() == expected => Ok(()),
        Some(_) => bail!("not confirmed (expected `{expected}`); nothing changed"),
    }
}

/// Write `.cervello/config.toml`, asking consent for each detected tool.
/// Consent defaults to "no"; nothing is executed and no hooks are installed.
pub fn run(root: &Path, non_interactive: bool, force: bool) -> anyhow::Result<()> {
    let path = root.join(CONFIG_REL_PATH);
    refuse_symlinks(root, &path)?;
    if path.exists() && !force {
        bail!("{} already exists (use --force to overwrite)", path.display());
    }
    let mut config = Config::default();
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    for tool in detect_tools(root) {
        let allowed = if non_interactive {
            false
        } else {
            print!(
                "Allow cervello to run `{}` inside an isolated copy of this repo during verification? [y/N] ",
                tool.command.join(" ")
            );
            std::io::stdout().flush()?;
            matches!(lines.next().transpose()?.as_deref().map(str::trim), Some("y" | "Y" | "yes"))
        };
        config.checks.insert(tool.name, ToolConsent { detected: true, allowed, command: tool.command });
    }
    std::fs::create_dir_all(path.parent().expect("config path has a parent"))?;
    std::fs::write(&path, format!("{HEADER}{}", toml::to_string_pretty(&config)?))?;

    println!("Wrote {}", path.display());
    println!(
        "Default provider: {} ({} at {})",
        config.default_provider,
        config.providers[&config.default_provider].model,
        config.providers[&config.default_provider].base_url.as_deref().unwrap_or("-")
    );
    println!("Offline demo: `cervello review --provider mock`. Check connectivity: `cervello models --check`.");
    let allowed: Vec<&str> = config.checks.iter().filter(|(_, c)| c.allowed).map(|(n, _)| n.as_str()).collect();
    println!("Tools allowed to run: {}", if allowed.is_empty() { "none".into() } else { allowed.join(", ") });
    println!("No git hooks were installed. Add `.cervello/` to .gitignore if you do not want to commit this config.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::check_confirmation;

    #[test]
    fn confirmation_needs_a_terminal_and_the_exact_word() {
        assert!(check_confirmation(Some("myrepo\n"), "myrepo", "c").is_ok());
        assert!(check_confirmation(Some("yes"), "yes", "c").is_ok());
        assert!(check_confirmation(Some("y"), "yes", "c").is_err());
        assert!(check_confirmation(Some(""), "", "c").is_err(), "an empty name never confirms");
        let err = check_confirmation(None, "yes", "cervello init --hooks off").unwrap_err().to_string();
        assert!(err.contains("ask the user to run `cervello init --hooks off` in their own terminal"), "{err}");
    }
}
