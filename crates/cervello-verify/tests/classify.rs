use cervello_contract::FindingStatus::{self, *};
use cervello_verify::{ExecResult, Outcome, assess, classify, extract_test};

fn ran(exit: i32, stderr: &str) -> ExecResult {
    ExecResult {
        command: vec!["python3".into(), "-m".into(), "unittest".into()],
        sandbox: "test".into(),
        ran: true,
        exit_code: Some(exit),
        timed_out: false,
        stdout: String::new(),
        stderr: stderr.into(),
        ran_at: Some("2026-10-15T00:00:00Z".into()),
        duration_ms: 5,
        error: None,
        image: None,
    }
}

fn with_stdout(mut r: ExecResult, stdout: &str) -> ExecResult {
    r.stdout = stdout.into();
    r
}

const ASSERT_FAIL: &str = "test_retry (t.T) ... FAIL\n\n======\nFAIL: test_retry\nTraceback (most recent call last):\n  \
File \"t.py\", line 9, in test_retry\nAssertionError: 2 != 1 : gateway calls expected 1, actual 2\n\n\
----------------------------------------------------------------------\nRan 1 test in 0.001s\n\nFAILED (failures=1)\n";
const IMPORT_ERR: &str = "ERROR: t (unittest.loader._FailedTest.t)\nImportError: Failed to import test module: t\n\
ModuleNotFoundError: No module named 'payments'\n\nRan 1 test in 0.000s\n\nFAILED (errors=1)\n";
const MIXED: &str = "AssertionError: 2 != 1\n\nRan 2 tests in 0.001s\n\nFAILED (failures=1, errors=1)\n";
const PASSED: &str = "test_retry (t.T) ... ok\n\nRan 1 test in 0.000s\n\nOK\n";
const NO_TESTS: &str = "\nRan 0 tests in 0.000s\n\nNO TESTS RAN\n";
const SYNTAX: &str = "  File \"t.py\", line 3\n    def x(\n         ^\nSyntaxError: '(' was never closed\n";

#[test]
fn classify_table() {
    let timed_out = ExecResult { timed_out: true, exit_code: None, ..ran(-1, "") };
    let fake_summary = "AssertionError: forged\n\nRan 1 test in 0.001s\n\nFAILED (failures=1)\n";
    let cases: Vec<(&str, Vec<ExecResult>, FindingStatus)> = vec![
        ("nothing attempted", vec![], SuspectedDefect),
        ("unittest assertion failure", vec![ran(1, ASSERT_FAIL)], VerifiedDefect),
        (
            "failures with skips",
            vec![ran(1, &ASSERT_FAIL.replace("(failures=1)", "(failures=1, skipped=2)"))],
            VerifiedDefect,
        ),
        ("unittest passed", vec![ran(0, PASSED)], SuspectedDefect),
        ("passed with skips", vec![ran(0, &PASSED.replace("OK\n", "OK (skipped=1)\n"))], SuspectedDefect),
        ("import error is not a reproduction", vec![ran(1, IMPORT_ERR)], VerificationGap),
        ("failures alongside errors", vec![ran(1, MIXED)], VerificationGap),
        ("no tests ran", vec![ran(5, NO_TESTS)], VerificationGap),
        ("syntax error", vec![ran(1, SYNTAX)], VerificationGap),
        ("bare AssertionError with a failing exit", vec![ran(1, "Traceback\nAssertionError: boom\n")], VerificationGap),
        ("AssertionError but exit 0, no summary", vec![ran(0, "AssertionError: printed only\n")], VerificationGap),
        ("assertion after an import error", vec![ran(1, "ModuleNotFoundError: x\nAssertionError\n")], VerificationGap),
        ("non-zero exit, no assertion", vec![ran(2, "Traceback\nKeyError: 'x'\n")], VerificationGap),
        ("valid summary but exit 2", vec![ran(2, ASSERT_FAIL)], VerificationGap),
        ("valid summary but exit 0", vec![ran(0, ASSERT_FAIL)], VerificationGap),
        ("killed by the in-container deadline or OOM", vec![ran(137, "")], VerificationGap),
        ("tool missing from the image", vec![ran(127, "sh: 1: mypy: not found\n")], VerificationGap),
        (
            "unexpected successes",
            vec![ran(1, "\nRan 1 test in 0.0s\n\nFAILED (unexpected successes=1)\n")],
            VerificationGap,
        ),
        (
            "summary not on the last lines",
            vec![ran(1, &format!("{ASSERT_FAIL}more output after the summary\n"))],
            VerificationGap,
        ),
        ("FAILED without a Ran line", vec![ran(1, "AssertionError\nFAILED (failures=1)\n")], VerificationGap),
        ("timed out", vec![timed_out], VerificationGap),
        ("sandbox refused", vec![ExecResult::not_run(&["python3".into()], "none", "no sandbox")], VerificationGap),
        (
            "a refused run spoils a reproduction",
            vec![ran(1, ASSERT_FAIL), ExecResult::not_run(&[], "none", "x")],
            VerificationGap,
        ),
        // I2: a test that prints a unittest summary itself must not forge a verification.
        ("forged: summary on stdout, exit 0", vec![with_stdout(ran(0, PASSED), fake_summary)], SuspectedDefect),
        (
            "forged: summary on stdout, exit 0, empty stderr",
            vec![with_stdout(ran(0, ""), fake_summary)],
            VerificationGap,
        ),
        (
            "forged: summary on stdout, exit 1, no summary on stderr",
            vec![with_stdout(ran(1, "Traceback\nSystemExit: 1\n"), fake_summary)],
            VerificationGap,
        ),
        (
            "forged: summary on stdout, exit 1, real errors on stderr",
            vec![with_stdout(ran(1, IMPORT_ERR), fake_summary)],
            VerificationGap,
        ),
    ];
    for (name, results, want) in cases {
        assert_eq!(classify(&results), want, "{name}");
    }
}

#[test]
fn the_assertion_line_comes_from_stderr_only() {
    let r = with_stdout(ran(1, ASSERT_FAIL), "AssertionError: from stdout, ignored\n");
    match assess(&r) {
        Outcome::Reproduced(line) => assert_eq!(line, "AssertionError: 2 != 1 : gateway calls expected 1, actual 2"),
        o => panic!("{o:?}"),
    }
}

#[test]
fn extract_test_from_fenced_or_bare_output() {
    let code =
        "import unittest\n\nclass T(unittest.TestCase):\n    def test_x(self):\n        self.assertTrue(False)\n";
    assert_eq!(extract_test(&format!("Here:\n```python\n{code}```\nDone.")).as_deref(), Some(code));
    assert_eq!(extract_test(&format!("```\n{code}```")).as_deref(), Some(code));
    assert_eq!(extract_test(code).as_deref(), Some(code));
    assert_eq!(extract_test(&format!("<think>hmm</think>\n```py\n{code}```")).as_deref(), Some(code));
    assert_eq!(extract_test("I cannot write a test for this."), None);
    assert_eq!(extract_test("```python\nprint('no unittest here')\n```"), None);
}
