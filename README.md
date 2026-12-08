# Cervello

Cervello reviews the code changes in your Git repository before you commit or merge them. It is built for changes written by AI coding agents, and works just as well on your own.

- It reports **findings with evidence**: the file, the lines, why it looks wrong and what to do.
- It keeps **suspected** defects (a model's claim) apart from **verified** defects (a test that actually failed in a sandbox).
- It runs on your machine with **your own model key**. Nothing goes to a Cervello server.
- It plugs into **Claude Code** as a plugin: a `/verify` command, MCP tools and an optional check before Claude finishes.

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/hooman96/cervello-cli/main/install.sh | sh
```

The installer downloads the binary for your platform (macOS or Linux, Intel or ARM), checks its SHA-256, and puts it in `~/.local/bin`. If Claude Code is installed, it also installs the Cervello plugin. Set `CERVELLO_NO_PLUGIN=1` to skip the plugin.

## Quick start

```sh
export ANTHROPIC_API_KEY=sk-ant-...     # your key; Cervello reads it from the environment
cervello init --provider anthropic      # once: make Claude the default reviewer
cd your-repo
cervello review                         # review uncommitted changes against HEAD
```

If `ANTHROPIC_API_KEY` is already set when you run the installer, it selects `anthropic` for you.

Try it without a key: `cervello review --provider mock` runs an offline reviewer that returns canned results.

## Use

```sh
cervello review                   # working tree vs HEAD (staged, unstaged and untracked files)
cervello review --base main       # working tree vs merge-base(main, HEAD)
cervello review --json            # machine-readable report on stdout
cervello findings                 # open findings
cervello findings show <id>       # evidence and code for one finding
cervello findings dismiss <id> --reason "intended"
cervello models                   # providers, and whether each key variable is set
cervello models --check           # verify key and model without spending tokens
```

`cervello review` exits with:

| Code | Meaning |
|---|---|
| `0` | The review completed, and no defect was verified. |
| `1` | At least one defect was verified. |
| `2` | The review failed, or another error occurred. |

## Add your API key

Cervello uses your own model key. You don't paste the key into Cervello: you set it as an environment variable, and Cervello reads it each time it runs a review.

```sh
export ANTHROPIC_API_KEY=sk-ant-...     # or OPENAI_API_KEY, GEMINI_API_KEY, XAI_API_KEY, MISTRAL_API_KEY, OPENROUTER_API_KEY
cervello init --provider anthropic      # once: use this provider by default
cervello models --check                 # confirm the key and model work; spends no tokens
```

To keep the key across terminals, add the `export` line to your shell profile (`~/.zshrc` or `~/.bashrc`).

- **Cervello never stores your key.** It never writes the key to disk, logs it or prints it. `~/.cervello/config.toml` holds only the *name* of the variable, for example `api_key_env = "OPENAI_API_KEY"`.
- **`cervello models` shows which key variables are set** (✓ or ✗), never their values.
- **The Claude Code plugin uses the same key.** It runs the same binary, so it reads the variables Claude Code was started with.
- **Some setups need no key.** Local models (Ollama, vLLM) and the `claude-sub` and `codex-sub` subscription providers need no API key.

## Choose a model

| Provider | Name | Key variable | Default model |
|---|---|---|---|
| Anthropic (Claude) | `anthropic` | `ANTHROPIC_API_KEY` | `claude-opus-5-5` |
| OpenAI | `openai` | `OPENAI_API_KEY` | pass `--model` |
| Google Gemini | `gemini` | `GEMINI_API_KEY` | pass `--model` |
| xAI Grok | `xai` | `XAI_API_KEY` | pass `--model` |
| Mistral | `mistral` | `MISTRAL_API_KEY` | pass `--model` |
| OpenRouter | `openrouter` | `OPENROUTER_API_KEY` | pass `--model` |
| Local (Ollama, vLLM) | `qwen`, `glm` | none | see below |

Set the default once with `cervello init --provider <name>`, or choose per run with `--provider` and `--model`:

```sh
cervello review --provider anthropic --model claude-sonnet-5-5
cervello models --remote openai          # list the model ids your OpenAI key can use
cervello review --provider openai --model <id>
```

To save a model for a provider, or to add any OpenAI-compatible server, edit `~/.cervello/config.toml`:

```toml
default_provider = "openai"

[providers.openai]
kind = "openai_compat"
base_url = "https://api.openai.com/v1"
api_key_env = "OPENAI_API_KEY"
model = "<model id>"
price_per_mtok_in = 0.0     # set your prices to see cost per review
price_per_mtok_out = 0.0
```

**Local models.** The `qwen` and `glm` providers call an Ollama server at `http://localhost:11434/v1`. Set `base_url` and `model` to match what `ollama list` shows. Your code then never leaves your machine.

**Claude or ChatGPT subscription.** For personal use on your own machine, `--provider claude-sub` runs your logged-in `claude` CLI and `--provider codex-sub` runs your `codex` CLI. Cervello runs them with no tools, in an empty directory, and never reads their credentials. Check your plan's terms before you use them for anything beyond your own work.

## Connect your agent

One install gives your coding agent (Claude Code, Cursor, Codex, VS Code) local review and the hosted Cervello platform, over MCP:

```sh
curl -fsSL https://raw.githubusercontent.com/hooman96/cervello-cli/main/install.sh | sh   # 1. install
cervello login                                                                           # 2. connect to the Cervello platform
cervello mcp install --client <claude-code|cursor|codex|vscode>                          # 3. add the MCP server to your agent
```

`cervello login` connects to the hosted platform at `https://pilot.cervellolab.xyz` and asks for your access token (starting with `cv_`). Cervello platform access is invite-only during the pilot — request it at https://www.cervellolab.xyz. To use your team's own server, pass its URL: `cervello login https://your-server.example`. Login is optional: skip step 2 and the agent still gets local review.

`cervello mcp install` adds a `cervello` server that runs this binary with `mcp`. It writes to the agent's user config by default; `--scope project` writes a config file in the current repository instead, and `--print` only shows the entry.

| `--client` | `--scope user` | `--scope project` |
|---|---|---|
| `claude-code` | runs `claude mcp add --scope user cervello -- <cervello> mcp` | `.mcp.json` |
| `cursor` | `~/.cursor/mcp.json` | `.cursor/mcp.json` |
| `codex` | `~/.codex/config.toml` (or `$CODEX_HOME`) | `.codex/config.toml` |
| `vscode` | the VS Code profile's `mcp.json` | `.vscode/mcp.json` |

Existing files are merged, not replaced: other servers keep their text and order, the old file is kept as `<file>.bak` (or `<file>.bak.1`, … if that exists), and a different `cervello` entry is replaced only with `--force`. Restart the agent afterwards. Claude Code users who installed the plugin already have the server and can skip this step.

The agent gets the review tools `review`, `findings`, `explain`, `verify`, `confirm` and `dismiss`. After `cervello login` it also gets `ticket` (file a change request; the server opens a reviewed pull request), `session` (one ticket's status, pull request or error) and `sessions` (recent tickets). Log in before you start the agent: the server checks for a login when it starts.

## Claude Code plugin

The installer adds the plugin when it finds the `claude` command. To add it by hand:

```sh
claude plugin marketplace add hooman96/cervello-cli
claude plugin install cervello@cervello
```

The plugin gives Claude:

- `/verify [base]`, which reviews the current changes and walks through each finding;
- the MCP tools `review`, `findings`, `explain`, `verify`, `confirm` and `dismiss` (plus `ticket`, `session` and `sessions` after `cervello login`);
- an optional Stop hook that reviews Claude's change before it finishes. It is off by default. Turn it on with `cervello init --hooks advise` (show findings to you) or `cervello init --hooks block` (keep Claude working while a serious finding is open).

Details: [`integrations/claude-code/README.md`](integrations/claude-code/README.md).

## Cervello server (optional)

Everything above runs on your machine and never needs a server. With access to the Cervello platform (or your team's own Cervello server), the CLI can also file tickets there: the server writes the change, opens a pull request on a `cervello/*` branch, and posts its review on it. Only a person merges. The same sessions are listed in the web app at `https://pilot.cervellolab.xyz/app`.

```sh
cervello login                                           # the hosted platform; paste your access token (starts with cv_)
cervello login https://your-cervello-server.example      # or your team's server
cervello ticket "Add input validation to parse_date; add a test"
cervello ticket "Fix the retry bug" --on owner/repo      # pick a repository other than your default
cervello session <id> --wait                             # follow a ticket filed with --no-wait
cervello logout
```

Your agent can do the same through MCP: after `cervello login`, `cervello mcp` also offers the tools `ticket`, `session` and `sessions` (see [Connect your agent](#connect-your-agent)).

Your model key and GitHub token are saved on the server, in its Settings page. The CLI stores only the server URL and your access token, in `~/.cervello/server.toml` (mode 0600), and sends the token only over HTTPS. Local review (`review`, `findings`, `models`, the Stop hook and the MCP review tools) never reads this login or contacts the server; `cervello mcp` checks it at start to decide whether to offer the server tools, and those tools read it again on every call, so a later `cervello login` or `cervello logout` takes effect without restarting the agent.

## Verified defects (optional, needs Docker)

By default, every finding is a suspected defect. With the `c` or `d` strategy, Cervello also runs your project's checks and writes a small test that tries to reproduce each finding. The test runs in a throwaway Docker container that gets a copy of the code under review, with no network and none of your other files. A finding becomes a **verified defect** only when that test fails.

Running code needs your consent for each repository. Type this in your own terminal; an agent cannot grant it:

```sh
cervello init --consent execute
cervello review --strategy d
```

Reproduction tests support Python projects today.

## Privacy and safety

- **Read-only.** Cervello runs only read-only Git commands. It never changes your working tree, index or branches.
- **Secrets stay out.** `.env*` files, keys and credentials are left out of every snapshot and prompt. So are symlinks, binaries and very large files. The report lists everything it left out.
- **One destination.** Your diff and its context go only to the provider you chose. The report header names the host, for example `→ api.anthropic.com (remote)`.
- **The repository cannot redirect your code.** Endpoints, key variables, Docker settings and consent live only in `~/.cervello/config.toml`, so a repository's `.cervello/config.toml` cannot set them. Once you choose a provider with `cervello init --provider`, a repository cannot switch it either.
- **Local storage.** Reviews and findings are stored in `~/.cervello` (mode 0700).

Findings come from a model. Treat suspected defects as leads to check, not as facts.

To report a security issue, see [`SECURITY.md`](SECURITY.md).

## Build from source

You need a recent stable Rust toolchain.

```sh
cargo install --git https://github.com/hooman96/cervello-cli cervello-cli
```

To develop:

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --check
```

## License

Apache-2.0. See [`LICENSE`](LICENSE).
