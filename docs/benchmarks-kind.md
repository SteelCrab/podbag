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
  Kiri 8.4 MiB (2), Podman 18.0 MiB (3), Docker 284.7 MiB (14).
- **The cluster's start (`kind create cluster`, until the node is Ready):** 23.9 s with
  podbag, 24.7–25.4 s with the others.
- **The cluster itself** (systemd, containerd, the kubelet and the control plane in the
  node) holds about the same memory with every tool: 489–516 MiB.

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
| Pull the node image | 3.2 s | 2.9 s | 4.0 s | 0.3 s |
| Store after the pull | 863 MiB | 1196 MiB | 867 MiB | 330 MiB (compressed only) |
| The tool's processes before the cluster (count, PSS) | 1, 5.0 MiB | 2, 183.1 MiB | 1, 11.1 MiB | 1, 4.6 MiB |
| `kind create cluster`, until the node is Ready | 23.9 s | 24.7 s | 25.2 s | 25.4 s |
| The tool's processes with the cluster (count, PSS) | 3, 7.2 MiB | 14, 284.7 MiB | 3, 18.0 MiB | 2, 8.4 MiB |
| Memory the system holds for the cluster, by category | 503.5 MiB | 488.5 MiB | 511.1 MiB | 515.8 MiB |
| Page cache the start fills | 1400 MiB | 1827 MiB | 1815 MiB | 1852 MiB |
| Store with the cluster running | 1907 MiB | 2240 MiB | 1911 MiB | 2232 MiB |
| `kind delete cluster` | 0.20 s | 0.32 s | 10.3 s | 0.11 s |

- "The tool's processes" are those in the host's PID namespace whose names are the tool's:
  `podbag*`; `dockerd`, `containerd*`, `docker-proxy`, `runc`; `conmon`, `podman`,
  `catatonit`, `netavark`, `aardvark-dns`, `pasta*`; `kiri`, `kiri-init`. The node runs a
  containerd of its own, which is not counted.
- "Memory the system holds" is the change in AnonPages + Shmem + Slab + KernelStack +
  PageTables + Percpu + VmallocUsed of `/proc/meminfo`, as in benchmarks.md. It does not
  count a daemon that ran before the cluster (Docker's 183 MiB).
- Kiri's store: its first run. Kiri keeps the layers it unpacked until its next container
  runs, so its later runs started with them (1374 MiB with the cluster).

## Reading the numbers

- **The engine.** With one node, Docker's processes hold 284.7 MiB: dockerd and containerd
  run before the cluster (183 MiB) and grow with it. podbag's processes, its API service
  included, hold 7.2 MiB: less than Kiri's (8.4 MiB) and Podman's (18.0 MiB).
- **The node.** systemd, containerd, the kubelet and the control plane run inside the node
  with every tool, so the memory the system holds for them is about the same: 489–516 MiB.
- **Start.** Most of the 24–25 s is Kubernetes starting in the node. podbag's runs took
  23.8–24.1 s; the others' 23.9–29.5 s.
- **Page cache.** podbag filled 1400 MiB in each run (1395–1419 MiB). The others moved
  between runs (Docker 1259–2007 MiB, Podman 910–1844 MiB), so only their medians are
  compared.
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
