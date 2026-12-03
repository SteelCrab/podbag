#!/usr/bin/env bash
# Exercise the macOS frontend and its bundled Linux guest in a private VM.
set -euo pipefail
# shellcheck source=dev/ci/pull-image.sh
source "$(dirname "$0")/pull-image.sh"
podbag=${1:?podbag executable required}
work=$(mktemp -d "${TMPDIR:-/tmp}/podbag-mac-swarm.XXXXXXXX")
export PODBAG_MAC_HOME="$work/home"
cleanup() {
    "$podbag" vm stop >/dev/null 2>&1 || true
    rm -rf -- "$work"
}
trap cleanup EXIT
if [[ -n ${2:-} ]]; then
    "$podbag" load <"$2" >/dev/null
else
    image=$(pull_test_image "${PODBAG_TEST_NGINX_IMAGE:-nginx:alpine}" "$podbag")
    if [[ $image != docker.io/library/nginx:alpine ]]; then "$podbag" tag "$image" nginx:alpine; fi
fi
"$podbag" swarm init >/dev/null
"$podbag" service create --name web --replicas 1 nginx:alpine
wait_http() {
    local url=$1
    shift
    # The container shell expands the probe variables.
    # shellcheck disable=SC2016
    "$podbag" "$@" sh -ec '
        for attempt in $(seq 1 20); do
            if page=$(wget -qO- -T 3 "$1") && printf "%s\n" "$page" | grep -Fq "Welcome to nginx"; then
                exit 0
            fi
            sleep 1
        done
        echo "Nginx did not serve its welcome page at $1" >&2
        exit 1
    ' sh "$url"
    echo "Nginx served HTTP at $url"
}
check_web() {
    local ids count=0
    ids=$("$podbag" ps -q)
    for id in $ids; do
        wait_http http://127.0.0.1/ exec "$id"
        count=$((count+1))
    done
    [[ $count == "$1" ]]
    echo "Running Nginx replicas serving HTTP in the macOS guest: $count"
}
check_web 1
"$podbag" service scale web=3
check_web 3
"$podbag" network create -d overlay --attachable app >/dev/null
"$podbag" run -d --network app -p 18081:80 --name frontend nginx:alpine >/dev/null
wait_http http://127.0.0.1:18081/ run --rm --network host nginx:alpine
wait_http http://frontend/ run --rm --network app nginx:alpine
"$podbag" service create --name vip-test --network app --publish published=18080,target=80 nginx:alpine >/dev/null
wait_http http://vip-test/ run --rm --network app nginx:alpine
wait_http http://127.0.0.1:18080/ run --rm --network host nginx:alpine
"$podbag" service rm vip-test >/dev/null
"$podbag" rm -f frontend >/dev/null
"$podbag" network rm app >/dev/null
"$podbag" swarm leave --force
echo "Verified overlay DNS, service VIP, ingress and standalone published-port HTTP in the macOS guest."
