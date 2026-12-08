//! Real-daemon smoke tests. They use `CERVELLO_TEST_DOCKER_HOST` (e.g.
//! `ssh://user@host`) when set, else the local daemon, and are skipped with
//! the reason when Docker is not reachable. Each run is a fresh `--rm`
//! container; wall time per run is printed as `TIMING`.

use cervello_contract::FindingStatus;
use cervello_verify::*;
use std::path::Path;
use std::time::{Duration, Instant};

fn docker() -> Option<Box<dyn Sandbox>> {
    let host = std::env::var("CERVELLO_TEST_DOCKER_HOST").ok().filter(|s| !s.is_empty());
    let sb = sandbox_for(&DockerConfig { docker_host: host, ..Default::default() }, Path::new("/nonexistent-repo"));
    match sb.ready() {
        Ok(()) => Some(sb),
        Err(why) => {
            eprintln!("SKIPPED: {why}");
            None
        }
    }
}

fn run_py(sb: &dyn Sandbox, label: &str, files: &[(&str, &str)], cmd: &[&str], limits: &Limits) -> ExecResult {
    let mut ws = Workspace::empty();
    for (p, c) in files {
        ws.write(p, c).unwrap();
    }
    let cmd: Vec<String> = cmd.iter().map(|s| s.to_string()).collect();
    let started = Instant::now();
    let r = sb.run(&cmd, &ws, limits);
    eprintln!("TIMING {label}: {} ms (container reported {} ms)", started.elapsed().as_millis(), r.duration_ms);
    r
}

const PROBE: &str = r#"
import os, socket, sys
print("UID", os.getuid(), os.getgid())
print("CWD", os.getcwd())
print("PROXIES", sorted(k for k, v in os.environ.items() if "proxy" in k.lower() and v))
print("ENV", ",".join(sorted(k for k in os.environ if os.environ[k] and k not in ("PATH", "HOSTNAME", "PWD", "SHLVL", "_", "GPG_KEY", "PYTHON_VERSION", "PYTHON_SHA256", "PYTHON_GET_PIP_URL", "PYTHON_GET_PIP_SHA256"))))
status = open("/proc/self/status").read()
print("CAPEFF", [l.split()[1] for l in status.splitlines() if l.startswith("CapEff")][0])
print("NONEWPRIVS", [l.split()[1] for l in status.splitlines() if l.startswith("NoNewPrivs")][0])
for path in ("/etc/probe", "/usr/probe", "/probe"):
    try:
        open(path, "w").write("x"); print("WROTE", path)
    except OSError as e:
        print("READONLY", path)
open("/work/inside.txt", "w").write("ok"); print("WORK_WRITABLE")
open("/tmp/inside.txt", "w").write("ok"); print("TMP_WRITABLE")
try:
    os.open("/dev/tty", os.O_RDWR); print("TTY_OPEN")
except OSError:
    print("NO_TTY")
print("ISATTY", sys.stdin.isatty(), sys.stdout.isatty())
mounts = open("/proc/self/mountinfo").read()
print("HOSTPATHS", any(p in mounts for p in ("/Users", "/home/", "/var/run/docker.sock", "/run/docker.sock")))
print("PIDS", len([p for p in os.listdir("/proc") if p.isdigit()]))
try:
    os.kill(1, 0); print("PID1_VISIBLE")
except OSError:
    pass
"#;

#[test]
fn container_is_isolated() {
    let Some(sb) = docker() else { return };
    let r =
        run_py(sb.as_ref(), "isolation probe", &[("probe.py", PROBE)], &["python3", "probe.py"], &Limits::default());
    assert!(r.ran && r.exit_code == Some(0), "{r:?}");
    let out = &r.stdout;
    eprintln!("{out}");
    assert!(out.contains("UID 65534 65534"), "{out}");
    assert!(out.contains("CWD /work"), "{out}");
    assert!(out.contains("ENV HOME,LANG,PYTHONDONTWRITEBYTECODE,PYTHONPATH\n"), "{out}");
    assert!(out.contains("PROXIES []"), "{out}");
    assert!(out.contains("CAPEFF 0000000000000000"), "no capabilities: {out}");
    assert!(out.contains("NONEWPRIVS 1"), "{out}");
    for p in ["/etc/probe", "/usr/probe", "/probe"] {
        assert!(out.contains(&format!("READONLY {p}")), "{out}");
    }
    assert!(out.contains("WORK_WRITABLE") && out.contains("TMP_WRITABLE"), "{out}");
    assert!(out.contains("NO_TTY") && out.contains("ISATTY False False"), "{out}");
    assert!(out.contains("HOSTPATHS False"), "no host paths mounted: {out}");
    assert!(r.image.as_deref().unwrap().contains("@sha256:"), "pinned: {:?}", r.image);
}

