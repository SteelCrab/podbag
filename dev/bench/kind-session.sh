#!/usr/bin/env bash
# One kind measurement session in the podbag-dev VM: dev/bench/kind.sh for every tool, in
# turn, in rounds (a figure is the median of its rounds), with lima's guest agent and the
# system's timers stopped, as dev/bench/session.sh does. Nothing else may run in the VM
# meanwhile.
#
# usage: dev/bench/kind-session.sh [results-dir]
# (BENCH_TOOLS: which tools, in order; BENCH_KIND_ROUNDS: how many rounds, default 3)
# Needs kind and kubectl in /usr/local/bin, `dev/vm.sh bench-setup` (and skopeo) and
# `dev/vm.sh static`.
set -u
here="$(cd "$(dirname "$0")" && pwd)"
out="${1:-$HOME/bench-results}"
node="${KIND_NODE:-v1.35.8}"
mkdir -p "$out"
for program in kind kubectl; do
  [ -x "/usr/local/bin/$program" ] || { echo "kind-session: install $program in /usr/local/bin" >&2; exit 2; }
done

# The node image, in the registry every tool pulls from.
"$here/msa-setup.sh" >/dev/null
if ! skopeo inspect --tls-verify=false "docker://127.0.0.1:5000/kindest/node:$node" >/dev/null 2>&1; then
  skopeo copy -q --override-arch "$(dpkg --print-architecture)" --dest-tls-verify=false \
    "docker://docker.io/kindest/node:$node" "docker://127.0.0.1:5000/kindest/node:$node"
fi

# kubelet wants these kernel settings. In the other tools' nodes it sets them itself, for
# the whole host (they are not per namespace); podbag's node, as Podbag Desktop makes it,
# has kubelet check them instead (protectKernelDefaults). Every tool starts from them, and
# the session puts the old values back.
sysctls=(vm.overcommit_memory=1 kernel.panic=10 kernel.panic_on_oops=1)
before=()
for setting in "${sysctls[@]}"; do before+=("${setting%%=*}=$(sysctl -n "${setting%%=*}")"); done
sudo -n sysctl -q -w "${sysctls[@]}"

paused=()
for unit in lima-guestagent.service apt-daily.timer apt-daily-upgrade.timer \
  fwupd-refresh.timer motd-news.timer man-db.timer; do
  if systemctl is-active --quiet "$unit"; then
    sudo -n systemctl stop "$unit" && paused+=("$unit")
  fi
done
trap '[ "${#paused[@]}" -eq 0 ] || sudo -n systemctl start "${paused[@]}"; sudo -n sysctl -q -w "${before[@]}"; "$here/msa-setup.sh" stop' EXIT

read -r -a tools <<<"${BENCH_TOOLS:-podbag docker podman kiri}"
failed=0
for round in $(seq "${BENCH_KIND_ROUNDS:-3}"); do
  for tool in "${tools[@]}"; do
    echo "=== kind $tool round $round $(date +%T)"
    if "$here/kind.sh" "$tool" "$out" >"$out/kind-$tool.out" 2>"$out/kind-$tool.log"; then
      mv "$out/kind-$tool.env" "$out/kind-$tool.round$round"
    else
      echo "FAILED $tool (see $out/kind-$tool.log)"
      mv "$out/kind-$tool.env" "$out/kind-$tool.failed$round" 2>/dev/null
      failed=1
    fi
  done
done
# Of each figure, the median of the rounds.
for tool in "${tools[@]}"; do
  ls "$out"/kind-"$tool".round* >/dev/null 2>&1 || continue
  awk -F= '
    { if (!($1 in n)) order[++keys] = $1; v[$1, ++n[$1]] = $2 }
    END {
      for (i = 1; i <= keys; i++) {
        key = order[i]; c = n[key]; numbers = 1
        for (j = 1; j <= c; j++) if (v[key, j] !~ /^-?[0-9.]+$/) numbers = 0
        if (!numbers) { print key "=" v[key, 1]; continue }
        for (a = 1; a <= c; a++) for (b = a + 1; b <= c; b++)
          if (v[key, b] + 0 < v[key, a] + 0) { t = v[key, a]; v[key, a] = v[key, b]; v[key, b] = t }
        print key "=" v[key, int((c + 1) / 2)]
      }
    }' "$out"/kind-"$tool".round* >"$out/kind-$tool.env"
done
echo "=== done $(date +%T)"
exit "$failed"
