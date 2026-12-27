//! The kubeconfig's contexts, and taking one out of it: the only thing
//! k9s-rs ever writes there, and only what was shown and confirmed.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use kube::config::{Context, Kubeconfig, NamedContext};
use model::feed::{ListedContext, Removal};
use yaml_serde::Value;

/// The kubeconfig at `path`, else as kubectl finds it (`$KUBECONFIG`, then
/// `~/.kube/config`), its pairs given a context of their own in memory.
pub fn read(path: Option<&Path>) -> Result<Kubeconfig> {
    let mut config = read_plain(path)?;
    for name in pairs(&config) {
        let context =
            Context { cluster: name.clone(), user: Some(name.clone()), ..Context::default() };
        config.contexts.push(NamedContext {
            name,
            context: Some(context),
            ..NamedContext::default()
        });
    }
    Ok(config)
}

/// The same with the contexts it has only, as other programs see it.
pub fn read_plain(path: Option<&Path>) -> Result<Kubeconfig> {
    match path {
        Some(path) => {
            Kubeconfig::read_from(path).with_context(|| format!("reading {}", path.display()))
        }
        None => Kubeconfig::read().context("reading kubeconfig"),
    }
}

/// Clusters no context uses that have a user of the same name, as `aws eks
/// update-kubeconfig` names both: they connect like a context.
fn pairs(config: &Kubeconfig) -> Vec<String> {
    let used = |cluster: &str| {
        config
            .contexts
            .iter()
            .any(|c| c.name == cluster || c.context.as_ref().is_some_and(|c| c.cluster == cluster))
    };
    let user = |name: &str| config.auth_infos.iter().any(|u| u.name == name);
    let clusters = config.clusters.iter().map(|c| c.name.clone());
    clusters.filter(|c| !used(c) && user(c)).collect()
}

pub fn list(path: Option<&Path>) -> Result<Vec<ListedContext>> {
    Ok(listed(&Files::read(path)?))
}

fn listed(files: &Files) -> Vec<ListedContext> {
    let contexts = files.contexts();
    let users = files.names("users");
    let used = |cluster: &String| contexts.iter().any(|c| c.0 == *cluster || c.1 == *cluster);
    let clusters = files.names("clusters");
    let pairs = clusters.iter().filter(|c| !used(c) && users.contains(c));
    let pairs = pairs.map(|c| ListedContext { name: c.clone(), pair: true });
    let own = contexts.iter().map(|c| ListedContext { name: c.0.clone(), pair: false });
    own.chain(pairs).collect()
}

/// What goes with the context `name`: its cluster and its user too, unless
/// something else uses them.
pub fn removal(path: Option<&Path>, name: &str) -> Result<Removal> {
    plan(&Files::read(path)?, name)
}

fn plan(files: &Files, name: &str) -> Result<Removal> {
    let contexts = files.contexts();
    let others = || contexts.iter().filter(|c| c.0 != name);
    let pair_uses =
        |user: &str| listed(files).iter().any(|c| c.pair && c.name == user && user != name);
    let exists = |list: &str, name: &String| files.names(list).contains(name);
    let removal = if let Some((_, cluster, user)) = contexts.iter().find(|c| c.0 == name) {
        let cluster =
            Some(cluster.clone()).filter(|c| exists("clusters", c) && !others().any(|o| o.1 == *c));
        let user = Some(user.clone())
            .filter(|u| exists("users", u) && !others().any(|o| o.2 == *u) && !pair_uses(u));
        Removal { context: Some(name.into()), cluster, user }
    } else if listed(files).iter().any(|c| c.pair && c.name == name) {
        let user = Some(name.to_string()).filter(|u| !contexts.iter().any(|c| c.2 == *u));
        Removal { context: None, cluster: Some(name.into()), user }
    } else {
        bail!("{name} is not in the kubeconfig any more");
    };
    // Taking the first of two out would let the other take its place.
    for (list, entry) in entries(&removal) {
        let mut holding = files.0.iter().filter(|f| f.names(list).contains(entry));
        if let (Some(_), Some(second)) = (holding.next(), holding.next()) {
            bail!("{entry} is also in {}: nothing changed", second.path.display());
        }
    }
    Ok(removal)
}

