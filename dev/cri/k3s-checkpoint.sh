#!/bin/sh
# Checkpoint a counter pod through the kubelet's API, read the archive with checkpointctl,
# and restore it into a new pod with crictl. Runs as root on the node of dev/cri/k3s.sh.
# The kubelet stops pods it did not make, so the restore runs after k3s is stopped (the
# pods keep running, and the CNI configuration stays). PODBAG_CRI_SOCKET names podbag's
# socket when it is not /run/podbag/cri.sock.
#
# usage: sudo dev/cri/k3s-checkpoint.sh K3S
set -eu
k3s=${1:?usage: k3s-checkpoint.sh K3S}
k() { "$k3s" kubectl "$@"; }
sock=${PODBAG_CRI_SOCKET:-/run/podbag/cri.sock}
c() { crictl --config /dev/null -r "unix://$sock" -i "unix://$sock" "$@"; }
tls=/var/lib/rancher/k3s/server/tls
work=$(mktemp -d /tmp/pbg-checkpoint.XXXXXX)
ok() { echo "ok: $*"; }

node=$(k get nodes -o jsonpath='{.items[0].metadata.name}')
k get --raw "/api/v1/nodes/$node/proxy/metrics" | grep 'kubernetes_feature_enabled{name="ContainerCheckpoint"' | grep -q ' 1$'
ok "the kubelet has ContainerCheckpoint on"

# A new cluster makes the default service account a moment after the node is ready.
i=0
until k get serviceaccount default >/dev/null 2>&1; do
  i=$((i + 1)); [ $i -lt 60 ] || exit 1; sleep 1
done
k delete pod counter --ignore-not-found --wait=true
k apply -f - <<'YAML'
apiVersion: v1
kind: Pod
metadata: {name: counter}
spec:
  containers:
  - name: counter
    image: busybox:1.36
    command: [sh, -c, 'i=0; while true; do echo $i; echo $i > /tmp/count; i=$((i+1)); sleep 1; done']
YAML
k wait --for=condition=Ready pod/counter --timeout=180s
sleep 5

out=$(curl -sk --cert "$tls/client-kube-apiserver.crt" --key "$tls/client-kube-apiserver.key" \
  -X POST https://localhost:10250/checkpoint/default/counter/counter)
echo "$out"
archive=$(echo "$out" | jq -r '.items[0]')
[ -f "$archive" ] && [ "$(stat -c %a "$archive")" = 600 ]
ok "the kubelet wrote $archive"
k get pod counter -o jsonpath='{.status.phase}' | grep -qx Running
ok "the pod still runs"

checkpointctl show "$archive" | tee "$work/show"
grep -q counter "$work/show" && grep -q podbag "$work/show"
# busybox's sh sleeps without a child (a builtin): the tree is the shell.
checkpointctl inspect --ps-tree "$archive" | grep -q '\[1\]  sh'
ok "checkpointctl reads the archive"

pkill -TERM -x k3s-server || pkill -TERM -f "$k3s server" || true
i=0
while pgrep -f "$k3s server" >/dev/null || pgrep -x k3s-server >/dev/null; do
  i=$((i + 1)); [ $i -lt 30 ] || exit 1; sleep 1
done

at=$(tar -xOf "$archive" rootfs-diff.tar | tar -xO tmp/count)
tar -xOf "$archive" podbag.json >"$work/podbag.json"
# The kubelet's mounts of the old pod (hosts, termination log, token): new files here.
jq -r '.mounts[] | select(.from_spec) | select(.key != "/etc/hostname" and .key != "/etc/resolv.conf" and .key != "/dev/shm") | "\(.dir) \(.key)"' \
  "$work/podbag.json" | while read -r dir key; do
  if [ "$dir" = true ]; then mkdir -p "$work/mnt$key"; else mkdir -p "$(dirname "$work/mnt$key")"; : >"$work/mnt$key"; fi
done
mounts=$(jq -c --arg w "$work/mnt" '[.mounts[] | select(.from_spec) | select(.key != "/etc/hostname" and .key != "/etc/resolv.conf" and .key != "/dev/shm") | {container_path: .key, host_path: ($w + .key)}]' "$work/podbag.json")
mkdir -p "$work/logs"
cat >"$work/pod.json" <<JSON
{"metadata": {"name": "counter-restored", "namespace": "default", "uid": "counter-restored-1"},
 "log_directory": "$work/logs",
 "linux": {"security_context": {"namespace_options": {"pid": 1}}}}
JSON
cat >"$work/ctr.json" <<JSON
{"metadata": {"name": "counter"}, "image": {"image": "$archive"},
 "log_path": "counter/0.log", "mounts": $mounts}
JSON
pod=$(c runp "$work/pod.json")
ctr=$(c create "$pod" "$work/ctr.json" "$work/pod.json")
c inspect "$ctr" | grep -q CONTAINER_CREATED
c start "$ctr"
sleep 3
c inspect "$ctr" | grep -q CONTAINER_RUNNING
now=$(c exec "$ctr" cat /tmp/count)
[ "$now" -gt "$at" ]
c logs "$ctr" | awk 'NR == 1 && $1 != 0 {exit 1} NR > 1 && $1 < prev {exit 1} {prev = $1}'
ok "the restored counter goes on from $at (now $now)"
c stop -t 2 "$ctr" && c inspect "$ctr" | grep -q CONTAINER_EXITED
c rm "$ctr" && c stopp "$pod" && c rmp "$pod"
ok "stop and removal work"
rm -rf "$work"
