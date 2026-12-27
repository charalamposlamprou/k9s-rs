#!/usr/bin/env bash
# Argo CD Applications and Argo Rollouts to try k9s-rs's Argo views on, without
# running Argo: minimal CRDs (no status subresource, so status is written
# here as Argo would) and a few objects in the dev cluster.
#
#   scripts/dev-argo.sh        # apply
#   scripts/dev-argo.sh down   # remove the objects and the CRDs
set -euo pipefail
ctx="${K9SRS_CONTEXT:-kind-k9srs-dev}"
k() { kubectl --context "$ctx" "$@"; }

crd() { # crd <plural> <singular> <Kind> <short,...>
  cat <<YAML
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata: {name: $1.argoproj.io}
spec:
  group: argoproj.io
  scope: Namespaced
  names: {plural: $1, singular: $2, kind: $3, shortNames: [$4]}
  versions:
  - name: v1alpha1
    served: true
    storage: true
    schema: {openAPIV3Schema: {type: object, x-kubernetes-preserve-unknown-fields: true}}
---
YAML
}

if [ "${1:-}" = down ]; then
  k delete ns argocd --ignore-not-found
  k -n shop delete rollouts.argoproj.io --all --ignore-not-found 2>/dev/null || true
  k delete crd applications.argoproj.io rollouts.argoproj.io --ignore-not-found
  exit 0
fi

{ crd applications application Application "app, apps"; crd rollouts rollout Rollout ro; } | k apply -f - >/dev/null
k wait --for condition=established crd/applications.argoproj.io crd/rollouts.argoproj.io >/dev/null
k create ns argocd --dry-run=client -o yaml | k apply -f - >/dev/null

k apply -f - >/dev/null <<'YAML'
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: shop-web, namespace: argocd}
spec:
  project: default
  source: {repoURL: "https://github.com/example/shop-config.git", path: apps/web, targetRevision: main}
  destination: {server: "https://kubernetes.default.svc", namespace: shop}
  syncPolicy: {automated: {prune: true, selfHeal: true}}
status:
  sync: {status: Synced, revision: 75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7}
  health: {status: Healthy}
  operationState: {phase: Succeeded, message: "successfully synced (all tasks run)", finishedAt: "2026-12-26T10:00:00Z"}
  resources:
  - {kind: Deployment, group: apps, version: v1, namespace: shop, name: web, status: Synced, health: {status: Healthy}}
  - {kind: Service, version: v1, namespace: shop, name: web, status: Synced, health: {status: Healthy}}
  history:
  - {id: 1, revision: 3b2c1d0e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c, deployedAt: "2026-12-26T08:00:00Z", deployStartedAt: "2026-12-26T07:59:40Z", initiatedBy: {automated: true}, source: {repoURL: "https://github.com/example/shop-config.git", path: apps/web, targetRevision: main}}
  - {id: 2, revision: 75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7, deployedAt: "2026-12-26T10:00:00Z", deployStartedAt: "2026-12-26T09:59:48Z", initiatedBy: {username: admin}, source: {repoURL: "https://github.com/example/shop-config.git", path: apps/web, targetRevision: main}}
---
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: shop-cart, namespace: argocd}
spec:
  project: default
  source: {repoURL: "git@github.com:example/shop-config.git", path: apps/cart, targetRevision: main}
  destination: {server: "https://kubernetes.default.svc", namespace: shop}
status:
  sync: {status: OutOfSync, revision: 9f8e7d6c5b4a39281706f5e4d3c2b1a098765432}
  health: {status: Degraded}
  operationState: {phase: Failed, message: "one or more objects failed to apply, reason: Deployment.apps \"cart\" is invalid", finishedAt: "2026-12-26T11:00:00Z"}
  resources:
  - {kind: Deployment, group: apps, version: v1, namespace: shop, name: cart, status: OutOfSync, health: {status: Degraded, message: "Deployment \"cart\" exceeded its progress deadline"}}
  - {kind: Rollout, group: argoproj.io, version: v1alpha1, namespace: shop, name: checkout-canary, status: Synced, health: {status: Suspended, message: "CanaryPauseStep"}}
  - {kind: ConfigMap, version: v1, namespace: shop, name: cart-settings, status: OutOfSync, health: {status: Missing}}
