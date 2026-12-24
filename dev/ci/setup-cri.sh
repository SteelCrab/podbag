#!/usr/bin/env bash
# Prepare a GitHub Ubuntu runner for podbag's Kubernetes runtime tests: crictl and critest
# (cri-tools), the CNI plugins, k3s, runc for the runtime handler tests, tmux for a restore
# test, and CRIU for the checkpoint tests where Ubuntu has a package of it. After
# dev/ci/setup.sh.
#
# usage: dev/ci/setup-cri.sh
set -euo pipefail

cri_tools=v1.37.0
cni=v1.10.0
k3s=v1.37.2+k3s1

case "$(uname -m)" in
  x86_64) arch=amd64 k3s_file=k3s ;;
  aarch64) arch=arm64 k3s_file=k3s-arm64 ;;
  *) echo "setup-cri: no downloads for $(uname -m)" >&2; exit 2 ;;
esac
fetch() { curl -fsSL --retry 5 --retry-delay 3 "$1"; }

sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
  runc apparmor iptables tmux >/dev/null
# The checkpoint tests skip themselves without CRIU.
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends criu \
  >/dev/null 2>&1 || echo "no criu package for this Ubuntu: the checkpoint tests are skipped"

tools=https://github.com/kubernetes-sigs/cri-tools/releases/download/$cri_tools
for tool in crictl critest; do
  fetch "$tools/$tool-$cri_tools-linux-$arch.tar.gz" | sudo tar -xz -C /usr/local/bin "$tool"
done
sudo mkdir -p /opt/cni/bin
fetch "https://github.com/containernetworking/plugins/releases/download/$cni/cni-plugins-linux-$arch-$cni.tgz" |
  sudo tar -xz -C /opt/cni/bin
fetch "https://github.com/k3s-io/k3s/releases/download/${k3s/+/%2B}/$k3s_file" >/tmp/k3s
sudo install -m 0755 /tmp/k3s /usr/local/bin/k3s
rm -f /tmp/k3s

uname -r
crictl --version
critest --version
k3s --version
runc --version
criu --version 2>/dev/null || true
