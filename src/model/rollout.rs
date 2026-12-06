//! Triggering a CronJob by hand and rolling a Deployment back, as `kubectl
//! create job --from` and `kubectl rollout undo` do.

use kube::api::DynamicObject;
use serde_json::{Map, Value, json};

const REVISION: &str = "deployment.kubernetes.io/revision";
const MAX_NAME: usize = 63;

/// The Job a manual run of `cronjob` creates, named `<cronjob>-manual-<now>`
/// (`now` in unix seconds), owned by the CronJob.
pub fn job_from_cronjob(cronjob: &DynamicObject, now: i64) -> Result<DynamicObject, String> {
    let name = cronjob.metadata.name.as_deref().ok_or("the cronjob has no name")?;
    let template = cronjob.data.pointer("/spec/jobTemplate").ok_or("the cronjob has no jobTemplate")?;
    let spec = template.get("spec").cloned().ok_or("the cronjob's jobTemplate has no spec")?;
    let labels = template.pointer("/metadata/labels").cloned().unwrap_or_else(|| json!({}));
    let mut annotations: Map<String, Value> =
        template.pointer("/metadata/annotations").and_then(Value::as_object).cloned().unwrap_or_default();
    annotations.insert("cronjob.kubernetes.io/instantiate".into(), json!("manual"));

    // Cut the CronJob's part, never the suffix: the suffix is what makes the
    // name unique. A label may not end in a dash, nor may the cut leave `--`.
    let suffix = format!("-manual-{now}");
    let keep = MAX_NAME.saturating_sub(suffix.len());
    let cut: String = name.chars().take(keep).collect();
    let job_name = format!("{}{suffix}", cut.trim_end_matches('-'));

    let mut metadata = json!({
        "name": job_name,
        "labels": labels,
        "annotations": annotations,
        "ownerReferences": [{
            "apiVersion": "batch/v1",
            "kind": "CronJob",
            "name": name,
            "uid": cronjob.metadata.uid.clone().unwrap_or_default(),
            "controller": true,
            "blockOwnerDeletion": true,
        }],
    });
    if let Some(ns) = &cronjob.metadata.namespace {
        metadata["namespace"] = json!(ns);
    }
    serde_json::from_value(json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": metadata,
        "spec": spec,
    }))
    .map_err(|e| e.to_string())
}

/// The earlier revision a deployment can go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackTarget {
    /// The deployment's revision when this was planned.
    pub current: i64,
    pub revision: i64,
    /// The ReplicaSet's pod template, without `pod-template-hash`.
    pub template: Value,
    /// The template's container images, in order.
    pub images: Vec<String>,
}

fn revision(obj: &DynamicObject) -> Option<i64> {
    obj.metadata.annotations.as_ref()?.get(REVISION)?.parse().ok()
}

