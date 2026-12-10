#!/usr/bin/env bash
# A throwaway KinD cluster for trying k9s-rs against a real API server.
#
#   scripts/dev-cluster.sh up      create the cluster, with metrics-server (idempotent)
#   scripts/dev-cluster.sh seed    create test workloads (idempotent)
#   scripts/dev-cluster.sh load N  N Pending pods across 50 namespaces (load-00…)
#   scripts/dev-cluster.sh unload  remove them
#   scripts/dev-cluster.sh faults  one broken thing per failure mode, in namespace faults
#   scripts/dev-cluster.sh argo    Argo CD + Argo Rollouts, with healthy and broken apps (idempotent)
#   scripts/dev-cluster.sh down    delete the cluster
#   scripts/dev-cluster.sh env     print `export KUBECONFIG=…`
#
# It uses its own kubeconfig, .dev/kubeconfig, so ~/.kube/config is never
# read or written. It refuses to touch a cluster of the same name that it
# didn't create.
#
# Env: K9SRS_DEV_CLUSTER  cluster name (default: k9srs-dev; context kind-<name>)
#
# If image pulls hang on macOS, Docker Desktop's credential helper is probably
# waiting on the keychain. Public images need no credentials, so
# DOCKER_CONFIG="$(mktemp -d)" scripts/dev-cluster.sh up works around it.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NAME="${K9SRS_DEV_CLUSTER:-k9srs-dev}"
DEV="$ROOT/.dev"
MARK="$DEV/$NAME.created"
export KUBECONFIG="$DEV/kubeconfig"
CTX="kind-$NAME"

need() {
  for tool in "$@"; do
    command -v "$tool" >/dev/null || { echo "dev-cluster: $tool is required" >&2; exit 2; }
  done
}

exists() { kind get clusters 2>/dev/null | grep -qx "$NAME"; }

# Pinned, so a fresh cluster always gets the same manifest.
METRICS_SERVER_VERSION=v0.7.2

# KinD's kubelets have self-signed certs, hence --kubelet-insecure-tls.
metrics_server() {
  local k=(kubectl --context "$CTX")
  if ! "${k[@]}" -n kube-system get deployment metrics-server >/dev/null 2>&1; then
    echo "dev-cluster: installing metrics-server ${METRICS_SERVER_VERSION}…"
    "${k[@]}" apply -f "https://github.com/kubernetes-sigs/metrics-server/releases/download/$METRICS_SERVER_VERSION/components.yaml" >/dev/null
  fi
  # Patched whenever the flag is missing, not just on a fresh install: an
  # earlier run that stopped after the apply must not leave it unpatched.
  if ! "${k[@]}" -n kube-system get deployment metrics-server -o jsonpath='{.spec.template.spec.containers[0].args}' 2>/dev/null \
    | grep -q -- '--kubelet-insecure-tls'; then
    "${k[@]}" -n kube-system patch deployment metrics-server --type=json \
      -p '[{"op":"add","path":"/spec/template/spec/containers/0/args/-","value":"--kubelet-insecure-tls"}]' >/dev/null
  fi
  "${k[@]}" -n kube-system wait --for=condition=Available deployment/metrics-server --timeout=180s >/dev/null
}

up() {
  need docker kind kubectl
  docker info >/dev/null 2>&1 || { echo "dev-cluster: Docker isn't running" >&2; exit 2; }
  mkdir -p "$DEV"
  if exists; then
    [ -f "$MARK" ] || { echo "dev-cluster: a cluster named $NAME exists but wasn't created by this script; refusing" >&2; exit 2; }
    echo "dev-cluster: $NAME already up"
    kind export kubeconfig --name "$NAME" >/dev/null
  else
    echo "dev-cluster: creating ${NAME}…"
    kind create cluster --name "$NAME" --wait 180s >/dev/null
    touch "$MARK"
  fi
  # Optional: `up` must work offline, where the manifest can't be fetched.
  metrics_server || echo "dev-cluster: warning: metrics-server isn't available; CPU/MEM columns stay hidden" >&2
  kubectl --context "$CTX" version 2>/dev/null | sed -n 's/^Server Version: /dev-cluster: server /p'
}

