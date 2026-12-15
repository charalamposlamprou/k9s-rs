//! Temp kubeconfig files only: never `~/.kube/config`.

use super::*;
use crate::cluster::exec::tests::script;

const KUBECONFIG: &str = r#"apiVersion: v1
kind: Config
current-context: kind-local
contexts:
  - name: kind-local
    context: { cluster: kind-local, user: kind-local }
  - name: shop
    context: { cluster: shared, user: shop-admin, namespace: shop }
  - name: billing
    context: { cluster: shared, user: billing-admin }
  - name: odd
    context: { cluster: odd-cluster, user: eks-b }
clusters:
  - name: kind-local
    cluster: { server: "https://127.0.0.1:6443" }
  - name: shared
    cluster: { server: "https://shared.example" }
  - name: odd-cluster
    cluster: { server: "https://odd.example" }
  - name: eks-a
    cluster: { server: "https://a.eks.example" }
  - name: eks-b
    cluster: { server: "https://b.eks.example" }
users:
  - name: kind-local
    user: { token: k }
  - name: shop-admin
    user: { token: s }
  - name: billing-admin
    user: { token: b }
  - name: eks-a
    user: { token: a }
  - name: eks-b
    user: { token: b2 }
"#;

fn kubeconfig() -> Kubeconfig {
    Kubeconfig::from_yaml(KUBECONFIG).unwrap()
}

fn removal(name: &str, context: bool, cluster: Option<&str>, user: Option<&str>, current: bool) -> Removal {
    Removal { name: name.into(), context, cluster: cluster.map(Into::into), user: user.map(Into::into), current }
}

#[test]
fn a_context_takes_its_cluster_and_user_only_when_nothing_else_uses_them() {
    let kc = kubeconfig();
    assert_eq!(
        plan(&kc, "kind-local").unwrap(),
        removal("kind-local", true, Some("kind-local"), Some("kind-local"), true)
    );
    // `shared` is billing's too.
    assert_eq!(plan(&kc, "shop").unwrap(), removal("shop", true, None, Some("shop-admin"), false));
    // `eks-b` is the user of the pair `eks-b` too: it stays.
    assert_eq!(plan(&kc, "odd").unwrap(), removal("odd", true, Some("odd-cluster"), None, false));
    assert_eq!(plan(&kc, "odd").unwrap().lines(), ["context odd", "cluster odd-cluster"]);
}

#[test]
fn a_pair_takes_its_cluster_and_its_user_unless_a_context_uses_it() {
    let kc = kubeconfig();
    let a = plan(&kc, "eks-a").unwrap();
    assert_eq!(a, removal("eks-a", false, Some("eks-a"), Some("eks-a"), false));
    assert_eq!(a.what(), "cluster eks-a, user eks-a");
    // `odd` uses the user `eks-b`.
    assert_eq!(plan(&kc, "eks-b").unwrap(), removal("eks-b", false, Some("eks-b"), None, false));
}

#[test]
fn an_entry_the_file_does_not_have_is_never_listed() {
    let mut kc = kubeconfig();
    kc.clusters.retain(|c| c.name != "kind-local");
    assert_eq!(plan(&kc, "kind-local").unwrap(), removal("kind-local", true, None, Some("kind-local"), true));
    let err = plan(&kc, "nope").unwrap_err();
    assert_eq!(err, "nope is no longer in the kubeconfig: nothing changed");
    // A cluster with no user of its name isn't a pair.
    assert!(plan(&kc, "shared").is_err());
}

#[test]
fn the_commands_are_context_then_cluster_then_user() {
    let r = removal("kind-local", true, Some("c"), Some("u"), false);
    let cmds: Vec<String> = r.commands().iter().map(|(verb, name)| format!("{verb} {name}")).collect();
    assert_eq!(cmds, ["delete-context kind-local", "delete-cluster c", "delete-user u"]);
}

