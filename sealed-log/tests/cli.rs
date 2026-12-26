//! Exercise the installed command's startup path without starting a server.
use std::process::Command;

fn command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_sealed-log"));
    cmd.env_remove("SEALED_LOG_METRICS");
    cmd
}

#[test]
fn help_works_without_credentials() {
    for flag in ["-h", "--help"] {
        let output = command().arg(flag).output().unwrap();
        assert!(output.status.success());
        assert!(output.stdout.starts_with(b"usage: sealed-log DATA_DIR"));
    }
}

#[test]
fn malformed_options_fail_before_loading_credentials() {
    for (args, message) in [
        (vec!["--listen"], "option requires a value"),
        (vec!["--unknown", "x"], "unknown or duplicate option"),
        (vec!["--cert", "one", "--cert", "two"], "unknown or duplicate option"),
        (vec!["--cert", "missing"], "at least one --grant is required"),
    ] {
        let output = command().arg("fixture").args(args).output().unwrap();
        assert!(!output.status.success());
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains(message), "{error}");
    }
}

#[test]
fn metrics_binding_must_succeed_before_opening_the_log() {
    // The data path is an existing file. Even if binding is skipped, startup must fail.
    let mut cmd = command();
    cmd.args([
        "tests/fixtures/ca.pem",
        "--cert",
        "tests/fixtures/server.pem",
        "--key",
        "tests/fixtures/server-key.pem",
        "--client-ca",
        "tests/fixtures/ca.pem",
        "--grant",
        &format!("{}:READ", "0".repeat(64)),
        "--listen",
        "127.0.0.1:0",
    ]);
    let output = cmd.env("SEALED_LOG_METRICS", "127.0.0.1:invalid").output().unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("InvalidInput"), "{error}");

    let output = cmd.args(["--metrics", ""]).output().unwrap();
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("AlreadyExists"), "{error}");
}
