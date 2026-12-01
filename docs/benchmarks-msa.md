# Benchmark: a node of Spring microservices

How each tool stores images when a node runs many Java services in two releases: layers
(Podman, Docker, Kiri) against files (podbag).

## Contents

- [Summary](#summary)
- [Setup](#setup)
  - [Machine](#machine)
  - [Images](#images)
- [What each tool did](#what-each-tool-did)
- [Results](#results)
- [Reading the numbers](#reading-the-numbers)
  - [Disk](#disk)
  - [Memory: the page cache](#memory-the-page-cache)
  - [Pull and the first start](#pull-and-the-first-start)
  - [The JVMs](#the-jvms)
  - [100 containers](#100-containers)
  - [Clean-up](#clean-up)
- [Limits](#limits)
- [Run it yourself](#run-it-yourself)

## Summary

- **Disk:** podbag kept both releases in 903 MiB as root, and 1473 MiB without root. Layer
  stores needed 1783–2970 MiB.
- **Memory:** to start the 16 services, podbag filled 342–343 MiB of page cache as root,
  and 685–689 MiB without root. Layer stores filled 964–994 MiB.
- **Pull and first start:** Kiri 8.0 s; podbag and Podman 12.4–12.6 s; Docker 31.6 s.
- **100 containers:** the tools' process models matter most here. Docker held 576 MiB;
  podbag and Kiri held 109–130 MiB.

## Setup

### Machine

- One VM: Ubuntu 26.04.1 LTS, kernel 7.0.0-44-generic, aarch64, 4 CPUs, 3.8 GiB of memory
  (lima on macOS).
- Measured on 2026-11-30 with podbag 0.4.1.
- Each tool ran 3 times, in turn. Each figure is the median of its 3 runs.
- Podman ran with crun, its default runtime.

### Images

- The eight services of Spring PetClinic Microservices (tag 3.4.1, arm64): config-server,
  discovery-server, api-gateway, customers-service, vets-service, visits-service,
  admin-server and genai-service.
- Two releases, in a registry on the same host (`dev/bench/msa-setup.sh`):
  - **n:** the published images (`springcommunity/spring-petclinic-*:3.4.1`), on
    eclipse-temurin:17, the full JDK 17.0.16,
  - **n+1:** the same services built again, as a CI pipeline does, on a newer and smaller
    base, eclipse-temurin:17-jre (JRE 17.0.21). Same jars, new file times.
- Each image is a Java base that all eight services share (n: 187 MiB compressed, n+1:
  105 MiB) and the service's own Spring Boot layers (35–100 MiB compressed, mostly jars).
- The two releases share no layer: 30 and 28 layers, 630 and 560 MiB compressed.
- Every tool downloads the same 1190 MiB.

## What each tool did

1. Pull release n, then release n+1.
2. Start the 16 services one after another. Each runs until Spring logs "Started", then it
   is removed.
   - The page cache is dropped first, so each JVM reads the JRE and its jars from the store.
   - This runs twice: right after the pull, then again.
   - There is no config server or Eureka here, so the services run with their default
     profile.
3. Start 100 containers of both releases on one network, spread as a deployment spreads
   replicas. In each release: config-server 2, discovery-server 3, api-gateway 6,
   customers-service 12, vets-service 9, visits-service 12, admin-server 2,
   genai-service 4.
   - Each runs `sleep infinity` in place of its JVM: 100 JVMs do not fit in 3.8 GiB.
   - Then one forced `rm` removes all of them. Podman gets `-t 0`: its `rm -f` waits 10 s
     for each container, and the other tools kill at once.
4. Remove the images and prune.

## Results

| | podbag (rootless) | podbag (root) | Podman (rootless) | Docker (root daemon) | Kiri (root daemon) |
|---|---|---|---|---|---|
| Version | podbag 0.4.1 | podbag 0.4.1 (composefs) | podman 5.7.0 (crun) | Docker 29.1.3 | Kiri 0.2.1 |
| Pull: release n / then n+1 | 6.2 s / 6.3 s | 5.3 s / 4.9 s | 6.4 s / 5.2 s | 21.8 s / 8.2 s | 1.0 s / 0.7 s |
| Disk: release n | 615 MiB | 593 MiB | 953 MiB | 1582 MiB | 630 MiB (compressed only) |
| Disk: then n+1 adds | 858 MiB | 310 MiB | 830 MiB | 1388 MiB | 560 MiB (compressed only) |
| Disk: both releases, after their services ran | 1473 MiB | 903 MiB | 1783 MiB | 2970 MiB | 2960 MiB |
| First start of each of the 16 services: `run -d`, all 16 | 0.2 s | 0.6 s | 0.9 s | 1.8 s | 5.8 s |
| Pull of both releases, then that first `run -d` of all 16 | 12.6 s | 12.4 s | 12.5 s | 31.6 s | 8.0 s |
| `run -d` when each service starts again, median | 13 ms | 15 ms | 47 ms | 91 ms | 15 ms |
| JVM uptime when Spring is ready, all 16: first / second start | 51.6 s / 57.4 s | 83.4 s / 83.6 s | 43.0 s / 36.3 s | 84.6 s / 67.7 s | 52.9 s / 48.6 s |
| Page cache the 16 starts fill: first / second | 689 MiB / 685 MiB | 343 MiB / 342 MiB | 970 MiB / 971 MiB | 994 MiB / 983 MiB | 2568 MiB / 964 MiB |
| 100 containers: start, median / p90 | 9.6 / 14.0 ms | 25.3 / 45.7 ms | 62.1 / 70.0 ms | 81.9 / 92.8 ms | 19.1 / 31.5 ms |
| 100 containers: memory the system holds, by category | 130.3 MiB | 108.9 MiB | 216.6 MiB | 576.5 MiB | 119.8 MiB |
| 100 containers: the tool's processes (count, PSS) | 3, 18.9 MiB | 1, 3.7 MiB | 104, 68.6 MiB | 104, 609.5 MiB | 2, 11.6 MiB |
| 100 containers: forced `rm` of all | 0.3 s | 0.5 s | 2.4 s | 2.5 s | 0.6 s |
| Disk left after `system prune -a` | 0 MiB | 0 MiB | 0 MiB | 0 MiB | 1770 MiB |

- Kiri unpacks a layer when a container first uses it, not at pull. Until then, its store
  holds only the compressed layers; after, both.
- Docker also keeps the compressed layers (in containerd's content store) next to the
  unpacked ones.
- JVM uptime is Spring's own "process running for" when it logs "Started". The sums varied
  a lot between the 3 runs of a tool (Docker's first start: 63–197 s).
- Page cache is the growth of `Cached` in `/proc/meminfo` over the 16 starts.

## Reading the numbers

### Disk

- The two releases share no layer, but they share many files: all the jars, and part of
  the operating system.
- A layer store keeps each layer whole:
  - Podman: 1783 MiB,
  - Docker, which also keeps the compressed layers: 2970 MiB,
  - Kiri, once its containers have run: 2960 MiB.
- As root, podbag keeps each file once, from whatever layer it came: 903 MiB.
- Without root, podbag keeps 1473 MiB. There an image's files are hard links to the stored
  ones, and a hard link shares its inode's modification time. Release n+1 extracted every
  jar again with new times, so each jar of n+1 is a copy with its own time (podbag keeps
  file times since a fix after 0.1.0, which measured 944 MiB here). As root, composefs
  keeps each file's time in the image's metadata, so the contents stay shared.
- Example: as root, `spring-core-6.2.1.jar` is one stored file for the containers of
  customers-service and visits-service, in both releases. libc and the JRE's `modules`
  changed between the releases, so there are two of each.
- Release n+1 adds 310 MiB to podbag as root (its new JRE and the changed system files),
  858 MiB without root, and 830–1388 MiB to the layer stores.

### Memory: the page cache

- The JVMs read the JRE and their jars.
- In a layer store, a jar that two services carry is two files. Each one is read into
  memory on its own.
- In podbag, it is one file, read once.
- Result: 342–343 MiB of page cache with podbag as root, and 964–994 MiB with the layer
  stores. Without root, podbag filled 685–689 MiB: each release's jars are files of their
  own there (see Disk).
- The kernel can take this memory back under pressure. Then the services read their code
  from disk again.
- In Kiri's first start, the cache also holds the layers it unpacks: 2568 MiB.

### Pull and the first start

- Kiri only downloads at pull time, so its pull is the fastest: 1.7 s for both releases.
- It unpacks when a container first starts: 5.8 s for all 16 (0.24 s each, in the median).
- The pull plus that first start take:
  - 8.0 s with Kiri,
  - 12.4 s with podbag (root), 12.5 s with Podman, 12.6 s with podbag (without root),
  - 31.6 s with Docker. Its pulls varied the most: 15–108 s over the 3 runs.
- After that, a start takes 13–15 ms with podbag and Kiri, and 47–91 ms with Podman and
  Docker.
- The registry was on the same host, so these times are unpacking and writing, not the
  network.
- Every tool downloads the same 1190 MiB: files save disk and memory, not downloads.

### The JVMs

- The JVMs' times varied more between the runs of one tool than between the tools
  (Docker's first start: 63–197 s; podbag's as root: 62–143 s).
- On this VM, the storage did not clearly change how fast the JVMs start.

### 100 containers

- Here the tools' processes decide, not their storage.
- Docker runs a shim process for each container: 104 processes with its daemons, 610 MiB.
- Podman runs a conmon process for each container: 104 processes, 69 MiB.
- Kiri and podbag run none per container.
- Memory the system holds: 109 MiB with podbag (root), 120 MiB with Kiri, 130 MiB with
  podbag (without root), 217 MiB with Podman, 576 MiB with Docker.
- podbag without root runs its container network in user space. Its processes take
  15 MiB more.

### Clean-up

- After `system prune -a`, Kiri still had 1770 MiB of unpacked layers.
- They went when the next container ran. Starting its daemon did not remove them.
- This was the same in all 3 runs. Each run started from an empty store: before it, a
  container ran on Kiri after the last prune.

## Limits

- **One VM on a Mac.** Its disk is a file on the Mac's SSD. A read that misses the VM's
  page cache can still come from the Mac's memory. With slower disks, each read costs
  more, and the layer stores read three times as much here.
- **Sleeping containers.** The 100 containers ran `sleep`, not JVMs. In production, the
  JVMs' heaps use most of a node's memory, the same with every tool.
- **Shared versions.** The eight services use the same Spring Boot and Spring Cloud
  versions, so they share most jars. Services on different versions share fewer.
- **The release change.** Release n+1 changes the base (also from the JDK image to the
  smaller JRE image) and keeps every jar. A real release also changes the service's own
  classes and some jars.
- **No Kubernetes.** Each tool ran from its command line. podbag as a Kubernetes node's
  runtime: [benchmarks-k8s.md](benchmarks-k8s.md).
- **Podman's message.** Podman reported "rootless netns: kill network process: permission
  denied" when it removed the last container of a rootless network. All containers were
  removed.
- **Free memory.** benchmarks.md also gives the change in MemTotal − MemAvailable. Here it
  varied too much (Kiri's: −22 to −8 MiB), so it is left out.

## Run it yourself

```sh
dev/vm.sh run dev/bench/msa-session.sh
```

- `msa-session.sh` starts the registry (`msa-setup.sh`; it builds release n+1 the first
  time).
- It stops the VM's guest agent and timers while it measures.
- It runs `msa.sh` for each tool. `BENCH_TOOLS="podbag podman"` picks some of them.
- Results: `~/bench-results/msa-<tool>.env` and `.log`, in the VM.
- Kiri keeps its unpacked layers (1.8 GiB) until it runs a container again.
- `dev/bench/msa-setup.sh stop` stops the registry.
