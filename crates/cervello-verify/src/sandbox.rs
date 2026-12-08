//! Where generated and repository code runs: a disposable Docker container,
//! local or on a remote daemon (`DOCKER_HOST=ssh://…`). Every run gets a
//! fresh container that receives the workspace as a tar on stdin, has no
//! network, no host mounts, no capabilities, a read-only root and tmpfs
//! scratch space, and is killed at a deadline. The host reads back only the
//! exit code and bounded, sanitized stdout/stderr.

use crate::{ExecResult, Workspace};
use cervello_contract::{clean_text, now_rfc3339};
use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Output kept per stream (the tail; earlier output is dropped).
pub const MAX_CAPTURE: usize = 64 * 1024;
const POLL: Duration = Duration::from_millis(20);
/// How long a short control command (`version`, `inspect`, `kill`, `rm`) may take.
const CONTROL_DEADLINE: Duration = Duration::from_secs(20);
const PULL_DEADLINE: Duration = Duration::from_secs(600);
/// After the child exits, how long to wait for its pipes to reach EOF.
const DRAIN_GRACE: Duration = Duration::from_secs(2);

pub const DEFAULT_IMAGE: &str = "python:3.12-slim";
/// Mount point of the workspace tmpfs inside the container.
pub const WORKDIR: &str = "/work";
/// The only environment a sandboxed process sees.
pub const CONTAINER_ENV: [&str; 4] = ["HOME=/tmp", "PYTHONDONTWRITEBYTECODE=1", "PYTHONPATH=/work", "LANG=C.UTF-8"];
/// Set explicitly empty so proxies from the user's `~/.docker/config.json`
/// (which the CLI injects into every container) never reach the sandbox.
pub const CLEARED_PROXY_ENV: [&str; 10] = [
    "HTTP_PROXY=",
    "HTTPS_PROXY=",
    "FTP_PROXY=",
    "ALL_PROXY=",
    "NO_PROXY=",
    "http_proxy=",
    "https_proxy=",
    "ftp_proxy=",
    "all_proxy=",
    "no_proxy=",
];
/// Unprivileged uid:gid (`nobody`) the sandboxed process runs as.
pub const CONTAINER_USER: &str = "65534:65534";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Wall-clock limit for the command inside the container (`timeout -s KILL`).
    pub wall: Duration,
    /// Extra host-side time for container start-up, tar transfer and teardown;
    /// past `wall + startup_grace` the host runs `docker kill`.
    pub startup_grace: Duration,
    pub memory_bytes: u64,
    pub pids: u32,
    pub cpus: u32,
    /// Size of the `/work` tmpfs (holds the workspace).
    pub work_bytes: u64,
    /// Size of the `/tmp` tmpfs (HOME).
    pub tmp_bytes: u64,
}

/// Ceilings applied to any configured limits (`Limits::clamped`).
pub const MAX_WALL: Duration = Duration::from_secs(300);
pub const MAX_MEMORY_BYTES: u64 = 2048 << 20;
pub const MAX_CPUS: u32 = 2;
pub const MAX_PIDS: u32 = 512;
/// At most this many cervello containers run at once per process.
pub const MAX_CONCURRENT_CONTAINERS: usize = 2;

impl Limits {
    /// The limits actually applied: each value forced into a sane range, so a
    /// config cannot ask a shared Docker host for unbounded time or memory.
    pub fn clamped(&self) -> Self {
        Self {
            wall: self.wall.clamp(Duration::from_secs(1), MAX_WALL),
            startup_grace: self.startup_grace.min(Duration::from_secs(120)),
            memory_bytes: self.memory_bytes.clamp(64 << 20, MAX_MEMORY_BYTES),
            pids: self.pids.clamp(16, MAX_PIDS),
            cpus: self.cpus.clamp(1, MAX_CPUS),
            work_bytes: self.work_bytes.clamp(1 << 20, 512 << 20),
            tmp_bytes: self.tmp_bytes.clamp(1 << 20, 256 << 20),
        }
    }
}

