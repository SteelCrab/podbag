#!/usr/bin/env bash
# The parent runs this script as PID 1 in disposable mount and network namespaces.
set -euo pipefail
[[ $$ == 1 ]]
# shellcheck source=dev/ci/swarm-namespace.sh
source "$(dirname "$0")/swarm-namespace.sh"

work=$1
podbag=$2
archive=$3
data=$4
mode=${5:-plain}
docker_addr=192.0.2.10
podbag_addr=192.0.2.11
docker_data=198.51.100.10
podbag_data=198.51.100.11
options=()
if [[ $mode != plain ]]; then options=(--opt encrypted); fi
if [[ $mode == encrypted ]]; then
    # Docker 29 installs its inbound IPsec policy for its local control IP.
    # Podbag advertises a distinct data address on this mixed cluster.
    docker_data=$docker_addr
    podbag_data=192.0.2.12
fi

ip netns add dockerlab
ip -n dockerlab link set lo up
link_pair() {
    local podbag_link=$1 docker_link=$2 podbag_ip=$3 docker_ip=$4
    ip link add "$podbag_link" type veth peer name "$docker_link" netns dockerlab
    ip addr add "$podbag_ip/24" dev "$podbag_link"
    ip link set "$podbag_link" up
    ip -n dockerlab addr add "$docker_ip/24" dev "$docker_link"
    ip -n dockerlab link set "$docker_link" up
}
link_pair pbpeer dockerpeer "$podbag_addr" "$docker_addr"
if [[ $mode == encrypted ]]; then
    ip addr add "$podbag_data/24" dev pbpeer
    ip route replace "$docker_addr/32" dev pbpeer src "$podbag_data"
else
    link_pair pbdata dockerdata "$podbag_data" "$docker_data"
fi

export PODBAG_DATA_DIR="$data/podbag" PODBAG_RUNTIME_DIR="$work/run"
export PODBAG_CONFIG_DIR="$work/config" DOCKER_CONFIG="$work/docker-config"
export DOCKER_HOST="unix://$work/docker.sock"
if [[ $mode == podbag-encrypted ]]; then
    nsenter --net=/run/netns/dockerlab env PODBAG_DATA_DIR="$data/manager" \
        PODBAG_RUNTIME_DIR="$work/manager-run" PODBAG_CONFIG_DIR="$work/manager-config" \
        "$podbag" system service --socket "$work/docker.sock" --timeout 0 >"$work/docker.log" 2>&1 &
else
    nsenter --net=/run/netns/dockerlab dockerd -H "$DOCKER_HOST" --pidfile "$work/docker.pid" \
    --data-root "$data/docker" --exec-root "$work/exec" --bridge=none \
    --iptables=false --ip6tables=false --ip-forward=false --ip-masq=false --storage-driver=vfs >"$work/docker.log" 2>&1 &
fi

wait_for() {
    for _ in {1..90}; do
        if "$@"; then return 0; fi
        sleep 0.5
    done
    echo "Timed out waiting for $1 on the $mode overlay" >&2
    return 1
}
echo "Checking the $mode overlay on $(uname -r)."
docker_ready() { docker info >/dev/null 2>&1; }
wait_for docker_ready || { tail -20 "$work/docker.log" >&2; exit 1; }
if [[ $mode == podbag-encrypted ]]; then
    nsenter --net=/run/netns/dockerlab env PODBAG_DATA_DIR="$data/manager" \
        PODBAG_RUNTIME_DIR="$work/manager-run" PODBAG_CONFIG_DIR="$work/manager-config" \
        "$podbag" swarm init --listen-addr "$docker_addr:2377" --advertise-addr "$docker_addr" \
        --data-path-addr "$docker_data" --data-path-port 14789 >/dev/null
else
    docker swarm init --listen-addr "$docker_addr:2377" --advertise-addr "$docker_addr" \
    --data-path-addr "$docker_data" --data-path-port 14789 >/dev/null
fi
docker load -i "$archive" >/dev/null
"$podbag" load -i "$archive" >/dev/null
"$podbag" swarm join --listen-addr "$podbag_addr:2377" --advertise-addr "$podbag_addr" \
    --data-path-addr "$podbag_data" --token "$(docker swarm join-token -q worker)" "$docker_addr:2377" >/dev/null
docker network create -d overlay --internal "${options[@]}" app >/dev/null
docker service create --detach=true --no-resolve-image --name dockerweb --network app \
    --constraint "node.id==$(docker info --format '{{.Swarm.NodeID}}')" \
    --publish published=18080,target=80 nginx:alpine >/dev/null
docker service create --detach=true --no-resolve-image --name podweb --network app \
    --constraint "node.id==$(docker node ls -q --filter role=worker)" nginx:alpine >/dev/null