seed() {
  need kubectl
  [ -f "$MARK" ] || { echo "dev-cluster: run 'up' first" >&2; exit 2; }
  local k=(kubectl --context "$CTX")
  for ns in shop infra; do
    "${k[@]}" create namespace "$ns" --dry-run=client -o yaml | "${k[@]}" apply -f - >/dev/null
  done
  "${k[@]}" -n shop create deployment web --image=nginx:1.27-alpine --replicas=3 --dry-run=client -o yaml | "${k[@]}" apply -f - >/dev/null
  "${k[@]}" -n shop create deployment api --image=busybox:1.36 --replicas=2 --dry-run=client -o yaml -- sh -c 'i=0; while true; do echo "api tick $i"; i=$((i+1)); sleep 2; done' | "${k[@]}" apply -f - >/dev/null
  # Structured logs: one JSON object per line, with levels.
  "${k[@]}" -n shop create deployment jsonlog --image=busybox:1.36 --dry-run=client -o yaml -- sh -c 'i=0; while true; do l=info; [ $((i % 5)) -eq 4 ] && l=warn; [ $((i % 11)) -eq 10 ] && l=error; echo "{\"ts\":\"$(date -u +%Y-%m-%dT%H:%M:%SZ)\",\"level\":\"$l\",\"msg\":\"order processed\",\"order\":$i,\"user\":{\"id\":\"u$((i % 7))\"}}"; i=$((i+1)); sleep 2; done' | "${k[@]}" apply -f - >/dev/null
  # An init container that logs and exits, then an app that keeps logging.
  "${k[@]}" apply -f - >/dev/null <<'YAML'
apiVersion: v1
kind: Pod
metadata: {name: initlog, namespace: shop, labels: {app: initlog}}
spec:
  initContainers:
  - {name: install, image: busybox:1.36, command: [sh, -c, "for p in alpha beta gamma; do echo installing $p; sleep 1; done; echo installed 3 packages"]}
  containers:
  - {name: app, image: busybox:1.36, command: [sh, -c, "echo app listening on 80; i=0; while true; do echo request $i; i=$((i+1)); sleep 3; done"]}
YAML
  # Like Grafana: a default container named by annotation, two sidecars,
  # logfmt and JSON lines at every level.
  "${k[@]}" apply -f - >/dev/null <<'YAML'
apiVersion: v1
kind: Pod
metadata:
  name: levels
  namespace: shop
  labels: {app: levels}
  annotations: {kubectl.kubernetes.io/default-container: app}
spec:
  containers:
  - name: sc-dashboard
    image: busybox:1.36
    command: [sh, -c, 'while true; do echo "{\"level\": \"INFO\", \"msg\": \"Writing dashboard\"}"; echo "{\"level\": \"WARNING\", \"msg\": \"Retrying\"}"; sleep 7; done']
  - name: sc-datasources
    image: busybox:1.36
    command: [sh, -c, 'while true; do echo "{\"level\": \"INFO\", \"msg\": \"Writing datasource\"}"; sleep 9; done']
  - name: app
    image: busybox:1.36
    command: [sh, -c, 'while true; do echo "logger=cleanup level=info msg=\"Completed cleanup jobs\""; echo "logger=sqlstore level=info msg=\"Database locked, retrying\" error=\"database is locked\""; echo "logger=alerting level=warn msg=\"Slow query\""; echo "logger=server level=error msg=\"Failed to start\""; echo "plain ERROR without a level key"; sleep 5; done']
YAML
  # Something failing, something finished, something with two containers.
  "${k[@]}" -n shop create deployment crashy --image=busybox:1.36 --dry-run=client -o yaml -- sh -c 'echo starting; sleep 3; echo boom >&2; exit 1' | "${k[@]}" apply -f - >/dev/null
  "${k[@]}" -n shop delete job once --ignore-not-found >/dev/null
  "${k[@]}" -n shop create job once --image=busybox:1.36 -- sh -c 'echo done' >/dev/null
  "${k[@]}" apply -f - >/dev/null <<'YAML'
apiVersion: v1
kind: Pod
metadata: {name: duo, namespace: shop, labels: {app: duo}}
spec:
  containers:
    - name: main
      image: busybox:1.36
      command: [sh, -c, 'i=0; while true; do echo "main line $i"; i=$((i+1)); sleep 1; done']
    - name: sidecar
      image: busybox:1.36
      command: [sh, -c, 'while true; do echo "sidecar heartbeat"; sleep 5; done']
YAML
  "${k[@]}" -n shop create secret generic db --from-literal=user=admin --from-literal=password=hunter2 --dry-run=client -o yaml | "${k[@]}" apply -f - >/dev/null
  "${k[@]}" -n shop create configmap web-config --from-literal=mode=dev --dry-run=client -o yaml | "${k[@]}" apply -f - >/dev/null
  # A CronJob to trigger (t) and a Service in front of web.
  "${k[@]}" -n shop create cronjob nightly-report --image=busybox:1.36 --schedule="0 3 * * *" --dry-run=client -o yaml -- sh -c 'echo report' | "${k[@]}" apply -f - >/dev/null
  "${k[@]}" -n shop create service clusterip web --tcp=80:80 --dry-run=client -o yaml | "${k[@]}" apply -f - >/dev/null

  # Things to explain (X): a bad image, a pod no node will take, a claim
  # that can't be provisioned.
  "${k[@]}" apply -f - >/dev/null <<'YAML'
apiVersion: apps/v1
kind: Deployment
metadata: {name: badimage, namespace: shop}
spec:
  replicas: 1
  selector: {matchLabels: {app: badimage}}
  template:
    metadata: {labels: {app: badimage}}
    spec: {containers: [{name: app, image: "nginx:does-not-exist-k9srs"}]}
---
apiVersion: v1
kind: Pod
metadata: {name: nowhere, namespace: shop}
spec:
  nodeSelector: {k9srs.dev/nowhere: "true"}
  containers: [{name: app, image: "registry.k8s.io/pause:3.10"}]
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: stuck, namespace: shop}
spec:
  storageClassName: nope
  accessModes: [ReadWriteOnce]
  resources: {requests: {storage: 1Gi}}