/// A temp dir with the kubeconfig, and a fake `kubectl` first on the PATH
/// it searches: it records its args, `KUBECONFIG`, and the backups that
/// exist when it runs, then edits the file (a comment) and exits `code`
/// for a `delete-<fail>`.
fn setup(name: &str, fail: Option<&str>) -> (PathBuf, PathBuf, Source) {
    let dir = std::env::temp_dir().join(format!("k9srs-kcedit-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let file = dir.join("config");
    std::fs::write(&file, KUBECONFIG).unwrap();
    let fail = fail.map(|f| format!("[ \"$2\" = delete-{f} ] && {{ echo 'error: boom' >&2; echo >&2; exit 1; }}\n"));
    script(
        &bin,
        "kubectl",
        &format!(
            "{{ echo \"$*\"; echo \"KUBECONFIG=$KUBECONFIG\"; ls '{dir}' | grep -c '\\.bak$'; }} >> '{dir}/calls'\n{}\
             [ \"$3\" = --kubeconfig ] && f=\"$4\" || f=\"$KUBECONFIG\"; eval last=\\${{$#}}; \
             echo \"# $2 $last\" >> \"${{f%%:*}}\"",
            fail.unwrap_or_default(),
            dir = dir.display()
        ),
    );
    let source = Source {
        path: Some(file.clone()),
        env: None,
        home: Some(dir.join("no-home")),
        kubectl: "kubectl".into(),
        search_path: Some(std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap()),
        timeout: None,
    };
    (dir, file, source)
}

fn calls(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("calls")).unwrap_or_default().lines().map(str::to_owned).collect()
}

fn backups(dir: &Path) -> Vec<PathBuf> {
    let mut b: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "bak"))
        .collect();
    b.sort();
    b
}

