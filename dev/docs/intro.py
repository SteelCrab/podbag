#!/usr/bin/env python3
"""The README's intro: docs/images/intro.svg, a 66-second animation (CSS, looping) of how
podbag differs from other container engines, what it works with, and the ways to use it. With --video, also
docs/media/intro.mp4 (needs Google Chrome, Node.js 22 and ffmpeg). The numbers are the ones
of dev/docs/perf.py.

One picture and one video per language: intro.svg and intro.mp4 in English, intro-<lang>.svg
and intro-<lang>.mp4 in the others. The app pictures take their labels from Podbag Desktop
(desktop-core/i18n) and the terminal dashboard (src/bin/podbag/tui/labels.json).

usage: python3 dev/docs/intro.py [--video] [--lang LANG]
"""
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from motion import (DARK as C, FILL_BOX_CENTRE, FILL_BOX_LEFT, LANGS, MONO, REPO, SANS,  # noqa: E402
                    Motion, clip, counter, flow, icon_moon, icon_ram, icon_stopwatch, logo, named,
                    number, ping, render_video, shine, stroke, svg_doc, text, text_width, typed)
from perf import (CACHE, DISK, KEEPER, NODE, REST, START, best, figures, less, langs,  # noqa: E402
                  shown, times, value_of)

W, H, T = 800, 450, 53.2
# The video's length. The scene times below count to T; the whole plays at SECONDS / T of that
# speed, slow enough to read each scene.
SECONDS = 66.0
EASE = "animation-timing-function:cubic-bezier(.2,.7,.2,1)"
# The window of a desktop app and of a terminal, in the "ways to use it" scene.
WINDOW = "#141519"
TERMINAL = "#0b0b0d"

