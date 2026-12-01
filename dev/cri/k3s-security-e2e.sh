#!/bin/sh
# Security checks on a k3s + podbag cluster (dev/cri/k3s.sh start): a Localhost seccomp
# profile, AppArmor profiles where AppArmor is on, SELinux labels where SELinux is on.
# Runs as root, on the node.
#
# usage: sudo dev/cri/k3s-security-e2e.sh K3S
set -eu
k3s=${1:?usage: k3s-security-e2e.sh K3S}
ns=pbg-sec
k() { "$k3s" kubectl -n $ns "$@"; }
# attr POD [-c CONTAINER] FILE: a process attribute file, without SELinux's NUL.
attr() { k exec "$@" 2>&1 | tr -d '\000'; }
seccomp_dir=/var/lib/kubelet/seccomp/podbag-e2e
aa_name=podbag-e2e-deny-write
aa_file=/tmp/$aa_name
apparmor=no
if grep -q '^Y' /sys/module/apparmor/parameters/enabled 2>/dev/null; then apparmor=yes; fi
selinux=no
if [ -e /sys/fs/selinux/enforce ]; then selinux=yes; fi

fail() {
  echo "FAIL: $1"
  k get pods -o wide || true
  k describe pods | tail -80 || true
  exit 1
}
# check NAME OUTPUT PATTERN: the output has the (basic) pattern.
check() {
  if ! printf '%s\n' "$2" | grep -q -- "$3"; then
    echo "FAIL: $1: expected '$3' in:"
    printf '%s\n' "$2"
    fail "$1"
  fi
  echo "ok: $1"
}
# check_re NAME OUTPUT REGEX: the output matches the extended regex.
check_re() {
  if ! printf '%s\n' "$2" | grep -Eq -- "$3"; then
    echo "FAIL: $1: expected /$3/ in:"
    printf '%s\n' "$2"
    fail "$1"
  fi
  echo "ok: $1"
}
# waiting_reason POD: wait up to 60 s for its first container to wait with a reason.
waiting_reason() {
  i=0
  while [ $i -lt 60 ]; do
    r=$(k get pod "$1" -o jsonpath='{.status.containerStatuses[0].state.waiting.reason}' 2>/dev/null || true)
    case "$r" in "" | ContainerCreating) ;; *) echo "$r"; return ;; esac
    i=$((i + 1))
    sleep 1
  done
  echo "(no reason after 60 s)"
}
cleanup() {
  "$k3s" kubectl delete namespace $ns --wait=false >/dev/null 2>&1 || true
  if [ $apparmor = yes ] && [ -f "$aa_file" ]; then
    apparmor_parser -R "$aa_file" >/dev/null 2>&1 || true
    rm -f "$aa_file"
  fi
  rm -rf "$seccomp_dir"
}
trap cleanup EXIT

# Left from an earlier run: gone first.
"$k3s" kubectl delete namespace $ns --ignore-not-found --timeout=180s
"$k3s" kubectl create namespace $ns
# Pods need the namespace's default service account, which comes a moment later.
i=0
until k get serviceaccount default >/dev/null 2>&1; do
  i=$((i + 1)); [ $i -lt 60 ] || break; sleep 1
done

# ----- seccomp -----
mkdir -p "$seccomp_dir"
cat >"$seccomp_dir/deny-mkdir.json" <<'EOF'
{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}
EOF
k apply -f - <<'EOF'
apiVersion: v1
kind: Pod
metadata: {name: seccomp}
spec:
  restartPolicy: Never
  containers:
  - name: c
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
    securityContext:
      seccompProfile: {type: Localhost, localhostProfile: podbag-e2e/deny-mkdir.json}
---
apiVersion: v1
kind: Pod
metadata: {name: seccomp-bad}
spec:
  restartPolicy: Never
  containers:
  - name: c
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
    securityContext:
      seccompProfile: {type: Localhost, localhostProfile: podbag-e2e/missing.json}
EOF
k wait --for=condition=Ready pod/seccomp --timeout=180s || fail "seccomp pod ready"
check "seccomp: mkdir is denied" "$(k exec seccomp -- mkdir /tmp/x 2>&1 || true)" \
  'Operation not permitted'
check "seccomp: other calls work" "$(k exec seccomp -- sh -c 'touch /tmp/y && echo wrote')" 'wrote'
check "seccomp: a missing profile fails the create" "$(waiting_reason seccomp-bad)" \
  'CreateContainerError'
check "seccomp: the error names the profile" "$(k describe pod seccomp-bad)" \
  'cannot read the seccomp profile'

# ----- AppArmor -----
if [ $apparmor = yes ]; then
  cat >"$aa_file" <<EOF
