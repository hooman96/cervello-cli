//! Docker sandbox, without Docker: the `docker run` argv is a pure function,
//! and process handling (deadlines, pipes, cleanup, sanitizing) is driven
//! through a fake `docker` script. Real-daemon tests are in `docker_smoke.rs`.

use cervello_contract::FindingStatus;
use cervello_verify::*;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

fn value_of<'a>(args: &'a [String], flag: &str) -> Vec<&'a str> {
    args.windows(2).filter(|w| w[0] == flag).map(|w| w[1].as_str()).collect()
}

#[test]
fn docker_run_args_set_every_isolation_flag_and_mount_nothing() {
    let limits = Limits::default();
    let cmd = s(&["python3", "-m", "unittest", "-v", "test_x"]);
    let a = docker_run_args("cervello-abc", "python@sha256:00", &limits, &cmd);
    assert_eq!(&a[..3], &s(&["run", "-i", "--rm"])[..]);
    for (flag, want) in [
        ("--name", "cervello-abc"),
        ("--pull", "never"),
        ("--network", "none"),
        ("--ipc", "none"),
        ("--workdir", "/work"),
        ("--user", "65534:65534"),
        ("--cap-drop", "ALL"),
        ("--security-opt", "no-new-privileges"),
        ("--pids-limit", "128"),
        ("--memory", "536870912"),
        ("--memory-swap", "536870912"),
        ("--cpus", "1"),
        ("--log-driver", "none"),
        ("--oom-score-adj", "1000"),
        ("--entrypoint", "/bin/sh"),
    ] {
        assert_eq!(value_of(&a, flag), vec![want], "{flag}");
    }
    assert!(a.contains(&"--read-only".to_string()));
    let tmpfs = value_of(&a, "--tmpfs");
    assert_eq!(tmpfs.len(), 2);
    assert!(tmpfs[0].starts_with("/work:rw,exec,") && tmpfs[0].ends_with(&format!("size={}", 128u64 << 20)));
    assert!(tmpfs[1].starts_with("/tmp:rw,") && tmpfs[1].ends_with(&format!("size={}", 64u64 << 20)));
    let mut env = value_of(&a, "--env");
    env.sort();
    let (set, cleared): (Vec<&str>, Vec<&str>) = env.iter().partition(|e| !e.ends_with('='));
    assert_eq!(set, vec!["HOME=/tmp", "LANG=C.UTF-8", "PYTHONDONTWRITEBYTECODE=1", "PYTHONPATH=/work"]);
    for proxy in ["HTTP_PROXY=", "HTTPS_PROXY=", "NO_PROXY=", "http_proxy=", "https_proxy=", "no_proxy=", "ALL_PROXY="]
    {
        assert!(cleared.contains(&proxy), "{proxy} must be explicitly empty: {cleared:?}");
    }
    // Nothing from the host is mounted or shared, and nothing privileged is asked for
    // (docker options are everything before the image).
    let opts = &a[..a.iter().position(|x| x == "python@sha256:00").unwrap()];
    for banned in [
        "-v",
        "--volume",
        "--mount",
        "--volumes-from",
        "--privileged",
        "--cap-add",
        "--device",
        "--pid",
        "--uts",
        "--userns",
        "-t",
        "--tty",
        "-e",
        "--env-file",
        "-p",
        "--publish",
        "--add-host",
    ] {
        assert!(!opts.iter().any(|x| x == banned || x.starts_with(&format!("{banned}="))), "{banned} present: {a:?}");
    }
    assert!(!opts.iter().any(|x| x == "host"), "no host namespaces");
    // The image, then the fixed script; the command follows as positional args, never inside the script.
    let img = a.iter().position(|x| x == "python@sha256:00").unwrap();
    assert_eq!(a[img + 1], "-c");
    let script = &a[img + 2];
    assert!(script.contains("tar -x") && script.contains("-C /work") && script.contains("timeout -s KILL"));
    assert!(!script.contains("unittest"));
    assert_eq!(a[img + 3], "sh");
    assert_eq!(a[img + 4], "60", "in-container deadline in seconds");
    assert_eq!(&a[img + 5..], &cmd[..]);
}