WORDS = {
    "en": {
        "tagline": "A container engine that works differently",
        "chips": ["no daemon", "files, not layers", "one static binary"],
        "daemons_others": "Other engines keep daemons running",
        "daemons_podbag": "podbag runs only while containers run",
        "docker_sub": "a client and two daemons",
        "podbag_sub": "one program, no daemon",
        "always_on": "always on",
        "nothing_running": "nothing running",
        "keeper_note": "about {mib} MiB",
        "rest_docker": "At rest: {procs} processes, {mem} MiB",
        "rest_podbag": "At rest: nothing runs",
        "layers_title": "Others store layers. podbag stores files.",
        "layers_tag": "Layers: Docker, Podman, Kiri",
        "files_tag": "Files: podbag",
        "again": "the same jars, stored again",
        "once": "each file once",
        "disk_big": "−{pct} disk",
        "disk_line": "8 Spring services in 2 releases: {mine} MiB instead of {docker} MiB",
        "cache_title": "Files stored once are cached once",
        "cache_sub": "Memory read to start 16 Spring services (page cache)",
        "cache_big": "−{pct} memory",
        "cache_line": "Containers that read the same file share one copy in memory.",
        "fast_title": "And it starts fast",
        "fast_sub": "Start a container: median of 100 runs on Linux",
        "fast_big": "{x}× faster start",
        "fast_line": "One static binary. No daemon to ask. No shim to start.",
        "tools_title": "Your Docker tools keep working",
        "tools_sub": "docker, Compose, buildx and kind talk to podbag's Docker API",
        "migrate_line": "Images, volumes and stopped containers copy over. The source stays in place.",
        "k8s_title": "It runs Kubernetes pods too",
        "k8s_sub": "The kubelet talks to podbag directly: no pause container, no process per pod",
        "k8s_line": "The runtime's own processes with 30 pods (k3s), MiB",
        "mac_title": "On a Mac, the Linux VM rests too",
        "mac_sub": "It shuts down after 60 idle seconds. The next command starts it again.",
        "vm_on": "running",
        "vm_off": "off",
        "vm_idle": "idle",
        "aria_more": " Docker's CLI, Compose, buildx and kind work through its Docker API. It runs Kubernetes pods as a node's runtime: with 30 pods its processes hold {node} MiB (containerd {node_containerd} MiB). On a Mac, its Linux VM shuts down after 60 idle seconds.",
        "ways_title": "Use it your way",
        "ways_sub": "The same engine in an app, in a terminal dashboard and in lessons",
        "desktop_s": "For Linux, macOS and Windows",
        "tui_t": "Terminal dashboard",
        "training_t": "Training",
        "training_s": "27 hands-on modules",
        "modules": "27 modules",
        "lessons": ["Run a container", "Open a web server in the browser",
                    "Keep files across containers", "Connect two containers by name",
                    "Run two services with Docker Compose"],
        "platforms": "Linux · macOS · Windows · x86_64 and arm64",
        "desktop_line": "Podbag Desktop, with the CLI inside: a package for each system",
        "title": "podbag: a container engine that works differently",
        "aria": "podbag intro. Other engines keep daemons running; podbag runs only while "
                "containers run, and nothing at rest. Others store layers; podbag stores files, "
                "each once: {disk} MiB of disk instead of {disk_docker} MiB for 8 Spring "
                "services in 2 releases, and {cache} MiB of page cache instead of "
                "{cache_docker} MiB. A container starts in {start} ms, {x} times faster than "
                "Docker's {start_docker} ms. Use it in Podbag Desktop or in the terminal "
                "dashboard (podbag tui), and learn it in 27 Training modules. Linux, macOS and "
                "Windows; podbag.dev.",
    },
    "ko": {
        "tagline": "다른 방식의 컨테이너 엔진",
        "chips": ["데몬 없음", "레이어 대신 파일", "정적 바이너리 하나"],
        "daemons_others": "다른 엔진은 데몬을 계속 실행합니다",
        "daemons_podbag": "podbag은 컨테이너가 실행될 때만 동작합니다",
        "docker_sub": "클라이언트 하나와 데몬 두 개",
        "podbag_sub": "프로그램 하나, 데몬 없음",
        "always_on": "항상 실행",
        "nothing_running": "실행 중인 것 없음",
        "keeper_note": "약 {mib} MiB",
        "rest_docker": "쉴 때: 프로세스 {procs}개, {mem} MiB",
        "rest_podbag": "쉴 때: 아무것도 실행 안 함",
        "layers_title": "다른 엔진은 레이어를, podbag은 파일을 저장합니다",
        "layers_tag": "레이어: Docker, Podman, Kiri",
        "files_tag": "파일: podbag",
        "again": "같은 jar를 또 저장",
        "once": "파일마다 한 번만",
        "disk_big": "디스크 −{pct}",
        "disk_line": "Spring 서비스 8개, 릴리스 2개: {docker} MiB 대신 {mine} MiB",
        "cache_title": "한 번 저장한 파일은 한 번만 캐시합니다",
        "cache_sub": "Spring 서비스 16개를 시작할 때 읽은 메모리 (페이지 캐시)",
        "cache_big": "메모리 −{pct}",
        "cache_line": "같은 파일을 읽는 컨테이너는 메모리의 사본 하나를 함께 씁니다.",
        "fast_title": "시작도 빠릅니다",
        "fast_sub": "컨테이너 시작: Linux에서 100번 실행한 중앙값",
        "fast_big": "{x}배 빠른 시작",
        "fast_line": "정적 바이너리 하나. 물어볼 데몬도, 띄울 shim도 없습니다.",
        "tools_title": "쓰던 Docker 도구를 그대로 씁니다",
        "tools_sub": "docker, Compose, buildx, kind가 podbag의 Docker API로 동작합니다",
        "migrate_line": "이미지, 볼륨, 중지된 컨테이너를 복사합니다. 원본은 그대로 남습니다.",
        "k8s_title": "Kubernetes 파드도 실행합니다",
        "k8s_sub": "kubelet이 podbag과 직접 통신합니다. pause 컨테이너도, 파드별 프로세스도 없습니다",
        "k8s_line": "파드 30개일 때 런타임 자체 프로세스 (k3s), MiB",
        "mac_title": "Mac에서는 Linux VM도 쉽니다",
        "mac_sub": "60초 동안 쉬면 VM이 꺼집니다. 다음 명령이 다시 켭니다.",
        "vm_on": "실행 중",
        "vm_off": "꺼짐",
        "vm_idle": "대기",
        "aria_more": " Docker CLI, Compose, buildx, kind가 podbag의 Docker API로 동작합니다. 노드의 런타임으로 Kubernetes 파드를 실행합니다: 파드 30개일 때 프로세스는 {node} MiB(containerd {node_containerd} MiB). Mac에서는 Linux VM이 60초 쉬면 꺼집니다.",
        "ways_title": "원하는 방식으로 쓰세요",
        "ways_sub": "같은 엔진을 앱으로, 터미널 대시보드로, 실습으로",
        "desktop_s": "Linux, macOS, Windows용",
        "tui_t": "터미널 대시보드",
        "training_t": "트레이닝",
        "training_s": "실습 모듈 27개",
        "modules": "모듈 27개",
        "lessons": ["컨테이너 실행하기", "브라우저에서 웹 서버 열기", "컨테이너를 바꿔도 파일 남기기",
                    "이름으로 컨테이너 두 개 연결하기", "Docker Compose로 서비스 두 개 실행하기"],
        "platforms": "Linux · macOS · Windows · x86_64, arm64",
        "desktop_line": "Podbag Desktop: CLI가 들어 있는 앱. 시스템마다 패키지가 있습니다",
        "title": "podbag: 다른 방식의 컨테이너 엔진",
        "aria": "podbag 소개 영상. 다른 엔진은 데몬이 계속 실행되지만, podbag은 컨테이너가 "
                "실행될 때만 동작하고 쉴 때는 아무것도 실행하지 않습니다. 다른 엔진은 레이어로, "
                "podbag은 파일로 저장하며 파일마다 한 번만 저장합니다: Spring 서비스 8개, 릴리스 "
                "2개에서 디스크 {disk} MiB({disk_docker} MiB 대신), 페이지 캐시 {cache} "
                "MiB({cache_docker} MiB 대신). 컨테이너는 {start} ms 만에 시작해 Docker"
                "({start_docker} ms)보다 {x}배 빠릅니다. Podbag Desktop이나 터미널 대시보드"
                "(podbag tui)로 쓰고, 트레이닝 모듈 27개로 배웁니다. Linux, macOS, Windows. "
                "podbag.dev.",
    },
    "ja": {
        "tagline": "ほかとは違うコンテナエンジン",
        "chips": ["デーモンなし", "レイヤーではなくファイル", "1つの静的バイナリ"],
        "daemons_others": "ほかのエンジンはデーモンが動き続けます",
        "daemons_podbag": "podbag はコンテナが動く間だけ動きます",
        "docker_sub": "クライアント1つとデーモン2つ",
        "podbag_sub": "プログラム1つ、デーモンなし",
        "always_on": "常に動作",
        "nothing_running": "何も動いていない",
        "keeper_note": "約 {mib} MiB",
        "rest_docker": "休止中: プロセス {procs} 個、{mem} MiB",
        "rest_podbag": "休止中: 何も動かない",
        "layers_title": "ほかはレイヤーを、podbag はファイルを保存",
        "layers_tag": "レイヤー: Docker、Podman、Kiri",
        "files_tag": "ファイル: podbag",
        "again": "同じ jar をもう一度保存",
        "once": "ファイルは1回だけ",
        "disk_big": "ディスク −{pct}",
        "disk_line": "Spring サービス8個・2リリース: {docker} MiB ではなく {mine} MiB",
        "cache_title": "1回保存したファイルは1回だけキャッシュ",
        "cache_sub": "Spring サービス16個の起動で読んだメモリ（ページキャッシュ）",
        "cache_big": "メモリ −{pct}",
        "cache_line": "同じファイルを読むコンテナは、メモリ上の1つのコピーを共有します。",
        "fast_title": "そして起動が速い",
        "fast_sub": "コンテナの起動: Linux で100回実行した中央値",
        "fast_big": "起動が{x}倍速い",
        "fast_line": "静的バイナリ1つ。問い合わせるデーモンも、起動する shim もありません。",
        "tools_title": "いつもの Docker ツールがそのまま使えます",
        "tools_sub": "docker、Compose、buildx、kind が podbag の Docker API で動きます",
        "migrate_line": "イメージ、ボリューム、停止中のコンテナをコピーします。元はそのまま残ります。",
        "k8s_title": "Kubernetes の pod も動かします",
        "k8s_sub": "kubelet が podbag と直接やり取りします。pause コンテナも、pod ごとのプロセスもありません",
        "k8s_line": "pod 30 個でのランタイム自身のプロセス（k3s）、MiB",
        "mac_title": "Mac では Linux VM も休みます",
        "mac_sub": "60 秒使わないと VM が止まります。次のコマンドでまた起動します。",
        "vm_on": "実行中",
        "vm_off": "停止",
        "vm_idle": "待機",
        "aria_more": "Docker の CLI、Compose、buildx、kind が podbag の Docker API で動きます。ノードのランタイムとして Kubernetes の pod を動かします: pod 30 個でプロセスは {node} MiB（containerd {node_containerd} MiB）。Mac では Linux VM が 60 秒使わないと止まります。",
        "ways_title": "好きな方法で使えます",
        "ways_sub": "同じエンジンを、アプリで、ターミナルのダッシュボードで、実習で",
        "desktop_s": "Linux、macOS、Windows 用",
        "tui_t": "ターミナルのダッシュボード",
        "training_t": "トレーニング",
        "training_s": "27 個の実習モジュール",
        "modules": "27 モジュール",
        "lessons": ["コンテナを実行する", "ブラウザーで Web サーバーを開く",
                    "コンテナが変わってもファイルを残す", "2 つのコンテナを名前でつなぐ",
                    "Docker Compose で 2 つのサービスを実行する"],
        "platforms": "Linux · macOS · Windows · x86_64 と arm64",
        "desktop_line": "Podbag Desktop: CLI 入りのアプリ。システムごとのパッケージがあります",
        "title": "podbag: ほかとは違うコンテナエンジン",
        "aria": "podbag の紹介動画。ほかのエンジンはデーモンが動き続けますが、podbag はコンテナが"
                "動いている間だけ動き、休んでいるときは何も動きません。ほかのエンジンはレイヤーで、"
                "podbag はファイルで保存し、ファイルを1回だけ保存します: Spring サービス8個・"
                "2リリースで、ディスク {disk} MiB（{disk_docker} MiB の代わりに）、ページキャッシュ "
                "{cache} MiB（{cache_docker} MiB の代わりに）。コンテナは {start} ms で起動し、"
                "Docker（{start_docker} ms）より{x}倍速いです。Podbag Desktop やターミナルの"
                "ダッシュボード（podbag tui）で使い、27 個のトレーニングモジュールで学べます。"
                "Linux、macOS、Windows。podbag.dev。",
    },
    "zh-CN": {
        "tagline": "一种不一样的容器引擎",
        "chips": ["没有守护进程", "按文件，不按层", "一个静态二进制文件"],
        "daemons_others": "其他引擎的守护进程一直在运行",
        "daemons_podbag": "podbag 只在容器运行时运行",
        "docker_sub": "一个客户端和两个守护进程",
        "podbag_sub": "一个程序，没有守护进程",
        "always_on": "一直运行",
        "nothing_running": "什么也没运行",
        "keeper_note": "约 {mib} MiB",
        "rest_docker": "空闲时：{procs} 个进程，{mem} MiB",
        "rest_podbag": "空闲时：什么也不运行",
        "layers_title": "其他引擎按层存储，podbag 按文件存储",
        "layers_tag": "按层：Docker、Podman、Kiri",
        "files_tag": "按文件：podbag",
        "again": "同样的 jar 又存了一份",
        "once": "每个文件只存一份",
        "disk_big": "磁盘 −{pct}",
        "disk_line": "8 个 Spring 服务、2 个版本：{mine} MiB，而不是 {docker} MiB",
        "cache_title": "只存一份的文件也只缓存一次",
        "cache_sub": "启动 16 个 Spring 服务读入的内存（页缓存）",
        "cache_big": "内存 −{pct}",
        "cache_line": "读取同一文件的容器共用内存中的一份副本。",
        "fast_title": "而且启动很快",
        "fast_sub": "启动一个容器：在 Linux 上运行 100 次的中位数",
        "fast_big": "启动快 {x} 倍",
        "fast_line": "一个静态二进制文件。无需询问守护进程，无需启动 shim。",
        "tools_title": "原有的 Docker 工具照常使用",
        "tools_sub": "docker、Compose、buildx 和 kind 通过 podbag 的 Docker API 工作",
        "migrate_line": "复制镜像、卷和已停止的容器。源保持不变。",
        "k8s_title": "也能运行 Kubernetes pod",
        "k8s_sub": "kubelet 直接与 podbag 通信：没有 pause 容器，也没有每个 pod 一个的进程",
        "k8s_line": "30 个 pod 时运行时自身的进程（k3s），MiB",
        "mac_title": "在 Mac 上，Linux 虚拟机也会休息",
        "mac_sub": "空闲 60 秒后虚拟机关闭。下一条命令会再次启动它。",
        "vm_on": "运行中",
        "vm_off": "已关闭",
        "vm_idle": "空闲",
        "aria_more": "Docker CLI、Compose、buildx 和 kind 通过 podbag 的 Docker API 工作。它作为节点的运行时运行 Kubernetes pod：30 个 pod 时进程占用 {node} MiB（containerd {node_containerd} MiB）。在 Mac 上，Linux 虚拟机空闲 60 秒后关闭。",
        "ways_title": "按你的方式使用",
        "ways_sub": "同一个引擎：应用、终端仪表板和实训",
        "desktop_s": "适用于 Linux、macOS 和 Windows",
        "tui_t": "终端仪表板",
        "training_t": "实训",
        "training_s": "27 个动手实训模块",
        "modules": "27 个模块",
        "lessons": ["运行容器", "在浏览器中打开 Web 服务器", "在不同容器之间保留文件",
                    "通过名称连接两个容器", "用 Docker Compose 运行两个服务"],
        "platforms": "Linux · macOS · Windows · x86_64 和 arm64",
        "desktop_line": "Podbag Desktop：内含 CLI 的应用，每个系统都有安装包",
        "title": "podbag：一种不一样的容器引擎",
        "aria": "podbag 介绍视频。其他引擎的守护进程一直在运行；podbag 只在容器运行时工作，空闲时"
                "什么也不运行。其他引擎按层存储，podbag 按文件存储，每个文件只存一份：8 个 Spring "
                "服务、2 个版本占用磁盘 {disk} MiB（而不是 {disk_docker} MiB），页缓存 {cache} "
                "MiB（而不是 {cache_docker} MiB）。容器 {start} 毫秒启动，比 Docker"
                "（{start_docker} 毫秒）快 {x} 倍。可以在 Podbag Desktop 或终端仪表板"
                "（podbag tui）中使用，并通过 27 个实训模块学习。支持 Linux、macOS 和 Windows。"
                "podbag.dev。",
    },
    "fil": {
        "tagline": "Ibang klase ng container engine",
        "chips": ["walang daemon", "mga file, hindi layer", "isang static binary"],
        "daemons_others": "Laging tumatakbo ang mga daemon ng ibang engine",
        "daemons_podbag": "Tumatakbo lang ang podbag habang may container",
        "docker_sub": "isang client at dalawang daemon",
        "podbag_sub": "isang program, walang daemon",
        "always_on": "laging bukas",
        "nothing_running": "walang tumatakbo",
        "keeper_note": "mga {mib} MiB",
        "rest_docker": "Nakapahinga: {procs} na proseso, {mem} MiB",
        "rest_podbag": "Nakapahinga: walang tumatakbo",
        "layers_title": "Layer ang iniimbak ng iba. File ang sa podbag.",
        "layers_tag": "Mga layer: Docker, Podman, Kiri",
        "files_tag": "Mga file: podbag",
        "again": "iniimbak ulit ang parehong jar",
        "once": "isang beses bawat file",
        "disk_big": "−{pct} disk",
        "disk_line": "8 Spring service sa 2 release: {mine} MiB sa halip na {docker} MiB",
        "cache_title": "Isang beses iniimbak, isang beses kina-cache",
        "cache_sub": "Memory na binasa para simulan ang 16 na Spring service (page cache)",
        "cache_big": "−{pct} memory",
        "cache_line": "Iisang kopya sa memory ang gamit ng mga container na bumabasa ng parehong file.",
        "fast_title": "At mabilis itong magsimula",
        "fast_sub": "Pagsisimula ng container: median ng 100 run sa Linux",
        "fast_big": "{x}× mas mabilis magsimula",
        "fast_line": "Isang static binary. Walang daemon na tatanungin. Walang shim na sisimulan.",
        "tools_title": "Gumagana pa rin ang mga Docker tool mo",
        "tools_sub": "Nakikipag-usap ang docker, Compose, buildx at kind sa Docker API ng podbag",
        "migrate_line": "Kinokopya ang mga image, volume at nakahintong container. Nananatili ang pinagmulan.",
        "k8s_title": "Nagpapatakbo rin ito ng mga Kubernetes pod",
        "k8s_sub": "Direktang nakikipag-usap ang kubelet sa podbag: walang pause container, walang proseso bawat pod",
        "k8s_line": "Sariling proseso ng runtime na may 30 pod (k3s), MiB",
        "mac_title": "Sa Mac, nagpapahinga rin ang Linux VM",
        "mac_sub": "Nagsasara ito pagkatapos ng 60 segundong walang ginagawa. Binubuksan ulit ito ng susunod na command.",
        "vm_on": "tumatakbo",
        "vm_off": "nakasara",
        "vm_idle": "walang ginagawa",
        "aria_more": " Gumagana ang Docker CLI, Compose, buildx at kind sa Docker API nito. Nagpapatakbo ito ng mga Kubernetes pod bilang runtime ng node: sa 30 pod, {node} MiB ang hawak ng mga proseso nito (containerd {node_containerd} MiB). Sa Mac, nagsasara ang Linux VM nito pagkatapos ng 60 segundong walang ginagawa.",
        "ways_title": "Gamitin ito sa paraang gusto mo",
        "ways_sub": "Iisang engine sa isang app, sa dashboard sa terminal at sa mga aralin",
        "desktop_s": "Para sa Linux, macOS at Windows",
        "tui_t": "Dashboard sa terminal",
        "training_t": "Pagsasanay",
        "training_s": "27 hands-on na module",
        "modules": "27 module",
        "lessons": ["Magpatakbo ng container", "Buksan ang web server sa browser",
                    "Panatilihin ang mga file sa pagitan ng mga container",
                    "Ikonekta ang dalawang container gamit ang pangalan",
                    "Magpatakbo ng dalawang service gamit ang Docker Compose"],
        "platforms": "Linux · macOS · Windows · x86_64 at arm64",
        "desktop_line": "Podbag Desktop, kasama ang CLI: may package para sa bawat system",
        "title": "podbag: ibang klase ng container engine",
        "aria": "Intro video ng podbag. Laging tumatakbo ang mga daemon ng ibang engine; tumatakbo "
                "lang ang podbag habang may container, at walang tumatakbo kapag nakapahinga. Mga "
                "layer ang iniimbak ng iba; mga file ang iniimbak ng podbag, bawat isa nang isang "
                "beses: {disk} MiB na disk sa halip na {disk_docker} MiB para sa 8 Spring service "
                "sa 2 release, at {cache} MiB na page cache sa halip na {cache_docker} MiB. "
                "Nagsisimula ang container sa {start} ms, {x} beses na mas mabilis kaysa sa "
                "{start_docker} ms ng Docker. Gamitin ito sa Podbag Desktop o sa dashboard sa "
                "terminal (podbag tui), at matuto sa 27 module ng Pagsasanay. Linux, macOS at "
                "Windows; podbag.dev.",
    },
    "es": {
        "tagline": "Un motor de contenedores distinto",
        "chips": ["sin demonio", "archivos, no capas", "un solo binario estático"],
        "daemons_others": "Otros motores mantienen demonios en marcha",
        "daemons_podbag": "podbag solo funciona mientras hay contenedores",
        "docker_sub": "un cliente y dos demonios",
        "podbag_sub": "un programa, sin demonio",
        "always_on": "siempre activo",
        "nothing_running": "nada en marcha",
        "keeper_note": "unos {mib} MiB",
        "rest_docker": "En reposo: {procs} procesos, {mem} MiB",
        "rest_podbag": "En reposo: nada en marcha",
        "layers_title": "Otros guardan capas. podbag guarda archivos.",
        "layers_tag": "Capas: Docker, Podman, Kiri",
        "files_tag": "Archivos: podbag",
        "again": "los mismos jar, guardados otra vez",
        "once": "cada archivo una vez",
        "disk_big": "−{pct} de disco",
        "disk_line": "8 servicios Spring en 2 versiones: {mine} MiB en lugar de {docker} MiB",
        "cache_title": "Lo que se guarda una vez se cachea una vez",
        "cache_sub": "Memoria leída para arrancar 16 servicios Spring (caché de páginas)",
        "cache_big": "−{pct} de memoria",
        "cache_line": "Los contenedores que leen el mismo archivo comparten una copia en memoria.",
        "fast_title": "Y arranca rápido",
        "fast_sub": "Iniciar un contenedor: mediana de 100 ejecuciones en Linux",
        "fast_big": "Arranca {x}× más rápido",
        "fast_line": "Un solo binario estático. Sin demonio al que preguntar. Sin shim que arrancar.",
        "tools_title": "Tus herramientas de Docker siguen funcionando",
        "tools_sub": "docker, Compose, buildx y kind hablan con la API de Docker de podbag",
        "migrate_line": "Copia imágenes, volúmenes y contenedores detenidos. El origen no cambia.",
        "k8s_title": "También ejecuta pods de Kubernetes",
        "k8s_sub": "El kubelet habla directamente con podbag: sin contenedor pause ni un proceso por pod",
        "k8s_line": "Procesos propios del runtime con 30 pods (k3s), MiB",
        "mac_title": "En un Mac, la VM Linux también descansa",
        "mac_sub": "Se apaga tras 60 segundos sin uso. El siguiente comando la arranca de nuevo.",
        "vm_on": "en marcha",
        "vm_off": "apagada",
        "vm_idle": "sin uso",
        "aria_more": " La CLI de Docker, Compose, buildx y kind funcionan a través de su API de Docker. Ejecuta pods de Kubernetes como runtime de un nodo: con 30 pods sus procesos ocupan {node} MiB (containerd {node_containerd} MiB). En un Mac, su VM Linux se apaga tras 60 segundos sin uso.",
        "ways_title": "Úsalo a tu manera",
        "ways_sub": "El mismo motor en una app, en un panel de terminal y en lecciones",
        "desktop_s": "Para Linux, macOS y Windows",
        "tui_t": "Panel en la terminal",
        "training_t": "Formación",
        "training_s": "27 módulos prácticos",
        "modules": "27 módulos",
        "lessons": ["Ejecuta un contenedor", "Abre un servidor web en el navegador",
                    "Conserva archivos entre contenedores", "Conecta dos contenedores por su nombre",
                    "Ejecuta dos servicios con Docker Compose"],
        "platforms": "Linux · macOS · Windows · x86_64 y arm64",
        "desktop_line": "Podbag Desktop, con la CLI incluida: un paquete para cada sistema",
        "title": "podbag: un motor de contenedores distinto",
        "aria": "Vídeo de introducción a podbag. Otros motores mantienen demonios en marcha; podbag "
                "solo funciona mientras hay contenedores y, en reposo, no ejecuta nada. Otros "
                "guardan capas; podbag guarda archivos, cada uno una vez: {disk} MiB de disco en "
                "lugar de {disk_docker} MiB para 8 servicios Spring en 2 versiones, y {cache} MiB "
                "de caché de páginas en lugar de {cache_docker} MiB. Un contenedor arranca en "
                "{start} ms, {x} veces más rápido que los {start_docker} ms de Docker. Úsalo en "
                "Podbag Desktop o en el panel de la terminal (podbag tui), y aprende con 27 "
                "módulos de Formación. Linux, macOS y Windows; podbag.dev.",
    },
    "vi": {
        "tagline": "Một công cụ container khác biệt",
        "chips": ["không daemon", "tệp, không phải lớp", "một tệp nhị phân tĩnh"],
        "daemons_others": "Các công cụ khác luôn chạy daemon",
        "daemons_podbag": "podbag chỉ chạy khi có container chạy",
        "docker_sub": "một client và hai daemon",
        "podbag_sub": "một chương trình, không daemon",
        "always_on": "luôn chạy",
        "nothing_running": "không có gì chạy",
        "keeper_note": "khoảng {mib} MiB",
        "rest_docker": "Khi nghỉ: {procs} tiến trình, {mem} MiB",
        "rest_podbag": "Khi nghỉ: không có gì chạy",
        "layers_title": "Công cụ khác lưu lớp. podbag lưu tệp.",
        "layers_tag": "Lớp: Docker, Podman, Kiri",
        "files_tag": "Tệp: podbag",
        "again": "cùng các jar, lưu thêm lần nữa",
        "once": "mỗi tệp một lần",
        "disk_big": "−{pct} đĩa",
        "disk_line": "8 dịch vụ Spring ở 2 bản phát hành: {mine} MiB thay vì {docker} MiB",
        "cache_title": "Tệp lưu một lần thì đệm một lần",
        "cache_sub": "Bộ nhớ đọc để khởi động 16 dịch vụ Spring (page cache)",
        "cache_big": "−{pct} bộ nhớ",
        "cache_line": "Các container đọc cùng một tệp dùng chung một bản trong bộ nhớ.",
        "fast_title": "Và khởi động nhanh",
        "fast_sub": "Khởi động một container: trung vị của 100 lần chạy trên Linux",
        "fast_big": "Khởi động nhanh hơn {x} lần",
        "fast_line": "Một tệp nhị phân tĩnh. Không daemon để hỏi. Không shim để khởi động.",
        "tools_title": "Công cụ Docker của bạn vẫn dùng được",
        "tools_sub": "docker, Compose, buildx và kind làm việc với Docker API của podbag",
        "migrate_line": "Sao chép image, volume và container đã dừng. Nguồn vẫn giữ nguyên.",
        "k8s_title": "Nó cũng chạy pod Kubernetes",
        "k8s_sub": "kubelet làm việc trực tiếp với podbag: không container pause, không tiến trình cho từng pod",
        "k8s_line": "Tiến trình của chính runtime với 30 pod (k3s), MiB",
        "mac_title": "Trên Mac, VM Linux cũng nghỉ",
        "mac_sub": "VM tắt sau 60 giây không dùng. Lệnh tiếp theo sẽ bật lại.",
        "vm_on": "đang chạy",
        "vm_off": "đã tắt",
        "vm_idle": "không dùng",
        "aria_more": " Docker CLI, Compose, buildx và kind làm việc qua Docker API của nó. Nó chạy pod Kubernetes như runtime của một node: với 30 pod, các tiến trình của nó giữ {node} MiB (containerd {node_containerd} MiB). Trên Mac, VM Linux tắt sau 60 giây không dùng.",
        "ways_title": "Dùng theo cách của bạn",
        "ways_sub": "Cùng một công cụ trong ứng dụng, bảng điều khiển terminal và bài học",
        "desktop_s": "Cho Linux, macOS và Windows",
        "tui_t": "Bảng điều khiển trong terminal",
        "training_t": "Thực hành",
        "training_s": "27 mô-đun thực hành",
        "modules": "27 mô-đun",
        "lessons": ["Chạy một container", "Mở máy chủ web trong trình duyệt",
                    "Giữ tệp khi thay container", "Kết nối hai container bằng tên",
                    "Chạy hai dịch vụ bằng Docker Compose"],
        "platforms": "Linux · macOS · Windows · x86_64 và arm64",
        "desktop_line": "Podbag Desktop, có sẵn CLI: gói cài cho từng hệ thống",
        "title": "podbag: một công cụ container khác biệt",
        "aria": "Video giới thiệu podbag. Các công cụ khác luôn chạy daemon; podbag chỉ chạy khi có "
                "container, và không chạy gì khi nghỉ. Các công cụ khác lưu theo lớp; podbag lưu "
                "theo tệp, mỗi tệp một lần: {disk} MiB đĩa thay vì {disk_docker} MiB cho 8 dịch vụ "
                "Spring ở 2 bản phát hành, và {cache} MiB page cache thay vì {cache_docker} MiB. "
                "Container khởi động trong {start} ms, nhanh hơn {x} lần so với {start_docker} ms "
                "của Docker. Dùng trong Podbag Desktop hoặc bảng điều khiển terminal (podbag tui), "
                "và học với 27 mô-đun Thực hành. Linux, macOS và Windows; podbag.dev.",
    },
    "ru": {
        "tagline": "Контейнерный движок, который работает иначе",
        "chips": ["без демона", "файлы, а не слои", "один статический файл"],
        "daemons_others": "Другие движки держат демоны запущенными",
        "daemons_podbag": "podbag работает, только пока работают контейнеры",
        "docker_sub": "клиент и два демона",
        "podbag_sub": "одна программа, без демона",
        "always_on": "всегда запущен",
        "nothing_running": "ничего не запущено",
        "keeper_note": "около {mib} MiB",
        "rest_docker": "В простое: {mem} MiB в {procs} процессах",
        "rest_podbag": "В простое: ничего не запущено",
        "layers_title": "Другие хранят слои. podbag хранит файлы.",
        "layers_tag": "Слои: Docker, Podman, Kiri",
        "files_tag": "Файлы: podbag",
        "again": "те же jar сохранены ещё раз",
        "once": "каждый файл один раз",
        "disk_big": "−{pct} диска",
        "disk_line": "8 сервисов Spring в 2 релизах: {mine} MiB вместо {docker} MiB",
        "cache_title": "Файл хранится один раз и кешируется один раз",
        "cache_sub": "Память, прочитанная при запуске 16 сервисов Spring (кеш страниц)",
        "cache_big": "−{pct} памяти",
        "cache_line": "Контейнеры, которые читают один файл, делят одну его копию в памяти.",
        "fast_title": "И быстро запускается",
        "fast_sub": "Запуск контейнера: медиана 100 запусков в Linux",
        "fast_big": "Запуск {x}× быстрее",
        "fast_line": "Один статический файл. Ни демона, ни shim.",
        "tools_title": "Ваши инструменты Docker работают как прежде",
        "tools_sub": "docker, Compose, buildx и kind работают через Docker API podbag",
        "migrate_line": "Копирует образы, тома и остановленные контейнеры. Источник не меняется.",
        "k8s_title": "Запускает и поды Kubernetes",
        "k8s_sub": "kubelet обращается к podbag напрямую: без контейнера pause и без процесса на каждый под",
        "k8s_line": "Собственные процессы среды выполнения при 30 подах (k3s), MiB",
        "mac_title": "На Mac отдыхает и ВМ Linux",
        "mac_sub": "Она выключается после 60 секунд простоя. Следующая команда запускает её снова.",
        "vm_on": "работает",
        "vm_off": "выключена",
        "vm_idle": "простой",
        "aria_more": " CLI Docker, Compose, buildx и kind работают через его Docker API. Он запускает поды Kubernetes как среда выполнения узла: при 30 подах его процессы занимают {node} MiB (containerd {node_containerd} MiB). На Mac его ВМ Linux выключается после 60 секунд простоя.",
        "ways_title": "Используйте как удобно",
        "ways_sub": "Один движок: в приложении, в панели в терминале и в уроках",
        "desktop_s": "Для Linux, macOS и Windows",
        "tui_t": "Панель в терминале",
        "training_t": "Обучение",
        "training_s": "27 практических модулей",
        "modules": "27 модулей",
        "platforms": "Linux · macOS · Windows · x86_64 и arm64",
        "desktop_line": "Podbag Desktop со встроенным CLI: пакет для каждой системы",
        "title": "podbag: контейнерный движок, который работает иначе",
        "aria": "Вводное видео podbag. Другие движки держат демоны запущенными; podbag работает, только пока работают контейнеры, а в простое не запускает ничего. Другие хранят слои; podbag хранит файлы, каждый один раз: {disk} MiB диска вместо {disk_docker} MiB для 8 сервисов Spring в 2 релизах и {cache} MiB кеша страниц вместо {cache_docker} MiB. Контейнер запускается за {start} ms, в {x} раз быстрее, чем {start_docker} ms у Docker. Работайте в Podbag Desktop или в панели в терминале (podbag tui) и учитесь на 27 модулях Обучения. Linux, macOS и Windows; podbag.dev.",
        "lessons": ["Запустите контейнер", "Откройте веб-сервер в браузере", "Сохраните файлы при смене контейнеров", "Соедините два контейнера по имени", "Запустите два сервиса с Docker Compose"],
    },
}