fn entries(removal: &Removal) -> impl Iterator<Item = (&'static str, &String)> {
    let lists =
        [("contexts", &removal.context), ("clusters", &removal.cluster), ("users", &removal.user)];
    lists.into_iter().filter_map(|(list, name)| Some((list, name.as_ref()?)))
}

/// Takes `shown` out, if that is still what goes with `name`. Every file it
/// changes is copied next to itself first; returns the copies.
pub fn remove(path: Option<&Path>, name: &str, shown: &Removal) -> Result<Vec<PathBuf>> {
    let paths = Files::paths(path);
    let _locks = paths.iter().map(|p| Lock::take(p)).collect::<Result<Vec<_>>>()?;
    let files = Files::read(path)?;
    ensure!(plan(&files, name)? == *shown, "the kubeconfig changed meanwhile: nothing changed");
    let mut changes = Vec::new();
    for file in &files.0 {
        let mut value = file.value.clone();
        for (list, entry) in entries(shown) {
            if let Some(all) = value.get_mut(list).and_then(Value::as_sequence_mut) {
                all.retain(|e| name_of(e) != Some(entry));
            }
        }
        if value != file.value {
            let text = written(&value)?;
            // What is written reads back as what was meant.
            ensure!(yaml_serde::from_str::<Value>(&text)? == value, "nothing changed");
            changes.push((&file.path, &file.text, text));
        }
    }
    // Every copy before any change.
    let stamp = k8s_openapi::jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S").to_string();
    let mut copies = Vec::new();
    for (path, before, _) in &changes {
        let mut name = path.as_os_str().to_owned();
        name.push(format!(".k9s-rs-{stamp}.bak"));
        let copy = PathBuf::from(name);
        write_new(&copy, before, 0o600)
            .with_context(|| format!("copying to {}", copy.display()))?;
        copies.push(copy);
    }
    for (i, (path, _, text)) in changes.iter().enumerate() {
        replace(path, text).with_context(|| {
            let done = if i == 0 { "nothing changed" } else { "part of it is done" };
            format!("writing {} ({done}; copy: {})", path.display(), copies[i].display())
        })?;
    }
    Ok(copies)
}

/// `value` as YAML that kubectl reads the same: it reads YAML 1.1, where a
/// bare `yes` is a boolean and `1_000` a number, so such strings are quoted.
fn written(value: &Value) -> Result<String> {
    let mut quoted = Vec::new();
    let mut text = yaml_serde::to_string(&with_stand_ins(value, &mut quoted))?;
    for (i, string) in quoted.iter().enumerate() {
        text = text.replace(&stand_in(i), &serde_json::to_string(string)?);
    }
    Ok(text)
}

fn stand_in(i: usize) -> String {
    format!("k9s-rs-quoted-{i}-")
}

/// What kubectl reads as a boolean: a bare `yes` there isn't a string, and is
/// an error to it once quoted.
const BOOLEANS: [&str; 4] =
    ["insecure-skip-tls-verify", "disable-compression", "provideClusterInfo", "colors"];

/// `value` with a stand-in for each string to quote.
fn with_stand_ins(value: &Value, quoted: &mut Vec<String>) -> Value {
    match value {
        Value::String(s) if ambiguous(s) => {
            quoted.push(s.clone());
            Value::String(stand_in(quoted.len() - 1))
        }
        Value::Sequence(all) => {
            Value::Sequence(all.iter().map(|v| with_stand_ins(v, quoted)).collect())
        }
        Value::Mapping(all) => {
            let mut entry = |(k, v): (&Value, &Value)| {
                let bare = k.as_str().is_some_and(|k| BOOLEANS.contains(&k));
                let v = if bare { v.clone() } else { with_stand_ins(v, quoted) };
                (with_stand_ins(k, quoted), v)
            };
            Value::Mapping(all.iter().map(&mut entry).collect())
        }
        other => other.clone(),
    }
}

/// Whether YAML 1.1 may read `s` as something else; more are quoted than
/// need it, which changes nothing.
fn ambiguous(s: &str) -> bool {
    let words = ["y", "n", "yes", "no", "on", "off", "true", "false", "null", "~", "=", "<<"];
    s.starts_with(|c: char| c.is_ascii_digit() || "+-.".contains(c))
        || words.iter().any(|w| s.eq_ignore_ascii_case(w))
}

