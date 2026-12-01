# Benchmark: a local Kubernetes cluster with kind

kind (Kubernetes in Docker) runs each Kubernetes node as a container. Here every tool runs
a one-node kind cluster, and the measurement is what the tool itself adds to it.

- Other benchmarks: [benchmarks.md](benchmarks.md) (container engines),
  [benchmarks-msa.md](benchmarks-msa.md) (a node of Spring microservices) and
  [benchmarks-k8s.md](benchmarks-k8s.md) (podbag as a node's container runtime).
- `dev/bench/kind-session.sh` measures, with `dev/bench/kind.sh` for each tool.

## Contents

- [Summary](#summary)
- [Setup](#setup)
- [Results](#results)
- [Reading the numbers](#reading-the-numbers)
- [Caveats](#caveats)
- [Run it yourself](#run-it-yourself)

## Summary

- **The tool's own processes with the cluster running:** podbag 7.2 MiB (3 processes),
  Kiri 8.4 MiB (2), Podman 18.0 MiB (4), Docker 199.7 MiB (5).
- **Page cache the cluster's start fills:** podbag 1402 MiB, the others 1802–1886 MiB.
- **The cluster's start (`kind create cluster`, until the node is Ready):** 23.2–25.1 s
  with every tool; most of it is Kubernetes starting in the node.
- **The cluster itself** (systemd, containerd, the kubelet and the control plane in the
  node) holds about the same memory with every tool: 487–514 MiB.

## Setup

- One VM: Ubuntu 26.04.1 LTS, kernel 7.0.0-44-generic, aarch64, 4 CPUs, 3.8 GiB of memory
  (lima on macOS). Measured on 2026-11-30.
- kind v0.33.0, node image `kindest/node:v1.35.8` (Kubernetes 1.35.8), one control-plane
  node, from a registry on the same host (that of `dev/bench/msa-setup.sh`).
- Every tool as root, as kind's node is a privileged container that runs systemd:
  - podbag 0.4.1 through its Docker API (`podbag system service`), with the node settings
    of Podbag Desktop (`/dev/kmsg` read-only, the kubelet's `protectKernelDefaults`),
  - Docker 29.1.3 and Kiri 0.2.1 as their daemons, through kind's docker provider,
  - Podman 5.7.0 with crun, through kind's podman provider.
- The kubelet wants vm.overcommit_memory=1, kernel.panic=10 and kernel.panic_on_oops=1.
  In the other tools' nodes it sets them itself, for the whole host; podbag's node has it
  check them. So the session sets them before every tool, and puts the old values back.
- Each tool ran 3 times, in turn. Each figure is the median of its 3 runs.
- One run: pull the node image from a cold page cache; `kind create cluster --wait 5m`;
  two minutes later, read the memory; `kind delete cluster`; remove the image.

## Results

| | podbag (root) | Docker (root daemon) | Podman (root) | Kiri (root daemon) |
|---|---|---|---|---|
| Version | podbag 0.4.1 | Docker 29.1.3 | podman 5.7.0 (crun) | Kiri 0.2.1 |
| Pull the node image | 3.1 s | 2.9 s | 3.9 s | 0.4 s |
| Store after the pull | 863 MiB | 1196 MiB | 867 MiB | 330 MiB (compressed only) |
| The tool's processes before the cluster (count, PSS) | 1, 5.0 MiB | 3, 213.4 MiB | 2, 7.0 MiB | 1, 4.6 MiB |
| `kind create cluster`, until the node is Ready | 24.8 s | 23.2 s | 25.1 s | 24.3 s |
| The tool's processes with the cluster (count, PSS) | 3, 7.2 MiB | 5, 199.7 MiB | 4, 18.0 MiB | 2, 8.4 MiB |
| Memory the system holds for the cluster, by category | 500.2 MiB | 487.1 MiB | 514.1 MiB | 510.5 MiB |
| Page cache the start fills | 1402 MiB | 1841 MiB | 1886 MiB | 1802 MiB |
| Store with the cluster running | 1907 MiB | 2240 MiB | 1911 MiB | 2232 MiB |
| `kind delete cluster` | 0.21 s | 0.29 s | 10.4 s | 0.20 s |

- "The tool's processes" are those in the host's PID namespace (read as root) whose names
  are the tool's:
  `podbag*`; `dockerd`, `containerd*`, `docker-proxy`, `runc`; `conmon`, `podman`,
  `catatonit`, `netavark`, `aardvark-dns`, `pasta*`; `kiri`, `kiri-init`. The node runs a
  containerd and shims of its own, which are not counted.
- "Memory the system holds" is the change in AnonPages + Shmem + Slab + KernelStack +
  PageTables + Percpu + VmallocUsed of `/proc/meminfo`, as in benchmarks.md. It does not
  count a daemon that ran before the cluster (Docker's 213 MiB).
- Kiri's store with the cluster: a run from an empty store. Kiri keeps the layers it
  unpacked after the cluster and the image are removed, until its next container runs, so
  runs after the first start with them (1374 MiB with the cluster).

## Reading the numbers

- **The engine.** With one node, Docker's processes hold 199.7 MiB: dockerd and containerd
  run before the cluster (213 MiB) and stay. podbag's processes, its API service included,
  hold 7.2 MiB: less than Kiri's (8.4 MiB) and Podman's (18.0 MiB).
- **The node.** systemd, containerd, the kubelet and the control plane run inside the node
  with every tool, so the memory the system holds for them is about the same: 487–514 MiB.
- **Page cache.** The start filled 1402 MiB with podbag and 1802–1886 MiB with the others.
  Each tool's three runs stayed within 50 MiB of each other.
- **Start.** Most of the 23–25 s is Kubernetes starting in the node. Docker's runs took
  23.0–24.0 s, Kiri's 23.5–24.4 s, podbag's 22.6–24.8 s and Podman's 24.8–28.5 s.
- **Disk.** podbag and Podman store the node image's files once: 863–867 MiB. Docker also
  keeps the compressed layers (1196 MiB). Kiri keeps only the compressed layers until the
  node starts.
- **Delete.** Podman waits 10 s for the node to stop before it kills it.

## Caveats

- One VM on a laptop, one node. Clusters of more nodes were not measured.
- Another VM ran on the same Mac during the session (another project's).
- The node image came from a registry on the same host: the pull times are unpacking and
  writing, not the network.
- podbag ran with Podbag Desktop's node settings. With the kubelet's `protectKernelDefaults`,
  the host needs the three kernel settings above before the node starts.

## Run it yourself

```sh
dev/vm.sh run dev/bench/kind-session.sh
```

- It needs kind and kubectl in `/usr/local/bin` of the VM, and `dev/vm.sh bench-setup`.
- It starts the registry (`dev/bench/msa-setup.sh`), copies the node image into it, stops
  the VM's guest agent and timers, and sets the kernel settings above while it measures.