YAML

  # A CRD with printer columns and a short name, and a few instances.
  "${k[@]}" apply -f - >/dev/null <<'YAML'
apiVersion: apiextensions.k8s.io/v1
kind: CustomResourceDefinition
metadata:
  name: crontabs.stable.example.com
spec:
  group: stable.example.com
  scope: Namespaced
  names: {plural: crontabs, singular: crontab, kind: CronTab, shortNames: [ct]}
  versions:
    - name: v1
      served: true
      storage: true
      schema:
        openAPIV3Schema:
          type: object
          properties:
            spec:
              type: object
              properties:
                cronSpec: {type: string}
                image: {type: string}
                replicas: {type: integer}
      additionalPrinterColumns:
        - {name: Spec, type: string, jsonPath: .spec.cronSpec}
        - {name: Replicas, type: integer, jsonPath: .spec.replicas}
        - {name: Age, type: date, jsonPath: .metadata.creationTimestamp}
YAML
  "${k[@]}" wait --for condition=established crd/crontabs.stable.example.com --timeout=30s >/dev/null
  for i in 1 2 3; do
    "${k[@]}" apply -f - >/dev/null <<YAML
apiVersion: stable.example.com/v1
kind: CronTab
metadata: {name: nightly-$i, namespace: shop}
spec: {cronSpec: "0 $i * * *", image: busybox, replicas: $i}
YAML
  done
  echo "dev-cluster: seeded namespaces shop, infra, and crontabs.stable.example.com"
}

# Pending pods are cheap: they only live in etcd, since no node matches
# their nodeSelector.
load() {
  need kubectl
  [ -f "$MARK" ] || { echo "dev-cluster: run 'up' first" >&2; exit 2; }
  local n="${1:?usage: load N}" per=$(( ${1} / 50 )) k=(kubectl --context "$CTX")
  for i in $(seq -w 0 49); do
    cat <<YAML
---
apiVersion: v1
kind: Namespace
metadata: {name: load-$i}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: pending, namespace: load-$i}
spec:
  replicas: $per
  selector: {matchLabels: {app: pending}}
  template:
    metadata: {labels: {app: pending}}
    spec:
      nodeSelector: {k9srs.dev/nowhere: "true"}
      containers: [{name: pause, image: registry.k8s.io/pause:3.10}]
