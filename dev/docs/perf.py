#!/usr/bin/env python3
"""docs/images/perf.svg: a 46-second animated comparison of podbag with Docker, Podman and
Kiri, from the numbers in docs/benchmarks.md, docs/benchmarks-msa.md,
docs/benchmarks-kind.md and docs/benchmarks-k8s.md. With --video, also
docs/media/perf.mp4 (needs Google Chrome, Node.js 22 and ffmpeg).

One picture and one video per language: perf.svg and perf.mp4 in English, perf-<lang>.svg
and perf-<lang>.mp4 in the others. The numbers here are also the ones of dev/docs/intro.py.

usage: python3 dev/docs/perf.py [--video] [--lang LANG]
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from motion import (DARK as C, FILL_BOX_CENTRE, FILL_BOX_LEFT, LANGS, REPO, Motion,  # noqa: E402
                    counter, icon_chip, icon_disk, icon_moon, icon_ram, icon_stopwatch, logo,
                    named, number, ping, render_video, shine, svg_doc, text)

# podbag's own color, as on podbag.dev (--podbag, dark theme).
PODBAG = C["accent"]

W, H, T = 800, 450, 46.0
# The medians of docs/benchmarks.md (Linux host) and docs/benchmarks-msa.md, both podbag
# modes: (tool, value, podbag's?). The pictures show podbag's better mode in each chart
# (shown() below), named with its mode.
START = [("podbag (root)", 5.9, True), ("podbag (rootless)", 6.2, True), ("Kiri", 9.8, False),
         ("Podman", 56.9, False), ("Docker", 73.7, False)]
MEMORY = [("podbag (root)", 108.9, True), ("Kiri", 119.8, False),
          ("podbag (rootless)", 130.3, True), ("Podman", 216.6, False), ("Docker", 576.5, False)]
# (tool, processes, MiB, podbag's?) with no containers.
REST = [("podbag", 0, 0, True), ("Kiri", 1, 7.0, False), ("Podman", 2, 11.7, False),
        ("Docker", 4, 201.6, False)]
DISK = [("podbag (root)", 903.0, True), ("podbag (rootless)", 1472.8, True),
        ("Podman", 1783.3, False), ("Kiri", 2960.1, False), ("Docker", 2969.7, False)]
CACHE = [("podbag (root)", 341.9, True), ("podbag (rootless)", 685.1, True),
         ("Kiri", 964.0, False), ("Podman", 971.0, False), ("Docker", 983.1, False)]
# The tool's own processes with a one-node kind cluster, MiB (PSS).
KIND = [("podbag (root)", 7.2, True), ("Kiri", 8.4, False), ("Podman", 18.0, False),
        ("Docker", 199.7, False)]
# The runtime's own processes with 30 pods on a k3s node, MiB (PSS): docs/benchmarks-k8s.md.
NODE = [("podbag", 6.7, True), ("CRI-O", 84.9, False), ("containerd", 276.6, False)]
# podbag's keeper with 50 containers, MiB (PSS), for dev/docs/intro.py.
KEEPER = 3.7

WORDS = {
    "en": {
        "title": "How podbag compares",
        "sub": "with Docker, Podman and Kiri, on one Linux VM. Lower is better.",
        "start_t": "Start a container",
        "start_s": "ms, median of 100 starts with no network",
        "start_call": "{docker}× faster than Docker, {kiri}× faster than Kiri",
        "start_call_docker": "{docker}× faster than Docker",
        "mem_t": "Memory for 100 containers",
        "mem_s": "MiB the system holds, one network",
        "mem_call": "About {x}× less memory than Docker",
        "rest_t": "With no containers running",
        "rest_s": "processes and memory the tool keeps",
        "no_procs": "no processes",
        "rest_call": "Nothing runs once the last container ends",
        "disk_t": "Disk for 8 Spring services in 2 releases",
        "disk_s": "MiB after their containers ran",
        "disk_call": "−{pct} disk: files, not layers",
        "cache_t": "Memory to start 16 Spring services",
        "cache_s": "MiB of page cache read to start them",
        "cache_call": "−{pct} memory: a shared file is cached once",
        "kind_t": "A local Kubernetes cluster (kind)",
        "kind_s": "MiB the engine's own processes hold, one node (PSS)",
        "kind_call": "About {x}× less engine memory than Docker",
        "aria_kind": " With a kind cluster, the engine's processes hold {kind} MiB (Docker {kind_docker} MiB).",
        "node_t": "A Kubernetes node's runtime",
        "node_s": "MiB the runtime's own processes hold with 30 pods (k3s, PSS)",
        "node_call": "About {x}× less than containerd",
        "aria_node": " As a Kubernetes node's runtime with 30 pods, its processes hold {node} MiB (containerd {node_containerd} MiB).",
        "summary": "podbag, measured",
        "card_start": "to start a container",
        "card_mem": "for 100 containers",
        "card_disk": "disk, 8 services × 2",
        "card_cache": "page cache, 16 services",
        "docker_was": "Docker: {v}",
        "aria": "How podbag compares with Docker, Podman and Kiri on one Linux VM: a container "
                "starts in {start} ms (Docker {start_docker} ms); 100 containers hold {mem} MiB "
                "(Docker {mem_docker} MiB); nothing runs with no containers (Docker "
                "{rest_docker} MiB); 8 Spring services in 2 releases take {disk} MiB of disk "
                "(Docker {disk_docker} MiB) and {cache} MiB of page cache (Docker "
                "{cache_docker} MiB).",
    },
    "ko": {
        "title": "podbag 비교",
        "sub": "Docker, Podman, Kiri와 비교했습니다. Linux VM 한 대, 낮을수록 좋습니다.",
        "start_t": "컨테이너 시작",
        "start_s": "ms, 네트워크 없이 100번 시작한 중앙값",
        "start_call": "Docker보다 {docker}배, Kiri보다 {kiri}배 빠름",
        "start_call_docker": "Docker보다 {docker}배 빠름",
        "mem_t": "컨테이너 100개의 메모리",
        "mem_s": "시스템이 차지한 MiB, 네트워크 하나",
        "mem_call": "메모리는 Docker의 약 {x}분의 1",
        "rest_t": "컨테이너가 없을 때",
        "rest_s": "도구가 남겨 두는 프로세스와 메모리",
        "no_procs": "프로세스 없음",
        "rest_call": "마지막 컨테이너가 끝나면 아무것도 실행하지 않습니다",
        "disk_t": "Spring 서비스 8개, 릴리스 2개의 디스크",
        "disk_s": "컨테이너를 실행한 뒤의 MiB",
        "disk_call": "디스크 −{pct}: 레이어 대신 파일",
        "cache_t": "Spring 서비스 16개를 시작하는 메모리",
        "cache_s": "시작할 때 읽어 들인 페이지 캐시 MiB",
        "cache_call": "메모리 −{pct}: 함께 쓰는 파일은 한 번만 캐시",
        "kind_t": "로컬 Kubernetes 클러스터 (kind)",
        "kind_s": "엔진 자체 프로세스가 차지한 MiB, 노드 하나 (PSS)",
        "kind_call": "엔진 메모리는 Docker의 약 {x}분의 1",
        "aria_kind": " kind 클러스터에서 엔진 프로세스는 {kind} MiB(Docker {kind_docker} MiB).",
        "node_t": "Kubernetes 노드의 런타임",
        "node_s": "파드 30개일 때 런타임 자체 프로세스가 차지한 MiB (k3s, PSS)",
        "node_call": "containerd의 약 {x}분의 1",
        "aria_node": " Kubernetes 노드의 런타임으로 파드 30개일 때 프로세스는 {node} MiB(containerd {node_containerd} MiB).",
        "summary": "측정한 podbag",
        "card_start": "컨테이너 시작",
        "card_mem": "컨테이너 100개",
        "card_disk": "디스크, 서비스 8개 × 2",
        "card_cache": "페이지 캐시, 서비스 16개",
        "docker_was": "Docker: {v}",
        "aria": "podbag과 Docker, Podman, Kiri 비교(Linux VM 한 대): 컨테이너 시작 {start} ms"
                "(Docker {start_docker} ms), 컨테이너 100개의 메모리 {mem} MiB(Docker "
                "{mem_docker} MiB), 컨테이너가 없을 때 실행 중인 것 없음(Docker {rest_docker} "
                "MiB), Spring 서비스 8개·릴리스 2개의 디스크 {disk} MiB(Docker {disk_docker} "
                "MiB), 페이지 캐시 {cache} MiB(Docker {cache_docker} MiB).",
    },
    "ja": {
        "title": "podbag の比較",
        "sub": "Docker、Podman、Kiri と比べました。Linux VM 1台、低いほど良い結果です。",
        "start_t": "コンテナの起動",
        "start_s": "ms、ネットワークなしで100回起動した中央値",
        "start_call": "Docker より{docker}倍、Kiri より{kiri}倍速い",
        "start_call_docker": "Docker より{docker}倍速い",
        "mem_t": "コンテナ100個のメモリ",
        "mem_s": "システムが使う MiB、ネットワーク1つ",
        "mem_call": "メモリは Docker の約{x}分の1",
        "rest_t": "コンテナが動いていないとき",
        "rest_s": "ツールが残すプロセスとメモリ",
        "no_procs": "プロセスなし",
        "rest_call": "最後のコンテナが終わると、何も動きません",
        "disk_t": "Spring サービス8個・2リリースのディスク",
        "disk_s": "コンテナを動かしたあとの MiB",
        "disk_call": "ディスク −{pct}: レイヤーではなくファイル",
        "cache_t": "Spring サービス16個の起動に使うメモリ",
        "cache_s": "起動時に読み込んだページキャッシュの MiB",
        "cache_call": "メモリ −{pct}: 共有ファイルは1回だけキャッシュ",
        "kind_t": "ローカル Kubernetes クラスター（kind）",
        "kind_s": "エンジン自身のプロセスが使う MiB、ノード1つ（PSS）",
        "kind_call": "エンジンのメモリは Docker の約{x}分の1",
        "aria_kind": "kind クラスターでは、エンジンのプロセスが {kind} MiB（Docker {kind_docker} MiB）。",
        "node_t": "Kubernetes ノードのランタイム",
        "node_s": "pod 30 個でランタイム自身のプロセスが使う MiB（k3s、PSS）",
        "node_call": "containerd の約{x}分の1",
        "aria_node": "Kubernetes ノードのランタイムとして pod 30 個で、プロセスは {node} MiB（containerd {node_containerd} MiB）。",
        "summary": "podbag の測定結果",
        "card_start": "コンテナの起動",
        "card_mem": "コンテナ100個",
        "card_disk": "ディスク、8サービス × 2",
        "card_cache": "ページキャッシュ、16サービス",
        "docker_was": "Docker: {v}",
        "aria": "podbag と Docker、Podman、Kiri の比較（Linux VM 1台）: コンテナの起動 {start} "
                "ms（Docker {start_docker} ms）、コンテナ100個のメモリ {mem} MiB（Docker "
                "{mem_docker} MiB）、コンテナがないときに動くものはなし（Docker {rest_docker} "
                "MiB）、Spring サービス8個・2リリースのディスク {disk} MiB（Docker "
                "{disk_docker} MiB）、ページキャッシュ {cache} MiB（Docker {cache_docker} MiB）。",
    },
    "zh-CN": {
        "title": "podbag 对比",
        "sub": "与 Docker、Podman 和 Kiri 对比，一台 Linux 虚拟机。越低越好。",
        "start_t": "启动一个容器",
        "start_s": "ms，不带网络启动 100 次的中位数",
        "start_call": "比 Docker 快 {docker} 倍，比 Kiri 快 {kiri} 倍",
        "start_call_docker": "比 Docker 快 {docker} 倍",
        "mem_t": "100 个容器的内存",
        "mem_s": "系统占用的 MiB，一个网络",
        "mem_call": "内存约为 Docker 的 {x} 分之一",
        "rest_t": "没有容器运行时",
        "rest_s": "工具保留的进程和内存",
        "no_procs": "没有进程",
        "rest_call": "最后一个容器结束后，什么也不运行",
        "disk_t": "8 个 Spring 服务、2 个版本的磁盘",
        "disk_s": "容器运行后的 MiB",
        "disk_call": "磁盘 −{pct}：按文件，不按层",
        "cache_t": "启动 16 个 Spring 服务的内存",
        "cache_s": "启动时读入的页缓存 MiB",
        "cache_call": "内存 −{pct}：共用的文件只缓存一次",
        "kind_t": "本地 Kubernetes 集群（kind）",
        "kind_s": "引擎自身进程占用的 MiB，一个节点（PSS）",
        "kind_call": "引擎内存约为 Docker 的 {x} 分之一",
        "aria_kind": "kind 集群中，引擎进程占用 {kind} MiB（Docker {kind_docker} MiB）。",
        "node_t": "Kubernetes 节点的运行时",
        "node_s": "30 个 pod 时运行时自身进程占用的 MiB（k3s，PSS）",
        "node_call": "约为 containerd 的 {x} 分之一",
        "aria_node": "作为 Kubernetes 节点的运行时，30 个 pod 时进程占用 {node} MiB（containerd {node_containerd} MiB）。",
        "summary": "podbag 实测",
        "card_start": "启动一个容器",
        "card_mem": "100 个容器",
        "card_disk": "磁盘，8 个服务 × 2",
        "card_cache": "页缓存，16 个服务",
        "docker_was": "Docker：{v}",
        "aria": "podbag 与 Docker、Podman、Kiri 的比较（一台 Linux 虚拟机）：启动容器 {start} "
                "毫秒（Docker {start_docker} 毫秒）；100 个容器的内存 {mem} MiB（Docker "
                "{mem_docker} MiB）；没有容器时不运行任何进程（Docker {rest_docker} MiB）；8 个 "
                "Spring 服务、2 个版本的磁盘 {disk} MiB（Docker {disk_docker} MiB），页缓存 "
                "{cache} MiB（Docker {cache_docker} MiB）。",
    },
    "fil": {
        "title": "Paghahambing ng podbag",
        "sub": "sa Docker, Podman at Kiri, sa isang Linux VM. Mas mababa, mas mabuti.",
        "start_t": "Magsimula ng container",
        "start_s": "ms, median ng 100 pagsisimula nang walang network",
        "start_call": "{docker}× mas mabilis kaysa Docker, {kiri}× kaysa Kiri",
        "start_call_docker": "{docker}× mas mabilis kaysa Docker",
        "mem_t": "Memory para sa 100 container",
        "mem_s": "MiB na hawak ng system, isang network",
        "mem_call": "Mga {x}× mas kaunting memory kaysa Docker",
        "rest_t": "Kapag walang tumatakbong container",
        "rest_s": "mga proseso at memory na iniiwan ng tool",
        "no_procs": "walang proseso",
        "rest_call": "Walang tumatakbo pagkatapos ng huling container",
        "disk_t": "Disk para sa 8 Spring service sa 2 release",
        "disk_s": "MiB matapos tumakbo ang kanilang mga container",
        "disk_call": "−{pct} disk: mga file, hindi layer",
        "cache_t": "Memory para simulan ang 16 na Spring service",
        "cache_s": "MiB ng page cache na binasa para simulan ang mga ito",
        "cache_call": "−{pct} memory: isang beses kina-cache ang shared na file",
        "kind_t": "Lokal na Kubernetes cluster (kind)",
        "kind_s": "MiB na hawak ng sariling proseso ng engine, isang node (PSS)",
        "kind_call": "Mga {x}× mas kaunting memory ng engine kaysa Docker",
        "aria_kind": " Sa isang kind cluster, {kind} MiB ang hawak ng mga proseso ng engine (Docker {kind_docker} MiB).",
        "node_t": "Runtime ng isang Kubernetes node",
        "node_s": "MiB na hawak ng sariling proseso ng runtime na may 30 pod (k3s, PSS)",
        "node_call": "Mga {x}× mas kaunti kaysa containerd",
        "aria_node": " Bilang runtime ng Kubernetes node na may 30 pod, {node} MiB ang hawak ng mga proseso nito (containerd {node_containerd} MiB).",
        "summary": "podbag, sinukat",
        "card_start": "simula ng container",
        "card_mem": "para sa 100 container",
        "card_disk": "disk, 8 service × 2",
        "card_cache": "page cache, 16 service",
        "docker_was": "Docker: {v}",
        "aria": "Paghahambing ng podbag sa Docker, Podman at Kiri sa isang Linux VM: nagsisimula "
                "ang container sa {start} ms (Docker {start_docker} ms); {mem} MiB para sa 100 "
                "container (Docker {mem_docker} MiB); walang tumatakbo kapag walang container "
                "(Docker {rest_docker} MiB); {disk} MiB na disk para sa 8 Spring service sa 2 "
                "release (Docker {disk_docker} MiB) at {cache} MiB na page cache (Docker "
                "{cache_docker} MiB).",
    },
    "es": {
        "title": "Cómo se compara podbag",
        "sub": "con Docker, Podman y Kiri, en una VM Linux. Menos es mejor.",
        "start_t": "Iniciar un contenedor",
        "start_s": "ms, mediana de 100 inicios sin red",
        "start_call": "{docker}× más rápido que Docker, {kiri}× más que Kiri",
        "start_call_docker": "{docker}× más rápido que Docker",
        "mem_t": "Memoria para 100 contenedores",
        "mem_s": "MiB que ocupa el sistema, una red",
        "mem_call": "Unas {x} veces menos memoria que Docker",
        "rest_t": "Sin contenedores en marcha",
        "rest_s": "procesos y memoria que mantiene la herramienta",
        "no_procs": "ningún proceso",
        "rest_call": "No queda nada en marcha al acabar el último contenedor",
        "disk_t": "Disco para 8 servicios Spring en 2 versiones",
        "disk_s": "MiB después de ejecutar sus contenedores",
        "disk_call": "−{pct} de disco: archivos, no capas",
        "cache_t": "Memoria para arrancar 16 servicios Spring",
        "cache_s": "MiB de caché de páginas leídos para arrancarlos",
        "cache_call": "−{pct} de memoria: un archivo compartido se cachea una vez",
        "kind_t": "Un clúster local de Kubernetes (kind)",
        "kind_s": "MiB que ocupan los procesos del propio motor, un nodo (PSS)",
        "kind_call": "Unas {x} veces menos memoria del motor que Docker",
        "aria_kind": " Con un clúster de kind, los procesos del motor ocupan {kind} MiB (Docker {kind_docker} MiB).",
        "node_t": "El runtime de un nodo de Kubernetes",
        "node_s": "MiB que ocupan los procesos propios del runtime con 30 pods (k3s, PSS)",
        "node_call": "Unas {x} veces menos que containerd",
        "aria_node": " Como runtime de un nodo de Kubernetes con 30 pods, sus procesos ocupan {node} MiB (containerd {node_containerd} MiB).",
        "summary": "podbag, medido",
        "card_start": "iniciar un contenedor",
        "card_mem": "para 100 contenedores",
        "card_disk": "disco, 8 servicios × 2",
        "card_cache": "caché de páginas, 16 servicios",
        "docker_was": "Docker: {v}",
        "aria": "Comparación de podbag con Docker, Podman y Kiri en una VM Linux: un contenedor "
                "arranca en {start} ms (Docker {start_docker} ms); 100 contenedores ocupan {mem} "
                "MiB (Docker {mem_docker} MiB); sin contenedores no queda nada en marcha (Docker "
                "{rest_docker} MiB); 8 servicios Spring en 2 versiones ocupan {disk} MiB de "
                "disco (Docker {disk_docker} MiB) y {cache} MiB de caché de páginas (Docker "
                "{cache_docker} MiB).",
    },
    "vi": {
        "title": "podbag so với các công cụ khác",
        "sub": "với Docker, Podman và Kiri, trên một VM Linux. Càng thấp càng tốt.",
        "start_t": "Khởi động một container",
        "start_s": "ms, trung vị của 100 lần khởi động không có mạng",
        "start_call": "Nhanh hơn Docker {docker} lần, hơn Kiri {kiri} lần",
        "start_call_docker": "Nhanh hơn Docker {docker} lần",
        "mem_t": "Bộ nhớ cho 100 container",
        "mem_s": "MiB hệ thống giữ, một mạng",
        "mem_call": "Ít bộ nhớ hơn Docker khoảng {x} lần",
        "rest_t": "Khi không có container nào chạy",
        "rest_s": "tiến trình và bộ nhớ công cụ giữ lại",
        "no_procs": "không có tiến trình",
        "rest_call": "Không còn gì chạy khi container cuối cùng kết thúc",
        "disk_t": "Đĩa cho 8 dịch vụ Spring ở 2 bản phát hành",
        "disk_s": "MiB sau khi các container của chúng chạy",
        "disk_call": "−{pct} đĩa: tệp, không phải lớp",
        "cache_t": "Bộ nhớ để khởi động 16 dịch vụ Spring",
        "cache_s": "MiB page cache đọc vào để khởi động chúng",
        "cache_call": "−{pct} bộ nhớ: tệp dùng chung chỉ đệm một lần",
        "kind_t": "Cụm Kubernetes cục bộ (kind)",
        "kind_s": "MiB các tiến trình của chính công cụ giữ, một node (PSS)",
        "kind_call": "Bộ nhớ công cụ ít hơn Docker khoảng {x} lần",
        "aria_kind": " Với một cụm kind, các tiến trình của công cụ giữ {kind} MiB (Docker {kind_docker} MiB).",
        "node_t": "Runtime của một node Kubernetes",
        "node_s": "MiB các tiến trình của chính runtime giữ với 30 pod (k3s, PSS)",
        "node_call": "Ít hơn containerd khoảng {x} lần",
        "aria_node": " Là runtime của node Kubernetes với 30 pod, các tiến trình của nó giữ {node} MiB (containerd {node_containerd} MiB).",
        "summary": "podbag, số đo thực tế",
        "card_start": "để khởi động container",
        "card_mem": "cho 100 container",
        "card_disk": "đĩa, 8 dịch vụ × 2",
        "card_cache": "page cache, 16 dịch vụ",
        "docker_was": "Docker: {v}",
        "aria": "So sánh podbag với Docker, Podman và Kiri trên một VM Linux: container khởi "
                "động trong {start} ms (Docker {start_docker} ms); 100 container chiếm {mem} MiB "
                "(Docker {mem_docker} MiB); không có gì chạy khi không có container (Docker "
                "{rest_docker} MiB); 8 dịch vụ Spring ở 2 bản phát hành chiếm {disk} MiB đĩa "
                "(Docker {disk_docker} MiB) và {cache} MiB page cache (Docker {cache_docker} MiB).",
    },
    "ru": {
        "title": "podbag в сравнении",
        "sub": "с Docker, Podman и Kiri на одной Linux VM. Меньше — лучше.",
        "start_t": "Запуск контейнера",
        "start_s": "ms, медиана 100 запусков без сети",
        "start_call": "{docker}× быстрее Docker, {kiri}× быстрее Kiri",
        "start_call_docker": "{docker}× быстрее Docker",
        "mem_t": "Память для 100 контейнеров",
        "mem_s": "MiB, которые занимает система, одна сеть",
        "mem_call": "Примерно {x}× меньше памяти, чем у Docker",
        "rest_t": "Когда контейнеры не запущены",
        "rest_s": "процессы и память, которые оставляет инструмент",
        "no_procs": "нет процессов",
        "rest_call": "После последнего контейнера ничего не работает",
        "disk_t": "Диск для 8 сервисов Spring в 2 релизах",
        "disk_s": "MiB после запуска их контейнеров",
        "disk_call": "−{pct} диска: файлы, а не слои",
        "cache_t": "Память для запуска 16 сервисов Spring",
        "cache_s": "MiB кеша страниц, прочитанные при запуске",
        "cache_call": "−{pct} памяти: общий файл кешируется один раз",
        "kind_t": "Локальный кластер Kubernetes (kind)",
        "kind_s": "MiB собственных процессов движка, один узел (PSS)",
        "kind_call": "Примерно {x}× меньше памяти движка, чем у Docker",
        "aria_kind": " С кластером kind процессы движка занимают {kind} MiB (Docker {kind_docker} MiB).",
        "node_t": "Среда выполнения узла Kubernetes",
        "node_s": "MiB собственных процессов среды выполнения при 30 подах (k3s, PSS)",
        "node_call": "Примерно {x}× меньше, чем у containerd",
        "aria_node": " Как среда выполнения узла Kubernetes при 30 подах его процессы занимают {node} MiB (containerd {node_containerd} MiB).",
        "summary": "podbag в цифрах",
        "card_start": "запуск контейнера",
        "card_mem": "для 100 контейнеров",
        "card_disk": "диск, 8 сервисов × 2",
        "card_cache": "кеш страниц, 16 сервисов",
        "docker_was": "Docker: {v}",
        "aria": "Сравнение podbag с Docker, Podman и Kiri на одной Linux VM: контейнер запускается за {start} ms (Docker {start_docker} ms); 100 контейнеров занимают {mem} MiB (Docker {mem_docker} MiB); без контейнеров ничего не работает (Docker {rest_docker} MiB); 8 сервисов Spring в 2 релизах занимают {disk} MiB диска (Docker {disk_docker} MiB) и {cache} MiB кеша страниц (Docker {cache_docker} MiB).",
    },
}


def best(rows):
    """podbag's lowest figure in one of the tables above."""
    return min(row[1] for row in rows if row[-1])