/// The ReplicaSet the deployment owns with the highest revision below the
/// current one.
pub fn rollback_target(deployment: &DynamicObject, replicasets: &[DynamicObject]) -> Result<RollbackTarget, String> {
    if deployment.data.pointer("/spec/paused").and_then(Value::as_bool) == Some(true) {
        return Err("deployment is paused: resume it to roll it back".into());
    }
    let current = revision(deployment).ok_or("the deployment has no revision yet")?;
    let uid = deployment.metadata.uid.as_deref();
    let owned = |rs: &DynamicObject| {
        rs.metadata.owner_references.iter().flatten().any(|o| o.controller == Some(true) && Some(o.uid.as_str()) == uid)
    };
    let (revision, rs) = replicasets
        .iter()
        .filter(|rs| owned(rs))
        .filter_map(|rs| revision(rs).filter(|r| *r < current).map(|r| (r, rs)))
        .max_by_key(|(r, _)| *r)
        .ok_or("no earlier revision to roll back to")?;
    let mut template = rs.data.pointer("/spec/template").cloned().ok_or("the earlier revision has no pod template")?;
    if let Some(labels) = template.pointer_mut("/metadata/labels").and_then(Value::as_object_mut) {
        labels.remove("pod-template-hash");
    }
    let images = template
        .pointer("/spec/containers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|c| c.get("image").and_then(Value::as_str).map(str::to_owned))
        .collect();
    Ok(RollbackTarget { current, revision, template, images })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obj(v: Value) -> DynamicObject {
        serde_json::from_value(v).unwrap()
    }

    fn cronjob(name: &str) -> DynamicObject {
        obj(json!({
            "apiVersion": "batch/v1", "kind": "CronJob",
            "metadata": {"name": name, "namespace": "shop", "uid": "u-1"},
            "spec": {"schedule": "* * * * *", "jobTemplate": {
                "metadata": {"labels": {"app": "x"}, "annotations": {"a": "b"}},
                "spec": {"backoffLimit": 2, "template": {"spec": {"containers": [{"name": "c", "image": "busybox"}]}}}
            }}
        }))
    }

    #[test]
    fn job_from_cronjob_names_labels_owns_and_copies_the_spec() {
        let job = job_from_cronjob(&cronjob("nightly"), 1700000000).unwrap();
        assert_eq!(job.metadata.name.as_deref(), Some("nightly-manual-1700000000"));
        assert_eq!(job.metadata.namespace.as_deref(), Some("shop"));
        assert_eq!(job.types.as_ref().map(|t| (t.api_version.as_str(), t.kind.as_str())), Some(("batch/v1", "Job")));
        assert_eq!(job.metadata.labels.unwrap()["app"], "x");
        let ann = job.metadata.annotations.unwrap();
        assert_eq!(ann["cronjob.kubernetes.io/instantiate"], "manual");
        assert_eq!(ann["a"], "b");
        let owner = &job.metadata.owner_references.unwrap()[0];
        assert_eq!((owner.kind.as_str(), owner.name.as_str(), owner.uid.as_str()), ("CronJob", "nightly", "u-1"));
        assert_eq!(owner.api_version, "batch/v1");
        assert_eq!((owner.controller, owner.block_owner_deletion), (Some(true), Some(true)));
        assert_eq!(job.data["spec"]["backoffLimit"], 2);
    }

    fn job_name(cronjob_name: &str, now: i64) -> String {
        job_from_cronjob(&cronjob(cronjob_name), now).unwrap().metadata.name.unwrap()
    }

    #[test]
    fn long_names_are_cut_before_the_suffix() {
        for len in [52, 63] {
            let name = job_name(&"a".repeat(len), 1700000000);
            assert!(name.len() <= 63, "{name}");
            assert!(name.ends_with("-manual-1700000000"), "{name}");
            assert!(!name.contains("--"), "{name}");
        }
        assert_eq!(job_name(&"a".repeat(63), 1700000000), format!("{}-manual-1700000000", "a".repeat(45)));
        assert_eq!(job_name(&"a".repeat(60), 1).len(), 63);
    }

    #[test]
    fn the_cut_never_leaves_a_dash_before_the_suffix() {
        // 45 characters are kept for this suffix; the 45th is a dash.
        let name = job_name(&format!("{}-{}", "a".repeat(44), "b".repeat(20)), 1700000000);
        assert_eq!(name, format!("{}-manual-1700000000", "a".repeat(44)));
        let name = job_name(&format!("{}--tail", "a".repeat(43)), 1700000000);
        assert_eq!(name, format!("{}-manual-1700000000", "a".repeat(43)));
    }

    #[test]
    fn a_short_name_is_unchanged() {
        assert_eq!(job_name("nightly", 1700000000), "nightly-manual-1700000000");
    }

    #[test]
    fn job_from_cronjob_needs_a_job_template() {
        let bare = obj(json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "x"}, "spec": {}}));
        assert!(job_from_cronjob(&bare, 1).unwrap_err().contains("jobTemplate"));
    }

    fn deployment(revision: Option<&str>) -> DynamicObject {
        let ann = revision.map(|r| json!({REVISION: r})).unwrap_or(json!({}));
        obj(json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop", "uid": "d-1", "annotations": ann},
            "spec": {}
        }))
    }

    fn rs(name: &str, revision: &str, owner: &str, image: &str) -> DynamicObject {
        obj(json!({
            "apiVersion": "apps/v1", "kind": "ReplicaSet",
            "metadata": {"name": name, "namespace": "shop", "annotations": {REVISION: revision},
                "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web",
                    "uid": owner, "controller": true}]},
            "spec": {"template": {
                "metadata": {"labels": {"app": "web", "pod-template-hash": "abc"}},
                "spec": {"containers": [{"name": "c", "image": image}, {"name": "d", "image": "side:1"}]}
            }}
        }))
    }

    #[test]
    fn rollback_picks_the_highest_revision_below_the_current_and_strips_the_hash() {
        let sets = [
            rs("r1", "1", "d-1", "nginx:1.24"),
            rs("r2", "2", "d-1", "nginx:1.26"),
            rs("r3", "3", "d-1", "nginx:1.27"),
            rs("r9", "2", "other", "evil:1"),
            rs("r4", "4", "d-1", "nginx:1.28"),
        ];
        let t = rollback_target(&deployment(Some("3")), &sets).unwrap();
        assert_eq!((t.current, t.revision), (3, 2));
        assert_eq!(t.images, ["nginx:1.26", "side:1"]);
        assert_eq!(t.template["metadata"]["labels"], json!({"app": "web"}));
        assert_eq!(t.template["spec"]["containers"][0]["image"], "nginx:1.26");
    }

    #[test]
    fn rollback_errors_without_a_revision_or_an_earlier_one() {
        let sets = [rs("r1", "1", "d-1", "nginx"), rs("r2", "2", "other", "nginx")];
        assert!(rollback_target(&deployment(None), &sets).is_err());
        assert_eq!(rollback_target(&deployment(Some("1")), &sets).unwrap_err(), "no earlier revision to roll back to");
        assert_eq!(
            rollback_target(&deployment(Some("2")), &sets[1..]).unwrap_err(),
            "no earlier revision to roll back to"
        );
    }

    #[test]
    fn a_paused_deployment_is_not_rolled_back() {
        let mut d = deployment(Some("3"));
        d.data["spec"]["paused"] = json!(true);
        let sets = [rs("r2", "2", "d-1", "nginx")];
        assert_eq!(rollback_target(&d, &sets).unwrap_err(), "deployment is paused: resume it to roll it back");
        d.data["spec"]["paused"] = json!(false);
        assert!(rollback_target(&d, &sets).is_ok());
    }
}