#[test]
fn shell_metacharacters_in_the_command_stay_arguments() {
    let cmd = s(&["python3", "-c", "print(1); $(touch /x) `id` && rm -rf /"]);
    let a = docker_run_args("n", "img", &Limits::default(), &cmd);
    assert_eq!(a.last().unwrap(), &cmd[2]);
    let script = &a[a.iter().position(|x| x == "-c").unwrap() + 1];
    assert!(!script.contains("touch"));
}

#[test]
fn pick_digest_prefers_the_repo_digest_then_the_image_id() {
    let out = "sha256:1111 python@sha256:aaaa other/python@sha256:bbbb\n";
    assert_eq!(pick_digest("python:3.12-slim", out).as_deref(), Some("python@sha256:aaaa"));
    assert_eq!(pick_digest("docker.io/library/python:3.12-slim", out).as_deref(), Some("python@sha256:aaaa"));
    assert_eq!(pick_digest("localbuild:dev", "sha256:2222\n").as_deref(), Some("sha256:2222"));
    assert_eq!(pick_digest("python@sha256:cccc", out).as_deref(), Some("python@sha256:cccc"));
    assert_eq!(pick_digest("x", "").as_deref(), None);
}

#[test]
fn no_sandbox_refuses_and_classifies_as_gap() {
    let ws = Workspace::empty();
    let nb = NoSandbox::default();
    assert!(nb.ready().is_err());
    let r = nb.run(&s(&["python3", "-c", "print(1)"]), &ws, &Limits::default());
    assert!(!r.ran);
    assert!(r.exit_code.is_none());
    assert!(r.error.as_deref().unwrap().contains("no sandbox"), "{r:?}");
    assert_eq!(classify(&[r]), FindingStatus::VerificationGap);
}

#[test]
fn missing_docker_cli_means_no_sandbox_with_a_reason() {
    let cfg = DockerConfig { docker_bin: "/nonexistent/docker".into(), ..Default::default() };
    let sb = sandbox_for(&cfg, Path::new("/nonexistent-repo"));
    assert_eq!(sb.name(), "none");
    assert!(sb.ready().unwrap_err().contains("Docker CLI"), "{:?}", sb.ready());
}

const H: &str = "a6e34c598f2467ed0e9a8d349809fcd8b5c603269512df273a0bb1784edc11b1";