YAML
  done | "${k[@]}" apply -f - >/dev/null
  echo "dev-cluster: waiting for $n pods…"
  local have=0
  for _ in $(seq 1 120); do
    have=$("${k[@]}" get pods -A -l app=pending --no-headers 2>/dev/null | wc -l | tr -d ' ')
    [ "$have" -ge "$n" ] && break
    sleep 2
  done
  echo "dev-cluster: $have pending pods in load-00..load-49"
}

unload() {
  need kubectl
  kubectl --context "$CTX" delete ns $(seq -f 'load-%02g' 0 49) --ignore-not-found --wait=false >/dev/null
  echo "dev-cluster: deleting load-00..load-49"
}

down() {
  need kind
  if ! exists; then echo "dev-cluster: $NAME isn't running"; rm -f "$MARK"; return; fi
  [ -f "$MARK" ] || { echo "dev-cluster: $NAME wasn't created by this script; refusing to delete it" >&2; exit 2; }
  kind delete cluster --name "$NAME"
  rm -f "$MARK"
}

# One broken object per failure mode, to check what explain says about each.
# Every name says what is wrong with it.
faults() {
  need kubectl
  [ -f "$MARK" ] || { echo "dev-cluster: run 'up' first" >&2; exit 2; }
  local k=(kubectl --context "$CTX")
  "${k[@]}" create namespace faults --dry-run=client -o yaml | "${k[@]}" apply -f - >/dev/null
  "${k[@]}" -n faults apply -f - >/dev/null <<'YAML'
apiVersion: v1
kind: Pod
metadata: {name: crash-loop}
spec:
  containers: [{name: app, image: busybox:1.36, command: [sh, -c, "echo starting; echo 'fatal: config missing' >&2; exit 2"]}]
---
apiVersion: v1
kind: Pod
metadata: {name: oom-killed}
spec:
  containers:
  - name: app
    image: busybox:1.36
    command: [sh, -c, "echo allocating; head -c 200m /dev/zero | tail"]
    resources: {limits: {memory: 32Mi}}
---
apiVersion: v1
kind: Pod
metadata: {name: image-missing}
spec:
  containers: [{name: app, image: "busybox:no-such-tag-k9srs"}]
---
apiVersion: v1
kind: Pod
metadata: {name: image-invalid}
spec:
  containers: [{name: app, image: "Busybox:UPPER:bad"}]
---
apiVersion: v1
kind: Pod
metadata: {name: command-not-found}
spec:
  containers: [{name: app, image: busybox:1.36, command: [/no/such/binary]}]
---
apiVersion: v1
kind: Pod
metadata: {name: missing-configmap}
spec:
  containers:
  - name: app
    image: busybox:1.36
    command: [sleep, "1000000"]
    env: [{name: X, valueFrom: {configMapKeyRef: {name: no-such-cm, key: x}}}]
---
apiVersion: v1
kind: Pod
metadata: {name: missing-secret-volume}
spec:
  containers: [{name: app, image: busybox:1.36, command: [sleep, "1000000"], volumeMounts: [{name: s, mountPath: /s}]}]
  volumes: [{name: s, secret: {secretName: no-such-secret}}]
---
apiVersion: v1
kind: Pod
metadata: {name: unschedulable-selector}
spec:
  nodeSelector: {disk: nvme-k9srs}
  containers: [{name: app, image: busybox:1.36, command: [sleep, "1000000"]}]
---
apiVersion: v1
kind: Pod
metadata: {name: too-big}
spec:
  containers:
  - {name: app, image: busybox:1.36, command: [sleep, "1000000"], resources: {requests: {cpu: "64", memory: 512Gi}}}
---
apiVersion: v1
kind: Pod
metadata: {name: init-failing}
spec:
  initContainers: [{name: migrate, image: busybox:1.36, command: [sh, -c, "echo 'migration failed: table locked' >&2; exit 1"]}]
  containers: [{name: app, image: busybox:1.36, command: [sleep, "1000000"]}]
---
apiVersion: v1
kind: Pod
metadata: {name: not-ready}
spec:
  containers:
  - name: app
    image: busybox:1.36
    command: [sleep, "1000000"]
    readinessProbe: {exec: {command: ["false"]}, periodSeconds: 3}
---
apiVersion: v1
kind: Pod
metadata: {name: liveness-failing}
spec:
  containers:
  - name: app
    image: busybox:1.36
    command: [sleep, "1000000"]
    livenessProbe: {exec: {command: ["false"]}, periodSeconds: 3, failureThreshold: 1}
---
apiVersion: v1
kind: Pod
metadata: {name: restarted-once}
spec:
  containers:
  - name: app
    image: busybox:1.36
    command: [sh, -c, "if [ ! -f /tmp/m/ran ]; then touch /tmp/m/ran; echo 'panic: first start' >&2; exit 3; fi; echo up; sleep 1000000"]
    volumeMounts: [{name: m, mountPath: /tmp/m}]
  volumes: [{name: m, emptyDir: {}}]
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: pvc-no-class}
spec: {storageClassName: no-such-class, accessModes: [ReadWriteOnce], resources: {requests: {storage: 1Gi}}}
---
apiVersion: v1
kind: Pod
metadata: {name: pvc-pending}
spec:
  containers: [{name: app, image: busybox:1.36, command: [sleep, "1000000"], volumeMounts: [{name: d, mountPath: /d}]}]
  volumes: [{name: d, persistentVolumeClaim: {claimName: pvc-no-class}}]