def shown(rows):
    """The bars of a chart: the other tools and podbag's better mode, lowest first."""
    mine = min((row for row in rows if row[-1]), key=lambda row: row[1])
    return sorted([row for row in rows if not row[-1]] + [mine], key=lambda row: row[1])


def value_of(rows, tool):
    return next(row for row in rows if row[0] == tool)[1]


def mib(value, lang):
    """A memory figure as the tables show it: no decimals from 100 MiB up."""
    return number(value, 0 if value == 0 or value >= 100 else 1, lang)


def times(ratio, lang):
    """18 for 18.0; 1.5 for 1.5: how many times faster or smaller."""
    return number(ratio, 0 if ratio >= 3 else 1, lang)


def less(mine, theirs):
    """'70%' for 902 against 2,970."""
    return f"{round(100 * (1 - mine / theirs))}%"


def figures(lang):
    """The numbers the words above take, written for lang."""
    rest_docker = next(row for row in REST if row[0] == "Docker")[2]
    return {
        "start": number(best(START), 1, lang), "start_docker": number(value_of(START, "Docker"), 1, lang),
        "mem": mib(best(MEMORY), lang), "mem_docker": mib(value_of(MEMORY, "Docker"), lang),
        "rest_docker": mib(rest_docker, lang),
        "disk": number(best(DISK), 0, lang), "disk_docker": number(value_of(DISK, "Docker"), 0, lang),
        "cache": number(best(CACHE), 0, lang), "cache_docker": number(value_of(CACHE, "Docker"), 0, lang),
        "kind": mib(best(KIND), lang), "kind_docker": mib(value_of(KIND, "Docker"), lang),
        "node": mib(best(NODE), lang), "node_containerd": mib(value_of(NODE, "containerd"), lang),
    }