#[test]
fn only_digest_pinned_references_and_plain_image_names_are_accepted() {
    assert!(check_pinned(&format!("python@sha256:{H}")).is_ok());
    assert!(check_pinned(&format!("sha256:{H}")).is_ok());
    for bad in [
        "python:3.12-slim".to_string(),
        "python@sha256:feed".to_string(),
        format!("-python@sha256:{H}"),
        format!("--privileged sha256:{H}"),
        format!("python@sha256:{}", &H[..63]),
        format!("python@sha256:{}z", &H[..63]),
        String::new(),
    ] {
        assert!(check_pinned(&bad).is_err(), "{bad:?}");
    }
    assert!(check_image_name("python:3.12-slim").is_ok());
    for bad in ["", "-python", "--privileged", "python 3", "py\nthon"] {
        assert!(check_image_name(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn an_option_like_image_or_unpinned_inspect_output_is_refused_before_running() {
    let fake = Fake::new(true, "echo should-not-run; exit 0");
    let sb = sandbox_for(
        &DockerConfig { docker_bin: fake.bin().display().to_string(), docker_host: None, image: "--privileged".into() },
        Path::new("/nonexistent-repo"),
    );
    assert!(sb.ready().unwrap_err().contains("not a valid image reference"));
    assert!(fake.log().is_empty(), "nothing was called: {}", fake.log());

    let fake = Fake::with_inspect(true, "echo should-not-run; exit 0", "notadigest --privileged@sha256:x");
    let sb = fake.sandbox();
    assert!(sb.ready().is_err());
    sb.run(&s(&["true"]), &ws(), &Limits::default());
    assert!(!fake.log().contains("run "), "{}", fake.log());
}

/// A fake `docker` CLI. `run_body` is the shell run for `docker run` after
/// stdin is saved to `stdin.tar`; every invocation's argv is logged.
struct Fake {
    dir: TempDir,
}

impl Fake {
    fn new(version_ok: bool, run_body: &str) -> Self {
        Self::with_inspect(version_ok, run_body, &format!("sha256:{H} python@sha256:{H}"))
    }
    fn with_inspect(version_ok: bool, run_body: &str, inspect: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path().display();
        let version = if version_ok { "echo 27.0.0" } else { "echo 'Cannot connect to the Docker daemon' >&2; exit 1" };
        let script = format!(
            "#!/bin/sh\necho \"$1 $2 $3 $4 $5\" >> {d}/log\nenv | sort > {d}/env\ncase \"$1\" in\n  \
             version) {version};;\n  image) echo '{inspect}';;\n  pull) exit 0;;\n  \
             kill|rm) exit 0;;\n  run) cat > {d}/stdin.tar\n{run_body}\n;;\nesac\n"
        );
        let bin = dir.path().join("docker");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir }
    }
    fn bin(&self) -> PathBuf {
        self.dir.path().join("docker")
    }
    fn sandbox(&self) -> Box<dyn Sandbox> {
        sandbox_for(
            &DockerConfig {
                docker_bin: self.bin().display().to_string(),
                docker_host: Some("ssh://nobody@example.invalid".into()),
                image: "python:3.12-slim".into(),
            },
            Path::new("/nonexistent-repo"),
        )
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("log")).unwrap_or_default()
    }
    fn file(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.dir.path().join(name)).unwrap_or_default()
    }
}

fn ws() -> Workspace {
    let mut ws = Workspace::empty();
    ws.write("app.py", "def add(a, b):\n    return a - b\n").unwrap();
    ws
}

fn quick() -> Limits {
    Limits { wall: Duration::from_secs(1), startup_grace: Duration::from_secs(1), ..Limits::default() }
}

const FAILED: &str =
    "printf 'AssertionError: 2 != 1\\n\\nRan 1 test in 0.001s\\n\\nFAILED (failures=1)\\n' >&2; exit 1";

#[test]
fn fake_docker_run_ships_the_workspace_as_tar_and_reports_the_result() {
    let fake = Fake::new(true, FAILED);
    let sb = fake.sandbox();
    assert_eq!(sb.name(), "docker");
    let r = sb.run(&s(&["python3", "-m", "unittest", "-v", "t"]), &ws(), &Limits::default());
    assert!(r.ran, "{r:?}");
    assert_eq!(r.exit_code, Some(1));
    assert_eq!(r.image, Some(format!("python@sha256:{H}")), "pinned by digest");
    assert_eq!(classify(&[r]), FindingStatus::VerifiedDefect);
    let tar = tar_listing(&fake.file("stdin.tar")).unwrap();
    assert_eq!(tar, vec![("app.py".to_string(), true, b"def add(a, b):\n    return a - b\n".to_vec())]);
    let log = fake.log();
    assert!(log.contains("run -i --rm --name cervello-"), "{log}");
    assert!(!log.lines().any(|l| l.starts_with("rm ")), "--rm cleans up a normal exit; no extra round trip: {log}");
    // The CLI child sees the configured DOCKER_HOST and no provider secrets.
    let env = String::from_utf8(fake.file("env")).unwrap();
    assert!(env.contains("DOCKER_HOST=ssh://nobody@example.invalid"), "{env}");
    for k in env.lines().filter_map(|l| l.split_once('=').map(|(k, _)| k)) {
        assert!(
            [
                "PATH",
                "HOME",
                "USER",
                "LOGNAME",
                "SSH_AUTH_SOCK",
                "DOCKER_HOST",
                "DOCKER_CLI_HINTS",
                "DOCKER_CONFIG",
                "PWD",
                "SHLVL",
                "_",
                "OLDPWD"
            ]
            .contains(&k),
            "unexpected env var {k} reaches the docker CLI"
        );
    }
}

#[test]
fn a_hanging_container_is_killed_at_the_host_deadline() {
    let fake = Fake::new(true, "sleep 1000");
    let sb = fake.sandbox();
    let started = Instant::now();
    let r = sb.run(&s(&["python3", "-c", "x"]), &ws(), &quick());
    let took = started.elapsed();
    assert!(took < Duration::from_secs(12), "returned promptly: {took:?}");
    assert!(took >= Duration::from_secs(2), "waited for the deadline: {took:?}");
    assert!(r.timed_out && r.exit_code.is_none(), "{r:?}");
    assert_eq!(classify(&[r]), FindingStatus::VerificationGap);
    let log = fake.log();
    assert!(log.lines().any(|l| l.starts_with("kill cervello-")), "docker kill on the deadline: {log}");
    assert!(log.lines().any(|l| l.starts_with("rm -f cervello-")), "{log}");
}

#[test]
fn a_detached_grandchild_holding_the_pipes_cannot_block_the_host() {
    // The CLI exits, but a setsid'd process keeps stdout/stderr open.
    let fake =
        Fake::new(true, "python3 -c 'import os, time; os.setsid(); time.sleep(20)' &\necho early-output\nexit 0");
    let sb = fake.sandbox();
    let started = Instant::now();
    let r = sb.run(&s(&["true"]), &ws(), &Limits::default());
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert_eq!(r.exit_code, Some(0));
    assert!(r.stdout.contains("early-output"), "{r:?}");
}

#[test]
fn output_is_bounded_and_sanitized_at_the_source() {
    let fake = Fake::new(
        true,
        "head -c 3000000 /dev/zero | tr '\\0' 'a'\n\
         printf '\\033]52;c;ZXZpbA==\\007\\033[2J\\033]8;;http://evil\\033\\\\AssertionError: 2 != 1\\n\\nRan 1 test in 0.1s\\n\\nFAILED (failures=1)\\n' >&2\nexit 1",
    );
    let r = fake.sandbox().run(&s(&["python3"]), &ws(), &Limits::default());
    assert!(r.stdout.len() <= MAX_CAPTURE, "{}", r.stdout.len());
    assert!(!r.stderr.contains('\x1b') && !r.stderr.contains('\x07'), "{:?}", r.stderr);
    assert!(r.stderr.contains("AssertionError: 2 != 1"));
    match assess(&r) {
        Outcome::Reproduced(line) => assert_eq!(line, "AssertionError: 2 != 1"),
        o => panic!("{o:?}"),
    }
}

#[test]
fn an_unreachable_daemon_is_a_gap_and_nothing_runs() {
    let fake = Fake::new(false, "echo should-not-run; exit 0");
    let sb = fake.sandbox();
    let why = sb.ready().unwrap_err();
    assert!(why.contains("not reachable") && why.contains("ssh://nobody@example.invalid"), "{why}");
    let r = sb.run(&s(&["python3"]), &ws(), &Limits::default());
    assert!(!r.ran);
    assert!(!fake.log().contains("run "), "{}", fake.log());
}

#[test]
fn docker_run_failure_is_not_a_run() {
    let fake = Fake::new(true, "echo 'docker: Error response from daemon: no such image' >&2; exit 125");
    let r = fake.sandbox().run(&s(&["python3"]), &ws(), &Limits::default());
    assert!(!r.ran, "{r:?}");
    assert!(fake.log().lines().any(|l| l.starts_with("rm -f cervello-")), "removed after a daemon error");
    assert!(r.error.as_deref().unwrap().contains("no such image"));
    assert_eq!(classify(&[r]), FindingStatus::VerificationGap);
}

#[test]
fn fresh_container_name_per_run() {
    let fake = Fake::new(true, "exit 0");
    let sb = fake.sandbox();
    sb.run(&s(&["true"]), &ws(), &Limits::default());
    sb.run(&s(&["true"]), &ws(), &Limits::default());
    let names: Vec<String> = fake
        .log()
        .lines()
        .filter(|l| l.starts_with("run "))
        .map(|l| l.split_whitespace().nth(4).unwrap().to_string())
        .collect();
    assert_eq!(names.len(), 2);
    assert_ne!(names[0], names[1]);
    assert!(Path::new(&fake.bin()).exists());
}

#[test]
fn docker_bin_must_resolve_outside_the_repository() {
    let repo = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let make = |dir: &Path| {
        let p = dir.join("docker");
        std::fs::write(&p, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    };
    let inside_bin = make(repo.path());
    std::fs::create_dir(repo.path().join("bin")).unwrap();
    make(&repo.path().join("bin"));
    let good = make(outside.path());
    let root = repo.path();

    // Relative paths are refused outright (they would resolve against the cwd, often the repo).
    for rel in ["./docker", "bin/docker", "../docker"] {
        let err = resolve_docker_bin(rel, root, None).unwrap_err();
        assert!(err.contains("relative"), "{rel}: {err}");
    }
    // An absolute path inside the repo is refused.
    let err = resolve_docker_bin(inside_bin.to_str().unwrap(), root, None).unwrap_err();
    assert!(err.contains("inside the repository"), "{err}");
    // A symlink outside the repo that points into it is refused.
    let link = outside.path().join("docker-link");
    std::os::unix::fs::symlink(&inside_bin, &link).unwrap();
    let err = resolve_docker_bin(link.to_str().unwrap(), root, None).unwrap_err();
    assert!(err.contains("inside the repository"), "{err}");
    // A bare name found via a PATH entry inside the repo is refused; relative PATH entries are skipped.
    let path_in_repo = std::env::join_paths([repo.path().join("bin")]).unwrap();
    let err = resolve_docker_bin("docker", root, Some(&path_in_repo)).unwrap_err();
    assert!(err.contains("inside the repository"), "{err}");
    let relative_path = std::env::join_paths(["bin", "."]).unwrap();
    assert!(resolve_docker_bin("docker", root, Some(&relative_path)).unwrap_err().contains("not found"));
    // Absolute paths and bare names outside the repo are fine.
    let real = good.canonicalize().unwrap();
    assert_eq!(resolve_docker_bin(good.to_str().unwrap(), root, None).unwrap(), real);
    let path_outside = std::env::join_paths([outside.path()]).unwrap();
    assert_eq!(resolve_docker_bin("docker", root, Some(&path_outside)).unwrap(), real);
    // Option-looking names are refused.
    assert!(resolve_docker_bin("-docker", root, Some(&path_outside)).is_err());
    // The registry turns a refusal into NoSandbox with the reason.
    let sb = sandbox_for(&DockerConfig { docker_bin: inside_bin.display().to_string(), ..Default::default() }, root);
    assert_eq!(sb.name(), "none");
    assert!(sb.ready().unwrap_err().contains("inside the repository"));
}

#[test]
fn configured_limits_are_clamped_to_sane_maxima() {
    let huge = Limits {
        wall: Duration::from_secs(86_400),
        startup_grace: Duration::from_secs(10_000),
        memory_bytes: 64 << 30,
        pids: 100_000,
        cpus: 64,
        work_bytes: 1 << 40,
        tmp_bytes: 1 << 40,
    };
    let c = huge.clamped();
    assert_eq!(c.wall, MAX_WALL);
    assert_eq!(c.memory_bytes, MAX_MEMORY_BYTES);
    assert_eq!(c.cpus, MAX_CPUS);
    assert_eq!(c.pids, MAX_PIDS);
    assert!(c.startup_grace <= Duration::from_secs(120));
    let a = docker_run_args("n", "img", &huge, &s(&["true"]));
    assert_eq!(value_of(&a, "--memory"), vec![MAX_MEMORY_BYTES.to_string().as_str()]);
    assert_eq!(value_of(&a, "--cpus"), vec!["2"]);
    assert_eq!(value_of(&a, "--pids-limit"), vec!["512"]);
    let img = a.iter().position(|x| x == "img").unwrap();
    assert_eq!(a[img + 4], "300", "in-container deadline clamped");
    let tiny = Limits { wall: Duration::ZERO, memory_bytes: 0, pids: 0, cpus: 0, ..Limits::default() }.clamped();
    assert_eq!((tiny.wall.as_secs(), tiny.memory_bytes, tiny.pids, tiny.cpus), (1, 64 << 20, 16, 1));
}

#[test]
fn at_most_two_containers_run_at_once() {
    let fake = Fake::new(
        true,
        &format!(
            "touch {d}/active.$$\nls {d} | grep -c '^active' >> {d}/counts\nsleep 1\nrm {d}/active.$$\nexit 0",
            d = "$(dirname \"$0\")"
        ),
    );
    let sb: std::sync::Arc<dyn Sandbox> = fake.sandbox().into();
    let handles: Vec<_> = (0..5)
        .map(|_| {
            let sb = sb.clone();
            std::thread::spawn(move || sb.run(&s(&["true"]), &ws(), &Limits::default()))
        })
        .collect();
    for h in handles {
        assert_eq!(h.join().unwrap().exit_code, Some(0));
    }
    let counts = String::from_utf8(fake.file("counts")).unwrap();
    let peak = counts.lines().map(|l| l.trim().parse::<usize>().unwrap()).max().unwrap();
    assert_eq!(counts.lines().count(), 5, "{counts}");
    assert!(peak <= MAX_CONCURRENT_CONTAINERS, "peak {peak}: {counts}");
}
