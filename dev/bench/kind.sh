#!/usr/bin/env bash
# A local Kubernetes cluster with kind (sigs.k8s.io/kind): one control-plane node, its image
# (kindest/node) from the registry of dev/bench/msa-setup.sh. For one tool, one round:
#  1. pull the node image from a cold page cache: the time, and what the store grows by;
#  2. `kind create cluster --wait 5m`: the time until the node is Ready;
#  3. two minutes later: the memory the system holds for the cluster (the node's own
#     processes, Kubernetes included, and the tool's), the tool's own processes, the page
#     cache the cluster filled, and the store;
#  4. `kind delete cluster`: its time; then the image is removed.
# Every tool runs as root, as kind's node is a privileged container that runs systemd:
# Docker and Kiri as their daemons, Podman through kind's podman provider, podbag through
# its Docker API (`podbag system service`) with the node settings of Podbag Desktop.
# Results go to <results-dir>/kind-<tool>.env as key=value lines.
#
# usage: dev/bench/kind.sh podbag|docker|podman|kiri [results-dir]
# (dev/bench/kind-session.sh runs every tool in rounds and puts the node image in the
#  registry; it needs kind in /usr/local/bin, `dev/vm.sh bench-setup` and `dev/vm.sh static`)
set -euo pipefail

tool="${1:?usage: dev/bench/kind.sh podbag|docker|podman|kiri [results-dir]}"
out="${2:-$HOME/bench-results}"
here="$(cd "$(dirname "$0")" && pwd)"
static="${CARGO_TARGET_DIR:-$HOME/podbag-target}/$(uname -m)-unknown-linux-musl/release/podbag"
image="127.0.0.1:5000/kindest/node:${KIND_NODE:-v1.35.8}"
kind=/usr/local/bin/kind
cluster=bench
mkdir -p "$out"
work="$(mktemp -d)"
config="$work/cluster.yaml"
cat >"$config" <<'EOF'
kind: Cluster
apiVersion: kind.x-k8s.io/v1alpha4
networking:
  apiServerAddress: 127.0.0.1
nodes:
- role: control-plane
EOF
pull_opts=()
stop_engine=()

case "$tool" in
  podbag)
    # The node settings Podbag Desktop gives kind (src/dashboard/local_kubernetes.rs).
    cat >>"$config" <<'EOF'
  extraMounts:
  - hostPath: /dev/kmsg
    containerPath: /dev/kmsg
    readOnly: true
kubeadmConfigPatches:
- |
  kind: KubeletConfiguration
  protectKernelDefaults: true
EOF
    socket=/run/podbag-kind/docker.sock
    # shellcheck disable=SC2024 # the log is this user's, in this user's folder
    sudo -n env PODBAG_DATA_DIR=/var/tmp/podbag-kind/data PODBAG_RUNTIME_DIR=/run/podbag-kind \
      "$static" system service --socket "$socket" --timeout 0 >"$work/service.log" 2>&1 &
    stop_engine=(sudo -n pkill -f "podbag system service --socket $socket")
    for _ in $(seq 50); do sudo -n test -S "$socket" && break; sleep 0.2; done
    cli=(sudo -n docker -H "unix://$socket")
    kind_env=(env DOCKER_HOST="unix://$socket" KIND_EXPERIMENTAL_PROVIDER=docker)
    proc_pattern='^(podbag.*)$'
    store=(/var/tmp/podbag-kind/data)
    version="$("$static" --version) (root)"
    ;;
  docker)
    sudo -n systemctl start docker.service
    stop_engine=("$here/docker-off.sh")
    cli=(sudo -n docker)
    kind_env=(env KIND_EXPERIMENTAL_PROVIDER=docker)
    proc_pattern='^(dockerd|containerd|containerd-shim.*|docker-proxy|runc)$'
    store=(/var/lib/docker /var/lib/containerd)
    version="$(docker --version | cut -d, -f1) (root daemon)"
    ;;
  podman)
    cli=(sudo -n podman)
    pull_opts=(--tls-verify=false)
    kind_env=(env KIND_EXPERIMENTAL_PROVIDER=podman)
    proc_pattern='^(conmon|podman|catatonit|netavark|aardvark-dns|pasta.*)$'
    store=(/var/lib/containers/storage)
    version="$(podman --version) (root, $(podman info --format '{{.Host.OCIRuntime.Name}}'))"
    ;;
  kiri)
    sudo -n systemctl start kiri.service
    stop_engine=(sudo -n systemctl stop kiri.service)
    cli=(sudo -n docker -H unix:///run/kiri/docker.sock)
    for _ in $(seq 50); do "${cli[@]}" version >/dev/null 2>&1 && break; sleep 0.2; done
    kind_env=(env DOCKER_HOST=unix:///run/kiri/docker.sock KIND_EXPERIMENTAL_PROVIDER=docker)
    proc_pattern='^(kiri|kiri-init)$'
    store=(/var/lib/kiri /var/lib/kiri-daemon)
    version="Kiri $(dpkg-query -W -f='${Version}' kiri-lite 2>/dev/null ||
      dpkg-query -W -f='${Version}' kiri 2>/dev/null) (root daemon)"
    ;;
  *) echo "unknown tool $tool" >&2; exit 2 ;;
esac
cleanup() {
  sudo -n "${kind_env[@]}" "$kind" delete cluster --name "$cluster" >/dev/null 2>&1 || true
  [ "${#stop_engine[@]}" -eq 0 ] || "${stop_engine[@]}" >/dev/null 2>&1 || true
  rm -rf "$work"
}
trap cleanup EXIT