def label(lang):
    """The picture's description, for screen readers (also podbag.dev's alt text)."""
    w = WORDS[lang]
    return (w["aria"] + w["aria_kind"] + w["aria_node"]).format(**figures(lang))


def build(lang):
    w = WORDS[lang]
    m = Motion(T)
    o = []

    def bar_scene(t0, t1, icon, title, subtitle, rows, unit, decimals, callout):
        o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
        o.append(icon(56, 48, 52, PODBAG, cls=m.pop(t0 + 0.1, t1), style=FILL_BOX_CENTRE))
        o.append(text(126, 78, title, 26, C["ink"], 700, cls=m.rise(t0 + 0.2, t1), width=640))
        o.append(text(126, 104, subtitle, 14, C["muted"], cls=m.rise(t0 + 0.35, t1), width=640))
        top = max(v for _, v, _ in rows)
        for i, (name, value, mine) in enumerate(rows):
            y = 140 + i * 50
            g0 = t0 + 0.7 + i * 0.18
            g1 = g0 + 1.0
            o.append(text(250, y + 19, name, 15, C["ink"] if mine else C["muted"],
                          700 if mine else None, "end", cls=m.rise(t0 + 0.5 + i * 0.08, t1)))
            width = max(4.0, 420 * value / top)
            color = PODBAG if mine else C["gray"]
            o.append(f'<rect class="{m.grow(g0, g1, t1)}" x="264" y="{y}" width="{width:.1f}" '
                     f'height="26" rx="5" fill="{color}" style="{FILL_BOX_LEFT}"/>')
            if mine:
                o.append(shine(m, 264, y, width, 26, 5, g1 + 0.15))
            o.append(counter(m, 264 + width + 10, y + 19,
                             [f"{number(value * k / 8, decimals, lang)} {unit}" for k in range(1, 9)],
                             g0, g1, t1, 15, C["ink"], 700 if mine else None))
        o.append(f'<g class="{m.pulse(t0 + 3.2)}" style="{FILL_BOX_CENTRE}">'
                 + text(400, 424, callout, 23, PODBAG, 800, "middle",
                        cls=m.pop(t0 + 2.6, t1), style=FILL_BOX_CENTRE, width=740) + "</g>")
        o.append("</g>")

    # The title.
    t0, t1 = 0.0, 3.6
    o.append(f'<g class="{m.scene(0.05, t1)}" opacity="0">')
    o.append(logo(368, 52, 64, cls=m.drop(0.2, t1)))
    o.append(text(400, 178, w["title"], 36, C["ink"], 800, "middle", cls=m.rise(0.6, t1),
                  width=720))
    o.append(text(400, 212, w["sub"], 16, C["muted"], None, "middle", cls=m.rise(0.9, t1),
                  width=720))
    icons = [icon_stopwatch, icon_chip, icon_moon, icon_disk, icon_ram]
    for i, icon in enumerate(icons):
        x = 400 - (len(icons) * 64 - 20) / 2 + i * 64
        o.append(f'<g class="bob" style="animation-delay:{i * 0.2:.1f}s">'
                 + icon(x, 252, 44, PODBAG, cls=m.pop(1.2 + i * 0.12, t1), style=FILL_BOX_CENTRE) + "</g>")
    o.append(ping(m, 400, 84, 40, 0.9, PODBAG))
    o.append("</g>")

    start, start_docker = best(START), value_of(START, "Docker")
    faster_kiri = value_of(START, "Kiri") / start
    call = w["start_call"] if faster_kiri >= 1.1 else w["start_call_docker"]
    hand = m.spin(4.2, 6.2, 2)
    bar_scene(3.6, 9.1, lambda x, y, s, c, cls, style: icon_stopwatch(x, y, s, c, hand, cls, style),
              w["start_t"], w["start_s"], shown(START), "ms", 1,
              call.format(docker=times(start_docker / start, lang), kiri=times(faster_kiri, lang)))
    bar_scene(9.1, 14.6, icon_chip, w["mem_t"], w["mem_s"], shown(MEMORY), "MiB", 0,
              w["mem_call"].format(x=times(value_of(MEMORY, "Docker") / best(MEMORY), lang)))

    # Nothing at rest.
    t0, t1 = 14.6, 19.6
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(icon_moon(56, 48, 52, PODBAG, cls=m.pop(t0 + 0.1, t1), style=FILL_BOX_CENTRE))
    o.append(text(126, 78, w["rest_t"], 26, C["ink"], 700, cls=m.rise(t0 + 0.2, t1), width=640))
    o.append(text(126, 104, w["rest_s"], 14, C["muted"], cls=m.rise(t0 + 0.35, t1), width=640))
    for i, (name, procs, held, mine) in enumerate(REST):
        y = 150 + i * 58
        o.append(text(250, y + 20, name, 16, C["ink"] if mine else C["muted"],
                      700 if mine else None, "end", cls=m.rise(t0 + 0.5 + i * 0.1, t1)))
        if procs == 0:
            o.append(text(268, y + 20, w["no_procs"], 16, C["once"], 700,
                          cls=m.rise(t0 + 0.9, t1), width=280))
        for j in range(procs):
            cx = 280 + j * 30
            o.append(f'<g class="{m.pop(t0 + 0.9 + i * 0.15 + j * 0.1, t1)}" style="{FILL_BOX_CENTRE}">'
                     f'<circle class="beat" cx="{cx}" cy="{y + 14}" r="10" fill="{C["gray"]}"/></g>')
        o.append(text(560, y + 20, f"{mib(held, lang)} MiB", 16, C["ink"], 700 if mine else None,
                      cls=m.rise(t0 + 1.3 + i * 0.1, t1, dy=0)))
    o.append(text(400, 424, w["rest_call"], 23, PODBAG, 800, "middle",
                  cls=m.pop(t0 + 2.4, t1), style=FILL_BOX_CENTRE, width=740))
    o.append("</g>")

    disk, disk_docker = best(DISK), value_of(DISK, "Docker")
    cache, cache_docker = best(CACHE), value_of(CACHE, "Docker")
    bar_scene(19.6, 25.1, icon_disk, w["disk_t"], w["disk_s"], shown(DISK), "MiB", 0,
              w["disk_call"].format(pct=less(disk, disk_docker)))
    bar_scene(25.1, 30.6, icon_ram, w["cache_t"], w["cache_s"], shown(CACHE), "MiB", 0,
              w["cache_call"].format(pct=less(cache, cache_docker)))

    bar_scene(30.6, 36.0, icon_chip, w["kind_t"], w["kind_s"], shown(KIND), "MiB", 1,
              w["kind_call"].format(x=times(value_of(KIND, "Docker") / best(KIND), lang)))

    bar_scene(36.0, 41.6, icon_chip, w["node_t"], w["node_s"], shown(NODE), "MiB", 1,
              w["node_call"].format(x=times(value_of(NODE, "containerd") / best(NODE), lang)))

    # Summary: the last scene, which stays when motion is off.
    t0 = 41.6
    f = figures(lang)
    o.append(f'<g class="{m.scene(t0, T)}">')
    o.append(text(400, 72, w["summary"], 30, C["ink"], 800, "middle", cls=m.rise(t0 + 0.1, T),
                  width=720))
    cards = [(icon_stopwatch, best(START), 1, "ms", w["card_start"], f"{f['start_docker']} ms"),
             (icon_chip, best(MEMORY), 0, "MiB", w["card_mem"], f"{f['mem_docker']} MiB"),
             (icon_disk, best(DISK), 0, "MiB", w["card_disk"], f"{f['disk_docker']} MiB"),
             (icon_ram, best(CACHE), 0, "MiB", w["card_cache"], f"{f['cache_docker']} MiB")]
    for i, (icon, value, decimals, unit, what, docker) in enumerate(cards):
        x = 40 + i * 185
        at = t0 + 0.3 + i * 0.15
        cls = m.rise(at, T)
        o.append(f'<g class="{cls}"><rect x="{x}" y="104" width="165" height="208" rx="14" '
                 f'fill="{C["panel"]}" stroke="{C["line"]}"/>'
                 + icon(x + 60.5, 122, 44, PODBAG)
                 + counter(m, x + 82.5, 214,
                           [f"{number(value * k / 8, decimals, lang)} {unit}" for k in range(1, 9)],
                           at + 0.2, at + 1.2, T, 26, PODBAG, 800, "middle")
                 + text(x + 82.5, 242, what, 13.5, C["ink"], None, "middle", width=150)
                 + text(x + 82.5, 290, w["docker_was"].format(v=docker), 12.5, C["muted"], None,
                        "middle", width=150) + "</g>")
    o.append(logo(318, 344, 40, cls=m.rise(t0 + 1.0, T)))
    o.append(text(368, 372, "podbag.dev", 24, C["ink"], 800, cls=m.rise(t0 + 1.1, T)))
    o.append("</g>")

    return svg_doc(W, H, m, o, label(lang), w["title"], C["bg"], lang)


def langs():
    """The languages to make: all, or the one after --lang."""
    if "--lang" in sys.argv:
        return [sys.argv[sys.argv.index("--lang") + 1]]
    return LANGS


def main():
    for lang in langs():
        svg = build(lang)
        out = REPO / f"docs/images/{named('perf', lang)}.svg"
        out.write_text(svg)
        print("wrote", out)
        if "--video" in sys.argv:
            render_video(svg, REPO / f"docs/media/{named('perf', lang)}.mp4", W, H, T)


if __name__ == "__main__":
    main()
