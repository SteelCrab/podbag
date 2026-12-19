#!/usr/bin/env bash
# Run with a private PID, mount and network namespace and a preloaded image archive.
set -euo pipefail
[[ $$ == 1 ]]
work=$1 podbag=$2 archive=$3 files=$4
# shellcheck source=dev/ci/swarm-namespace.sh
source "$(dirname "$0")/swarm-namespace.sh"
ip link add localnet type dummy
ip addr add 192.0.2.20/24 dev localnet
ip link set localnet up
mkdir -p "$work" "$files"
export PODBAG_DATA_DIR="$files/data" PODBAG_RUNTIME_DIR="$work/run" PODBAG_CONFIG_DIR="$work/config"
"$podbag" swarm init --advertise-addr 192.0.2.20 >/dev/null
trap '"$podbag" swarm leave --force >/dev/null' EXIT
"$podbag" load -i "$archive" >/dev/null

node=$("$podbag" node ls --format '{{.ID}}')
"$podbag" node update --label-add env=test "$node" >/dev/null
[[ $("$podbag" node inspect self --format '{{index .Spec.Labels "env"}}') == test ]]
printf 'private-value' | "$podbag" secret create credential - >/dev/null
printf 'sample-settings' | "$podbag" config create settings - >/dev/null
[[ $("$podbag" secret ls --format '{{.Name}}') == credential ]]
[[ $("$podbag" config inspect settings --format '{{.Spec.Name}}') == settings ]]
"$podbag" service create --detach --no-resolve-image --name workload --secret credential \
    --config source=settings,target=/settings --constraint node.labels.env==test nginx:alpine >/dev/null
wait_for() {
    for _ in {1..80}; do
        if "$@"; then return 0; fi
        sleep 0.5
    done
    return 1
}
running() { [[ $("$podbag" service ls --filter "name=$1" --format '{{.Replicas}}') == "$2/$2" ]]; }
wait_for running workload 1
id=$("$podbag" ps -q)
[[ $("$podbag" exec "$id" cat /run/secrets/credential) == private-value ]]
[[ $("$podbag" exec "$id" cat /settings) == sample-settings ]]
[[ -n $("$podbag" node ps "$node" -q) ]]
"$podbag" service update --detach --replicas 2 workload >/dev/null
wait_for running workload 2
"$podbag" service rollback --detach workload >/dev/null
wait_for running workload 1
"$podbag" service ps workload --no-trunc
"$podbag" service update --detach --limit-memory 64M --memory-swap 96M --memory-swappiness 15 --oom-score-adj 150 workload >/dev/null
limited() {
    local task
    task=$("$podbag" ps -q | head -1)
    [[ -n $task && $("$podbag" exec "$task" cat /proc/1/oom_score_adj 2>/dev/null) == 150 ]]
}
wait_for limited
limited_id=$("$podbag" ps -q | head -1)
curl -fsS --unix-socket "$PODBAG_RUNTIME_DIR/swarmkit/executor.sock" "http://localhost/containers/$limited_id/json" |
    jq -e '.HostConfig.MemorySwap == 100663296 and .HostConfig.OomScoreAdj == 150' >/dev/null
if "$podbag" service update --detach --memory-swappiness 101 workload >/dev/null 2>&1; then
    echo "Invalid swappiness accepted" >&2
    exit 1
fi
[[ $("$podbag" service inspect workload --format '{{.Spec.TaskTemplate.Resources.SwapBytes}}') == 100663296 ]]
[[ $("$podbag" service inspect workload --format '{{.Spec.TaskTemplate.Resources.MemorySwappiness}}') == 15 ]]
"$podbag" service rm workload >/dev/null
"$podbag" secret rm credential >/dev/null
"$podbag" config rm settings >/dev/null

printf '#!/bin/sh\necho batch-complete\n' | "$podbag" config create batch-entrypoint - >/dev/null
"$podbag" service create --detach --no-resolve-image --mode replicated-job --replicas 2 \
    --max-concurrent 1 --name batch --entrypoint /batch.sh \
    --config source=batch-entrypoint,target=/batch.sh,mode=0555 nginx:alpine >/dev/null
jobs_complete() {
    [[ $("$podbag" service ps batch --format '{{.CurrentState}}' | grep -c '^Complete') == 2 ]]
}
if ! wait_for jobs_complete; then
    "$podbag" service ps --no-trunc batch >&2
    "$podbag" ps -a >&2
    exit 1
fi
[[ $("$podbag" service ls --filter mode=replicated-job --format '{{.Name}}') == batch ]]
[[ -z $("$podbag" service ls --filter mode=global --format '{{.Name}}') ]]
[[ $("$podbag" service ps batch --filter desired-state=running -q | wc -l) -eq 0 ]]
timeout 15 "$podbag" service logs --raw batch >"$work/batch.log"
[[ $(grep -c batch-complete "$work/batch.log") == 2 ]]
"$podbag" service rm batch >/dev/null
"$podbag" config rm batch-entrypoint >/dev/null
echo "Verified two completed job replicas and the output from both tasks."

