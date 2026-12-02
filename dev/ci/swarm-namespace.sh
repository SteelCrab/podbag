# shellcheck shell=bash
# Called by PID 1 after unshare creates the lab's mount and network namespaces.
mount --make-rprivate /
mount -t tmpfs tmpfs /run
# containerd uses this directory for runc exec requests. The host's directory
# disappeared when the lab mounted its own /run.
export XDG_RUNTIME_DIR=/run/swarm-runtime
mkdir -m 0700 "$XDG_RUNTIME_DIR"
ip link set lo up