---
apiVersion: argoproj.io/v1alpha1
kind: Rollout
metadata: {name: checkout-canary, namespace: shop}
spec:
  replicas: 2
  selector: {matchLabels: {app: checkout-canary}}
  template:
    metadata: {labels: {app: checkout-canary}}
    spec: {containers: [{name: app, image: "nginx:1.27-alpine"}]}
  strategy:
    canary:
      steps: [{setWeight: 20}, {pause: {}}, {setWeight: 50}, {pause: {duration: 60}}]
status:
  phase: Paused
  currentStepIndex: 1
  readyReplicas: 2
  stableRS: aaa111
  currentPodHash: bbb222
  pauseConditions: [{reason: CanaryPauseStep, startTime: "2026-12-26T10:30:00Z"}]
  message: CanaryPauseStep
---
# An app of apps, and one on another cluster whose Deployment this one has too.
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: platform, namespace: argocd}
spec:
  project: default
  source: {repoURL: "https://github.com/example/shop-config.git", path: apps, targetRevision: main}
  destination: {server: "https://kubernetes.default.svc", namespace: argocd}
status:
  sync: {status: Synced, revision: 75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7}
  health: {status: Healthy}
  resources:
  - {kind: Application, group: argoproj.io, version: v1alpha1, namespace: argocd, name: shop-web, status: Synced}
  - {kind: Application, group: argoproj.io, version: v1alpha1, namespace: argocd, name: shop-cart, status: OutOfSync}
---
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: shop-eu, namespace: argocd}
spec:
  project: default
  source: {repoURL: "https://github.com/example/shop-config.git", path: apps/web, targetRevision: main}
  destination: {name: prod-eu, namespace: shop}
status:
  sync: {status: Synced, revision: 75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7}
  health: {status: Healthy}
  resources:
  - {kind: Deployment, group: apps, version: v1, namespace: shop, name: web, status: Synced, health: {status: Healthy}}
YAML

# The Rollout's ReplicaSets and Services, as its controller would make them.
uid=$(k -n shop get rollouts.argoproj.io checkout-canary -o jsonpath='{.metadata.uid}')
owner="[{apiVersion: argoproj.io/v1alpha1, kind: Rollout, name: checkout-canary, uid: $uid}]"
set_() { # set_ <hash> <revision>
  cat <<YAML
apiVersion: apps/v1
kind: ReplicaSet
metadata:
  name: checkout-canary-$1
  namespace: shop
  labels: {app: checkout-canary, rollouts-pod-template-hash: $1}
  annotations: {rollout.argoproj.io/revision: "$2"}
  ownerReferences: $owner
spec:
  replicas: 1
  selector: {matchLabels: {app: checkout-canary, rollouts-pod-template-hash: $1}}
  template:
    metadata: {labels: {app: checkout-canary, rollouts-pod-template-hash: $1}}
    spec: {containers: [{name: app, image: "nginx:1.27-alpine"}]}
---
YAML
}
service() { # service <name> <selector>
  cat <<YAML
apiVersion: v1
kind: Service
metadata: {name: $1, namespace: shop, ownerReferences: $owner}
spec: {selector: {$2}, ports: [{port: 80}]}
---
YAML
}
{
  set_ aaa111 1
  set_ bbb222 2
  service checkout-canary "app: checkout-canary"
  service checkout-canary-next "app: checkout-canary, rollouts-pod-template-hash: bbb222"
} | k apply -f - >/dev/null
echo "Argo objects in argocd (applications) and shop (rollouts)."
