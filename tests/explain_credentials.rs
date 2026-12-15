//! `k9s-rs explain` with an `aws` plugin whose credentials ran out: it
//! never logs in, and exits 2 with the line the TUI shows. Temp files and
//! a fake `aws` only: never the user's kubeconfig or AWS config.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A fresh dir with a fake `aws` that records its args and fails with
/// `stderr`, a kubeconfig whose user runs it with `env`, and an AWS config
/// with an SSO profile `dev-admin` and a static one `static`.
fn setup(name: &str, stderr: &str, env: &str) -> (PathBuf, PathBuf) {
    let dir = std::env::temp_dir().join(format!("k9srs-explain-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let aws = dir.join("aws");
    let body =
        format!("#!/bin/sh\necho \"$*\" >> \"$(dirname \"$0\")/args\"\necho >&2\necho '{stderr}' >&2\nexit 255\n");
    std::fs::write(&aws, body).unwrap();
    std::fs::set_permissions(&aws, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.join("aws-config"),
        "[profile dev-admin]\nsso_session = corp\n\n[profile static]\nregion = eu-west-1\n\n[sso-session corp]\nsso_start_url = https://corp.awsapps.com/start\n",
    )
    .unwrap();
    let kubeconfig = dir.join("kubeconfig");
    std::fs::write(
        &kubeconfig,
        format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: eks\ncontexts:\n  - name: eks\n    context: {{ cluster: c, user: u }}\n\
             clusters:\n  - name: c\n    cluster: {{ server: \"https://127.0.0.1:1\" }}\nusers:\n  - name: u\n    user:\n      exec:\n\
             \x20       apiVersion: client.authentication.k8s.io/v1beta1\n        command: {}\n\
             \x20       args: [eks, get-token, --cluster-name, demo]\n\
             \x20       env:\n{env}",
            aws.display()
        ),
    )
    .unwrap();
    (dir, kubeconfig)
}

/// Runs `explain` with HOME and the AWS config in `dir`: its exit status
/// and stderr.
fn explain(dir: &Path, kubeconfig: &Path) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_k9s-rs"))
        .args(["--kubeconfig", kubeconfig.to_str().unwrap(), "--log-file", dir.join("log").to_str().unwrap()])
        .args(["explain", "pod/web", "-n", "shop"])
        .env("HOME", dir)
        .env("AWS_CONFIG_FILE", dir.join("aws-config"))
        .env_remove("AWS_PROFILE")
        .env("XDG_CONFIG_HOME", dir)
        .env("XDG_STATE_HOME", dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    (out.status.code(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// What the fake `aws` was run with, one run per line.
fn runs(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("args")).unwrap_or_default().lines().map(str::to_owned).collect()
}

#[test]
fn explain_says_to_run_aws_sso_login_for_an_sso_profile_and_never_runs_it() {
    let (dir, kubeconfig) = setup(
        "sso",
        "Error when retrieving token from sso: Token has expired and refresh failed",
        "          - { name: AWS_PROFILE, value: dev-admin }\n",
    );
    let (code, stderr) = explain(&dir, &kubeconfig);
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stderr.trim(), "k9s-rs: AWS credentials expired or missing: run aws sso login --profile dev-admin");
    assert_eq!(runs(&dir), ["eks get-token --cluster-name demo"], "the plugin only, once, quietly");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn explain_says_what_aws_said_when_the_credentials_ran_out_otherwise() {
    let (dir, kubeconfig) = setup(
        "static",
        "error retrieving credentials: operation error STS: GetCallerIdentity",
        "          - { name: AWS_PROFILE, value: static }\n",
    );
    let (code, stderr) = explain(&dir, &kubeconfig);
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(
        stderr.trim(),
        "k9s-rs: AWS credentials expired or missing: error retrieving credentials: operation error STS: GetCallerIdentity"
    );
    assert!(runs(&dir).iter().all(|r| !r.contains("sso")), "{:?}", runs(&dir));
    std::fs::remove_dir_all(dir).unwrap();
}
