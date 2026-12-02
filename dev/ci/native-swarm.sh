#!/usr/bin/env bash
# Exercise the native CLI against a private rootless Podbag store.
set -euo pipefail
# shellcheck source=dev/ci/pull-image.sh
source "$(dirname "$0")/pull-image.sh"
podbag=${1:-podbag}
work=$(mktemp -d)
files=$(mktemp -d "${RUNNER_TEMP:-$PWD}/pb-native-data.XXXXXXXX")
export PODBAG_DATA_DIR="$files" PODBAG_RUNTIME_DIR="$work/run" PODBAG_CONFIG_DIR="$work/config"

cleanup() {
    if [[ -e $PODBAG_DATA_DIR/swarmkit/node.json ]]; then
        "$podbag" swarm leave --force >/dev/null 2>&1 || true
    fi
    local id
    while read -r id; do
        [[ -z $id ]] || "$podbag" rm -f "$id" >/dev/null
    done < <("$podbag" ps -aq)
    rm -rf -- "$work" "$files"
}
trap cleanup EXIT

# Fail the test if the native workflow calls a Docker CLI, even on a runner that has one.
mkdir "$work/bin"
cat > "$work/bin/docker" <<'EOF'
#!/bin/sh
touch "$PODBAG_DOCKER_CALL"
exit 97
EOF
chmod +x "$work/bin/docker"
export PODBAG_DOCKER_CALL="$work/docker-invoked" PATH="$work/bin:$PATH"

"$podbag" swarm init >/dev/null
if "$podbag" swarm init; then
    echo "A second init unexpectedly succeeded" >&2
    exit 1
fi
# CI can prefetch the same official image from a mirror before using its short name.
if [[ -n ${PODBAG_TEST_NGINX_IMAGE:-} ]]; then
    PODBAG_TEST_NGINX_IMAGE=$(pull_test_image "$PODBAG_TEST_NGINX_IMAGE" "$podbag")
    if [[ $PODBAG_TEST_NGINX_IMAGE != docker.io/library/nginx:alpine ]]; then
        "$podbag" tag "$PODBAG_TEST_NGINX_IMAGE" nginx:alpine
    fi
fi
"$podbag" service create --name web --replicas 1 nginx:alpine

verify_web() {
    local expected=$1 ids id
    ids=$("$podbag" ps -q)
    mapfile -t tasks < <(printf '%s' "$ids")
    [[ ${#tasks[@]} == "$expected" ]]
    for id in "${tasks[@]}"; do
        "$podbag" exec "$id" sh -ec 'for attempt in 1 2 3 4 5; do
            if wget -qO- http://127.0.0.1/ | grep -q "Welcome to nginx"; then exit 0; fi
            sleep 1
        done; exit 1'
    done
    "$podbag" ps
    echo "Verified $expected running Nginx replica(s) serving HTTP."
}

verify_web 1
first=$("$podbag" ps -q)
"$podbag" service scale web=3
verify_web 3
"$podbag" ps -q | grep -Fx "$first"
for count in 10 2; do
    "$podbag" service scale "web=$count"
    verify_web "$count"
done
"$podbag" service scale web=0
test -z "$("$podbag" ps -q)"
echo "Verified zero running Nginx replicas."
printf 'rootless-credential' | "$podbag" secret create worker-key - >/dev/null
"$podbag" service create --detach --no-resolve-image --name mapped \
    --secret source=worker-key,target=key,uid=101,gid=101,mode=0440 nginx:alpine >/dev/null
for _ in {1..60}; do
    if [[ $("$podbag" service ls --filter name=mapped --format '{{.Replicas}}') == 1/1 ]]; then break; fi
    sleep 0.5
done
id=$("$podbag" ps -q)
[[ $("$podbag" exec "$id" stat -c '%u:%g:%a' /run/secrets/key) == '101:101:440' ]]
echo "Verified mapped secret ownership on a rootless worker."
"$podbag" service create --detach --replicas 0 --name pinned "${PODBAG_TEST_NGINX_IMAGE:-nginx:alpine}" >/dev/null
pinned=$("$podbag" service inspect pinned --format '{{.Spec.TaskTemplate.ContainerSpec.Image}}')
[[ "$pinned" =~ @sha256:[[:xdigit:]]{64}$ ]]
echo "Verified the manager pinned the multi-platform image by its registry digest."
"$podbag" swarm leave --force
test ! -e "$PODBAG_DOCKER_CALL"
echo "Verified the native workflow completed without invoking the Docker CLI."