profile $aa_name flags=(attach_disconnected) {
  file,
  signal,
  capability,
  network,
  umount,
  deny /tmp/** w,
}
EOF
  apparmor_parser -r "$aa_file"
  k apply -f - <<'EOF'
apiVersion: v1
kind: Pod
metadata: {name: aa}
spec:
  restartPolicy: Never
  terminationGracePeriodSeconds: 30
  containers:
  - name: default
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
  - name: local
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
    securityContext:
      appArmorProfile: {type: Localhost, localhostProfile: podbag-e2e-deny-write}
  - name: none
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
    securityContext:
      appArmorProfile: {type: Unconfined}
---
apiVersion: v1
kind: Pod
metadata: {name: aa-missing}
spec:
  restartPolicy: Never
  containers:
  - name: c
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
    securityContext:
      appArmorProfile: {type: Localhost, localhostProfile: podbag-e2e-missing}
EOF
  k wait --for=condition=Ready pod/aa --timeout=180s || fail "aa pod ready"
  check "apparmor: default profile" "$(k exec aa -c default -- cat /proc/1/attr/current)" \
    '^podbag-default (enforce)$'
  check "apparmor: default profile in exec" \
    "$(k exec aa -c default -- cat /proc/self/attr/current)" '^podbag-default (enforce)$'
  check "apparmor: Localhost profile denies" \
    "$(k exec aa -c local -- sh -c 'echo x > /tmp/f' 2>&1 || true)" 'Permission denied'
  check "apparmor: Localhost profile" "$(k exec aa -c local -- cat /proc/1/attr/current)" \
    "^$aa_name (enforce)\$"
  # Unconfined keeps podbag's own label: unconfined, or a profile in unconfined mode.
  check_re "apparmor: Unconfined" "$(k exec aa -c none -- cat /proc/1/attr/current)" \
    '^(unconfined|.* \(unconfined\))$'
  check "apparmor: podbag-default is loaded" \
    "$(grep '^podbag-default ' /sys/kernel/security/apparmor/profiles)" '^podbag-default (enforce)$'
  check "apparmor: a missing profile fails the create" "$(waiting_reason aa-missing)" \
    'CreateContainerError'
  check "apparmor: the error names the profile" "$(k describe pod aa-missing)" 'is not loaded'
  start=$(date +%s)
  k delete pod aa --wait
  end=$(date +%s)
  check_re "apparmor: SIGTERM stops confined containers ($((end - start)) s)" \
    "$((end - start))" '^([0-9]|1[0-4])$'
else
  echo "skipped: AppArmor is off"
fi

# ----- SELinux -----
if [ $selinux = yes ]; then
  k apply -f - <<'EOF'
apiVersion: v1
kind: Pod
metadata: {name: se}
spec:
  restartPolicy: Never
  securityContext:
    seLinuxOptions: {level: "s0:c123,c456"}
  volumes:
  - {name: data, emptyDir: {}}
  containers:
  - name: a
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
    volumeMounts: [{name: data, mountPath: /data}]
  - name: b
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
---
apiVersion: v1
kind: Pod
metadata: {name: se-default}
spec:
  restartPolicy: Never
  containers:
  - name: c
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
---
apiVersion: v1
kind: Pod
metadata: {name: se-img}
spec:
  restartPolicy: Never
  containers:
  - name: c
    image: busybox:1.37
    command: [sh, -c, 'trap "exit 0" TERM; while :; do sleep 1; done']
    volumeMounts: [{name: img, mountPath: /img}]
  volumes:
  - {name: img, image: {reference: "docker.io/library/alpine:3.20", pullPolicy: IfNotPresent}}
EOF
  k wait --for=condition=Ready pod/se pod/se-default pod/se-img --timeout=180s ||
    fail "selinux pods ready"
  label=system_u:system_r:container_t:s0:c123,c456
  check "selinux: process label" "$(attr se -c a -- cat /proc/1/attr/current)" "^$label$"
  check "selinux: exec label" "$(attr se -c a -- cat /proc/self/attr/current)" "^$label"
  check "selinux: the pod's other container" "$(attr se -c b -- cat /proc/1/attr/current)" \
    "^$label"
  check "selinux: the emptyDir is writable" \
    "$(k exec se -c a -- sh -c 'echo x > /data/f && cat /data/f')" '^x$'
  uid=$(k get pod se -o jsonpath='{.metadata.uid}')
  check "selinux: the emptyDir is relabelled" \
    "$(ls -Zd /var/lib/kubelet/pods/$uid/volumes/kubernetes.io~empty-dir/data)" \
    'container_file_t:s0:c123,c456'
  check_re "selinux: both containers run labelled" \
    "$(ps -eZ | grep -c 'container_t:s0:c123,c456')" '^([2-9]|[1-9][0-9]+)$'
  check_re "selinux: a pod without options gets its own level" \
    "$(attr se-default -- cat /proc/1/attr/current)" \
    '^system_u:system_r:container_t:s0:c[0-9]+,c[0-9]+$'
  # An image volume: container_t reads it (the image's files are labelled
  # container_ro_file_t; a composefs overlay gets the container's file label).
  check "selinux: an image volume is readable" \
    "$(k exec se-img -- cat /img/etc/alpine-release 2>&1)" '^3\.20'
else
  echo "skipped: SELinux is off"
fi

echo "all security checks passed"
