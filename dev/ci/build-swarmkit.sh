#!/bin/sh
set -eu
mode=${1:?give an output binary path or --test}
shift
# Build from the locked modules. An external namespace can already contain a
# bridge interface created by Podbag. Patch the private vendor copy only.
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
cp swarmkit/*.go swarmkit/go.mod swarmkit/go.sum "$tmp/"
go -C "$tmp" mod vendor
patch -s -d "$tmp/vendor/github.com/docker/docker/libnetwork" -p0 < swarmkit/libnetwork-agent.patch
patch -s -d "$tmp/vendor/github.com/docker/docker/libnetwork/osl" -p0 < swarmkit/osl-external-interfaces.patch
patch -s -d "$tmp/vendor" -p0 < swarmkit/service-resources.patch
patch -s -d "$tmp/vendor/github.com/docker/docker/libnetwork/drivers/overlay" -p0 < swarmkit/legacy-ipv4-spi.patch
# The pre-module networkdb package uses the Go 1.18 any alias.
export CGO_ENABLED=0
lang='github.com/docker/docker/libnetwork/networkdb=-lang=go1.18'
if [ "$mode" = --test ]; then
    go -C "$tmp" test -vet=off -mod=vendor -gcflags="$lang" "$@" .
    exit
fi
case $mode in /*) out=$mode ;; *) out="$PWD/$mode";; esac
go -C "$tmp" build -mod=vendor -trimpath -gcflags="$lang" \
    -ldflags='-s -w' -o "$out" .