/// Over the file in one step, with its permissions; a link stays one.
fn replace(path: &Path, text: &str) -> Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let path = fs::canonicalize(path)?;
    let mode = fs::metadata(&path)?.permissions().mode() & 0o777;
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".k9s-rs-{}.tmp", std::process::id()));
    let new = PathBuf::from(name);
    let written = write_new(&new, text, mode).and_then(|()| Ok(fs::rename(&new, &path)?));
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

fn write_new(path: &Path, text: &str, mode: u32) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

/// The lock kubectl takes while it writes a kubeconfig.
struct Lock(PathBuf);

impl Lock {
    fn take(path: &Path) -> Result<Lock> {
        let mut name = path.as_os_str().to_owned();
        name.push(".lock");
        let lock = PathBuf::from(name);
        write_new(&lock, "", 0o600)
            .with_context(|| format!("{} is in the way: nothing changed", lock.display()))?;
        Ok(Lock(lock))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The kubeconfig's files as they are, with all they hold.
struct Files(Vec<File>);

struct File {
    path: PathBuf,
    text: String,
    value: Value,
}

impl File {
    fn list(&self, list: &str) -> impl Iterator<Item = &Value> {
        self.value.get(list).and_then(Value::as_sequence).into_iter().flatten()
    }

    fn names(&self, list: &str) -> Vec<String> {
        self.list(list).filter_map(|e| name_of(e).map(String::from)).collect()
    }
}

fn name_of(entry: &Value) -> Option<&str> {
    entry.get("name")?.as_str()
}

impl Files {
    /// Those there are: kubectl skips one that is missing.
    fn paths(path: Option<&Path>) -> Vec<PathBuf> {
        if let Some(path) = path {
            return vec![path.to_path_buf()];
        }
        let all: Vec<PathBuf> = match std::env::var_os("KUBECONFIG").filter(|v| !v.is_empty()) {
            Some(paths) => std::env::split_paths(&paths).collect(),
            None => std::env::home_dir().map(|h| h.join(".kube/config")).into_iter().collect(),
        };
        let mut files: Vec<PathBuf> = Vec::new();
        for path in all {
            if path.is_file() && !files.contains(&path) {
                files.push(path);
            }
        }
        files
    }

    fn read(path: Option<&Path>) -> Result<Files> {
        let read = |path: PathBuf| -> Result<File> {
            let text =
                fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
            let value: Value = yaml_serde::from_str(&text)
                .map_err(|_| anyhow!("{} is not a kubeconfig", path.display()))?;
            Ok(File { path, text, value })
        };
        Ok(Files(Self::paths(path).into_iter().map(read).collect::<Result<_>>()?))
    }

    /// The names in every file's `list`, each once.
    fn names(&self, list: &str) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        for name in self.0.iter().flat_map(|f| f.names(list)) {
            if !names.contains(&name) {
                names.push(name);
            }
        }
        names
    }

    /// Name, cluster and user; the first of a name counts, as for kubectl.
    fn contexts(&self) -> Vec<(String, String, String)> {
        let mut contexts: Vec<(String, String, String)> = Vec::new();
        for entry in self.0.iter().flat_map(|f| f.list("contexts")) {
            let of = |key: &str| {
                let value = entry.get("context").and_then(|c| c.get(key)).and_then(Value::as_str);
                value.unwrap_or_default().to_string()
            };
            if let Some(name) = name_of(entry)
                && !contexts.iter().any(|c| c.0 == name)
            {
                contexts.push((name.to_string(), of("cluster"), of("user")));
            }
        }
        contexts
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    /// Two contexts that share a user, one alone, a pair, and what k9s-rs
    /// doesn't know.
    const CONFIG: &str = "\
apiVersion: v1
kind: Config
current-context: dev
preferences: {colors: true}
clusters:
- {name: dev, cluster: {server: 'https://dev', certificate-authority-data: QUFB}}
- {name: test, cluster: {server: 'https://test', x-new-field: 'yes'}}
- {name: alone, cluster: {server: 'https://alone'}}
- {name: 'arn:aws:eks:eu-west-1:1:cluster/shop', cluster: {server: 'https://eks'}}
- {name: no-user, cluster: {server: 'https://no'}}
contexts:
- {name: dev, context: {cluster: dev, user: me, namespace: shop}}
- {name: test, context: {cluster: test, user: me}}
- {name: single, context: {cluster: alone, user: alone}}
users:
- {name: me, user: {token: '0123'}}
- {name: alone, user: {client-key-data: QkJC}}
- {name: 'arn:aws:eks:eu-west-1:1:cluster/shop', user: {exec: {command: aws, args: [eks, get-token], env: null}}}
extensions:
- {name: other-tool, extension: {keep: 007}}
";
    const EKS: &str = "arn:aws:eks:eu-west-1:1:cluster/shop";

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("k9s-rs-kc-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }

        fn file(&self, name: &str, text: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, text).unwrap();
            path
        }

        fn names(&self) -> Vec<String> {
            let all = fs::read_dir(&self.0).unwrap();
            let mut names: Vec<String> =
                all.map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn some(s: &str) -> Option<String> {
        Some(s.into())
    }

    #[test]
    fn a_cluster_with_a_user_of_its_name_is_listed_and_connects() {
        let dir = Dir::new("pairs");
        let path = dir.file("config", CONFIG);
        let all = list(Some(&path)).unwrap();
        let names: Vec<_> = all.iter().map(|c| (c.name.as_str(), c.pair)).collect();
        assert_eq!(names, [("dev", false), ("test", false), ("single", false), (EKS, true)]);
        let config = read(Some(&path)).unwrap();
        let made = config.contexts.last().unwrap();
        assert_eq!(made.name, EKS);
        assert_eq!(made.context.as_ref().unwrap().user.as_deref(), Some(EKS));
        assert_eq!(fs::read_to_string(&path).unwrap(), CONFIG, "in memory only");
    }

    #[test]
    fn what_others_use_stays() {
        let dir = Dir::new("plan");
        let path = dir.file("config", CONFIG);
        let of = |name: &str| removal(Some(&path), name);
        let dev = Removal { context: some("dev"), cluster: some("dev"), user: None };
        assert_eq!(of("dev").unwrap(), dev, "test uses the same user");
        let single =
            Removal { context: some("single"), cluster: some("alone"), user: some("alone") };
        assert_eq!(of("single").unwrap(), single);
        assert_eq!(
            of(EKS).unwrap(),
            Removal { context: None, cluster: some(EKS), user: some(EKS) }
        );
        assert!(of("no-user").is_err() && of("gone").is_err());
        // A context that borrows the pair's user.
        let more = CONFIG.replace("user: me}}", &format!("user: '{EKS}'}}}}"));
        let path = dir.file("config2", &more);
        assert_eq!(removal(Some(&path), EKS).unwrap().user, None);
        assert_eq!(removal(Some(&path), "test").unwrap().user, None, "the pair uses it");
    }

    #[test]
    fn only_what_was_shown_goes_and_a_copy_is_left() {
        let dir = Dir::new("remove");
        let path = dir.file("config", CONFIG);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let shown = removal(Some(&path), "single").unwrap();
        let copies = remove(Some(&path), "single", &shown).unwrap();
        assert_eq!(copies.len(), 1);
        assert_eq!(fs::read_to_string(&copies[0]).unwrap(), CONFIG);
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&copies[0]), mode(&path)), (0o600, 0o640));
        assert_eq!(dir.names().len(), 2, "no lock or half a file left: {:?}", dir.names());

        let value = |text: &str| yaml_serde::from_str::<Value>(text).unwrap();
        let mut want = value(CONFIG);
        for (list, name) in [("contexts", "single"), ("clusters", "alone"), ("users", "alone")] {
            let all = want.get_mut(list).unwrap().as_sequence_mut().unwrap();
            all.retain(|e| name_of(e) != Some(name));
        }
        assert_eq!(value(&fs::read_to_string(&path).unwrap()), want, "all the rest is there");
        assert_eq!(list(Some(&path)).unwrap().len(), 3);
    }

