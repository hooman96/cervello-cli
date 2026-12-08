//! `cervello` — Git-native verification for AI-written code. A thin client of
//! `cervello_engine::Engine`; all logic lives in the engine.

mod hook;
mod init;
mod mcp_install;
mod render;
mod server;

use cervello_contract::{Event, FindingStatus, ReviewRequest, ReviewState, Strategy};
use cervello_engine::{
    CASE_FILE, Config, Engine, EventSink, FindingQuery, HookMode, USER_CONFIG_FILE, find_cases, grant_execute_consent,
    load_config, load_user_config, run_case, set_default_provider, set_hook_mode, validate_case,
};
use clap::{Parser, Subcommand, ValueEnum};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "cervello", version, about = "Git-native verification for AI-written code")]
struct Cli {
    /// Where reviews, findings and blobs are stored (default ~/.cervello).
    #[arg(long, global = true, env = "CERVELLO_HOME")]
    home: Option<PathBuf>,
    /// Repository (or any directory inside it) to work on.
    #[arg(long, global = true, default_value = ".")]
    repo: PathBuf,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Create .cervello/config.toml and record per-tool consent.
    Init {
        #[arg(long)]
        non_interactive: bool,
        #[arg(long)]
        force: bool,
        /// Record consent in the user config (not the repo): `execute` allows
        /// strategies C and D (code run in Docker) in this repository. Asks
        /// you to type the repository's name; needs a terminal.
        #[arg(long, value_enum)]
        consent: Option<ConsentArg>,
        /// Set the Claude Code Stop-hook mode in the user config (`off` asks
        /// you to confirm at a terminal).
        #[arg(long, value_enum)]
        hooks: Option<HookArg>,
        /// Set the provider reviews use by default, in the user config
        /// (e.g. `anthropic`; see `cervello models`).
        #[arg(long, value_name = "NAME")]
        provider: Option<String>,
    },
    /// Connect to a Cervello server with your access token (asked for, or
    /// read from CERVELLO_TOKEN).
    Login {
        /// Server URL; default: the hosted Cervello platform, https://pilot.cervellolab.xyz
        url: Option<String>,
    },
    /// Forget the saved server login.
    Logout,
    /// File a ticket on the Cervello server; it opens a reviewed pull request.
    Ticket {
        /// What to change. The first line becomes the title.
        text: String,
        /// Read the full description from this file instead of TEXT.
        #[arg(long, value_name = "FILE")]
        body_file: Option<PathBuf>,
        /// Target repository (owner/name); defaults to the one in your server settings.
        #[arg(long = "on", value_name = "OWNER/NAME")]
        target: Option<String>,
        /// Return right after filing instead of following the run.
        #[arg(long)]
        no_wait: bool,
        #[arg(long)]
        json: bool,
    },
    /// Show a server session (a filed ticket), or follow it with --wait.
    Session {
        id: String,
        #[arg(long)]
        wait: bool,
        #[arg(long)]
        json: bool,
    },
    /// Snapshot the current changes and review them.
    Review {
        /// Compare against merge-base(BASE, HEAD) instead of HEAD.
        #[arg(long)]
        base: Option<String>,
        #[arg(long, value_enum)]
        strategy: Option<StrategyArg>,
        #[arg(long)]
        provider: Option<String>,
        /// Model id to use instead of the provider's configured one.
        #[arg(long)]
        model: Option<String>,
        /// File with the task specification the change implements.
        #[arg(long)]
        task: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// List, show, confirm or dismiss findings.
    Findings {
        #[command(subcommand)]
        action: Option<FindingsAction>,
        /// Include stale, superseded and dismissed findings.
        #[arg(long)]
        all: bool,
        #[arg(long)]
        json: bool,
    },
    /// List configured model providers; --check verifies each (no tokens spent).
    Models {
        #[arg(long)]
        check: bool,
        /// List the model ids your key can use with this provider.
        #[arg(long, value_name = "PROVIDER")]
        remote: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Benchmark cases: validate them or review one in a scratch repo.
    #[command(hide = true)]
    Eval {
        #[command(subcommand)]
        action: EvalCmd,
    },
    /// Agent hooks (read the hook event as JSON on stdin).
    Hook {
        #[command(subcommand)]
        kind: HookCmd,
    },
    /// Serve the review engine over MCP on stdin/stdout for coding agents.
    /// The repository is fixed to --repo (default: the current directory).
    /// With a `cervello login`, it also offers the platform tools.
    Mcp {
        #[command(subcommand)]
        action: Option<McpCmd>,
    },
    /// Print or write the JSON Schemas of the output contract.
    Schema {
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum FindingsAction {
    Show {
        id: String,
        #[arg(long)]
        json: bool,
    },
    Dismiss {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Record that a finding is a real defect (kept open; builds ground truth).
    Confirm {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
}

#[derive(Subcommand)]
enum McpCmd {
    /// Add the cervello MCP server (this binary) to a coding agent's config.
    Install {
        #[arg(long, value_enum)]
        client: mcp_install::Agent,
        /// `user`: every project; `project`: a config file in --repo.
        #[arg(long, value_enum, default_value = "user")]
        scope: mcp_install::Scope,
        /// Print the entry (or the `claude mcp add` command) instead of writing it.
        #[arg(long)]
        print: bool,
        /// Replace an existing, different cervello entry.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand)]
enum HookCmd {
    /// Claude Code Stop hook (mode set by `cervello init --hooks`; off by default).
    /// Always exits 0: any error allows the stop.
    ClaudeStop,
}

#[derive(Subcommand)]
enum EvalCmd {
    /// Check case directories (or suites containing them) are well formed.
    Validate {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Review one case in a throwaway repo; providers come from --repo's config.
    Run {
        #[arg(long)]
        case: PathBuf,
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, value_enum)]
        strategy: Option<StrategyArg>,
        #[arg(long)]
        json: bool,
    },
}

fn tag<T: serde::Serialize>(v: &T) -> String {
    serde_json::to_value(v).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
}

#[derive(Clone, Copy, ValueEnum)]
enum ConsentArg {
    Execute,
}

#[derive(Clone, Copy, ValueEnum)]
enum HookArg {
    Off,
    Advise,
    Block,
}

impl From<HookArg> for HookMode {
    fn from(h: HookArg) -> Self {
        match h {
            HookArg::Off => HookMode::Off,
            HookArg::Advise => HookMode::Advise,
            HookArg::Block => HookMode::Block,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum StrategyArg {
    A,
    B,
    C,
    D,
}

impl From<StrategyArg> for Strategy {
    fn from(s: StrategyArg) -> Self {
        match s {
            StrategyArg::A => Strategy::A,
            StrategyArg::B => Strategy::B,
            StrategyArg::C => Strategy::C,
            StrategyArg::D => Strategy::D,
        }
    }
}

/// Progress on stderr so stdout stays clean for JSON.
struct StderrSink;

impl EventSink for StderrSink {
    fn emit(&self, e: &Event) {
        let state = serde_json::to_value(e.state).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
        match &e.note {
            Some(n) => eprintln!("· {state} ({n})"),
            None => eprintln!("· {state}"),
        }
    }
}

/// The resolved home, kept private (0700, tightened if it exists): it holds
/// snapshots of reviewed code, every review's findings and the user config.
fn home_dir(cli: &Cli) -> anyhow::Result<PathBuf> {
    let home = match &cli.home {
        Some(h) => h.clone(),
        None => {
            let home = std::env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME is not set; pass --home"))?;
            Path::new(&home).join(".cervello")
        }
    };
    cervello_engine::create_private_dir(&home)?;
    Ok(home)
}

fn print_json<T: serde::Serialize>(v: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

async fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    let color = std::io::stdout().is_terminal();
    match &cli.cmd {
        Cmd::Login { url } => {
            server::login(&home_dir(&cli)?, url.as_deref()).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Logout => {
            server::logout(&home_dir(&cli)?)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Ticket { text, body_file, target, no_wait, json } => {
            let body = body_file.as_ref().map(std::fs::read_to_string).transpose()?;
            let args = server::TicketArgs { text, body, repo: target.as_deref(), wait: !no_wait, json: *json };
            server::ticket(&home_dir(&cli)?, args).await
        }
        Cmd::Session { id, wait, json } => server::session(&home_dir(&cli)?, id, *wait, *json).await,
        Cmd::Schema { out } => {
            match out {
                Some(dir) => cervello_contract::write_schemas(dir)?,
                None => {
                    let all: serde_json::Map<String, serde_json::Value> = cervello_contract::all_schemas()
                        .into_iter()
                        .map(|(n, s)| (n.to_string(), serde_json::to_value(s).expect("schema serializes")))
                        .collect();
                    print_json(&all)?;
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Init { consent, hooks, provider, .. } if consent.is_some() || hooks.is_some() || provider.is_some() => {
            // User-config writes only; the repository config is left alone.
            let home = home_dir(&cli)?;
            // An agent with a shell could run these itself: granting execute
            // consent or switching the guard off needs a human at a terminal.
            let tty = std::io::stdin().is_terminal();
            if let Some(ConsentArg::Execute) = consent {
                let root = Engine::repo_toplevel(&cli.repo)?;
                let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                init::confirm(
                    tty,
                    &format!(
                        "Allow strategies C and D to run generated code in Docker for {}?\nType the repository name \
                         ({name}) to confirm: ",
                        root.display()
                    ),
                    &name,
                    "cervello init --consent execute",
                )?;
                grant_execute_consent(&home, &root)?;
                println!("Strategies C and D may now run code in Docker for {}", root.display());
            }
            if let Some(mode) = hooks {
                let mode = HookMode::from(*mode);
                if mode == HookMode::Off {
                    init::confirm(
                        tty,
                        "Turn the Claude Code Stop hook off? Type yes: ",
                        "yes",
                        "cervello init --hooks off",
                    )?;
                }
                set_hook_mode(&home, mode)?;
                println!("Claude Code Stop hook: {}", mode.as_str());
            }
            if let Some(name) = provider {
                let mut providers = Config::default().providers;
                providers.extend(load_user_config(&home)?.providers);
                let Some(p) = providers.get(name) else {
                    let names: Vec<&str> = providers.keys().map(String::as_str).collect();
                    anyhow::bail!("unknown provider `{name}`; choose one of: {}", names.join(", "));
                };
                set_default_provider(&home, name)?;
                let model =
                    if p.model.is_empty() { "set one with --model or [providers] in the config" } else { &p.model };
                println!("Default provider: {name} (model: {model})");
                if let Some(var) = &p.api_key_env {
                    let state =
                        if std::env::var_os(var).is_some_and(|v| !v.is_empty()) { "is set" } else { "is NOT set" };
                    println!("Reads the API key from ${var}, which {state} in this shell.");
                }
            }
            println!("Updated {}", home.join(USER_CONFIG_FILE).display());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Init { non_interactive, force, .. } => {
            init::run(&Engine::repo_toplevel(&cli.repo)?, *non_interactive, *force)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Review { base, strategy, provider, model, task, json } => {
            let engine = Engine::open(&cli.repo, &home_dir(&cli)?)?;
            let task = task.as_ref().map(std::fs::read_to_string).transpose()?;
            let mut req = ReviewRequest {
                base: base.clone(),
                strategy: strategy.map(Into::into),
                provider: provider.clone(),
                model: model.clone(),
                task,
            };
            // A strategy typed here is the user's choice; one inherited from a
            // repository's default_strategy needs the user's consent to execute.
            let effective = engine.effective_strategy(&req);
            if req.strategy.is_none() && !engine.execution_consented(effective) {
                eprintln!(
                    "warning: the repository's default strategy {effective:?} runs code in Docker without your \
                     consent; using strategy B (pass --strategy {} or run `cervello init --consent execute`)",
                    format!("{effective:?}").to_lowercase()
                );
                req.strategy = Some(Strategy::B);
            }
            let report = if *json {
                engine.review(&req, &cervello_engine::NullSink).await?
            } else {
                engine.review(&req, &StderrSink).await?
            };
            if *json {
                print_json(&report)?;
            } else {
                print!("{}", render::report(&report, color));
            }
            Ok(match report.state {
                ReviewState::Completed if report.count(FindingStatus::VerifiedDefect) > 0 => ExitCode::from(1),
                ReviewState::Completed => ExitCode::SUCCESS,
                _ => ExitCode::from(2),
            })
        }
        Cmd::Findings { action, all, json } => {
            let engine = Engine::open(&cli.repo, &home_dir(&cli)?)?;
            match action {
                None => {
                    let fs = engine.findings(FindingQuery { include_inactive: *all, ..Default::default() })?;
                    if *json { print_json(&fs)? } else { print!("{}", render::findings_list(&fs, color)) }
                }
                Some(FindingsAction::Show { id, json }) => {
                    let f = engine.finding(id)?.ok_or_else(|| anyhow::anyhow!("no finding with id {id}"))?;
                    if *json { print_json(&f)? } else { print!("{}", render::finding_detail(&f, color)) }
                }
                Some(FindingsAction::Dismiss { id, reason }) => {
                    anyhow::ensure!(engine.dismiss(id, reason.as_deref())?, "no finding with id {id}");
                    println!("Dismissed {id}");
                }
                Some(FindingsAction::Confirm { id, reason }) => {
                    anyhow::ensure!(engine.confirm(id, reason.as_deref())?, "no finding with id {id}");
                    println!("Confirmed {id}");
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Eval { action: EvalCmd::Validate { paths } } => {
            let (mut ok, mut bad) = (0, 0);
            for p in paths {
                let dirs = if p.join(CASE_FILE).is_file() { vec![p.clone()] } else { find_cases(p) };
                if dirs.is_empty() {
                    println!("FAIL {}: no {CASE_FILE} found", p.display());
                    bad += 1;
                }
                for d in dirs {
                    match validate_case(&d) {
                        Ok(c) => {
                            println!("ok  {} ({}, {} truth)", c.id, tag(&c.split), c.truth.len());
                            ok += 1;
                        }
                        Err(e) => {
                            println!("FAIL {}: {e:#}", d.display());
                            bad += 1;
                        }
                    }
                }
            }
            println!("{ok} ok, {bad} failed");
            Ok(if bad == 0 { ExitCode::SUCCESS } else { ExitCode::from(2) })
        }
        Cmd::Eval { action: EvalCmd::Run { case, provider, model, strategy, json } } => {
            let config = match Engine::repo_toplevel(&cli.repo) {
                Ok(root) => load_config(&root)?,
                Err(_) => Config::default(),
            };
            let req = ReviewRequest {
                provider: provider.clone(),
                model: model.clone(),
                strategy: strategy.map(Into::into),
                ..Default::default()
            };
            let r = run_case(case, &home_dir(&cli)?.join("eval"), config, &req, None).await?;
            if *json {
                print_json(&r)?;
            } else {
                let n = r.report.findings.len();
                println!(
                    "{}: {} · {n} finding{} · {} truth · {} ms · {}",
                    r.case.id,
                    tag(&r.report.state),
                    if n == 1 { "" } else { "s" },
                    r.case.truth.len(),
                    r.wall_ms,
                    r.provider
                );
                if let Some(e) = &r.report.error {
                    println!("error: {e}");
                }
            }
            Ok(if r.report.state == ReviewState::Completed { ExitCode::SUCCESS } else { ExitCode::from(2) })
        }
        Cmd::Hook { kind: HookCmd::ClaudeStop } => {
            match home_dir(&cli) {
                Ok(home) => hook::claude_stop(&home, &cli.repo).await,
                Err(e) => eprintln!("cervello hook: allowing stop: {e:#}"),
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Mcp { action: Some(McpCmd::Install { client, scope, print, force }) } => {
            let exe = std::env::current_exe()?;
            let exe = exe.canonicalize().unwrap_or(exe);
            let bin = exe.to_str().ok_or_else(|| anyhow::anyhow!("{} is not a UTF-8 path", exe.display()))?;
            let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
            let project = match Engine::repo_toplevel(&cli.repo) {
                Ok(root) => root,
                Err(_) => cli.repo.canonicalize()?,
            };
            mcp_install::run(&mcp_install::Install {
                agent: *client,
                scope: *scope,
                print: *print,
                force: *force,
                bin,
                home: &home,
                project: &project,
            })?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Mcp { action: None } => {
            let home = home_dir(&cli)?;
            if !cli.repo.is_dir() {
                anyhow::bail!("{} is not a directory", cli.repo.display());
            }
            // Outside a git repository only the platform tools are served.
            let engine = match Engine::repo_toplevel(&cli.repo) {
                Ok(_) => Some(Engine::open(&cli.repo, &home)?),
                Err(_) => None,
            };
            let platform = server::platform(&home);
            let with = if platform.is_some() { " (with platform tools)" } else { "" };
            match &engine {
                Some(e) => eprintln!("cervello mcp: serving {} over stdio{with}", e.repo_root().display()),
                None => eprintln!(
                    "cervello mcp: {} is not in a git repository; local review is off (use --repo <path>){with}",
                    cli.repo.display()
                ),
            }
            cervello_mcp::serve_stdio(engine, platform).await?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Models { check, remote, json } => {
            let engine = Engine::open(&cli.repo, &home_dir(&cli)?)?;
            if let Some(name) = remote {
                let ids = engine.remote_models(name).await?;
                if *json {
                    print_json(&ids)?;
                } else {
                    for id in ids {
                        println!("{id}");
                    }
                }
                return Ok(ExitCode::SUCCESS);
            }
            let infos = engine.check_providers(*check).await;
            if *json {
                print_json(&infos)?;
            } else {
                print!("{}", render::providers(&infos));
            }
            Ok(ExitCode::SUCCESS)
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::from(2)
        }
    }
}
