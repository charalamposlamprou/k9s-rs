#!/usr/bin/env bash
# A throwaway KinD cluster for trying k9s-rs against a real API server.
#
#   scripts/dev-cluster.sh up      create the cluster (idempotent)
#   scripts/dev-cluster.sh seed    create test workloads (idempotent)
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

down() {
  need kind
  if ! exists; then echo "dev-cluster: $NAME isn't running"; rm -f "$MARK"; return; fi
  [ -f "$MARK" ] || { echo "dev-cluster: $NAME wasn't created by this script; refusing to delete it" >&2; exit 2; }
  kind delete cluster --name "$NAME"
  rm -f "$MARK"
}

case "${1:-}" in
  up) up ;;
  seed) seed ;;
  down) down ;;
  env) echo "export KUBECONFIG=$KUBECONFIG" ;;
  *) sed -n '2,17p' "$0" | sed 's/^# \{0,1\}//'; exit 2 ;;
esac