    /// kubectl reads YAML 1.1, where these are no strings unless quoted.
    #[test]
    fn kubectl_reads_what_is_left() {
        let words = [
            "yes",
            "No",
            "ON",
            "off",
            "y",
            "N",
            "true",
            "null",
            "~",
            "1_000",
            "0x1f",
            "012",
            "1e3",
            ".5",
            "+1",
            "-",
            "=",
            "<<",
            "2026-12-27",
            "1:30",
            "",
            "a: b",
            "two\nlines",
            "é",
        ];
        let env: Vec<_> =
            words.iter().map(|w| serde_json::json!({"name": "V", "value": w})).collect();
        let user = serde_json::json!({"name": "odd", "user": {"token": "yes", "exec": {
            "apiVersion": "client.authentication.k8s.io/v1", "command": "aws", "env": env,
            "interactiveMode": "Never"}}});
        let dir = Dir::new("kubectl");
        let path = dir.file("config", &CONFIG.replace("users:\n", &format!("users:\n- {user}\n")));
        let shown = removal(Some(&path), "single").unwrap();
        remove(Some(&path), "single", &shown).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("token: \"yes\"\n") && text.contains("value: \"1_000\"\n"), "{text}");
        assert!(text.contains("command: aws\n"), "the others stay bare: {text}");