def app_labels(lang):
    """The labels of Podbag Desktop and of the terminal dashboard in lang."""
    desktop = json.loads((REPO / f"desktop-core/i18n/{lang}.json").read_text())
    tui = json.loads((REPO / "src/bin/podbag/tui/labels.json").read_text())
    i = LANGS.index(lang)
    kinds = ["containers", "images", "volumes", "networks"]
    return {
        "nav": [desktop[f"nav.{k}"] for k in kinds + ["kubernetes", "tutorials"]],
        "run": desktop["action.run"],
        "tabs": [tui[f"nav.{k}"][i] for k in kinds],
        "cols": [tui[k][i] for k in ("col.name", "col.image", "detail.status")],
        "stop": tui["action.stop"][i],
        "logs": tui["action.logs"][i],
    }


def mode(rows):
    """The name of podbag's bar: its better mode, as in perf.svg."""
    return next(row[0] for row in shown(rows) if row[-1])


def speedup():
    return value_of(START, "Docker") / best(START)


def label(lang):
    """The picture's description, for screen readers (also podbag.dev's alt text)."""
    w = WORDS[lang]
    return (w["aria"] + w["aria_more"]).format(x=times(speedup(), lang), **figures(lang))


def chip_width(name):
    return len(name) * 7.2 + 16