/// A process-wide counting semaphore for container runs.
struct Slots {
    used: Mutex<usize>,
    freed: std::sync::Condvar,
}

static SLOTS: Slots = Slots { used: Mutex::new(0), freed: std::sync::Condvar::new() };

struct Slot;

impl Slot {
    fn acquire() -> Self {
        let mut used = SLOTS.used.lock().unwrap_or_else(|e| e.into_inner());
        while *used >= MAX_CONCURRENT_CONTAINERS {
            used = SLOTS.freed.wait(used).unwrap_or_else(|e| e.into_inner());
        }
        *used += 1;
        Slot
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut used = SLOTS.used.lock().unwrap_or_else(|e| e.into_inner());
        *used -= 1;
        SLOTS.freed.notify_one();
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            wall: Duration::from_secs(60),
            startup_grace: Duration::from_secs(30),
            memory_bytes: 512 << 20,
            pids: 128,
            cpus: 1,
            work_bytes: 128 << 20,
            tmp_bytes: 64 << 20,
        }
    }
}

pub trait Sandbox: Send + Sync {
    fn name(&self) -> &str;
    /// Whether runs can start; `Err` carries why not (→ verification gap).
    /// Checked before any repro tokens are spent.
    fn ready(&self) -> Result<(), String> {
        Ok(())
    }
    /// Run `cmd` with the workspace as cwd. Never panics; failures are in the result.
    fn run(&self, cmd: &[String], ws: &Workspace, limits: &Limits) -> ExecResult;
}

/// Used when no isolation exists: refuses to run anything (→ verification gap).
pub struct NoSandbox {
    reason: String,
}

impl NoSandbox {
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into() }
    }
}

impl Default for NoSandbox {
    fn default() -> Self {
        Self::new("no sandbox available (Docker is not configured or not reachable); generated code was not run")
    }
}

impl Sandbox for NoSandbox {
    fn name(&self) -> &str {
        "none"
    }
    fn ready(&self) -> Result<(), String> {
        Err(self.reason.clone())
    }
    fn run(&self, cmd: &[String], _: &Workspace, _: &Limits) -> ExecResult {
        ExecResult::not_run(cmd, "none", &self.reason)
    }
}

/// Where the `docker` CLI points and what it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockerConfig {
    /// The `docker` CLI (a name looked up in `PATH`, or a path).
    pub docker_bin: String,
    /// `DOCKER_HOST` for the CLI child only, e.g. `ssh://user@host`. `None`
    /// keeps the user's own `DOCKER_HOST`/`DOCKER_CONTEXT` (usually local).
    pub docker_host: Option<String>,
    /// Image reference; pinned to its digest on first use.
    pub image: String,
}

impl Default for DockerConfig {
    fn default() -> Self {
        Self { docker_bin: "docker".into(), docker_host: None, image: DEFAULT_IMAGE.into() }
    }
}

/// Resolve the docker CLI without ever choosing a file from the repository
/// under review: a config file can arrive with an untrusted patch, so a path
/// it names must not point at code that patch also brought.
///
/// Accepted: a bare command name found in an absolute `PATH` entry, or an
/// absolute path. Either way the resolved file (symlinks followed) must lie
/// outside `repo_root`. Relative paths are refused.
pub fn resolve_docker_bin(bin: &str, repo_root: &Path, path_var: Option<&OsStr>) -> Result<PathBuf, String> {
    let repo = repo_root.canonicalize().unwrap_or_else(|_| repo_root.to_path_buf());
    let candidate = if bin.contains('/') {
        let p = PathBuf::from(bin);
        if !p.is_absolute() {
            return Err(format!(
                "[verify] docker_bin {bin:?} is a relative path; use a command name found in PATH or an absolute path"
            ));
        }
        p
    } else {
        if bin.is_empty() || bin.starts_with('-') {
            return Err(format!("[verify] docker_bin {bin:?} is not a command name"));
        }
        let dirs = path_var.map(|v| std::env::split_paths(v).collect::<Vec<_>>()).unwrap_or_default();
        dirs.into_iter().filter(|d| d.is_absolute()).map(|d| d.join(bin)).find(|p| p.is_file()).ok_or_else(|| {
            format!("the Docker CLI ({bin}) was not found in PATH; install Docker or set [verify] docker_bin")
        })?
    };
    let real =
        candidate.canonicalize().map_err(|_| format!("the Docker CLI ({}) was not found", candidate.display()))?;
    if !real.is_file() {
        return Err(format!("the Docker CLI ({}) is not a file", candidate.display()));
    }
    if real.starts_with(&repo) {
        return Err(format!(
            "refusing to run the Docker CLI from inside the repository under review ({}); \
             set [verify] docker_bin to a binary outside it",
            real.display()
        ));
    }
    Ok(real)
}

