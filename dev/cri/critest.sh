#!/bin/sh
# The CRI validation suite (critest from cri-tools) against `podbag cri serve`, with the
# tests podbag fails by design skipped (each with its reason below). Runs on
# Linux as root; needs critest, the CNI plugins (bridge, host-local, portmap) and network.
#
# usage: sudo dev/cri/critest.sh PODBAG CRITEST [CNI_BIN_DIR] [extra critest flags...]
set -eu
podbag=${1:?usage: critest.sh PODBAG CRITEST [CNI_BIN_DIR] [flags...]}
critest=${2:?usage: critest.sh PODBAG CRITEST [CNI_BIN_DIR] [flags...]}
cni_bin=${3:-/opt/cni/bin}
shift 3 2>/dev/null || shift $#
dir=$(mktemp -d /tmp/pbg-critest.XXXXXX)
sock=$dir/cri.sock
mkdir "$dir/net.d"
cat >"$dir/net.d/10-critest.conflist" <<EOF
{
  "cniVersion": "1.0.0",
  "name": "pbgcritest",
  "plugins": [
    {"type": "bridge", "bridge": "pbgcrit0", "isGateway": true, "ipMasq": true,
     "ipam": {"type": "host-local", "ranges": [[{"subnet": "10.233.78.0/24"}]],
              "routes": [{"dst": "0.0.0.0/0"}], "dataDir": "$dir/ipam"}},
    {"type": "portmap", "capabilities": {"portMappings": true}}
  ]
}
EOF
"$podbag" cri serve --socket "$sock" --cni-conf-dir "$dir/net.d" --cni-bin-dir "$cni_bin" \
  >"$dir/serve.log" 2>&1 &
pid=$!
cleanup() {
  crictl --config /dev/null -r "unix://$sock" rmp -fa >/dev/null 2>&1 || true
  kill $pid 2>/dev/null || true
  wait $pid 2>/dev/null || true
  ip link del pbgcrit0 2>/dev/null || true
  rm -rf "$dir"
}
trap cleanup EXIT
i=0
while [ ! -S "$sock" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done

# Skipped, and why:
# - UserNamespaces "runtime should support NamespaceMode_POD": critest maps the pod to
#   host IDs below 65536. podbag refuses those (they belong to the host's users); the
#   kubelet maps pods from 65536 up.
# - Image Volume "should correctly mount image and enforce read-only": critest wants a
#   program in the image volume to run. podbag mounts image volumes noexec.
# - SELinux "privileged ... should error on create with wrong options": podbag does not
#   check the SELinux options of a container in a privileged pod (it runs as spc_t).
# critest v1.37.0 has no specs for checkpoints or runtime handlers (its --runtime-handler
# flag runs every spec with one handler), and registers its SELinux specs only where
# SELinux is on. There, run this script as system_u (for example with systemd-run): a
# privileged container and the pod's own process get podbag's SELinux user and role.
skip='NamespaceMode_POD|should correctly mount image and enforce read-only|is privileged should error on create with wrong options'
"$critest" --runtime-endpoint "unix://$sock" --image-endpoint "unix://$sock" \
  --ginkgo.skip "$skip" "$@"
