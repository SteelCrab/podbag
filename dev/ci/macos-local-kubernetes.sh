#!/usr/bin/env bash
# Exercise Desktop's Kind lifecycle against a private Virtualization.framework VM.
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 || ! -x "$1" ]]; then
  echo "Usage: $0 PATH_TO_SIGNED_PODBAG [PREPARED_TOOLS_DIRECTORY]" >&2
  exit 2
fi

export LC_ALL=C
PODBAG_BIN="$(cd "$(dirname "$1")" && pwd -P)/$(basename "$1")"
export PODBAG_BIN
# Keep Unix socket paths short enough for macOS.
scratch=$(mktemp -d /tmp/podbag-kube.XXXXXX)
export PODBAG_MAC_HOME="$scratch/engine" PODBAG_UI_DIR="$scratch/desktop"
export PODBAG_VM_CPUS="${PODBAG_VM_CPUS:-2}" PODBAG_VM_MEMORY=6144 PODBAG_VM_IDLE=0
export KUBECONFIG="$scratch/external-kubeconfig" DOCKER_CONFIG="$scratch/docker-config"
export DOCKER_HOST="unix://$scratch/unused.sock"
export PODBAG_TEST_KIND_DIAGNOSTICS=1
unset DOCKER_CONTEXT DOCKER_TLS DOCKER_TLS_VERIFY DOCKER_CERT_PATH DOCKER_API_VERSION
unset KIND_EXPERIMENTAL_DOCKER_NETWORK

cleanup() {
  local status=$? log
  if ! "$PODBAG_BIN" vm stop; then
    echo "Could not stop the private VM. Its files are in $scratch." >&2
    if [[ "$status" == 0 ]]; then
      status=1
    fi
    exit "$status"
  fi
  if [[ "$status" != 0 ]]; then
    for log in "$PODBAG_MAC_HOME/console.log" "$PODBAG_MAC_HOME/run/host.log"; do
      if [[ -f "$log" ]]; then
        echo "== $log"
        tail -n 150 "$log"
      fi
    done
  fi
  rm -rf "$scratch"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

mkdir -p "$PODBAG_MAC_HOME" "$PODBAG_UI_DIR" "$DOCKER_CONFIG"
tools=${2:-$scratch/tools}
if [[ $# == 1 ]]; then
  "$(dirname "$0")/prepare-macos-local-kubernetes.sh" "$tools"
fi
export PATH="$tools/bin:$PATH"

cat > "$KUBECONFIG" <<'CONFIG'
apiVersion: v1
kind: Config
clusters:
- name: external-demo
  cluster:
    server: https://127.0.0.1:1
contexts:
- name: external-demo
  context:
    cluster: external-demo
    user: external-demo
current-context: external-demo
users:
- name: external-demo
  user: {}
CONFIG

"$tools/app/podbag-kind" version
kubectl version --client
docker --version
test_name=dashboard::local_kubernetes::tests::macos_desktop_manages_kind_in_its_private_vm
"$tools/app/podbag-test" "$test_name" --ignored --exact --nocapture | tee "$scratch/test.log"
grep -qFx "test $test_name ... ok" "$scratch/test.log"
# The guest starts its agent again when it ends, and the test can pass over that.
if grep -F -A 24 "the VM agent ended" "$PODBAG_MAC_HOME/console.log"; then
  echo "The VM agent ended during the test." >&2
  exit 1
fi
