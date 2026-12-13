use serde_json::{Value, json};

use super::*;

fn pvc(phase: &str, modes: &[&str]) -> PersistentVolumeClaim {
    serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": {"name": "data", "namespace": "shop"},
        "spec": {"accessModes": modes},
        "status": {"phase": phase},
    }))
    .unwrap()
}

fn pod(name: &str, claim: &str, node: &str, phase: &str) -> Pod {
    serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop"},
        "spec": {"nodeName": node, "volumes": [{"name": "v", "persistentVolumeClaim": {"claimName": claim}}]},
        "status": {"phase": phase},
    }))
    .unwrap()
}

#[test]
fn an_unbound_claim_is_refused() {
    assert_eq!(placement(&pvc("Pending", &["ReadWriteOnce"]), &[]), Err("data is Pending, nothing to browse".into()));
    assert_eq!(placement(&pvc("Lost", &["ReadWriteOnce"]), &[]), Err("data is Lost, nothing to browse".into()));
}

#[test]
fn a_read_write_once_pod_claim_in_use_is_refused_with_the_pod() {
    let pods = [pod("web-0", "data", "n1", "Running")];
    assert_eq!(
        placement(&pvc("Bound", &["ReadWriteOncePod"]), &pods),
        Err("data is ReadWriteOncePod and in use by pod web-0".into())
    );
}

#[test]
fn a_read_write_once_pod_claim_not_in_use_is_free() {
    assert_eq!(placement(&pvc("Bound", &["ReadWriteOncePod"]), &[]), Ok(Placement::Any));
}

#[test]
fn a_read_write_once_claim_in_use_follows_the_pod_to_its_node() {
    let pods = [pod("other", "else", "n9", "Running"), pod("web-0", "data", "n1", "Running")];
    assert_eq!(placement(&pvc("Bound", &["ReadWriteOnce"]), &pods), Ok(Placement::Node("n1".into())));
}

#[test]
fn a_read_write_once_claim_follows_a_scheduled_user_past_an_unscheduled_one() {
    let mut pending = pod("web-1", "data", "", "Pending");
    pending.spec.as_mut().unwrap().node_name = None;
    let pods = [pending, pod("web-0", "data", "n1", "Running")];
    assert_eq!(placement(&pvc("Bound", &["ReadWriteOnce"]), &pods), Ok(Placement::Node("n1".into())));
}

#[test]
fn a_read_write_once_claim_not_in_use_runs_anywhere() {
    let pods = [pod("other", "else", "n9", "Running")];
    assert_eq!(placement(&pvc("Bound", &["ReadWriteOnce"]), &pods), Ok(Placement::Any));
}

#[test]
fn a_shared_claim_in_use_runs_anywhere() {
    let pods = [pod("web-0", "data", "n1", "Running")];
    for modes in [&["ReadWriteMany"][..], &["ReadOnlyMany"], &["ReadWriteOnce", "ReadOnlyMany"]] {
        assert_eq!(placement(&pvc("Bound", modes), &pods), Ok(Placement::Any), "{modes:?}");
    }
}

#[test]
fn finished_pods_do_not_hold_the_claim() {
    let pods = [pod("job-1", "data", "n1", "Succeeded"), pod("job-2", "data", "n2", "Failed")];
    assert_eq!(placement(&pvc("Bound", &["ReadWriteOnce"]), &pods), Ok(Placement::Any));
    assert_eq!(placement(&pvc("Bound", &["ReadWriteOncePod"]), &pods), Ok(Placement::Any));
}

#[test]
fn a_pod_of_another_namespace_does_not_hold_the_claim() {
    let mut other = pod("web-0", "data", "n1", "Running");
    other.metadata.namespace = Some("elsewhere".into());
    assert_eq!(placement(&pvc("Bound", &["ReadWriteOnce"]), &[other]), Ok(Placement::Any));
}

fn spec(pvc: &str, root: bool, placement: Placement) -> HelperSpec {
    HelperSpec {
        namespace: "shop".into(),
        pvc: pvc.into(),
        image: "busybox:1.36".into(),
        root,
        placement,
        name: helper_name(pvc, "ab3x9"),
    }
}

fn manifest(s: &HelperSpec) -> Value {
    serde_json::to_value(helper_pod(s)).unwrap()
}

#[test]
fn the_shell_command_is_fixed() {
    assert_eq!(SHELL, "cd /data && df -h . && exec sh");
}