/// The registry: Docker if its CLI resolves safely (reachability is checked
/// lazily by `ready`, so a review that runs nothing never dials the daemon),
/// else `NoSandbox` with the reason.
pub fn sandbox_for(cfg: &DockerConfig, repo_root: &Path) -> Box<dyn Sandbox> {
    match resolve_docker_bin(&cfg.docker_bin, repo_root, std::env::var_os("PATH").as_deref()) {
        Ok(bin) => Box::new(DockerSandbox::new(cfg.clone(), bin)),
        Err(why) => Box::new(NoSandbox::new(format!("no sandbox: {why}. Generated code was not run"))),
    }
}

pub struct DockerSandbox {
    cfg: DockerConfig,
    bin: PathBuf,
    /// The image pinned by digest, or why Docker cannot be used.
    pinned: OnceLock<Result<String, String>>,
}

/// Arguments for `docker run`, everything after the binary. Pure, so tests can
/// assert every isolation flag. `cmd` is passed as positional parameters to a
/// fixed script, never interpolated into it.
pub fn docker_run_args(name: &str, image: &str, limits: &Limits, cmd: &[String]) -> Vec<String> {
    let limits = &limits.clamped();
    let wall = limits.wall.as_secs();
    let mut a: Vec<String> = [
        "run",
        "-i",
        "--rm",
        "--name",
        name,
        "--pull",
        "never",
        "--network",
        "none",
        "--ipc",
        "none",
        "--read-only",
        "--tmpfs",
        &format!("{WORKDIR}:rw,exec,nosuid,nodev,mode=1777,size={}", limits.work_bytes),
        "--tmpfs",
        &format!("/tmp:rw,nosuid,nodev,mode=1777,size={}", limits.tmp_bytes),
        "--workdir",
        WORKDIR,
        "--user",
        CONTAINER_USER,
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--pids-limit",
        &limits.pids.to_string(),
        "--memory",
        &limits.memory_bytes.to_string(),
        "--memory-swap",
        &limits.memory_bytes.to_string(),
        "--cpus",
        &limits.cpus.max(1).to_string(),
        "--oom-score-adj",
        "1000",
        "--log-driver",
        "none",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    for e in CONTAINER_ENV.iter().chain(&CLEARED_PROXY_ENV) {
        a.extend(["--env".into(), e.to_string()]);
    }
    a.extend(["--entrypoint".into(), "/bin/sh".into(), image.into(), "-c".into(), RUN_SCRIPT.into(), "sh".into()]);
    a.push(wall.to_string());
    a.extend(cmd.iter().cloned());
    a
}

/// Unpack the workspace from stdin (regular files only, owned by the
/// container user, mtimes not restored), then run the command under a hard
/// in-container deadline. `$1` is the deadline in seconds; the rest is argv.
const RUN_SCRIPT: &str = "set -e; tar -x -m --no-same-owner --no-same-permissions -f - -C /work; t=\"$1\"; shift; exec timeout -s KILL \"$t\" \"$@\"";

fn container_name() -> String {
    format!("cervello-{}", uuid::Uuid::new_v4().simple())
}

impl DockerSandbox {
    pub fn new(cfg: DockerConfig, bin: PathBuf) -> Self {
        Self { cfg, bin, pinned: OnceLock::new() }
    }

    fn command(&self, args: &[String]) -> Command {
        let mut c = Command::new(&self.bin);
        c.args(args).env_clear();
        // The CLI (and the ssh it spawns for ssh:// hosts) needs these; the
        // container itself gets only CONTAINER_ENV.
        for k in [
            "PATH",
            "HOME",
            "USER",
            "LOGNAME",
            "SSH_AUTH_SOCK",
            "DOCKER_CONFIG",
            "DOCKER_CERT_PATH",
            "DOCKER_TLS_VERIFY",
        ] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        match &self.cfg.docker_host {
            Some(host) => {
                c.env("DOCKER_HOST", host);
            }
            None => {
                for k in ["DOCKER_HOST", "DOCKER_CONTEXT"] {
                    if let Some(v) = std::env::var_os(k) {
                        c.env(k, v);
                    }
                }
            }
        }
        c.env("DOCKER_CLI_HINTS", "false");
        c
    }

    fn control(&self, args: &[&str], deadline: Duration) -> Raw {
        let args: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        run_bounded(self.command(&args), None, deadline, || {})
    }

    fn where_(&self) -> String {
        self.cfg.docker_host.clone().unwrap_or_else(|| "the local Docker daemon".into())
    }

    /// Reach the daemon and pin the image to a digest (pulling it once if absent).
    fn pin(&self) -> Result<String, String> {
        check_image_name(&self.cfg.image)?;
        let v = self.control(&["version", "--format", "{{.Server.Version}}"], CONTROL_DEADLINE);
        if !v.success() {
            return Err(format!("no sandbox: Docker is not reachable at {}: {}", self.where_(), v.why()));
        }
        let inspect = |img: &str| {
            let r = self.control(
                &["image", "inspect", "--format", "{{.Id}} {{join .RepoDigests \" \"}}", img],
                CONTROL_DEADLINE,
            );
            r.success().then(|| pick_digest(&self.cfg.image, &r.stdout)).flatten()
        };
        if let Some(d) = inspect(&self.cfg.image) {
            return check_pinned(&d).map(|_| d);
        }
        let pull = self.control(&["pull", "--quiet", &self.cfg.image], PULL_DEADLINE);
        if !pull.success() {
            return Err(format!("no sandbox: could not pull {} on {}: {}", self.cfg.image, self.where_(), pull.why()));
        }
        let d = inspect(&self.cfg.image)
            .ok_or_else(|| format!("no sandbox: could not resolve a digest for {}", self.cfg.image))?;
        check_pinned(&d).map(|_| d)
    }

    /// The pinned image reference (`repo@sha256:…`), once resolved.
    pub fn image(&self) -> Result<String, String> {
        self.pinned.get_or_init(|| self.pin()).clone()
    }

    fn remove(&self, name: &str) {
        let _ = self.control(&["rm", "-f", name], CONTROL_DEADLINE);
    }
}

fn plain(r: &str) -> bool {
    !r.is_empty() && !r.starts_with('-') && r.chars().all(|c| c.is_ascii_graphic())
}

/// A configured image name: never empty, never option-like, no whitespace or control characters.
pub fn check_image_name(image: &str) -> Result<(), String> {
    if plain(image) {
        Ok(())
    } else {
        Err(format!("no sandbox: [verify] image {image:?} is not a valid image reference"))
    }
}

/// A reference that is safe to run: content-addressed (`repo@sha256:…` or `sha256:…`).
pub fn check_pinned(r: &str) -> Result<(), String> {
    let digest = r.strip_prefix("sha256:").or_else(|| r.split_once("@sha256:").map(|(_, d)| d));
    match digest {
        Some(d) if plain(r) && d.len() == 64 && d.chars().all(|c| c.is_ascii_hexdigit()) => Ok(()),
        _ => Err(format!("no sandbox: {r:?} is not a digest-pinned image reference")),
    }
}

/// Drop guard for a container that may still exist: `docker rm -f` unless disarmed.
struct Live<'a> {
    sandbox: &'a DockerSandbox,
    name: &'a str,
    armed: bool,
}