def build(lang):
    w = WORDS[lang]
    ui = app_labels(lang)
    m = Motion(T, SECONDS / T)
    o = []
    f = figures(lang)
    disk, disk_docker = best(DISK), value_of(DISK, "Docker")
    cache, cache_docker = best(CACHE), value_of(CACHE, "Docker")
    start, start_docker = best(START), value_of(START, "Docker")
    _, rest_procs, rest_mem, _ = next(row for row in REST if row[0] == "Docker")

    def chip(x, y, name, kind="plain", cls=None):
        cw = chip_width(name)
        fill, stroke, ink = {"shared": (C["accent"], C["accent"], "#1a1a19"),
                             "again": (C["again"], C["again"], "#1a1a19"),
                             "plain": (C["panel"], C["line"], C["ink"])}[kind]
        c = f' class="{cls}"' if cls else ""
        o.append(f'<g{c}><rect x="{x:.1f}" y="{y}" width="{cw:.1f}" height="24" rx="6" fill="{fill}" '
                 f'stroke="{stroke}"/>' + text(x + cw / 2, y + 16.5, name, 12, ink, None, "middle",
                                                font=MONO) + "</g>")
        return cw

    def pill(x, y, name, note, cls, beat=False):
        dot = f'<circle{" class=\"beat\"" if beat else ""} cx="{x + 18}" cy="{y + 17}" r="5" fill="{C["accent"]}"/>'
        o.append(f'<g class="{cls}"><rect x="{x}" y="{y}" width="290" height="34" rx="9" '
                 f'fill="{C["panel2"]}"/>{dot}' + text(x + 32, y + 22, name, 14, C["ink"], None,
                                                        font=MONO)
                 + text(x + 278, y + 22, note, 12, C["muted"], None, "end", width=110) + "</g>")

    def bars(rows, t0, t1, top, unit, decimals):
        for i, (name, value, mine, g0, g1) in enumerate(rows):
            y = 150 + i * 62
            o.append(text(190, y + 21, name, 17, C["ink"] if mine else C["muted"],
                          700 if mine else None, "end", cls=m.rise(t0 + 0.4, t1)))
            width = max(5.0, 470 * value / top)
            o.append(f'<rect class="{m.grow(g0, g1, t1)}" x="204" y="{y}" width="{width:.1f}" '
                     f'height="30" rx="6" fill="{C["accent"] if mine else C["gray"]}" '
                     f'style="{FILL_BOX_LEFT}"/>')
            if mine:
                o.append(shine(m, 204, y, width, 30, 6, g1 + 0.15))
            o.append(counter(m, 204 + width + 12, y + 21,
                             [f"{number(value * k / 8, decimals, lang)} {unit}" for k in range(1, 9)],
                             g0, g1, t1, 17, C["ink"], 700 if mine else None))

    # 1. Who we are.
    t1 = 3.8
    o.append(f'<g class="{m.scene(0.05, t1)}" opacity="0">')
    o.append(logo(352, 40, 96, cls=m.drop(0.15, t1)))
    o.append(text(400, 206, "podbag", 68, C["ink"], 800, "middle", cls=m.rise(0.6, t1)))
    o.append(text(400, 248, w["tagline"], 22, C["muted"], None, "middle", cls=m.rise(1.0, t1),
                  width=720))
    widths = [text_width(word, 15) * 1.06 + 32 for word in w["chips"]]
    x = 400 - (sum(widths) + 12 * (len(widths) - 1)) / 2
    for i, (word, cw) in enumerate(zip(w["chips"], widths)):
        o.append(f'<g class="bob" style="animation-delay:{i * 0.3:.1f}s">'
                 f'<g class="{m.rise(1.5 + i * 0.2, t1)}"><rect x="{x:.1f}" y="284" width="{cw:.1f}" '
                 f'height="34" rx="17" fill="{C["panel2"]}" stroke="{C["line"]}"/>'
                 + text(x + cw / 2, 306, word, 15, C["ink"], 600, "middle") + "</g></g>")
        x += cw + 12
    o.append(ping(m, 400, 88, 58, 0.9, C["accent"]))
    o.append("</g>")

    # 2. No daemon.
    t0, t1 = 3.8, 10.0
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(text(400, 56, w["daemons_others"], 26, C["ink"], 800, "middle",
                  cls=m.rise(4.0, 6.9), width=740))
    o.append(text(400, 56, w["daemons_podbag"], 26, C["ink"], 800, "middle",
                  cls=m.rise(6.9, 9.9), width=740))
    for x, title, sub in [(60, "Docker Engine", w["docker_sub"]),
                          (410, "podbag", w["podbag_sub"])]:
        o.append(f'<rect x="{x}" y="84" width="330" height="324" rx="16" fill="{C["panel"]}" '
                 f'stroke="{C["line"]}"/>')
        o.append(text(x + 20, 116, title, 18, C["ink"], 700))
        o.append(text(x + 20, 138, sub, 13, C["muted"], width=290))
    pill(80, 156, "dockerd", w["always_on"], m.rise(4.3, 9.9), beat=True)
    pill(80, 196, "containerd", w["always_on"], m.rise(4.5, 9.9), beat=True)
    for i, name in enumerate(["web", "api", "db"]):
        pill(80, 236 + i * 40, "containerd-shim", name, m.rise(5.4 + i * 0.15, 8.2))
    o.append(f'<g class="{m.windows((4.0, 5.3), (8.9, 9.9))}"><rect x="430" y="156" width="290" '
             f'height="160" rx="10" fill="none" stroke="{C["line"]}" stroke-dasharray="6 5"/>'
             + text(575, 242, w["nothing_running"], 16, C["muted"], None, "middle", width=270)
             + "</g>")
    pill(430, 156, "keeper", w["keeper_note"].format(mib=number(KEEPER, 0, lang)), m.rise(5.3, 8.9))
    for x in (80, 430):
        cx = x
        for i, name in enumerate(["web", "api", "db"]):
            cx += chip(cx, 362, name, cls=m.rise(5.4 + i * 0.15, 8.2)) + 8
    o.append(text(80, 392, w["rest_docker"].format(procs=rest_procs, mem=f["rest_docker"]), 16,
                  C["again"], 700, cls=m.rise(8.4, 9.9), width=300))
    o.append(text(430, 392, w["rest_podbag"], 16, C["once"], 700, cls=m.rise(8.9, 9.9),
                  width=300))
    o.append("</g>")

    # 3. Files, not layers.
    t0, t1 = 10.0, 16.4
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(text(400, 56, w["layers_title"], 26, C["ink"], 800, "middle", cls=m.rise(10.1, t1),
                  width=740))
    o.append(text(60, 100, w["layers_tag"], 15, C["muted"], 600, width=330))
    o.append(text(420, 100, w["files_tag"], 15, C["muted"], 600, width=320))
    for y, tag, names, kinds, start_at in [
            (114, "A", ["spring.jar", "jackson.jar", "orders.jar"], ["shared", "shared", "plain"], 10.5),
            (164, "B", ["spring.jar", "jackson.jar", "payments.jar"], ["again", "again", "plain"], 11.2)]:
        cls = m.rise(start_at, t1)
        o.append(f'<g class="{cls}"><rect x="60" y="{y}" width="330" height="40" rx="9" '
                 f'fill="{C["panel2"]}"/>' + text(78, y + 26, tag, 14, C["muted"], 700) + "</g>")
        x = 100
        for name, kind in zip(names, kinds):
            x += chip(x, y + 8, name, kind, cls=cls) + 6
    o.append(text(60, 236, w["again"], 15, C["again"], 700, cls=m.rise(11.8, t1), width=330))
    o.append(f'<rect x="420" y="114" width="320" height="90" rx="10" fill="none" '
             f'stroke="{C["line"]}" stroke-dasharray="6 5"/>')
    slots = {}
    x = 438
    for i, (name, kind) in enumerate([("spring.jar", "shared"), ("jackson.jar", "shared"),
                                      ("orders.jar", "plain")]):
        slots[name] = (x, 128)
        x += chip(x, 128, name, kind, cls=m.rise(10.6 + i * 0.12, t1)) + 8
    slots["payments.jar"] = (438, 164)
    chip(438, 164, "payments.jar", "plain", cls=m.rise(11.4, t1))
    # Image B's copies of the shared jars fly over from the left and merge with the ones here.
    source_x = {"spring.jar": 100, "jackson.jar": 100 + chip_width("spring.jar") + 6}
    for name in ("spring.jar", "jackson.jar"):
        sx, sy = slots[name]
        chip(sx, sy, name, "shared", cls=m.move(source_x[name] - sx, 172 - sy, 11.6, 12.3, 12.6))
        o.append(f'<rect class="{m.frames([(0, "opacity:0"), (12.3, "opacity:0"), (12.45, "opacity:1"), (13.0, "opacity:0"), (T, "opacity:0")])}" '
                 f'x="{sx - 3:.1f}" y="{sy - 3}" width="{chip_width(name) + 6:.1f}" height="30" rx="8" '
                 f'fill="none" stroke="{C["once"]}" stroke-width="2.5"/>')
    o.append(text(420, 236, w["once"], 15, C["once"], 700, cls=m.rise(12.6, t1), width=320))
    o.append(f'<g class="{m.pulse(13.8)}" style="{FILL_BOX_CENTRE}">'
             + text(400, 322, w["disk_big"].format(pct=less(disk, disk_docker)), 54, C["accent"],
                  800, "middle", cls=m.pop(13.2, t1), style=FILL_BOX_CENTRE, width=720) + "</g>")
    o.append(text(400, 360, w["disk_line"].format(mine=f["disk"], docker=f["disk_docker"]), 16,
                  C["muted"], None, "middle", cls=m.rise(13.6, t1), width=720))
    o.append("</g>")

    # 4. Stored once, cached once.
    t0, t1 = 16.4, 21.8
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(icon_ram(56, 46, 52, C["accent"], cls=m.pop(16.5, t1), style=FILL_BOX_CENTRE))
    o.append(text(126, 76, w["cache_title"], 26, C["ink"], 800, cls=m.rise(16.6, t1), width=640))
    o.append(text(126, 102, w["cache_sub"], 15, C["muted"], cls=m.rise(16.8, t1), width=640))
    bars([("Docker", cache_docker, False, 17.3, 18.4), (mode(CACHE), cache, True, 17.5, 18.4)], t0,
         t1, cache_docker, "MiB", 0)
    o.append(f'<g class="{m.pulse(19.5)}" style="{FILL_BOX_CENTRE}">'
             + text(400, 330, w["cache_big"].format(pct=less(cache, cache_docker)), 54, C["accent"],
                  800, "middle", cls=m.pop(18.9, t1), style=FILL_BOX_CENTRE, width=720) + "</g>")
    o.append(text(400, 368, w["cache_line"], 16, C["muted"], None, "middle", cls=m.rise(19.3, t1),
                  width=720))
    o.append("</g>")

    # 5. Fast.
    t0, t1 = 21.8, 26.2
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(icon_stopwatch(56, 46, 52, C["accent"], hand_cls=m.spin(22.2, 24.2, 2),
                            cls=m.pop(21.9, t1), style=FILL_BOX_CENTRE))
    o.append(text(126, 76, w["fast_title"], 26, C["ink"], 800, cls=m.rise(22.0, t1), width=640))
    o.append(text(126, 102, w["fast_sub"], 15, C["muted"], cls=m.rise(22.2, t1), width=640))
    # podbag's bar grows in the same share of the time as its share of Docker's.
    bars([("Docker", start_docker, False, 22.6, 23.9),
          (mode(START), start, True, 22.6, 22.6 + max(0.15, 1.3 * start / start_docker))],
         t0, t1, start_docker, "ms", 1)
    o.append(f'<g class="{m.pulse(24.7)}" style="{FILL_BOX_CENTRE}">'
             + text(400, 330, w["fast_big"].format(x=times(speedup(), lang)), 54, C["accent"], 800,
                  "middle", cls=m.pop(24.1, t1), style=FILL_BOX_CENTRE, width=720) + "</g>")
    o.append(text(400, 368, w["fast_line"], 16, C["muted"], None, "middle", cls=m.rise(24.4, t1),
                  width=720))
    o.append("</g>")

    # 6. The Docker tools, through podbag's Docker API; and moving over from Docker.
    t0, t1 = 26.2, 32.2
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(text(400, 56, w["tools_title"], 26, C["ink"], 800, "middle", cls=m.rise(t0 + 0.1, t1),
                  width=740))
    o.append(text(400, 82, w["tools_sub"], 15, C["muted"], None, "middle", cls=m.rise(t0 + 0.3, t1),
                  width=740))
    o.append(f'<g class="{m.rise(t0 + 0.5, t1)}"><rect x="352" y="150" width="120" height="76" rx="12" '
             f'fill="{C["panel"]}" stroke="{C["accent"]}"/>'
             + text(412, 183, "Docker API", 14, C["ink"], 700, "middle")
             + text(412, 205, "docker.sock", 11, C["muted"], None, "middle", font=MONO) + "</g>")
    o.append(f'<g class="{m.rise(t0 + 0.7, t1)}"><rect x="560" y="132" width="180" height="112" rx="16" '
             f'fill="{C["panel"]}" stroke="{C["line"]}"/>' + logo(626, 144, 48)
             + text(650, 222, "podbag", 20, C["ink"], 800, "middle") + "</g>")
    for i, tool in enumerate(["docker", "docker compose", "docker buildx", "kind"]):
        y, at = 108 + i * 42, t0 + 0.6 + i * 0.15
        o.append(f'<g class="{m.rise(at, t1)}"><rect x="60" y="{y}" width="200" height="32" rx="8" '
                 f'fill="{C["panel2"]}"/>' + text(76, y + 21, "$ " + tool, 13, C["ink"], None, font=MONO)
                 + "</g>")
        o.append(stroke(m, 260, y + 16, 352, 188, at + 0.3, at + 0.8, t1, C["line"], 1.5))
        o.append(flow(m, 260, y + 16, 352, 188, at + 0.9, C["accent"], times=3, gap=1.0))
    o.append(stroke(m, 472, 188, 560, 188, t0 + 1.4, t0 + 1.8, t1, C["line"], 1.5))
    o.append(flow(m, 472, 188, 560, 188, t0 + 2.1, C["accent"], times=4, gap=0.8))
    command = "podbag migrate --from docker --to podbag image alpine:latest"
    o.append(f'<g class="{m.rise(t0 + 2.4, t1)}"><rect x="70" y="296" width="660" height="44" rx="10" '
             f'fill="{C["panel2"]}" stroke="{C["line"]}"/>'
             + text(90, 323, "$", 11.6, C["muted"], None, font=MONO)
             + typed(m, 104, 323, command, 11.6, C["ink"], t0 + 2.9, t0 + 4.2, C["panel2"], caret_end=t1)
             + "</g>")
    o.append(text(400, 372, w["migrate_line"], 15, C["muted"], None, "middle",
                  cls=m.rise(t0 + 4.3, t1), width=720))
    o.append("</g>")

    # 7. Kubernetes: the kubelet runs pods with podbag as the node's runtime.
    t0, t1 = 32.2, 38.4
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(text(400, 56, w["k8s_title"], 26, C["ink"], 800, "middle", cls=m.rise(t0 + 0.1, t1),
                  width=740))
    o.append(text(400, 82, w["k8s_sub"], 15, C["muted"], None, "middle", cls=m.rise(t0 + 0.3, t1),
                  width=740))
    o.append(f'<g class="{m.rise(t0 + 0.5, t1)}"><rect x="50" y="108" width="130" height="50" rx="10" '
             f'fill="{C["panel"]}" stroke="{C["line"]}"/>'
             + text(115, 139, "kubelet", 14, C["ink"], None, "middle", font=MONO) + "</g>")
    o.append(f'<g class="{m.rise(t0 + 0.7, t1)}"><rect x="250" y="108" width="200" height="50" rx="10" '
             f'fill="{C["panel"]}" stroke="{C["accent"]}"/>'
             + text(350, 139, "podbag cri serve", 14, C["ink"], None, "middle", font=MONO) + "</g>")
    o.append(text(215, 126, "CRI", 11, C["muted"], None, "middle", cls=m.rise(t0 + 0.9, t1)))
    o.append(stroke(m, 180, 133, 250, 133, t0 + 0.9, t0 + 1.2, t1, C["line"], 1.5))
    o.append(flow(m, 180, 133, 250, 133, t0 + 1.3, C["accent"], times=5, gap=0.9, took=0.5))
    o.append(stroke(m, 450, 133, 500, 133, t0 + 1.1, t0 + 1.4, t1, C["line"], 1.5))
    for n in range(30):
        px, py = 510 + (n % 10) * 24, 100 + (n // 10) * 24
        o.append(f'<rect class="{m.pop(t0 + 1.4 + n * 0.05, t1)}" x="{px}" y="{py}" width="18" '
                 f'height="18" rx="4" fill="{C["accent"]}" fill-opacity=".85" style="{FILL_BOX_CENTRE}"/>')
    o.append(counter(m, 627, 192, [f"× {k}" for k in (5, 10, 15, 20, 25, 30)], t0 + 1.4, t0 + 2.9, t1,
                     14, C["muted"], 700, "middle", MONO))
    cx = 50
    for i, name in enumerate(["kubectl exec", "kubectl attach", "volumes[].image"]):
        cx += chip(cx, 176, name, cls=m.rise(t0 + 1.8 + i * 0.12, t1)) + 8
    cx = 50
    for i, name in enumerate(["seccomp", "AppArmor", "SELinux"]):
        cx += chip(cx, 208, name, cls=m.rise(t0 + 2.2 + i * 0.12, t1)) + 8
    o.append(text(400, 268, w["k8s_line"], 14, C["muted"], None, "middle", cls=m.rise(t0 + 2.6, t1),
                  width=720))
    rows = shown(NODE)
    top = max(row[1] for row in rows)
    for i, (name, value, mine) in enumerate(rows):
        y, g0 = 284 + i * 36, t0 + 2.9 + i * 0.18
        g1 = g0 + 1.0
        o.append(text(250, y + 16, name, 15, C["ink"] if mine else C["muted"], 700 if mine else None,
                      "end", cls=m.rise(t0 + 2.7 + i * 0.08, t1)))
        width = max(4.0, 380 * value / top)
        o.append(f'<rect class="{m.grow(g0, g1, t1)}" x="264" y="{y}" width="{width:.1f}" height="22" '
                 f'rx="5" fill="{C["accent"] if mine else C["gray"]}" style="{FILL_BOX_LEFT}"/>')
        if mine:
            o.append(shine(m, 264, y, width, 22, 5, g1 + 0.15))
        o.append(counter(m, 264 + width + 10, y + 16,
                         [f"{number(value * k / 8, 1, lang)} MiB" for k in range(1, 9)], g0, g1, t1, 15,
                         C["ink"], 700 if mine else None))
    o.append("</g>")

    # 8. On a Mac: the Linux VM shuts down when idle, and the next command starts it.
    t0, t1 = 38.4, 44.4
    idle, off, again = t0 + 1.9, t0 + 3.2, t0 + 5.0
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(text(400, 56, w["mac_title"], 26, C["ink"], 800, "middle", cls=m.rise(t0 + 0.1, t1),
                  width=740))
    o.append(text(400, 82, w["mac_sub"], 15, C["muted"], None, "middle", cls=m.rise(t0 + 0.3, t1),
                  width=740))
    o.append(f'<rect x="110" y="104" width="580" height="222" rx="16" fill="{C["panel"]}" '
             f'stroke="{C["line"]}"/>' + text(132, 130, "macOS", 13, C["muted"], 600))
    dim = m.frames([(0, "opacity:1"), (off, "opacity:1"), (off + 0.3, "opacity:.3"),
                    (again, "opacity:.3"), (again + 0.3, "opacity:1"), (T, "opacity:1")])
    o.append(f'<g class="{dim}"><rect x="140" y="144" width="330" height="160" rx="12" '
             f'fill="{C["panel2"]}" stroke="{C["accent"]}"/>'
             + text(160, 172, "Linux VM", 15, C["ink"], 700) + "</g>")
    o.append(text(452, 172, w["vm_on"], 13, C["once"], 700, "end",
                  cls=m.windows((t0 + 0.4, off + 0.1), (again + 0.2, t1)), width=130))
    o.append(text(452, 172, w["vm_off"], 13, C["muted"], 700, "end", cls=m.show(off + 0.2, again + 0.1, 0.2),
                  width=130))
    cx = 160
    for i, name in enumerate(["web", "api", "db"]):
        shown_until = t0 + 1.0 + i * 0.3
        cw = chip_width(name)
        o.append(f'<g class="{m.show(t0 + 0.6, shown_until, 0.2)}"><rect x="{cx:.1f}" y="212" '
                 f'width="{cw:.1f}" height="24" rx="6" fill="{C["panel"]}" stroke="{C["line"]}"/>'
                 + text(cx + cw / 2, 228.5, name, 12, C["ink"], None, "middle", font=MONO) + "</g>")
        cx += cw + 8
    cw = chip_width("web")
    o.append(f'<g class="{m.pop(again + 0.4, t1)}" style="{FILL_BOX_CENTRE}"><rect x="160" y="212" '
             f'width="{cw:.1f}" height="24" rx="6" fill="{C["accent"]}"/>'
             + text(160 + cw / 2, 228.5, "web", 12, "#1a1a19", None, "middle", font=MONO) + "</g>")
    # The idle time runs out on a ring; then the VM is off.
    around = 2 * 3.14159 * 44
    ring = m.frames([(0, f"stroke-dashoffset:{around:.1f}"), (idle, f"stroke-dashoffset:{around:.1f}"),
                     (off, "stroke-dashoffset:0"), (T, "stroke-dashoffset:0")])
    o.append(f'<g class="{m.show(idle - 0.2, off + 0.3, 0.2)}"><circle cx="580" cy="216" r="44" fill="none" '
             f'stroke="{C["line"]}" stroke-width="6"/><circle class="{ring}" cx="580" cy="216" r="44" '
             f'fill="none" stroke="{C["accent"]}" stroke-width="6" stroke-linecap="round" '
             f'stroke-dasharray="{around:.1f}" transform="rotate(-90 580 216)"/>'
             + text(580, 286, w["vm_idle"], 12, C["muted"], None, "middle", width=160) + "</g>")
    o.append(counter(m, 580, 222, [f"{k} s" for k in (10, 20, 30, 40, 50, 60)], idle, off, off + 0.3, 17,
                     C["ink"], 700, "middle"))
    o.append(icon_moon(554, 190, 52, C["muted"], cls=m.show(off + 0.3, again + 0.1, 0.25)))
    command = "podbag run -d --name web nginx:alpine"
    o.append(f'<g class="{m.rise(t0 + 3.4, t1)}"><rect x="110" y="342" width="580" height="42" rx="10" '
             f'fill="{C["panel2"]}" stroke="{C["line"]}"/>'
             + text(130, 368, "$", 11.6, C["muted"], None, font=MONO)
             + typed(m, 144, 368, command, 11.6, C["ink"], t0 + 3.9, again - 0.1, C["panel2"], caret_end=t1)
             + "</g>")
    o.append(ping(m, 305, 224, 90, again + 0.1, C["accent"]))
    o.append("</g>")

    # 9. The ways to use it: the app, the terminal dashboard and Training.
    t0, t1 = 44.4, 49.6
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(text(400, 56, w["ways_title"], 26, C["ink"], 800, "middle", cls=m.rise(t0 + 0.1, t1),
                  width=720))
    o.append(text(400, 82, w["ways_sub"], 15, C["muted"], None, "middle", cls=m.rise(t0 + 0.3, t1),
                  width=720))
    cards = [("Podbag Desktop", w["desktop_s"], SANS, desktop_mock),
             (w["tui_t"], "podbag tui", MONO, tui_mock),
             (w["training_t"], w["training_s"], SANS, training_mock)]
    for i, (title, sub, font, mock) in enumerate(cards):
        x, y = 40 + i * 246, 108
        cls = m.rise(t0 + 0.5 + i * 0.35, t1, dy=20)
        o.append(f'<g class="{cls}"><rect x="{x}" y="{y}" width="228" height="300" rx="14" '
                 f'fill="{C["panel"]}" stroke="{C["line"]}"/>'
                 + text(x + 114, y + 254, title, 18, C["ink"], 700, "middle", width=210)
                 + text(x + 114, y + 279, sub, 13, C["muted"], None, "middle", font=font,
                        width=210) + "</g>")
        mock(o, m, x + 14, y + 14, cls, t0 + 0.5 + i * 0.35, t1, w, ui)
    o.append("</g>")

    # 10. Get it: the last scene, which stays when motion is off.
    t0 = 49.6
    o.append(f'<g class="{m.scene(t0, T)}">')
    o.append(logo(368, 34, 64, cls=m.drop(t0 + 0.1, T)))
    o.append(text(400, 148, "podbag", 50, C["ink"], 800, "middle", cls=m.rise(t0 + 0.4, T)))
    o.append(text(400, 180, w["platforms"], 17, C["muted"], None, "middle",
                  cls=m.rise(t0 + 0.6, T), width=720))
    cmd = "curl -fsSL https://podbag.dev/install.sh | sh"
    o.append(f'<g class="{m.rise(t0 + 0.8, T)}"><rect x="70" y="204" width="660" height="48" rx="10" '
             f'fill="{C["panel2"]}" stroke="{C["line"]}"/>'
             + text(90, 233, "$", 11.6, C["muted"], None, font=MONO)
             + typed(m, 104, 233, cmd, 11.6, C["ink"], t0 + 1.2, t0 + 2.3, C["panel2"]) + "</g>")
    o.append(text(400, 284, w["desktop_line"], 15, C["muted"], None, "middle",
                  cls=m.rise(t0 + 1.0, T), width=720))
    o.append(text(400, 334, "podbag.dev", 30, C["accent"], 800, "middle", cls=m.rise(t0 + 1.2, T)))
    o.append(stroke(m, 318, 344, 482, 344, t0 + 1.7, t0 + 2.3, T, C["accent"], 3))
    o.append(ping(m, 400, 66, 40, t0 + 0.8, C["accent"]))
    o.append(text(400, 366, "Apache-2.0 · github.com/SteelCrab/podbag", 15, C["muted"], None,
                  "middle", cls=m.rise(t0 + 1.4, T)))
    o.append("</g>")

    return svg_doc(W, H, m, o, label(lang), w["title"], C["bg"], lang)


def desktop_mock(o, m, x, y, cls, t0, t1, w, ui):
    """Podbag Desktop's window: the sidebar and three running containers."""
    mw, mh = 200, 222
    parts = [f'<rect x="{x}" y="{y}" width="{mw}" height="{mh}" rx="8" fill="{WINDOW}" '
             f'stroke="{C["line"]}"/>']
    for i, dot in enumerate(["#ff5f57", "#febc2e", "#28c840"]):
        parts.append(f'<circle cx="{x + 12 + i * 11}" cy="{y + 11}" r="3.5" fill="{dot}"/>')
    parts.append(f'<rect x="{x + 1}" y="{y + 22}" width="64" height="{mh - 23}" fill="{C["panel"]}"/>')
    for i, name in enumerate(ui["nav"]):
        ty = y + 42 + i * 20
        if i == 0:
            parts.append(f'<rect x="{x + 5}" y="{ty - 11}" width="56" height="16" rx="4" '
                         f'fill="{C["accent"]}" fill-opacity=".25"/>')
        parts.append(text(x + 10, ty, name, 8.5, C["ink"] if i == 0 else C["muted"],
                          600 if i == 0 else None, width=50))
    parts.append(text(x + 74, y + 42, ui["nav"][0], 11, C["ink"], 700, width=116))
    for i, (name, image) in enumerate([("web", "nginx:alpine"), ("api", "python:3.12"),
                                       ("db", "postgres:17")]):
        ry = y + 54 + i * 30
        parts.append(f'<rect x="{x + 72}" y="{ry}" width="{mw - 80}" height="24" rx="5" '
                     f'fill="{C["panel2"]}"/>'
                     f'<circle class="beat" cx="{x + 82}" cy="{ry + 12}" r="3.5" fill="{C["once"]}"/>'
                     + text(x + 90, ry + 15.5, name, 9, C["ink"], 600, font=MONO)
                     + text(x + mw - 14, ry + 15.5, image, 8, C["muted"], None, "end", font=MONO))
    # The Run button.
    bw = max(56.0, text_width(ui["run"], 9) * 1.06 + 18)
    by = y + 186
    parts.append(f'<rect x="{x + 72}" y="{by}" width="{bw:.1f}" height="20" rx="5" '
                 f'fill="{C["accent"]}"/>' + text(x + 72 + bw / 2, by + 13.5, ui["run"], 9,
                                                  "#1a1a19", 700, "middle"))
    o.append(f'<g class="{cls}">' + "".join(parts) + "</g>")
    # The pointer goes to Run and clicks it; a fourth container appears.
    bx, cy = x + 72 + bw / 2, by + 10
    click = t0 + 1.7
    glide = "animation-timing-function:cubic-bezier(.45,0,.25,1)"
    start = f"transform:translate({x + 176:.1f}px,{y + 210:.1f}px)"
    at = f"transform:translate({bx:.1f}px,{cy:.1f}px)"
    pointer = m.frames([(0, f"opacity:0;{start}"), (t0 + 0.8, f"opacity:0;{start}"),
                        (t0 + 0.9, f"opacity:1;{start};{glide}"), (click - 0.1, f"opacity:1;{at}"),
                        (click, f"opacity:1;transform:translate({bx:.1f}px,{cy + 1.5:.1f}px)"),
                        (click + 0.15, f"opacity:1;{at}"), (t1 - 0.3, f"opacity:1;{at}"),
                        (t1, f"opacity:0;{at}"), (m.loop, f"opacity:0;{at}")])
    ripple = m.frames([(0, "opacity:0;transform:scale(.2)"),
                       (click, "opacity:0;transform:scale(.2)"),
                       (click + 0.05, f"opacity:.8;transform:scale(.2);{EASE}"),
                       (click + 0.6, "opacity:0;transform:scale(1.6)"),
                       (m.loop, "opacity:0;transform:scale(1.6)")])
    o.append(f'<circle class="{ripple}" cx="{bx:.1f}" cy="{cy:.1f}" r="12" fill="none" '
             f'stroke="{C["ink"]}" stroke-width="1.5" style="{FILL_BOX_CENTRE}"/>')
    ry = y + 144
    o.append(f'<g class="{m.rise(click + 0.35, t1, dy=6, ramp=0.35)}"><rect x="{x + 72}" y="{ry}" '
             f'width="{mw - 80}" height="24" rx="5" fill="{C["panel2"]}" stroke="{C["accent"]}"/>'
             f'<circle class="beat" cx="{x + 82}" cy="{ry + 12}" r="3.5" fill="{C["once"]}"/>'
             + text(x + 90, ry + 15.5, "cache", 9, C["ink"], 600, font=MONO)
             + text(x + mw - 14, ry + 15.5, "redis:7", 8, C["muted"], None, "end", font=MONO)
             + "</g>")
    o.append(f'<g class="{pointer}"><path d="M0 0v13l3.4-3 2.4 5.2 2.2-1-2.4-5H10z" fill="#fff" '
             f'stroke="#111" stroke-width=".8" stroke-linejoin="round"/></g>')


def tui_mock(o, m, x, y, cls, t0, t1, w, ui):
    """podbag tui in a terminal: the tabs, the container table and the keys."""
    mw, mh = 200, 222
    parts = [f'<rect x="{x}" y="{y}" width="{mw}" height="{mh}" rx="8" fill="{TERMINAL}" '
             f'stroke="{C["line"]}"/>']
    for i in range(3):
        parts.append(f'<circle cx="{x + 12 + i * 11}" cy="{y + 11}" r="3.5" fill="{C["line"]}"/>')
    parts.append(text(x + mw / 2, y + 14.5, "podbag tui", 8.5, C["muted"], None, "middle",
                      font=MONO))
    # The tabs that fit in the terminal's width, as a narrow terminal shows them.
    tx = x + 10
    for i, tab in enumerate(ui["tabs"]):
        tw = text_width(tab, 8, mono=True)
        if tx + tw > x + mw - 8:
            break
        parts.append(text(tx, y + 40, tab, 8, C["accent"] if i == 0 else C["muted"],
                          700 if i == 0 else None, font=MONO))
        if i == 0:
            parts.append(f'<rect x="{tx}" y="{y + 44}" width="{tw:.1f}" height="1.5" '
                         f'fill="{C["accent"]}"/>')
        tx += tw + 8
    parts.append(f'<rect x="{x + 6}" y="{y + 52}" width="{mw - 12}" height="1" fill="{C["line"]}"/>')
    columns = [(10, 32), (44, 92), (140, 54)]
    for (col, room), head in zip(columns, ui["cols"]):
        parts.append(text(x + col, y + 68, head, 7.5, C["muted"], 700, font=MONO, width=room))
    for i, (name, image, status) in enumerate([("web", "nginx:alpine", "Up 2m"),
                                               ("api", "python:3.12", "Up 2m"),
                                               ("db", "postgres:17", "Up 5m"),
                                               ("job", "alpine:3.22", "Exited")]):
        ry = y + 86 + i * 18
        if i == 0:
            # The selection moves down a row twice, as the arrow keys move it.
            step = "animation-timing-function:cubic-bezier(.2,.7,.2,1)"
            moves = m.frames([(0, "transform:translateY(0px)"),
                              (t0 + 1.3, f"transform:translateY(0px);{step}"),
                              (t0 + 1.5, "transform:translateY(18px)"),
                              (t0 + 2.3, f"transform:translateY(18px);{step}"),
                              (t0 + 2.5, "transform:translateY(36px)"),
                              (m.loop, "transform:translateY(36px)")])
            parts.append(f'<rect class="{moves}" x="{x + 6}" y="{ry - 12}" width="{mw - 12}" '
                         f'height="17" rx="3" fill="{C["accent"]}" fill-opacity=".25"/>')
        up = status.startswith("Up")
        for (col, _), value, color in zip(columns, (name, image, status),
                                          (C["ink"], C["ink"], C["once"] if up else C["muted"])):
            parts.append(text(x + col, ry, value, 8, color, None, font=MONO))
    keys = f"x {ui['stop']}  l {ui['logs']}"
    parts.append(text(x + 10, y + mh - 14, keys, 7.5, C["muted"], None, font=MONO,
                      style="white-space:pre", width=mw - 40))
    # A blinking cursor after the keys.
    parts.append(f'<rect class="beat" x="{x + mw - 18}" y="{y + mh - 22}" width="5" height="10" '
                 f'fill="{C["ink"]}"/>')
    o.append(f'<g class="{cls}">' + "".join(parts) + "</g>")


def training_mock(o, m, x, y, cls, t0, t1, w, ui):
    """Training: modules done, the one in progress, the next, and the progress bar."""
    mw, mh = 200, 222
    o.append(f'<g class="{cls}"><rect x="{x}" y="{y}" width="{mw}" height="{mh}" rx="8" '
             f'fill="{WINDOW}" stroke="{C["line"]}"/>'
             + text(x + 12, y + 26, w["training_t"], 11, C["ink"], 700, width=110)
             + text(x + mw - 12, y + 26, w["modules"], 8.5, C["muted"], None, "end", width=66)
             + "</g>")
    states = ["done", "done", "now", "next", "next"]
    for i, (name, state) in enumerate(zip(w["lessons"], states)):
        ry = y + 52 + i * 28
        cx = x + 20
        if state == "done":
            mark = (f'<circle cx="{cx}" cy="{ry}" r="7" fill="{C["once"]}"/>'
                    f'<path d="M{cx - 3.5} {ry} l2.5 2.5 l4.5 -5" fill="none" stroke="#1a1a19" '
                    f'stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/>')
        elif state == "now":
            mark = (f'<circle cx="{cx}" cy="{ry}" r="6.5" fill="none" stroke="{C["accent"]}" '
                    f'stroke-width="2"/><circle class="beat" cx="{cx}" cy="{ry}" r="3" '
                    f'fill="{C["accent"]}"/>')
        else:
            mark = (f'<circle cx="{cx}" cy="{ry}" r="6.5" fill="none" stroke="{C["line"]}" '
                    f'stroke-width="1.5"/>')
        o.append(f'<g class="{m.rise(t0 + 0.4 + i * 0.12, t1, dy=6)}">{mark}'
                 + text(x + 34, ry + 3.5, clip(name, 9, mw - 46), 9,
                        C["ink"] if state != "next" else C["muted"],
                        600 if state == "now" else None) + "</g>")
    # The module in progress is done a moment later.
    cx, ry = x + 20, y + 52 + 2 * 28
    o.append(f'<g class="{m.pop(t0 + 2.6, t1)}" style="{FILL_BOX_CENTRE}">'
             f'<circle cx="{cx}" cy="{ry}" r="7" fill="{C["once"]}"/>'
             f'<path d="M{cx - 3.5} {ry} l2.5 2.5 l4.5 -5" fill="none" stroke="#1a1a19" '
             f'stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"/></g>')
    # Progress: the share of the steps done, growing.
    o.append(f'<g class="{cls}"><rect x="{x + 12}" y="{y + mh - 26}" width="{mw - 24}" height="6" '
             f'rx="3" fill="{C["panel2"]}"/></g>')
    o.append(f'<rect class="{m.grow(t0 + 0.8, t0 + 2.2, t1)}" x="{x + 12}" y="{y + mh - 26}" '
             f'width="{(mw - 24) * 0.45:.1f}" height="6" rx="3" fill="{C["accent"]}" '
             f'style="{FILL_BOX_LEFT}"/>')
    o.append(f'<rect class="{m.grow(t0 + 2.8, t0 + 3.4, t1)}" x="{x + 12 + (mw - 24) * 0.45:.1f}" '
             f'y="{y + mh - 26}" width="{(mw - 24) * 0.2:.1f}" height="6" fill="{C["accent"]}" '
             f'style="{FILL_BOX_LEFT}"/>')


def main():
    for lang in langs():
        svg = build(lang)
        out = REPO / f"docs/images/{named('intro', lang)}.svg"
        out.write_text(svg)
        print("wrote", out)
        if "--video" in sys.argv:
            render_video(svg, REPO / f"docs/media/{named('intro', lang)}.mp4", W, H, SECONDS)


if __name__ == "__main__":
    main()
