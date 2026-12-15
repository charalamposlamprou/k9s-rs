//! `k9s-rs explain` with an `aws` plugin whose SSO session ran out: the
//! error names `aws sso login` as the fix. A temp kubeconfig only.

use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

#[test]
fn explain_names_aws_sso_login_as_the_fix() {
    let dir = std::env::temp_dir().join(format!("k9srs-explain-sso-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let aws = dir.join("aws");
    let body = "#!/bin/sh\necho >&2\necho 'Error when retrieving token from sso: Token has expired and refresh failed' >&2\nexit 255\n";
    std::fs::write(&aws, body).unwrap();
    std::fs::set_permissions(&aws, std::fs::Permissions::from_mode(0o755)).unwrap();
    let kubeconfig = dir.join("kubeconfig");
    std::fs::write(
        &kubeconfig,
        format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: eks\ncontexts:\n  - name: eks\n    context: {{ cluster: c, user: u }}\n\
             clusters:\n  - name: c\n    cluster: {{ server: \"https://127.0.0.1:1\" }}\nusers:\n  - name: u\n    user:\n      exec:\n\
             \x20       apiVersion: client.authentication.k8s.io/v1beta1\n        command: {}\n\
             \x20       args: [eks, get-token, --cluster-name, demo]\n\
             \x20       env:\n          - {{ name: AWS_PROFILE, value: dev-admin }}\n",
            aws.display()
        ),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_k9s-rs"))
        .args(["--kubeconfig", kubeconfig.to_str().unwrap(), "--log-file", dir.join("log").to_str().unwrap()])
        .args(["explain", "pod/web", "-n", "shop"])
        .env("XDG_CONFIG_HOME", &dir)
        .env("XDG_STATE_HOME", &dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Token has expired and refresh failed"), "{stderr}");
    assert!(stderr.contains("AWS SSO session expired: run aws sso login --profile dev-admin"), "{stderr}");
    std::fs::remove_dir_all(dir).unwrap();
}