impl Drop for Live<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.sandbox.remove(self.name);
        }
    }
}

/// Prefer a repo digest of the configured repository; fall back to the image ID.
pub fn pick_digest(image: &str, inspect_out: &str) -> Option<String> {
    let mut parts = inspect_out.split_whitespace();
    let id = parts.next()?.to_string();
    let digests: Vec<&str> = parts.collect();
    if image.contains("@sha256:") {
        return Some(image.to_string());
    }
    let repo = image.rsplit_once(':').filter(|(_, tag)| !tag.contains('/')).map_or(image, |(r, _)| r);
    let short = repo.trim_start_matches("docker.io/").trim_start_matches("library/");
    digests
        .iter()
        .find(|d| d.split_once('@').is_some_and(|(r, _)| r == repo || r == short || r.ends_with(&format!("/{short}"))))
        .or(digests.first())
        .map(|d| d.to_string())
        .or(Some(id).filter(|i| i.starts_with("sha256:")))
}

impl Sandbox for DockerSandbox {
    fn name(&self) -> &str {
        "docker"
    }

    fn ready(&self) -> Result<(), String> {
        self.image().map(|_| ())
    }

    fn run(&self, cmd: &[String], ws: &Workspace, limits: &Limits) -> ExecResult {
        if cmd.is_empty() {
            return ExecResult::not_run(cmd, self.name(), "empty command");
        }
        let image = match self.image() {
            Ok(i) => i,
            Err(why) => return ExecResult::not_run(cmd, self.name(), &why),
        };
        let limits = &limits.clamped();
        let _slot = Slot::acquire();
        let name = container_name();
        // Until disarmed, dropping this (any early return or a panic) runs `docker rm -f`.
        let mut live = Live { sandbox: self, name: &name, armed: true };
        let args = docker_run_args(&name, &image, limits, cmd);
        let ran_at = now_rfc3339();
        let deadline = limits.wall + limits.startup_grace;
        let raw = run_bounded(self.command(&args), Some(ws.to_tar()), deadline, || {
            let _ = self.control(&["kill", &name], CONTROL_DEADLINE);
        });
        // `docker run --rm` removes the container itself when the CLI saw it
        // exit. Only when that may not have happened (deadline, kill, a signal,
        // a CLI or daemon error) is an explicit `docker rm -f` needed.
        let clean_exit = !raw.timed_out && raw.spawn_error.is_none() && raw.status.is_some_and(|s| s.code().is_some());
        live.armed = !clean_exit || raw.code() == Some(125);
        drop(live);
        let mut r = ExecResult {
            command: cmd.to_vec(),
            sandbox: self.name().into(),
            ran: true,
            exit_code: raw.code(),
            timed_out: raw.timed_out,
            stdout: raw.stdout,
            stderr: raw.stderr,
            ran_at: Some(ran_at),
            duration_ms: raw.elapsed.as_millis() as u64,
            error: None,
            image: Some(image),
        };
        if let Some(e) = raw.spawn_error {
            r.ran = false;
            r.error = Some(format!("could not start {}: {e}", self.bin.display()));
        } else if raw.timed_out {
            r.exit_code = None;
            r.error = Some(format!("host deadline passed after {}s; container killed", deadline.as_secs()));
        } else if r.exit_code == Some(137) && raw.elapsed >= limits.wall {
            r.timed_out = true;
            r.exit_code = None;
            r.error = Some(format!("timed out after {}s; killed inside the container", limits.wall.as_secs()));
        } else if r.exit_code == Some(125) {
            // `docker run` itself failed: the container never ran the command.
            r.ran = false;
            r.error = Some(format!("docker could not start the container: {}", last_line(&r.stderr)));
        }
        r
    }
}