        let mut kubectl = std::process::Command::new("kubectl");
        kubectl.args(["config", "view", "--raw", "-o", "json", "--kubeconfig"]).arg(&path);
        // Not everywhere.
        let Ok(out) = kubectl.output() else { return };
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let seen: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let users = seen["users"].as_array().unwrap();
        let odd = &users.iter().find(|u| u["name"] == "odd").unwrap()["user"];
        assert_eq!(odd["token"], "yes");
        let values: Vec<_> =
            odd["exec"]["env"].as_array().unwrap().iter().map(|e| e["value"].clone()).collect();
        assert_eq!(values, words);
    }

    /// Where kubectl wants a boolean, a quoted one is an error to it.
    #[test]
    fn a_bare_yes_where_a_boolean_goes_stays_bare() {
        let dir = Dir::new("bare");
        let odd = "clusters:\n- name: odd\n  cluster:\n    server: https://odd\n    insecure-skip-tls-verify: yes\n    disable-compression: On\n";
        let path = dir.file("config", &CONFIG.replace("clusters:\n", odd));
        let shown = removal(Some(&path), "single").unwrap();
        remove(Some(&path), "single", &shown).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("insecure-skip-tls-verify: yes\n"), "{text}");
        assert!(text.contains("disable-compression: On\n"), "{text}");
    }

    #[test]
    fn nothing_changes_when_it_is_not_what_was_shown_or_is_locked() {
        let dir = Dir::new("refuse");
        let path = dir.file("config", CONFIG);
        let shown = removal(Some(&path), "single").unwrap();
        // Another context uses the cluster by now.
        let more = CONFIG.replace(
            "contexts:\n",
            "contexts:\n- {name: late, context: {cluster: alone, user: me}}\n",
        );
        fs::write(&path, &more).unwrap();
        let e = remove(Some(&path), "single", &shown).unwrap_err();
        assert!(format!("{e:#}").contains("changed meanwhile"), "{e:#}");
        assert_eq!(fs::read_to_string(&path).unwrap(), more);
        assert_eq!(dir.names(), ["config"]);

        let lock = dir.file("config.lock", "");
        let shown = removal(Some(&path), "single").unwrap();
        let e = remove(Some(&path), "single", &shown).unwrap_err();
        assert!(format!("{e:#}").contains("config.lock is in the way"), "{e:#}");
        assert_eq!(fs::read_to_string(&path).unwrap(), more);
        assert!(lock.exists(), "another's lock stays");
    }

    #[test]
    fn a_link_stays_a_link() {
        let dir = Dir::new("link");
        let real = dir.file("real", CONFIG);
        let link = dir.0.join("config");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let shown = removal(Some(&link), "test").unwrap();
        remove(Some(&link), "test", &shown).unwrap();
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert!(!fs::read_to_string(&real).unwrap().contains("https://test"));
    }

    #[test]
    fn an_entry_in_two_files_is_left_alone() {
        let dir = Dir::new("two");
        let read = |name: &str, text: &str| File {
            path: dir.file(name, text),
            text: text.into(),
            value: yaml_serde::from_str(text).unwrap(),
        };
        let second = "clusters:\n- {name: alone, cluster: {server: 'https://other'}}\n";
        let files = Files(vec![read("a", CONFIG), read("b", second)]);
        let e = plan(&files, "single").unwrap_err().to_string();
        assert!(e.contains("alone is also in") && e.contains("/b"), "{e}");
        assert!(plan(&files, "test").is_ok(), "the others can go");
    }
}