#[test]
fn delete_backs_up_first_then_runs_kubectl_with_the_same_kubeconfig() {
    let (dir, file, source) = setup("ok", None);
    let r = plan(&source.read().unwrap(), "kind-local").unwrap();
    let flash = delete(&source, &r, "20261215-101500").unwrap();
    let backup = dir.join("config.k9s-rs-20261215-101500.bak");
    assert_eq!(
        flash,
        format!("deleted context kind-local, cluster kind-local, user kind-local (backup: {})", backup.display())
    );
    let f = file.display();
    assert_eq!(
        calls(&dir),
        [
            format!("config delete-context --kubeconfig {f} -- kind-local"),
            "KUBECONFIG=".into(),
            "1".into(),
            format!("config delete-cluster --kubeconfig {f} -- kind-local"),
            "KUBECONFIG=".into(),
            "1".into(),
            format!("config delete-user --kubeconfig {f} -- kind-local"),
            "KUBECONFIG=".into(),
            "1".into(),
        ],
        "the backup was there before the first kubectl"
    );
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), KUBECONFIG, "the file as it was");
    assert_eq!(std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
    assert!(std::fs::read_to_string(&file).unwrap().ends_with("# delete-user kind-local\n"), "kubectl edited it");
    // Again in the same second: a backup of its own.
    let r = plan(&source.read().unwrap(), "eks-a").unwrap();
    delete(&source, &r, "20261215-101500").unwrap();
    assert_eq!(backups(&dir).len(), 2);
    assert!(dir.join("config.k9s-rs-20261215-101500-2.bak").exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_kubectl_failure_stops_there_and_says_what_was_done() {
    let (dir, _, source) = setup("fail", Some("cluster"));
    let r = plan(&source.read().unwrap(), "kind-local").unwrap();
    let err = delete(&source, &r, "20261215-101500").unwrap_err();
    let backup = dir.join("config.k9s-rs-20261215-101500.bak");
    assert_eq!(
        err.message,
        format!(
            "kubectl config delete-cluster kind-local: error: boom (done: context kind-local; backup: {})",
            backup.display()
        )
    );
    assert!(err.partial, "the context is gone");
    let ran: Vec<String> = calls(&dir).into_iter().filter(|c| c.starts_with("config")).collect();
    assert_eq!(ran.len(), 2, "nothing after the failure: {ran:?}");
    assert_eq!(backups(&dir).len(), 1);
    std::fs::remove_dir_all(dir).unwrap();
    // The first one failing: nothing changed.
    let (dir, _, source) = setup("fail-first", Some("context"));
    let r = plan(&source.read().unwrap(), "kind-local").unwrap();
    let err = delete(&source, &r, "20261215-101500").unwrap_err();
    assert_eq!(err.message, "kubectl config delete-context kind-local: error: boom");
    assert!(!err.partial);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_kubectl_that_hangs_is_stopped() {
    let (dir, _, mut source) = setup("hang", None);
    let bin = dir.join("bin");
    script(&bin, "kubectl", "sleep 5");
    source.timeout = Some(Duration::from_millis(300));
    let r = plan(&source.read().unwrap(), "eks-a").unwrap();
    let started = Instant::now();
    let err = delete(&source, &r, "s").unwrap_err();
    assert_eq!(err.message, "kubectl config delete-cluster eks-a: timed out after 300 ms");
    assert!(started.elapsed() < Duration::from_secs(3));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_entry_in_two_files_is_refused_as_kubectl_removes_only_the_first() {
    let (dir, file, mut source) = setup("dup", None);
    let other = dir.join("b.yaml");
    std::fs::write(
        &other,
        "apiVersion: v1\nkind: Config\nclusters:\n  - name: eks-a\n    cluster: { server: \"https://other.example\" }\n",
    )
    .unwrap();
    source.path = None;
    source.env = Some(std::env::join_paths([file.clone(), other.clone()]).unwrap());
    let r = plan(&source.read().unwrap(), "eks-a").unwrap();
    let err = delete(&source, &r, "s").unwrap_err();
    assert_eq!(
        err.message,
        format!("eks-a is also in {}: kubectl removes only the first; nothing changed", other.display())
    );
    assert!(calls(&dir).is_empty() && backups(&dir).is_empty());
    // Told before the confirm too.
    assert_eq!(source.check(&r).unwrap_err(), err.message);
    // One file: nothing to check.
    source.env = Some(file.clone().into_os_string());
    assert!(source.check(&r).is_ok());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn without_kubectl_or_with_a_changed_file_nothing_is_done() {
    let (dir, file, mut source) = setup("missing", None);
    let r = plan(&source.read().unwrap(), "kind-local").unwrap();
    source.search_path = Some(dir.join("nowhere").into_os_string());
    assert_eq!(delete(&source, &r, "s").unwrap_err().message, "kubectl not found: nothing changed");
    assert!(backups(&dir).is_empty(), "no backup either");
    // Back on the PATH, but another context uses the cluster now.
    let (dir2, file2, source2) = setup("changed", None);
    let r = plan(&source2.read().unwrap(), "kind-local").unwrap();
    std::fs::write(
        &file2,
        KUBECONFIG.replace("  - name: odd\n", "  - name: also\n    context: { cluster: kind-local }\n  - name: odd\n"),
    )
    .unwrap();
    let err = delete(&source2, &r, "s").unwrap_err().message;
    assert!(err.starts_with("the kubeconfig changed since the confirm") && err.ends_with("nothing changed"), "{err}");
    assert!(calls(&dir2).is_empty() && backups(&dir2).is_empty());
    let _ = file;
    std::fs::remove_dir_all(dir).unwrap();
    std::fs::remove_dir_all(dir2).unwrap();
}

#[test]
fn with_kubeconfig_every_file_is_backed_up_and_passed_on() {
    let (dir, file, mut source) = setup("env", None);
    let other = dir.join("eks.yaml");
    std::fs::write(&other, "apiVersion: v1\nkind: Config\nclusters: []\nusers: []\ncontexts: []\n").unwrap();
    let env = std::env::join_paths([file.clone(), other.clone(), dir.join("missing")]).unwrap();
    source.path = None;
    source.env = Some(env.clone());
    assert_eq!(source.files(), [file.clone(), other.clone()]);
    let r = plan(&source.read().unwrap(), "eks-a").unwrap();
    let flash = delete(&source, &r, "20261215-101500").unwrap();
    let (b1, b2) = (dir.join("config.k9s-rs-20261215-101500.bak"), dir.join("eks.yaml.k9s-rs-20261215-101500.bak"));
    assert!(flash.ends_with(&format!("(backup: {}, {})", b1.display(), b2.display())), "{flash}");
    let calls = calls(&dir);
    assert_eq!(calls[0], "config delete-cluster -- eks-a");
    assert_eq!(calls[1], format!("KUBECONFIG={}", env.to_string_lossy()));
    assert_eq!(calls[2], "2");
    std::fs::remove_dir_all(dir).unwrap();
}

/// The real `kubectl`, if installed, on a temp kubeconfig: the file ends as
/// planned and the backup holds it as it was.
#[test]
fn the_real_kubectl_leaves_the_file_as_planned() {
    let (dir, file, mut source) = setup("real", None);
    source.search_path = None;
    if source.kubectl().is_none() {
        eprintln!("kubectl isn't installed: skipped");
        std::fs::remove_dir_all(dir).unwrap();
        return;
    }
    let r = plan(&source.read().unwrap(), "shop").unwrap();
    let flash = delete(&source, &r, "20261215-101500").unwrap();
    assert!(flash.starts_with("deleted context shop, user shop-admin (backup: "), "{flash}");
    let after = Kubeconfig::read_from(&file).unwrap();
    // kubectl writes them sorted.
    let sorted = |mut v: Vec<String>| {
        v.sort();
        v
    };
    assert_eq!(sorted(after.contexts.iter().map(|c| c.name.clone()).collect()), ["billing", "kind-local", "odd"]);
    assert!(after.clusters.iter().any(|c| c.name == "shared"), "billing still uses it");
    assert!(!after.auth_infos.iter().any(|u| u.name == "shop-admin"));
    assert_eq!(after.current_context.as_deref(), Some("kind-local"));
    // A pair, then the current context.
    delete(&source, &plan(&source.read().unwrap(), "eks-a").unwrap(), "20261215-101501").unwrap();
    delete(&source, &plan(&source.read().unwrap(), "kind-local").unwrap(), "20261215-101502").unwrap();
    let after = Kubeconfig::read_from(&file).unwrap();
    let clusters = sorted(after.clusters.iter().map(|c| c.name.clone()).collect());
    let users = sorted(after.auth_infos.iter().map(|u| u.name.clone()).collect());
    assert_eq!(clusters, ["eks-b", "odd-cluster", "shared"]);
    assert_eq!(users, ["billing-admin", "eks-b"]);
    let contexts = sorted(after.contexts.iter().map(|c| c.name.clone()).collect());
    assert_eq!(contexts, ["billing", "odd"]);
    let backup = dir.join("config.k9s-rs-20261215-101500.bak");
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), KUBECONFIG);
    assert_eq!(std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A temp HOME with `files` (name, YAML), for the real kubectl.
fn real(name: &str, files: &[(&str, &str)]) -> Option<(PathBuf, Vec<PathBuf>, Source)> {
    let dir = std::env::temp_dir().join(format!("k9srs-kcreal-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let paths: Vec<PathBuf> = files
        .iter()
        .map(|(n, y)| {
            let p = dir.join(n);
            std::fs::write(&p, y).unwrap();
            p
        })
        .collect();
    let source = Source {
        path: None,
        env: Some(std::env::join_paths(&paths).unwrap()),
        home: Some(dir.join("home")),
        kubectl: "kubectl".into(),
        search_path: None,
        timeout: None,
    };
    if source.kubectl().is_none() {
        eprintln!("kubectl isn't installed: skipped");
        std::fs::remove_dir_all(dir).unwrap();
        return None;
    }
    Some((dir, paths, source))
}

/// The real kubectl with `KUBECONFIG=a:b`: an entry in both is refused
/// (kubectl would remove a's and leave b's in its place); one in b alone
/// (`other`: a YAML 1.1 `y` is a boolean to kubectl)
/// is removed from b, a untouched.
#[test]
fn the_real_kubectl_across_two_files() {
    let a = "apiVersion: v1\nkind: Config\ncurrent-context: x\ncontexts:\n  - name: x\n    context: { cluster: c, user: u }\n\
             clusters:\n  - name: c\n    cluster: { server: \"https://a.example\" }\nusers:\n  - name: u\n    user: { token: a }\n";
    let b = "apiVersion: v1\nkind: Config\ncontexts:\n  - name: other\n    context: { cluster: d, user: v }\n\
             clusters:\n  - name: c\n    cluster: { server: \"https://b.example\" }\n  - name: d\n    cluster: { server: \"https://d.example\" }\n\
             users:\n  - name: v\n    user: { token: b }\n";
    let Some((dir, paths, source)) = real("two", &[("a.yaml", a), ("b.yaml", b)]) else { return };
    let r = plan(&source.read().unwrap(), "x").unwrap();
    assert_eq!(r.cluster.as_deref(), Some("c"));
    let err = delete(&source, &r, "20261215-101500").unwrap_err();
    assert_eq!(
        err.message,
        format!("c is also in {}: kubectl removes only the first; nothing changed", paths[1].display())
    );
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), a);
    assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), b);
    let r = plan(&source.read().unwrap(), "other").unwrap();
    let done = delete(&source, &r, "20261215-101500").unwrap();
    assert!(done.starts_with("deleted context other, cluster d, user v (backup: "), "{done}");
    assert!(
        dir.join("a.yaml.k9s-rs-20261215-101500.bak").exists()
            && dir.join("b.yaml.k9s-rs-20261215-101500.bak").exists()
    );
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), a, "a untouched");
    let b_now = Kubeconfig::read_from(&paths[1]).unwrap();
    assert!(b_now.contexts.is_empty() && b_now.auth_infos.is_empty(), "{b_now:?}");
    assert_eq!(b_now.clusters.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["c"]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// Names that look like options are names: `kubectl config delete-context
/// -h` would print its help, exit 0 and change nothing.
#[test]
fn the_real_kubectl_with_a_name_like_an_option() {
    let y = "apiVersion: v1\nkind: Config\ncontexts:\n  - name: \"-weird\"\n    context: { cluster: \"-weird-c\", user: \"-h\" }\n\
             \x20 - name: keep\n    context: { cluster: k, user: k }\n\
             clusters:\n  - name: \"-weird-c\"\n    cluster: { server: \"https://w.example\" }\n  - name: k\n    cluster: { server: \"https://k.example\" }\n\
             users:\n  - name: \"-h\"\n    user: { token: w }\n  - name: k\n    user: { token: k }\n";
    let Some((dir, paths, mut source)) = real("weird", &[("config", y)]) else { return };
    source.env = None;
    source.path = Some(paths[0].clone());
    let r = plan(&source.read().unwrap(), "-weird").unwrap();
    assert_eq!(r.what(), "context -weird, cluster -weird-c, user -h");
    delete(&source, &r, "20261215-101500").unwrap();
    let after = Kubeconfig::read_from(&paths[0]).unwrap();
    assert_eq!(after.contexts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["keep"]);
    assert_eq!(after.clusters.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["k"]);
    assert_eq!(after.auth_infos.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["k"]);
    std::fs::remove_dir_all(dir).unwrap();
}