fn last_line(s: &str) -> String {
    s.lines().rev().map(str::trim).find(|l| !l.is_empty()).unwrap_or("no output").chars().take(300).collect()
}

/// A bounded process run: output tails, exit status, whether the deadline passed.
pub(crate) struct Raw {
    pub status: Option<ExitStatus>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub elapsed: Duration,
    pub spawn_error: Option<String>,
}

impl Raw {
    fn success(&self) -> bool {
        !self.timed_out && self.status.is_some_and(|s| s.success())
    }
    fn code(&self) -> Option<i32> {
        self.status.and_then(|s| s.code().or_else(|| s.signal().map(|sig| 128 + sig)))
    }
    fn why(&self) -> String {
        if let Some(e) = &self.spawn_error {
            e.clone()
        } else if self.timed_out {
            "timed out".into()
        } else {
            last_line(&self.stderr)
        }
    }
}

type Tail = Arc<Mutex<Vec<u8>>>;

fn tail_reader(stream: Option<impl Read + Send + 'static>, buf: Tail) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let Some(mut s) = stream else { return };
        let mut chunk = [0u8; 8192];
        while let Ok(n) = s.read(&mut chunk) {
            if n == 0 {
                break;
            }
            let mut b = buf.lock().unwrap_or_else(|e| e.into_inner());
            b.extend_from_slice(&chunk[..n]);
            if b.len() > 2 * MAX_CAPTURE {
                let cut = b.len() - MAX_CAPTURE;
                b.drain(..cut);
            }
        }
    })
}