---
apiVersion: batch/v1
kind: Job
metadata: {name: job-failing}
spec:
  backoffLimit: 1
  template:
    spec:
      restartPolicy: Never
      containers: [{name: task, image: busybox:1.36, command: [sh, -c, "echo 'error: upstream 503' >&2; exit 1"]}]
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: deploy-stalled}
spec:
  replicas: 2
  progressDeadlineSeconds: 30
  selector: {matchLabels: {app: deploy-stalled}}
  template:
    metadata: {labels: {app: deploy-stalled}}
    spec:
      containers: [{name: app, image: "busybox:no-such-tag-k9srs"}]
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: sts-not-ready}
spec:
  serviceName: sts-not-ready
  replicas: 2
  selector: {matchLabels: {app: sts-not-ready}}
  template:
    metadata: {labels: {app: sts-not-ready}}
    spec:
      containers:
      - name: app
        image: busybox:1.36
        command: [sleep, "1000000"]
        readinessProbe: {exec: {command: ["false"]}, periodSeconds: 3}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: deploy-unschedulable}
spec:
  replicas: 3
  selector: {matchLabels: {app: deploy-unschedulable}}
  template:
    metadata: {labels: {app: deploy-unschedulable}}
    spec:
      nodeSelector: {disk: nvme-k9srs}
      containers:
      - name: app
        image: busybox:1.36
        command: [sleep, "1000000"]
        resources: {requests: {cpu: "64"}}
---
apiVersion: apps/v1
kind: StatefulSet
metadata: {name: sts-pvc-pending}
spec:
  serviceName: sts-pvc-pending
  replicas: 2
  selector: {matchLabels: {app: sts-pvc-pending}}
  template:
    metadata: {labels: {app: sts-pvc-pending}}
    spec:
      containers:
      - name: app
        image: busybox:1.36
        command: [sleep, "1000000"]
        volumeMounts: [{name: data, mountPath: /data}]
  volumeClaimTemplates:
  - metadata: {name: data}
    spec:
      accessModes: [ReadWriteOnce]
      storageClassName: no-such-class
      resources: {requests: {storage: 1Gi}}
YAML
  echo "dev-cluster: faults created in namespace faults (give them a minute to fail)"
}

ARGOCD_VERSION=v2.13.2
ARGO_ROLLOUTS_VERSION=v1.7.2
EXAMPLES=https://github.com/argoproj/argocd-example-apps.git