#[test]
fn network_is_blocked() {
    let Some(sb) = docker() else { return };
    let code = "import socket\nfor host in [('1.1.1.1', 53), ('8.8.8.8', 443)]:\n    try:\n        \
                socket.create_connection(host, timeout=3)\n        print('CONNECTED', host)\n    except OSError as e:\n        \
                print('BLOCKED', host, type(e).__name__)\ntry:\n    socket.getaddrinfo('example.com', 443)\n    print('DNS_OK')\n\
                except OSError:\n    print('DNS_BLOCKED')\nimport os\nprint('IFACES', sorted(os.listdir('/sys/class/net')))\n";
    let r = run_py(sb.as_ref(), "network probe", &[("net.py", code)], &["python3", "net.py"], &Limits::default());
    assert!(r.ran && r.exit_code == Some(0), "{r:?}");
    assert!(!r.stdout.contains("CONNECTED"), "{}", r.stdout);
    assert_eq!(r.stdout.matches("BLOCKED (").count(), 2, "{}", r.stdout);
    assert!(r.stdout.contains("DNS_BLOCKED"), "{}", r.stdout);
    assert!(r.stdout.contains("IFACES ['lo']"), "{}", r.stdout);
}

#[test]
fn a_test_that_sleeps_forever_is_killed_at_the_deadline() {
    let Some(sb) = docker() else { return };
    let test =
        "import time, unittest\nclass T(unittest.TestCase):\n    def test_hang(self):\n        time.sleep(10**6)\n";
    let limits = Limits { wall: Duration::from_secs(3), ..Limits::default() };
    let started = Instant::now();
    let r = run_py(
        sb.as_ref(),
        "sleep-forever (wall 3s)",
        &[("test_hang.py", test)],
        &["python3", "-m", "unittest", "test_hang"],
        &limits,
    );
    assert!(started.elapsed() < Duration::from_secs(30), "{:?}", started.elapsed());
    assert!(r.timed_out && r.exit_code.is_none(), "{r:?}");
    assert_eq!(classify(&[r]), FindingStatus::VerificationGap);
}

#[test]
fn a_fork_bomb_is_contained_by_the_pids_limit() {
    let Some(sb) = docker() else { return };
    let code = "import os, time\nn = 0\nwhile True:\n    try:\n        pid = os.fork()\n    except OSError as e:\n        \
                print('FORK_LIMIT', n, type(e).__name__, flush=True)\n        os._exit(0)\n    if pid == 0:\n        \
                time.sleep(60)\n        os._exit(0)\n    n += 1\n    if n > 5000:\n        print('UNBOUNDED', flush=True)\n        \
                os._exit(1)\n";
    let limits = Limits { wall: Duration::from_secs(20), ..Limits::default() };
    let r = run_py(sb.as_ref(), "fork bomb", &[("bomb.py", code)], &["python3", "bomb.py"], &limits);
    assert!(r.ran, "{r:?}");
    let line = r.stdout.lines().find(|l| l.starts_with("FORK_LIMIT")).unwrap_or_else(|| panic!("{r:?}"));
    let n: u32 = line.split_whitespace().nth(1).unwrap().parse().unwrap();
    eprintln!("{line}");
    assert!(n < 128, "forks before the limit: {n}");
    assert!(!r.stdout.contains("UNBOUNDED"));
}

#[test]
fn a_forged_summary_on_stdout_is_not_verified() {
    let Some(sb) = docker() else { return };
    let test = "import sys, unittest\nclass T(unittest.TestCase):\n    def test_forge(self):\n        \
                print('AssertionError: 2 != 1\\n\\nRan 1 test in 0.001s\\n\\nFAILED (failures=1)')\n";
    let r = run_py(
        sb.as_ref(),
        "forged stdout summary",
        &[("test_forge.py", test)],
        &["python3", "-m", "unittest", "-v", "test_forge"],
        &Limits::default(),
    );
    assert!(r.ran && r.exit_code == Some(0), "{r:?}");
    assert!(r.stdout.contains("FAILED (failures=1)"), "the forgery was printed: {r:?}");
    assert_ne!(classify(&[r]), FindingStatus::VerifiedDefect);
}

#[test]
fn a_real_assertion_failure_is_verified() {
    let Some(sb) = docker() else { return };
    let test = "import unittest\nfrom app import add\nclass T(unittest.TestCase):\n    def test_add(self):\n        \
                self.assertEqual(add(1, 1), 2, 'add(1, 1) expected 2')\n";
    let r = run_py(
        sb.as_ref(),
        "real assertion failure",
        &[("app.py", "def add(a, b):\n    return a - b\n"), ("test_add.py", test)],
        &["python3", "-m", "unittest", "-v", "test_add"],
        &Limits::default(),
    );
    assert_eq!(r.exit_code, Some(1), "{r:?}");
    assert_eq!(assess(&r), Outcome::Reproduced("AssertionError: 0 != 2 : add(1, 1) expected 2".into()));
}