"$podbag" service create --detach --no-resolve-image --mode global --oom-score-adj 75 --name per-node nginx:alpine >/dev/null
wait_for running per-node 1
"$podbag" node update --availability drain "$node" >/dev/null
wait_for running per-node 0
"$podbag" node update --availability active "$node" >/dev/null
wait_for running per-node 1
"$podbag" service rm per-node >/dev/null
echo "Verified one task per active node and rescheduling after a drain."

cat >"$work/compose.yml" <<'COMPOSE'
version: "3.8"
services:
  web:
    image: nginx:alpine
    deploy:
      replicas: 2
COMPOSE
"$podbag" stack config -c "$work/compose.yml" | grep -q nginx:alpine
"$podbag" stack deploy --detach=false --quiet --resolve-image never -c "$work/compose.yml" example
wait_for running example_web 2
[[ $("$podbag" stack ls --format '{{.Name}}') == example ]]
[[ $("$podbag" stack services example --format '{{.Name}}') == example_web ]]
[[ -n $("$podbag" stack ps example -q) ]]
"$podbag" stack rm --detach=false example
echo "Verified node labels, service updates and rollback, secrets, configs and the stack lifecycle."

"$podbag" network create -d overlay --attachable standalone >/dev/null
"$podbag" network create -d overlay managed >/dev/null
if "$podbag" run -d --network managed nginx:alpine >/dev/null 2>&1; then
    echo "Non-attachable network accepted a standalone container" >&2
    exit 1
fi
server=$("$podbag" run -d --name web-alone --network standalone nginx:alpine)
if "$podbag" network disconnect standalone "$server" >/dev/null 2>&1; then
    echo "The primary overlay was disconnected" >&2
    exit 1
fi
"$podbag" run --rm --network standalone nginx:alpine sh -ec '
    if ! timeout 15 sh -c "until getent hosts web-alone >/dev/null; do sleep 0.5; done"; then
        echo "Failed to resolve web-alone on the standalone overlay within 15 seconds" >&2
        cat /etc/resolv.conf >&2
        exit 1
    fi
    exec wget -qO- --timeout=5 http://web-alone/
' | grep 'Welcome to nginx' >/dev/null
client=$("$podbag" run -d --network none nginx:alpine sleep 300)
"$podbag" network connect standalone "$client"
[[ $("$podbag" network inspect standalone --format '{{len .Containers}}') == 2 ]]
curl -fsS --unix-socket "$PODBAG_RUNTIME_DIR/docker.sock" "http://localhost/containers/$client/json" |
    jq -e '.NetworkSettings.Networks.standalone | (.IPAddress != "" and .EndpointID != "")' >/dev/null
server_ip=$("$podbag" network inspect standalone --format '{{json .Containers}}' |
    jq -er --arg id "$server" '.[$id].IPv4Address | split("/")[0]')
[[ $server_ip != 127.* && -n $server_ip ]]
"$podbag" exec "$client" wget -qO- --timeout=5 "http://$server_ip/" | grep -q 'Welcome to nginx'
"$podbag" network disconnect standalone "$client"
"$podbag" stop "$client" >/dev/null
"$podbag" network connect standalone "$client"
"$podbag" start "$client" >/dev/null
"$podbag" exec "$client" wget -qO- --timeout=5 "http://$server_ip/" | grep -q 'Welcome to nginx'
"$podbag" restart "$client" >/dev/null
"$podbag" exec "$client" wget -qO- --timeout=5 "http://$server_ip/" | grep -q 'Welcome to nginx'
"$podbag" network disconnect standalone "$client"
bridged=$("$podbag" create --network bridge nginx:alpine sleep 300)
"$podbag" network connect standalone "$bridged"
"$podbag" start "$bridged" >/dev/null
"$podbag" exec "$bridged" wget -qO- --timeout=5 "http://$server_ip/" | grep -q 'Welcome to nginx'
"$podbag" rm -f "$server" "$client" "$bridged" >/dev/null
"$podbag" network rm standalone managed >/dev/null

api_socket="$PODBAG_RUNTIME_DIR/docker.sock"
local_id=$(curl -fsS --unix-socket "$api_socket" -H 'Content-Type: application/json' -d '{"Name":"duplicate","Driver":"bridge"}' http://localhost/networks/create | jq -er .Id)
overlay_id=$("$podbag" network create -d overlay duplicate)
status=$(curl -sS -o /dev/null -w '%{http_code}' --unix-socket "$api_socket" -X DELETE http://localhost/networks/duplicate)
[[ $status == 400 ]]
for id in "$local_id" "$overlay_id"; do
    curl -fsS --unix-socket "$api_socket" -X DELETE "http://localhost/networks/$id"
done
echo "Ambiguous network deletion preserved both networks until deletion by ID."
echo "Verified standalone overlay DNS, HTTP, live and stopped attachments, restart and manager authorization."

"$podbag" network create -d overlay --attachable retained >/dev/null
standalone=$("$podbag" run -d --network retained nginx:alpine)
"$podbag" swarm leave --force
trap - EXIT
[[ $("$podbag" exec "$standalone" cat /proc/1/comm) == nginx ]]
"$podbag" rm -f "$standalone" >/dev/null
echo "Leaving the Swarm preserved the standalone container."