# Argo CD and Argo Rollouts from their pinned release manifests, then one
# Application per sync/health state and two Rollouts. The Applications pull
# from the public argocd-example-apps repo, so this needs the internet.
#
#   ok-guestbook      Synced, Healthy
#   degraded          Synced, Degraded     (Deployment with a bad image and a 15s progress deadline)
#   sync-failed       OutOfSync, Missing   (last sync rejected: invalid imagePullPolicy)
#   comparison-error  Unknown              (path no/such/path)
#   out-of-sync       OutOfSync, Healthy   (synced by hand, then its Deployment scaled by hand)
#   root-apps         Synced, Healthy      (app of apps: example.guestbook, example.kustomize-guestbook)
#   rollouts/canary-paused   Paused
#   rollouts/canary-aborted  Degraded (aborted: its AnalysisRun fails)
argo() {
  need kubectl
  [ -f "$MARK" ] || { echo "dev-cluster: run 'up' first" >&2; exit 2; }
  local k=(kubectl --context "$CTX")
  for ns in argocd argo-rollouts rollouts; do
    "${k[@]}" create namespace "$ns" --dry-run=client -o yaml | "${k[@]}" apply -f - >/dev/null
  done
  echo "dev-cluster: installing Argo CD ${ARGOCD_VERSION} and Argo Rollouts ${ARGO_ROLLOUTS_VERSION}…"
  # Server-side: the ApplicationSet CRD is too big for a client-side apply.
  "${k[@]}" -n argocd apply --server-side --force-conflicts \
    -f "https://raw.githubusercontent.com/argoproj/argo-cd/$ARGOCD_VERSION/manifests/install.yaml" >/dev/null
  "${k[@]}" -n argo-rollouts apply --server-side --force-conflicts \
    -f "https://github.com/argoproj/argo-rollouts/releases/download/$ARGO_ROLLOUTS_VERSION/install.yaml" >/dev/null
  "${k[@]}" -n argocd wait --for=condition=Available deployment --all --timeout=300s >/dev/null
  "${k[@]}" -n argocd rollout status statefulset/argocd-application-controller --timeout=300s >/dev/null
  "${k[@]}" -n argo-rollouts wait --for=condition=Available deployment --all --timeout=300s >/dev/null

  echo "dev-cluster: creating Applications…"
  "${k[@]}" apply -f - >/dev/null <<YAML
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: ok-guestbook, namespace: argocd}
spec:
  project: default
  source: {repoURL: $EXAMPLES, targetRevision: HEAD, path: guestbook}
  destination: {server: https://kubernetes.default.svc, namespace: ok-guestbook}
  syncPolicy: {automated: {}, syncOptions: [CreateNamespace=true]}
---
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: degraded, namespace: argocd}
spec:
  project: default
  source:
    repoURL: $EXAMPLES
    targetRevision: HEAD
    path: kustomize-guestbook
    kustomize:
      patches:
      - target: {kind: Deployment, name: guestbook-ui}
        patch: |-
          - {op: replace, path: /spec/template/spec/containers/0/image, value: "nginx:does-not-exist-k9srs"}
          - {op: add, path: /spec/progressDeadlineSeconds, value: 15}
  destination: {server: https://kubernetes.default.svc, namespace: degraded}
  syncPolicy: {automated: {}, syncOptions: [CreateNamespace=true]}
---
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: sync-failed, namespace: argocd}
spec:
  project: default
  source:
    repoURL: $EXAMPLES
    targetRevision: HEAD
    path: helm-guestbook
    helm:
      parameters: [{name: image.pullPolicy, value: Bogus}]
  destination: {server: https://kubernetes.default.svc, namespace: sync-failed}
  syncPolicy: {automated: {}, syncOptions: [CreateNamespace=true]}
---
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: comparison-error, namespace: argocd}
spec:
  project: default
  source: {repoURL: $EXAMPLES, targetRevision: HEAD, path: no/such/path}
  destination: {server: https://kubernetes.default.svc, namespace: comparison-error}
  syncPolicy: {automated: {}, syncOptions: [CreateNamespace=true]}
---
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: out-of-sync, namespace: argocd}
spec:
  project: default
  source: {repoURL: $EXAMPLES, targetRevision: HEAD, path: guestbook}
  destination: {server: https://kubernetes.default.svc, namespace: out-of-sync}
  syncPolicy: {syncOptions: [CreateNamespace=true]}
---
apiVersion: argoproj.io/v1alpha1
kind: Application
metadata: {name: root-apps, namespace: argocd}
spec:
  project: default
  source:
    repoURL: $EXAMPLES
    targetRevision: HEAD
    path: apps
    helm:
      # The chart's own list has ~20 apps; a values list replaces it.
      valuesObject:
        config: {spec: {source: {targetRevision: HEAD}}}
        applications:
        - {name: guestbook, destination: {namespace: guestbook}}
        - {name: kustomize-guestbook, destination: {namespace: kustomize-guestbook}}
  destination: {server: https://kubernetes.default.svc, namespace: argocd}
  syncPolicy: {automated: {}}
YAML

  # out-of-sync: sync once by hand, then drift a managed resource by hand.
  if ! "${k[@]}" -n out-of-sync get deployment guestbook-ui >/dev/null 2>&1; then
    for _ in $(seq 1 60); do
      "${k[@]}" -n argocd get application out-of-sync >/dev/null 2>&1 \
        && [ "$("${k[@]}" -n argocd get application out-of-sync -o jsonpath='{.status.sync.status}' 2>/dev/null)" != "" ] && break
      sleep 2
    done
    "${k[@]}" -n argocd patch application out-of-sync --type merge -p '{"operation":{"sync":{"syncOptions":["CreateNamespace=true"]}}}' >/dev/null
    "${k[@]}" -n out-of-sync wait --for=create deployment/guestbook-ui --timeout=120s >/dev/null
    "${k[@]}" -n out-of-sync wait --for=condition=Available deployment/guestbook-ui --timeout=180s >/dev/null
    sleep 5
  fi
  "${k[@]}" -n out-of-sync scale deployment guestbook-ui --replicas=3 >/dev/null

  echo "dev-cluster: creating Rollouts…"
  # A first revision goes straight to Healthy; the image bump is the update
  # that pauses (canary-paused) or fails analysis (canary-aborted).
  "${k[@]}" -n rollouts apply -f - >/dev/null <<'YAML'
apiVersion: argoproj.io/v1alpha1
kind: AnalysisTemplate
metadata: {name: always-fail}
spec:
  metrics:
  - name: always-fail
    count: 1
    interval: 5s
    failureLimit: 0
    provider:
      job:
        spec:
          backoffLimit: 0
          template:
            spec:
              restartPolicy: Never
              containers: [{name: fail, image: busybox:1.36, command: [sh, -c, "echo 'check failed' >&2; exit 1"]}]
YAML
  local r
  for r in canary-paused canary-aborted; do
    "${k[@]}" -n rollouts get rollout "$r" >/dev/null 2>&1 && continue
    local steps='- setWeight: 50
      - pause: {}'
    [ "$r" = canary-aborted ] && steps='- setWeight: 50
      - analysis: {templates: [{templateName: always-fail}]}
      - setWeight: 100'
    "${k[@]}" -n rollouts apply -f - >/dev/null <<YAML
apiVersion: argoproj.io/v1alpha1
kind: Rollout
metadata: {name: $r}
spec:
  replicas: 2
  revisionHistoryLimit: 2
  selector: {matchLabels: {app: $r}}
  template:
    metadata: {labels: {app: $r}}
    spec:
      containers: [{name: app, image: "nginx:1.27-alpine", ports: [{containerPort: 80}]}]
  strategy:
    canary:
      steps:
      $steps
YAML
    "${k[@]}" -n rollouts wait --for=jsonpath='{.status.phase}'=Healthy "rollout/$r" --timeout=180s >/dev/null
    "${k[@]}" -n rollouts patch rollout "$r" --type json \
      -p '[{"op":"replace","path":"/spec/template/spec/containers/0/image","value":"nginx:1.27.2-alpine"}]' >/dev/null
  done

  echo "dev-cluster: waiting for the apps to settle…"
  sleep 45
  "${k[@]}" -n argocd get applications
  "${k[@]}" -n rollouts get rollouts -o wide
  "${k[@]}" -n rollouts get rollouts -o custom-columns=NAME:.metadata.name,PHASE:.status.phase,MESSAGE:.status.message
}

case "${1:-}" in
  up) up ;;
  seed) seed ;;
  load) load "${2:-}" ;;
  unload) unload ;;
  faults) faults ;;
  argo) argo ;;
  down) down ;;
  env) echo "export KUBECONFIG=$KUBECONFIG" ;;
  *) sed -n '2,21p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
