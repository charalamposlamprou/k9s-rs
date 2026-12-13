//! The PVC browser's helper pod: where it runs, and what it is.

use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use serde_json::json;

/// What the shell in the helper pod runs: show the volume's size, then stay.
pub const SHELL: &str = "cd /data && df -h . && exec sh";

/// Where the helper pod has to run for the volume to attach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placement {
    /// Anywhere; nothing holds the volume to one node.
    Any,
    /// On this node, where a pod already has a single-node volume attached.
    Node(String),
}

/// Where a helper pod for `pvc` can run, given the pods of its namespace;
/// `Err` is the reason there is nothing to browse.
pub fn placement(pvc: &PersistentVolumeClaim, pods: &[Pod]) -> Result<Placement, String> {
    let name = pvc.metadata.name.as_deref().unwrap_or_default();
    let phase = pvc.status.as_ref().and_then(|s| s.phase.as_deref()).unwrap_or("Unknown");
    if phase != "Bound" {
        return Err(format!("{name} is {phase}, nothing to browse"));
    }
    let modes: Vec<&str> = pvc
        .spec
        .as_ref()
        .and_then(|s| s.access_modes.as_ref())
        .map_or(vec![], |m| m.iter().map(String::as_str).collect());
    let has = |m: &str| modes.contains(&m);
    let user = pods.iter().find(|p| uses(p, pvc));
    match user {
        Some(p) if has("ReadWriteOncePod") => Err(format!(
            "{name} is ReadWriteOncePod and in use by pod {}",
            p.metadata.name.as_deref().unwrap_or_default()
        )),
        // Shared modes let any node mount it; a lone ReadWriteOnce claim is
        // held by the node of a scheduled pod using it (an unscheduled one
        // holds no node yet, so it must not hide one that does).
        Some(_) if has("ReadWriteOnce") && !has("ReadWriteMany") && !has("ReadOnlyMany") => Ok(pods
            .iter()
            .filter(|p| uses(p, pvc))
            .find_map(|p| p.spec.as_ref().and_then(|s| s.node_name.clone()))
            .map_or(Placement::Any, Placement::Node)),
        _ => Ok(Placement::Any),
    }
}

/// Whether `pod` mounts `pvc` and hasn't finished (a finished pod holds nothing).
fn uses(pod: &Pod, pvc: &PersistentVolumeClaim) -> bool {
    let finished = matches!(pod.status.as_ref().and_then(|s| s.phase.as_deref()), Some("Succeeded" | "Failed"));
    let same_ns = pod.metadata.namespace == pvc.metadata.namespace;
    let claim = pvc.metadata.name.as_deref();
    let mounts = pod
        .spec
        .iter()
        .flat_map(|s| s.volumes.iter().flatten())
        .any(|v| v.persistent_volume_claim.as_ref().is_some_and(|c| Some(c.claim_name.as_str()) == claim));
    !finished && same_ns && mounts
}

/// Everything the helper pod is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperSpec {
    pub namespace: String,
    pub pvc: String,
    pub image: String,
    /// Run as uid 0. With every capability dropped, root reads only what
    /// root owns (or what is readable by group 0 or by anyone), not other
    /// users' private files. Root mode needs a namespace below Pod Security
    /// "restricted" (which rejects uid 0).
    pub root: bool,
    pub placement: Placement,
    /// The pod's name: [`helper_name`] with the caller's random suffix.
    pub name: String,
}

const PREFIX: &str = "k9s-rs-browse-";
/// A Kubernetes name or label value is at most this long.
const MAX: usize = 63;

/// `s` cut to `max` characters, without a trailing character a name or label
/// value can't end in.
fn cut(s: &str, max: usize) -> &str {
    let end = s.char_indices().nth(max).map_or(s.len(), |(i, _)| i);
    s[..end].trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
}

/// `k9s-rs-browse-<pvc cut>-<suffix>`, within 63 characters.
pub fn helper_name(pvc: &str, suffix: &str) -> String {
    let room = MAX - PREFIX.len() - 1 - suffix.len();
    format!("{PREFIX}{}-{suffix}", cut(pvc, room))
}

/// The pod: the claim mounted read-only at `/data`, a restricted security
/// context, no service account token, and a deadline that ends it if nobody
/// deletes it.
pub fn helper_pod(spec: &HelperSpec) -> Pod {
    let mut security = json!({
        "runAsNonRoot": true,
        "runAsUser": 65534,
        "runAsGroup": 65534,
        "allowPrivilegeEscalation": false,
        "capabilities": {"drop": ["ALL"]},
        "seccompProfile": {"type": "RuntimeDefault"},
        "readOnlyRootFilesystem": true,
    });
    if spec.root {
        security["runAsUser"] = json!(0);
        security.as_object_mut().expect("an object").remove("runAsNonRoot");
    }
    let mut pod = json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": spec.name,
            "namespace": spec.namespace,
            "labels": {
                "app.kubernetes.io/managed-by": "k9s-rs",
                "k9s-rs.io/browse": cut(&spec.pvc, MAX),
            },
        },
        "spec": {
            "restartPolicy": "Never",
            "activeDeadlineSeconds": 3600,
            // `sleep` as PID 1 ignores SIGTERM: don't wait out 30 s on delete.
            "terminationGracePeriodSeconds": 1,
            "automountServiceAccountToken": false,
            "containers": [{
                "name": "browse",
                "image": spec.image,
                "command": ["sleep", "3600"],
                "stdin": true,
                "tty": true,
                "securityContext": security,
                "resources": {"requests": {"cpu": "10m", "memory": "16Mi"}, "limits": {"memory": "64Mi"}},
                "volumeMounts": [{"name": "data", "mountPath": "/data", "readOnly": true}],
            }],
            "volumes": [{"name": "data", "persistentVolumeClaim": {"claimName": spec.pvc, "readOnly": true}}],
        },
    });
    if let Placement::Node(node) = &spec.placement {
        pod["spec"]["nodeName"] = json!(node);
    }
    serde_json::from_value(pod).expect("a valid pod")
}

#[cfg(test)]
mod tests;
