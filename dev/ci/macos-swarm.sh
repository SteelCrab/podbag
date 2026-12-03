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
check_web() {
    local ids count=0
    ids=$("$podbag" ps -q)
    for id in $ids; do
        "$podbag" exec "$id" sh -ec 'for n in 1 2 3 4 5; do
            if wget -qO- http://127.0.0.1/ | grep -q "Welcome to nginx"; then exit 0; fi
            sleep 1
        done; exit 1'
        count=$((count+1))
    done
    [[ $count == "$1" ]]
    echo "The macOS guest has $count running Nginx replicas serving HTTP."
}
check_web 1
"$podbag" service scale web=3
check_web 3
"$podbag" network create -d overlay --attachable app >/dev/null
"$podbag" run -d --network app -p 18081:80 --name frontend nginx:alpine >/dev/null
"$podbag" run --rm --network host nginx:alpine wget -qO- -T 5 http://127.0.0.1:18081/ | grep -q "Welcome to nginx"
"$podbag" run --rm --network app nginx:alpine wget -qO- -T 5 http://frontend/ | grep -q "Welcome to nginx"
"$podbag" service create --name vip-test --network app --publish published=18080,target=80 nginx:alpine >/dev/null
"$podbag" run --rm --network app nginx:alpine wget -qO- -T 5 http://vip-test/ | grep -q "Welcome to nginx"
"$podbag" run --rm --network host nginx:alpine wget -qO- -T 5 http://127.0.0.1:18080/ | grep -q "Welcome to nginx"
"$podbag" service rm vip-test >/dev/null
"$podbag" rm -f frontend >/dev/null
"$podbag" network rm app >/dev/null
"$podbag" swarm leave --force
echo "Verified overlay DNS, service VIP, ingress and standalone published-port HTTP in the macOS guest."