fn snapshot(buf: &Tail) -> String {
    let b = buf.lock().unwrap_or_else(|e| e.into_inner());
    let start = b.len().saturating_sub(MAX_CAPTURE);
    clean_text(&String::from_utf8_lossy(&b[start..]))
}

fn kill_group(child: &mut Child) {
    let _ = Command::new("/bin/kill")
        .args(["-KILL", "--", &format!("-{}", child.id())])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = child.kill();
}

/// Spawn `c` in its own process group, feed `stdin`, and never wait past
/// `deadline` (+ a short grace for `on_deadline`, e.g. `docker kill`). Pipe
/// readers are never joined blindly: output is snapshotted from shared
/// buffers, so a grandchild holding a pipe open cannot block the caller.
pub(crate) fn run_bounded(
    mut c: Command,
    stdin: Option<Vec<u8>>,
    deadline: Duration,
    on_deadline: impl FnOnce(),
) -> Raw {
    c.stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let started = Instant::now();
    let mut child = match c.spawn() {
        Ok(child) => child,
        Err(e) => {
            return Raw {
                status: None,
                timed_out: false,
                stdout: String::new(),
                stderr: String::new(),
                elapsed: started.elapsed(),
                spawn_error: Some(e.to_string()),
            };
        }
    };
    if let (Some(data), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // A container that stops reading gets EPIPE once it is killed.
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        });
    }
    let (out, err): (Tail, Tail) = (Arc::default(), Arc::default());
    let readers = [tail_reader(child.stdout.take(), out.clone()), tail_reader(child.stderr.take(), err.clone())];
    let mut timed_out = false;
    let mut on_deadline = Some(on_deadline);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if !timed_out && started.elapsed() >= deadline => {
                timed_out = true;
                if let Some(f) = on_deadline.take() {
                    f();
                }
                // Give the CLI a moment to exit on its own after the kill.
                let until = Instant::now() + Duration::from_secs(5);
                while Instant::now() < until && matches!(child.try_wait(), Ok(None)) {
                    std::thread::sleep(POLL);
                }
                kill_group(&mut child);
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(_) => {
                kill_group(&mut child);
                break None;
            }
        }
    };
    let until = Instant::now() + DRAIN_GRACE;
    while Instant::now() < until && !readers.iter().all(JoinHandle::is_finished) {
        std::thread::sleep(POLL);
    }
    if !readers.iter().all(JoinHandle::is_finished) {
        // Something in the group still holds a pipe: kill it, keep what we have.
        kill_group(&mut child);
    }
    Raw {
        status,
        timed_out,
        stdout: snapshot(&out),
        stderr: snapshot(&err),
        elapsed: started.elapsed(),
        spawn_error: None,
    }
}
