# IMAGE column: which image and version is running

Status: **dropped** by the user on 2026-12-13 ("also this not needed"), before planning. Was: design (small change), chosen by the user on 2026-12-13 (M16 "wide columns" reworked:
"mostly the image and which version is running"; option 1, an IMAGE column by default).

## Why

At work the user opens YAML or runs `kubectl` mostly to see a workload's image and version.
Today only the containers view (`enter` on a pod) shows IMAGE.

## Goals

1. **An IMAGE column by default** in the tables of Deployments, StatefulSets, DaemonSets,
   ReplicaSets, Jobs, CronJobs, pods and Argo Rollouts, placed before AGE (before CPU/MEM for
   pods).
2. **Compact:** each image as its last path segment with its tag or digest
   (`ghcr.io/org/team/microservice-a:1.4.2` → `microservice-a:1.4.2`; `nginx@sha256:abcd…` →
   `nginx@abcd1234`, 8 hex). An image without tag shows as is (`nginx`). Several containers are
   joined with `, ` in spec order; init containers left out. The full reference stays in
   describe/YAML/the containers view. Filtering `/` matches the cell as shown.
3. **Pods: what runs.** A pod's cell uses each container's status image when it has one (what
   the kubelet runs), else the spec image (pending pods).
4. **Rollouts in progress:** a Deployment or Argo Rollout whose pods run more than one version
   of a container shows `old → new` for it (`microservice-a:1.4.1 → 1.4.2`; the name once when
   it's the same), until the old ReplicaSet has no ready pods. Source: the ReplicaSets the
   object owns, from a side watch of ReplicaSets in the view's scope (as `:nodes` counts pods);
   refused or not yet loaded → the template image alone.
5. **Optional column:** it gives way first on a narrow terminal (with IP, NODE…), and `→`
   reaches it, as today.

## Non-goals / anti-goals

- No wide key, no custom columns in config (left for later if a need beyond the image shows).
- No new network beyond the one ReplicaSet watch for Deployment/Rollout tables; a table must
  open no slower than today (the side watch never blocks rows).
- Never show registry credentials or pull secrets (only image references).

## Approaches

- **Chosen:** an IMAGE column by default (the answer where the user already looks).
- Rejected for now: a wide key (`ctrl-w`) — one more key for the thing looked at most; custom
  JSONPath columns in config — flexible but can't show the running version or the rollout arrow.

## Left to the builder

Exact width rules beyond "optional, gives way first", the side-watch plumbing (reuse the
`PodCounts` pattern), sort order of the column (text), README/help/snapshot updates, tests
(digest, no tag, multi-container, pending pod, rollout arrow, refused ReplicaSet watch).