both_running() { [[ $(docker service ls --format '{{.Replicas}}' | grep -cx '1/1') == 2 ]]; }
wait_for both_running || { docker service ps --no-trunc podweb dockerweb >&2; exit 1; }

task_ip() {
    local task
    task=$(docker service ps -q --filter desired-state=running "$1")
    docker inspect "$task" --format '{{range .NetworksAttachments}}{{if eq .Network.Spec.Name "app"}}{{index .Addresses 0}}{{end}}{{end}}' | cut -d/ -f1
}
docker_ip=$(task_ip dockerweb)
podbag_ip=$(task_ip podweb)
docker_container=$(docker ps -q)
podbag_container=$("$podbag" ps -q)
if [[ -z $docker_ip || -z $podbag_ip || -z $docker_container || -z $podbag_container ]]; then
    echo "Missing overlay task address or container. Docker: $docker_ip $docker_container; Podbag: $podbag_ip $podbag_container" >&2
    exit 1
fi
cross_node_http() {
    "$podbag" exec "$podbag_container" wget -T 2 -qO- "http://$docker_ip/" | grep -q 'Welcome to nginx' &&
        docker exec "$docker_container" wget -T 2 -qO- "http://$podbag_ip/" | grep -q 'Welcome to nginx'
}
if ! wait_for cross_node_http; then
    # Show both directions and the VXLAN devices while the isolated namespaces still exist.
    docker version --format 'Engine {{.Server.Version}}'
    docker network inspect app --format 'Peers {{json .Peers}}'
    "$podbag" exec "$podbag_container" ip route
    docker exec "$docker_container" ip route
    "$podbag" exec "$podbag_container" wget -S -O /dev/null -T 3 "http://$docker_ip/" || true
    docker exec "$docker_container" wget -S -O /dev/null -T 3 "http://$podbag_ip/" || true
    for ns in /run/docker/netns/* "$work"/exec/netns/* "$PODBAG_RUNTIME_DIR"/swarmkit/libnetwork/netns/*; do
        [[ -e $ns ]] || continue
        nsenter --net="$ns" ip -d -s link show type vxlan
        nsenter --net="$ns" bridge fdb show
    done
    exit 1
fi
echo "Verified bidirectional Nginx HTTP over the $mode overlay on UDP port 14789."
ingress_http() { curl --noproxy '*' -fsS --max-time 2 "http://$podbag_addr:18080/" 2>/dev/null | grep -q 'Welcome to nginx'; }
wait_for ingress_http
echo "Verified a published port on the Podbag worker forwarded HTTP to the task on the other node."
docker service rm dockerweb podweb >/dev/null
if [[ $mode != podbag-encrypted ]]; then
    "$podbag" swarm leave
    exit 0
fi

# A worker stops for good. The Podbag manager marks it down and starts its task on
# another node. Both nodes are Podbag nodes in this mode.
manager_node=$(docker info --format '{{.Swarm.NodeID}}')
worker_node=$(docker node ls -q --filter role=worker)
task_runs_on() {
    curl -fsS --unix-socket "$work/docker.sock" -G http://localhost/v1.44/tasks \
        --data-urlencode 'filters={"service":["survivor"],"desired-state":["running"]}' |
        jq -e --arg node "$1" 'any(.[]; .NodeID == $node and .Status.State == "running")' >/dev/null
}
docker node update --availability drain "$manager_node" >/dev/null
docker service create --detach=true --no-resolve-image --name survivor nginx:alpine >/dev/null
wait_for task_runs_on "$worker_node" || { docker service ps --no-trunc survivor >&2; exit 1; }
docker node update --availability active "$manager_node" >/dev/null
worker_pid=$(cat "$PODBAG_RUNTIME_DIR/swarmkit/owner.pid")
[[ $(readlink "/proc/$worker_pid/exe") == *podbag-swarmkit* ]]
kill -KILL "$worker_pid"
ip link set pbpeer down
ip link set pbdata down
worker_down() { [[ $(docker node inspect "$worker_node" --format '{{.Status.State}}') == down ]]; }
wait_for worker_down || { docker node ls >&2; exit 1; }
wait_for task_runs_on "$manager_node" || { docker service ps --no-trunc survivor >&2; exit 1; }
manager_podbag() {
    nsenter --net=/run/netns/dockerlab env PODBAG_DATA_DIR="$data/manager" \
        PODBAG_RUNTIME_DIR="$work/manager-run" PODBAG_CONFIG_DIR="$work/manager-config" "$podbag" "$@"
}
replacement=$(manager_podbag ps -q)
[[ -n $replacement ]]
manager_podbag exec "$replacement" wget -T 2 -qO- http://127.0.0.1/ | grep -q 'Welcome to nginx'
docker node rm "$worker_node" >/dev/null
[[ $(docker node ls -q | wc -l) == 1 ]]
docker service rm survivor >/dev/null
echo "The Podbag manager moved the task of a worker that never returned to another node and removed the worker."