#[test]
fn the_pod_is_what_the_constraints_say() {
    let m = manifest(&spec("data", false, Placement::Any));
    assert_eq!(m["metadata"]["name"], "k9s-rs-browse-data-ab3x9");
    assert_eq!(m["metadata"]["namespace"], "shop");
    assert_eq!(m["metadata"]["labels"], json!({"app.kubernetes.io/managed-by": "k9s-rs", "k9s-rs.io/browse": "data"}));
    let s = &m["spec"];
    assert_eq!(s["restartPolicy"], "Never");
    assert_eq!(s["activeDeadlineSeconds"], 3600);
    // `sleep` ignores SIGTERM: a delete shouldn't wait out the default 30 s.
    assert_eq!(s["terminationGracePeriodSeconds"], 1);
    assert_eq!(s["automountServiceAccountToken"], false);
    assert!(s.get("nodeName").is_none());
    assert!(s.get("securityContext").is_none(), "no pod-level context, so no fsGroup");
    assert!(!m.to_string().contains("fsGroup"));
    // Read-only at both the volume and the mount.
    assert_eq!(
        s["volumes"],
        json!([{"name": "data", "persistentVolumeClaim": {"claimName": "data", "readOnly": true}}])
    );
    let c = &s["containers"][0];
    assert_eq!(s["containers"].as_array().unwrap().len(), 1);
    assert_eq!(c["name"], "browse");
    assert_eq!(c["image"], "busybox:1.36");
    assert_eq!(c["command"], json!(["sleep", "3600"]));
    assert_eq!(c["stdin"], true);
    assert_eq!(c["tty"], true);
    assert_eq!(c["volumeMounts"], json!([{"name": "data", "mountPath": "/data", "readOnly": true}]));
    assert_eq!(c["resources"], json!({"requests": {"cpu": "10m", "memory": "16Mi"}, "limits": {"memory": "64Mi"}}));
    assert_eq!(
        c["securityContext"],
        json!({
            "runAsNonRoot": true, "runAsUser": 65534, "runAsGroup": 65534,
            "allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]},
            "seccompProfile": {"type": "RuntimeDefault"}, "readOnlyRootFilesystem": true,
        })
    );
}

#[test]
fn root_mode_runs_as_uid_zero_and_keeps_the_rest() {
    let m = manifest(&spec("data", true, Placement::Any));
    let sc = &m["spec"]["containers"][0]["securityContext"];
    assert_eq!(sc["runAsUser"], 0);
    assert!(sc.get("runAsNonRoot").is_none());
    assert_eq!(sc["runAsGroup"], 65534);
    assert_eq!(sc["allowPrivilegeEscalation"], false);
    assert_eq!(sc["capabilities"], json!({"drop": ["ALL"]}));
    assert_eq!(sc["seccompProfile"], json!({"type": "RuntimeDefault"}));
    assert_eq!(sc["readOnlyRootFilesystem"], true);
    assert_eq!(m["spec"]["volumes"][0]["persistentVolumeClaim"]["readOnly"], true);
}

#[test]
fn a_node_placement_pins_the_pod_to_it() {
    let m = manifest(&spec("data", false, Placement::Node("ip-10-0-1-5".into())));
    assert_eq!(m["spec"]["nodeName"], "ip-10-0-1-5");
}

#[test]
fn a_63_character_claim_still_gives_a_valid_name_and_label() {
    let long = format!("{}z", "a".repeat(61) + "-"); // 63 chars, ends in z
    assert_eq!(long.len(), 63);
    let m = manifest(&spec(&long, false, Placement::Any));
    let name = m["metadata"]["name"].as_str().unwrap();
    let label = m["metadata"]["labels"]["k9s-rs.io/browse"].as_str().unwrap();
    assert!(name.len() <= 63, "{name}");
    assert!(name.starts_with("k9s-rs-browse-aaaa") && name.ends_with("-ab3x9"));
    assert_eq!(label, long);
    // The claim itself is referenced whole.
    assert_eq!(m["spec"]["volumes"][0]["persistentVolumeClaim"]["claimName"], long.as_str());
}

#[test]
fn a_cut_never_ends_the_name_or_label_on_a_separator() {
    // Cut falls right after a '-' (43 chars of room): 42 a's, '-', then more.
    let pvc = format!("{}-{}", "a".repeat(42), "b".repeat(20));
    let name = helper_name(&pvc, "ab3x9");
    assert_eq!(name, format!("k9s-rs-browse-{}-ab3x9", "a".repeat(42)));
    let m = manifest(&spec(&format!("{}-", "a".repeat(62)), false, Placement::Any));
    let label = m["metadata"]["labels"]["k9s-rs.io/browse"].as_str().unwrap();
    assert_eq!(label, "a".repeat(62));
}

#[test]
fn the_pod_takes_the_name_it_is_given() {
    let mut s = spec("data", false, Placement::Any);
    s.name = "k9s-rs-browse-data-zzzzz".into();
    assert_eq!(manifest(&s)["metadata"]["name"], "k9s-rs-browse-data-zzzzz");
}