now_ms() { local t="$EPOCHREALTIME"; t="${t/./}"; echo "${t:0:-3}"; }
drop_caches() { sync; sudo -n sh -c 'echo 3 > /proc/sys/vm/drop_caches'; sleep 2; }
# As dev/bench/run.sh: what processes and the kernel hold, without the page cache, and
# without the VM's own helpers, which a Linux host does not have.
bystanders="${BENCH_BYSTANDERS:-^(lima-guestagent|fwupd|fwupdmgr)$}"
pss_of() {
  local sum=0 pid kb
  for pid in "$@"; do
    kb="$(sudo -n awk '/^Pss:/{print $2}' "/proc/$pid/smaps_rollup" 2>/dev/null || echo 0)"
    sum=$((sum + ${kb:-0}))
  done
  echo "$sum"
}
held_kb() {
  local all bystander
  all="$(awk '/^(AnonPages|Shmem|Slab|KernelStack|PageTables|Percpu|VmallocUsed):/{s+=$2} END{print s}' /proc/meminfo)"
  local pids
  mapfile -t pids < <(ps -eo pid=,comm= | awk -v re="$bystanders" '$2 ~ re {print $1}')
  bystander="$(pss_of "${pids[@]}")"
  echo $((all - bystander))
}
cached_kb() { awk '/^Cached:/{print $2}' /proc/meminfo; }
settle() {
  local prev cur
  prev="$(held_kb)"
  for _ in $(seq 15); do
    sleep 2
    cur="$(held_kb)"
    [ $((prev - cur)) -gt 256 ] || return 0
    prev="$cur"
  done
}
# The tool's own processes: those in the host's PID namespace. The node runs containerd and
# runc of its own, which a name alone would count as Docker's. Only root sees the namespace of
# root's processes: without sudo, ps shows "-" for all of them, and every one would pass.
host_ns="$(sudo -n ps -o pidns= -p 1 | tr -d ' ')"
tool_pids() {
  sudo -n ps -eo pid=,pidns=,comm= |
    awk -v re="$proc_pattern" -v ns="$host_ns" '$2 == ns && $3 ~ re {print $1}'
}
tool_procs() { tool_pids | wc -l; }
tool_pss_kb() {
  local pids
  mapfile -t pids < <(tool_pids)
  pss_of "${pids[@]}"
}
store_kb() { sudo -n du -scxk "${store[@]}" 2>/dev/null | tail -1 | cut -f1; }

results="$out/kind-$tool.env"
echo "== kind $tool: $version" >&2
sudo -n "${kind_env[@]}" "$kind" delete cluster --name "$cluster" >/dev/null 2>&1 || true
"${cli[@]}" rmi -f "$image" >/dev/null 2>&1 || true
settle
base_store="$(store_kb)"
{
  echo "tool=$tool"
  echo "version=$version"
  echo "kind=$("$kind" version | awk '{print $2}')"
  echo "image=$image"
} >"$results"

# 1. The node image.
drop_caches
t0="$(now_ms)"
"${cli[@]}" pull "${pull_opts[@]}" "$image" >/dev/null
t1="$(now_ms)"
echo "pull_ms=$((t1 - t0))" >>"$results"
echo "store_after_pull_kb=$(($(store_kb) - base_store))" >>"$results"

# 2. The cluster.
settle
drop_caches
held0="$(held_kb)"
cache0="$(cached_kb)"
{
  echo "idle_procs=$(tool_procs)"
  echo "idle_pss_kb=$(tool_pss_kb)"
} >>"$results"
t0="$(now_ms)"
# shellcheck disable=SC2024 # the log is this user's, in this user's folder
if ! sudo -n "${kind_env[@]}" "$kind" create cluster --name "$cluster" --image "$image" \
  --config "$config" --wait 5m --kubeconfig "$work/kubeconfig" >"$work/create.log" 2>&1; then
  echo "create_failed=1" >>"$results"
  tail -5 "$work/create.log" | sed 's/^/create_error: /' >>"$results"
  cat "$work/create.log" >&2
  exit 1
fi
t1="$(now_ms)"
echo "create_ms=$((t1 - t0))" >>"$results"

# 3. Two minutes later.
sleep 120
{
  echo "nodes_ready=$(sudo -n kubectl --kubeconfig "$work/kubeconfig" get nodes --no-headers 2>/dev/null | grep -c ' Ready' || true)"
  echo "pods_running=$(sudo -n kubectl --kubeconfig "$work/kubeconfig" get pods -A --no-headers 2>/dev/null | grep -c ' Running' || true)"
  echo "held_kb=$(($(held_kb) - held0))"
  echo "page_cache_kb=$(($(cached_kb) - cache0))"
  echo "tool_procs=$(tool_procs)"
  echo "tool_pss_kb=$(tool_pss_kb)"
  echo "store_with_cluster_kb=$(($(store_kb) - base_store))"
} >>"$results"

# 4. Remove it.
t0="$(now_ms)"
sudo -n "${kind_env[@]}" "$kind" delete cluster --name "$cluster" >/dev/null 2>&1
t1="$(now_ms)"
echo "delete_ms=$((t1 - t0))" >>"$results"
"${cli[@]}" rmi -f "$image" >/dev/null 2>&1 || true
settle
echo "store_after_rmi_kb=$(($(store_kb) - base_store))" >>"$results"
cat "$results" >&2
