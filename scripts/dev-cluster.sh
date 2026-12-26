#!/usr/bin/env bash
# A kind cluster with healthy and broken workloads for trying k9s-rs.
#
#   scripts/dev-cluster.sh up [--metrics]   create it (and metrics-server)
#   scripts/dev-cluster.sh down             delete it
#
# Workloads, in namespace "shop": a healthy deployment, a crash loop, an
# image pull error, a pending pod, an OOMKilled pod, a failed job, a
# completed job, a cron job, a two-container pod and a pod logging
# INFO/WARN/ERROR.
set -euo pipefail

NAME=${K9SRS_DEV_CLUSTER:-k9srs-dev}

up() {
  if ! kind get clusters 2>/dev/null | grep -qx "$NAME"; then
    kind create cluster --name "$NAME" --wait 120s
  fi
  kubectl config use-context "kind-$NAME" >/dev/null
  kubectl apply -f - <<'YAML'
apiVersion: v1
kind: Namespace
metadata: {name: shop}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: web, namespace: shop}
spec:
  replicas: 2
  selector: {matchLabels: {app: web}}
  template:
    metadata: {labels: {app: web}}
    spec:
      containers:
      - {name: web, image: nginx:1.27-alpine}
---
apiVersion: v1
kind: PersistentVolumeClaim
metadata: {name: uploads, namespace: shop}
spec:
  accessModes: [ReadWriteOnce]
  resources: {requests: {storage: 100Mi}}
---
apiVersion: v1
kind: Service
metadata: {name: web, namespace: shop}
spec:
  selector: {app: web}
  ports:
  - {name: http, port: 8080, targetPort: 80}
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: cart, namespace: shop}
spec:
  replicas: 1
  selector: {matchLabels: {app: cart}}
  template:
    metadata: {labels: {app: cart}}
    spec:
      containers:
      - name: cart
        image: busybox:1.37
        command: [sh, -c, "echo starting cart; echo 'ERROR config missing' >&2; exit 1"]
---
apiVersion: apps/v1
kind: Deployment
metadata: {name: checkout, namespace: shop}
spec:
  replicas: 1
  selector: {matchLabels: {app: checkout}}
  template:
    metadata: {labels: {app: checkout}}
    spec:
      containers:
      - {name: checkout, image: "registry.invalid/shop/checkout:does-not-exist"}
---
apiVersion: v1
kind: Pod
metadata: {name: payments, namespace: shop}
spec:
  containers:
  - name: payments
    image: busybox:1.37
    command: [sleep, infinity]
    resources: {requests: {cpu: "500"}}
---
apiVersion: v1
kind: Pod
metadata: {name: search, namespace: shop}
spec:
  restartPolicy: Never
  containers:
  - name: search
    image: busybox:1.37
    command: [sh, -c, "x=aaaaaaaaaaaaaaaa; while true; do x=$x$x; done"]
    resources: {limits: {memory: 16Mi}}
---
apiVersion: batch/v1
kind: Job
metadata: {name: report, namespace: shop}
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      containers:
      - {name: report, image: busybox:1.37, command: [sh, -c, "echo generating; exit 3"]}
---
apiVersion: batch/v1
kind: Job
metadata: {name: migrate, namespace: shop}
spec:
  template:
    spec:
      restartPolicy: Never
      containers:
      - {name: migrate, image: busybox:1.37, command: [sh, -c, "echo migrated"]}
---
apiVersion: batch/v1
kind: CronJob
metadata: {name: nightly-report, namespace: shop}
spec:
  schedule: "0 3 * * *"
  jobTemplate:
    spec:
      template:
        spec:
          restartPolicy: Never
          containers:
          - {name: report, image: busybox:1.37, command: [sh, -c, "echo report done"]}
---
apiVersion: v1
kind: Pod
metadata: {name: db-0, namespace: shop}
spec:
  containers:
  - {name: db, image: nginx:1.27-alpine}
  - name: metrics
    image: busybox:1.37
    command: [sh, -c, "while true; do echo scraped; sleep 5; done"]
---
apiVersion: v1
kind: Pod
metadata: {name: logger, namespace: shop}
spec:
  containers:
  - name: logger
    image: busybox:1.37
    command:
    - sh
    - -c
    - |
      i=0
      while true; do
        i=$((i+1))
        echo "INFO request $i served in 12ms"
        [ $((i % 5)) -eq 0 ] && echo "WARN slow upstream: 1200ms"
        [ $((i % 9)) -eq 0 ] && echo "ERROR upstream timed out"
        sleep 2
      done
---
apiVersion: v1
kind: Secret
metadata: {name: db-creds, namespace: shop}
stringData: {username: shop, password: not-a-real-password}
YAML
  if [ "${1:-}" = "--metrics" ]; then
    kubectl apply -f https://github.com/kubernetes-sigs/metrics-server/releases/download/v0.7.2/components.yaml
    kubectl -n kube-system patch deployment metrics-server --type=json \
      -p '[{"op":"add","path":"/spec/template/spec/containers/0/args/-","value":"--kubelet-insecure-tls"}]'
  fi
  echo "Ready: k9s-rs --context kind-$NAME -n shop"
}

down() {
  kind delete cluster --name "$NAME"
}

case "${1:-}" in
  up) shift; up "$@" ;;
  down) down ;;
  *) echo "usage: $0 up [--metrics] | down" >&2; exit 2 ;;
esac
