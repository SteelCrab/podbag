#!/usr/bin/env python3
"""docs/images/kind.svg: a 30-second animation of a one-node kind cluster on podbag, Docker,
Podman and Kiri, from the medians in docs/benchmarks-kind.md. With --video, also
docs/media/kind.mp4 (needs Google Chrome, Node.js 22 and ffmpeg).

One picture and one video per language, as dev/docs/perf.py makes them: kind.svg and kind.mp4
in English, kind-<lang>.svg and kind-<lang>.mp4 in the others.

usage: python3 dev/docs/kind.py [--video] [--lang LANG]
"""
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from motion import (DARK as C, FILL_BOX_CENTRE, FILL_BOX_LEFT, MONO, REPO, Motion,  # noqa: E402
                    counter, icon_chip, icon_disk, icon_ram, logo, named, number, ping,
                    render_video, shine, svg_doc, text, typed)
from perf import KIND as ENGINE, PODBAG, best, langs, less, mib, shown, times, value_of  # noqa: E402

W, H, T = 800, 450, 30.0
TERMINAL = "#0b0b0d"
# What the terminal scene shows: the commands, then kind's own output (in English everywhere).
COMMANDS = ["export DOCKER_HOST=unix:///run/podbag/docker.sock",
            "kind create cluster --config cluster.yaml"]
OUTPUT = ['Creating cluster "kind" ...', "✓ Ensuring node image (kindest/node:v1.35.8)",
          "✓ Preparing nodes", "✓ Writing configuration", "✓ Starting control-plane",
          "✓ Installing CNI", "✓ Installing StorageClass", 'Set kubectl context to "kind-kind"']
# docs/benchmarks-kind.md: (tool, value, podbag's?).
# Page cache the start fills, and the store with the cluster running (Kiri's: its first run,
# from an empty store).
CACHE = [("podbag (root)", 1401.8, True), ("Kiri", 1801.9, False), ("Docker", 1840.54, False),
         ("Podman", 1886.4, False)]
DISK = [("podbag (root)", 1906.9, True), ("Podman", 1911.1, False), ("Kiri", 2231.6, False),
        ("Docker", 2240.5, False)]

WORDS = {
    "en": {
        "title": "kind on podbag",
        "sub": "A one-node kind cluster (Kubernetes 1.35) on one Linux VM. Lower is better.",
        "term_t": "kind uses podbag's Docker API",
        "mem_t": "The engine's memory with the cluster running",
        "mem_s": "MiB its own processes hold (PSS); the node itself is the same with all",
        "mem_call": "About {x}× less engine memory than Docker",
        "cache_t": "Page cache the cluster's start fills",
        "cache_s": "MiB read into memory until the node is Ready",
        "cache_call": "−{pct} page cache against Docker",
        "disk_t": "Disk with the cluster running",
        "disk_s": "MiB of the tool's store: the node image and the node",
        "disk_call": "−{pct} disk against Docker",
        "summary": "kind on podbag, measured",
        "card_mem": "engine memory",
        "card_cache": "page cache at start",
        "card_disk": "disk with the cluster",
        "docker_was": "Docker: {v}",
        "aria": "kind on podbag: with a one-node kind cluster, the engine's processes hold {mem} MiB (Docker {mem_docker} MiB); its start fills {cache} MiB of page cache (Docker {cache_docker} MiB); the store takes {disk} MiB (Docker {disk_docker} MiB).",
    },
    "ko": {
        "title": "podbag에서 kind",
        "sub": "노드 하나짜리 kind 클러스터(Kubernetes 1.35), Linux VM 한 대. 낮을수록 좋습니다.",
        "term_t": "kind는 podbag의 Docker API를 씁니다",
        "mem_t": "클러스터 실행 중 엔진 메모리",
        "mem_s": "엔진 자체 프로세스가 차지한 MiB (PSS). 노드 자체는 모든 도구에서 같습니다",
        "mem_call": "엔진 메모리는 Docker의 약 {x}분의 1",
        "cache_t": "클러스터 시작이 채운 페이지 캐시",
        "cache_s": "노드가 Ready가 될 때까지 메모리에 읽어 들인 MiB",
        "cache_call": "Docker보다 페이지 캐시 −{pct}",
        "disk_t": "클러스터 실행 중 디스크",
        "disk_s": "도구 저장소의 MiB: 노드 이미지와 노드",
        "disk_call": "Docker보다 디스크 −{pct}",
        "summary": "측정한 podbag의 kind",
        "card_mem": "엔진 메모리",
        "card_cache": "시작 시 페이지 캐시",
        "card_disk": "클러스터 디스크",
        "docker_was": "Docker: {v}",
        "aria": "podbag에서 kind: 노드 하나짜리 kind 클러스터에서 엔진 프로세스는 {mem} MiB(Docker {mem_docker} MiB), 시작할 때 페이지 캐시 {cache} MiB(Docker {cache_docker} MiB), 저장소 {disk} MiB(Docker {disk_docker} MiB).",
    },
    "ja": {
        "title": "podbag で kind",
        "sub": "ノード1つの kind クラスター（Kubernetes 1.35）、Linux VM 1台。低いほど良い結果です。",
        "term_t": "kind は podbag の Docker API を使います",
        "mem_t": "クラスター実行中のエンジンのメモリ",
        "mem_s": "エンジン自身のプロセスが使う MiB（PSS）。ノード自体はどのツールでも同じです",
        "mem_call": "エンジンのメモリは Docker の約{x}分の1",
        "cache_t": "クラスターの起動で使うページキャッシュ",
        "cache_s": "ノードが Ready になるまでにメモリへ読み込んだ MiB",
        "cache_call": "Docker よりページキャッシュ −{pct}",
        "disk_t": "クラスター実行中のディスク",
        "disk_s": "ツールのストアの MiB: ノードイメージとノード",
        "disk_call": "Docker よりディスク −{pct}",
        "summary": "podbag の kind 測定結果",
        "card_mem": "エンジンのメモリ",
        "card_cache": "起動時のページキャッシュ",
        "card_disk": "クラスターのディスク",
        "docker_was": "Docker: {v}",
        "aria": "podbag で kind: ノード1つの kind クラスターで、エンジンのプロセスは {mem} MiB（Docker {mem_docker} MiB）、起動時のページキャッシュは {cache} MiB（Docker {cache_docker} MiB）、ストアは {disk} MiB（Docker {disk_docker} MiB）。",
    },
    "zh-CN": {
        "title": "在 podbag 上运行 kind",
        "sub": "单节点 kind 集群（Kubernetes 1.35），一台 Linux 虚拟机。越低越好。",
        "term_t": "kind 使用 podbag 的 Docker API",
        "mem_t": "集群运行时的引擎内存",
        "mem_s": "引擎自身进程占用的 MiB（PSS）；节点本身对所有工具都一样",
        "mem_call": "引擎内存约为 Docker 的 {x} 分之一",
        "cache_t": "集群启动填充的页缓存",
        "cache_s": "节点 Ready 之前读入内存的 MiB",
        "cache_call": "页缓存比 Docker 少 {pct}",
        "disk_t": "集群运行时的磁盘",
        "disk_s": "工具存储的 MiB：节点镜像和节点",
        "disk_call": "磁盘比 Docker 少 {pct}",
        "summary": "podbag 上的 kind 实测",
        "card_mem": "引擎内存",
        "card_cache": "启动时的页缓存",
        "card_disk": "集群磁盘",
        "docker_was": "Docker：{v}",
        "aria": "在 podbag 上运行 kind：单节点 kind 集群中，引擎进程占用 {mem} MiB（Docker {mem_docker} MiB）；启动时页缓存 {cache} MiB（Docker {cache_docker} MiB）；存储占用 {disk} MiB（Docker {disk_docker} MiB）。",
    },
    "fil": {
        "title": "kind sa podbag",
        "sub": "Isang kind cluster na may isang node (Kubernetes 1.35) sa isang Linux VM. "
               "Mas mababa, mas mabuti.",
        "term_t": "Ginagamit ng kind ang Docker API ng podbag",
        "mem_t": "Memory ng engine habang tumatakbo ang cluster",
        "mem_s": "MiB na hawak ng sariling proseso nito (PSS); pareho ang node sa lahat",
        "mem_call": "Mga {x}× mas kaunting memory ng engine kaysa Docker",
        "cache_t": "Page cache na napuno sa pagsisimula ng cluster",
        "cache_s": "MiB na binasa sa memory hanggang maging Ready ang node",
        "cache_call": "−{pct} page cache kumpara sa Docker",
        "disk_t": "Disk habang tumatakbo ang cluster",
        "disk_s": "MiB ng store ng tool: ang node image at ang node",
        "disk_call": "−{pct} disk kumpara sa Docker",
        "summary": "kind sa podbag, sinukat",
        "card_mem": "memory ng engine",
        "card_cache": "page cache sa pagsisimula",
        "card_disk": "disk ng cluster",
        "docker_was": "Docker: {v}",
        "aria": "kind sa podbag: sa isang kind cluster na may isang node, {mem} MiB ang hawak ng mga proseso ng engine (Docker {mem_docker} MiB); {cache} MiB ang page cache sa pagsisimula (Docker {cache_docker} MiB); {disk} MiB ang store (Docker {disk_docker} MiB).",
    },
    "es": {
        "title": "kind sobre podbag",
        "sub": "Un clúster de kind de un nodo (Kubernetes 1.35) en una VM Linux. Menos es mejor.",
        "term_t": "kind usa la API de Docker de podbag",
        "mem_t": "Memoria del motor con el clúster en marcha",
        "mem_s": "MiB que ocupan sus propios procesos (PSS); el nodo es igual con todos",
        "mem_call": "Unas {x} veces menos memoria del motor que Docker",
        "cache_t": "Caché de páginas al arrancar el clúster",
        "cache_s": "MiB leídos en memoria hasta que el nodo está Ready",
        "cache_call": "−{pct} de caché de páginas frente a Docker",
        "disk_t": "Disco con el clúster en marcha",
        "disk_s": "MiB del almacén de la herramienta: la imagen del nodo y el nodo",
        "disk_call": "−{pct} de disco frente a Docker",
        "summary": "kind sobre podbag, medido",
        "card_mem": "memoria del motor",
        "card_cache": "caché de páginas al arrancar",
        "card_disk": "disco del clúster",
        "docker_was": "Docker: {v}",
        "aria": "kind sobre podbag: con un clúster de kind de un nodo, los procesos del motor ocupan {mem} MiB (Docker {mem_docker} MiB); al arrancar llena {cache} MiB de caché de páginas (Docker {cache_docker} MiB); el almacén ocupa {disk} MiB (Docker {disk_docker} MiB).",
    },
    "vi": {
        "title": "kind trên podbag",
        "sub": "Cụm kind một node (Kubernetes 1.35) trên một VM Linux. Càng thấp càng tốt.",
        "term_t": "kind dùng Docker API của podbag",
        "mem_t": "Bộ nhớ của công cụ khi cụm đang chạy",
        "mem_s": "MiB các tiến trình của chính nó giữ (PSS); node thì như nhau với mọi công cụ",
        "mem_call": "Bộ nhớ công cụ ít hơn Docker khoảng {x} lần",
        "cache_t": "Page cache khi khởi động cụm",
        "cache_s": "MiB đọc vào bộ nhớ đến khi node Ready",
        "cache_call": "−{pct} page cache so với Docker",
        "disk_t": "Đĩa khi cụm đang chạy",
        "disk_s": "MiB kho của công cụ: image của node và node",
        "disk_call": "−{pct} đĩa so với Docker",
        "summary": "kind trên podbag, số đo thực tế",
        "card_mem": "bộ nhớ công cụ",
        "card_cache": "page cache khi khởi động",
        "card_disk": "đĩa của cụm",
        "docker_was": "Docker: {v}",
        "aria": "kind trên podbag: với cụm kind một node, các tiến trình của công cụ giữ {mem} MiB (Docker {mem_docker} MiB); khi khởi động dùng {cache} MiB page cache (Docker {cache_docker} MiB); kho chiếm {disk} MiB (Docker {disk_docker} MiB).",
    },
    "ru": {
        "title": "kind на podbag",
        "sub": "Кластер kind с одним узлом (Kubernetes 1.35) на одной Linux VM. Меньше — лучше.",
        "term_t": "kind использует Docker API podbag",
        "mem_t": "Память движка при работающем кластере",
        "mem_s": "MiB его собственных процессов (PSS); сам узел одинаков у всех",
        "mem_call": "Примерно {x}× меньше памяти движка, чем у Docker",
        "cache_t": "Кеш страниц при запуске кластера",
        "cache_s": "MiB, прочитанные в память до готовности узла",
        "cache_call": "−{pct} кеша страниц по сравнению с Docker",
        "disk_t": "Диск при работающем кластере",
        "disk_s": "MiB хранилища инструмента: образ узла и сам узел",
        "disk_call": "−{pct} диска по сравнению с Docker",
        "summary": "kind на podbag в цифрах",
        "card_mem": "память движка",
        "card_cache": "кеш страниц при запуске",
        "card_disk": "диск с кластером",
        "docker_was": "Docker: {v}",
        "aria": "kind на podbag: с кластером kind из одного узла процессы движка занимают {mem} MiB (Docker {mem_docker} MiB); при запуске кеш страниц занимает {cache} MiB (Docker {cache_docker} MiB); хранилище занимает {disk} MiB (Docker {disk_docker} MiB).",
    },
}


def figures(lang):
    return {
        "mem": mib(best(ENGINE), lang), "mem_docker": mib(value_of(ENGINE, "Docker"), lang),
        "cache": number(best(CACHE), 0, lang), "cache_docker": number(value_of(CACHE, "Docker"), 0, lang),
        "disk": number(best(DISK), 0, lang), "disk_docker": number(value_of(DISK, "Docker"), 0, lang),
    }


def label(lang):
    """The picture's description, for screen readers (also podbag.dev's alt text)."""
    return WORDS[lang]["aria"].format(**figures(lang))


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
            y = 150 + i * 56
            g0 = t0 + 0.7 + i * 0.18
            g1 = g0 + 1.0
            o.append(text(250, y + 19, name, 15, C["ink"] if mine else C["muted"],
                          700 if mine else None, "end", cls=m.rise(t0 + 0.5 + i * 0.08, t1)))
            width = max(4.0, 400 * value / top)
            o.append(f'<rect class="{m.grow(g0, g1, t1)}" x="264" y="{y}" width="{width:.1f}" '
                     f'height="26" rx="5" fill="{PODBAG if mine else C["gray"]}" '
                     f'style="{FILL_BOX_LEFT}"/>')
            if mine:
                o.append(shine(m, 264, y, width, 26, 5, g1 + 0.15))
            o.append(counter(m, 264 + width + 10, y + 19,
                             [f"{number(value * k / 8, decimals, lang)} {unit}" for k in range(1, 9)],
                             g0, g1, t1, 15, C["ink"], 700 if mine else None))
        o.append(f'<g class="{m.pulse(t0 + 3.2)}" style="{FILL_BOX_CENTRE}">'
                 + text(400, 410, callout, 23, PODBAG, 800, "middle",
                        cls=m.pop(t0 + 2.6, t1), style=FILL_BOX_CENTRE, width=740) + "</g>")
        o.append("</g>")

    # The title.
    t1 = 3.6
    o.append(f'<g class="{m.scene(0.05, t1)}" opacity="0">')
    o.append(logo(368, 52, 64, cls=m.drop(0.2, t1)))
    o.append(text(400, 178, w["title"], 36, C["ink"], 800, "middle", cls=m.rise(0.6, t1),
                  width=720))
    o.append(text(400, 212, w["sub"], 16, C["muted"], None, "middle", cls=m.rise(0.9, t1),
                  width=720))
    icons = [icon_chip, icon_ram, icon_disk]
    for i, icon in enumerate(icons):
        x = 400 - (len(icons) * 64 - 20) / 2 + i * 64
        o.append(f'<g class="bob" style="animation-delay:{i * 0.2:.1f}s">'
                 + icon(x, 252, 44, PODBAG, cls=m.pop(1.2 + i * 0.12, t1), style=FILL_BOX_CENTRE) + "</g>")
    o.append(ping(m, 400, 84, 40, 0.9, PODBAG))
    o.append("</g>")

    # kind at work: the commands typed, then its steps.
    t0, t1 = 3.6, 9.1
    o.append(f'<g class="{m.scene(t0, t1)}" opacity="0">')
    o.append(text(400, 56, w["term_t"], 26, C["ink"], 800, "middle", cls=m.rise(t0 + 0.1, t1),
                  width=720))
    o.append(f'<rect x="80" y="84" width="640" height="310" rx="12" fill="{TERMINAL}" '
             f'stroke="{C["line"]}"/>')
    for i in range(3):
        o.append(f'<circle cx="{100 + i * 14}" cy="102" r="4.5" fill="{C["line"]}"/>')
    for i, command in enumerate(COMMANDS):
        y, start = 140 + i * 24, t0 + 0.5 + i * 1.05
        o.append(text(100, y, "$", 13, C["muted"], font=MONO))
        # The cursor leaves a line when the next one, or kind's output, begins.
        o.append(typed(m, 116, y, command, 13, C["ink"], start, start + 0.85, TERMINAL,
                       caret_end=start + 1.05 if i + 1 < len(COMMANDS) else t0 + 2.7))
    for i, line in enumerate(OUTPUT):
        y, at = 196 + i * 22, t0 + 2.7 + i * 0.28
        cls = m.rise(at, t1, dy=4, ramp=0.25)
        if line.startswith("✓"):
            o.append(f'<g class="{cls}">' + text(108, y, "✓", 13, C["once"], 700, font=MONO)
                     + text(126, y, line[2:], 13, C["ink"], font=MONO) + "</g>")
        else:
            o.append(text(100, y, line, 13, C["muted"], font=MONO, cls=cls))
    o.append("</g>")

    f = figures(lang)
    bar_scene(9.1, 14.6, icon_chip, w["mem_t"], w["mem_s"], shown(ENGINE), "MiB", 1,
              w["mem_call"].format(x=times(value_of(ENGINE, "Docker") / best(ENGINE), lang)))
    bar_scene(14.6, 20.1, icon_ram, w["cache_t"], w["cache_s"], shown(CACHE), "MiB", 0,
              w["cache_call"].format(pct=less(best(CACHE), value_of(CACHE, "Docker"))))
    bar_scene(20.1, 25.6, icon_disk, w["disk_t"], w["disk_s"], shown(DISK), "MiB", 0,
              w["disk_call"].format(pct=less(best(DISK), value_of(DISK, "Docker"))))

    # Summary: the last scene, which stays when motion is off.
    t0 = 25.6
    o.append(f'<g class="{m.scene(t0, T)}">')
    o.append(text(400, 72, w["summary"], 30, C["ink"], 800, "middle", cls=m.rise(t0 + 0.1, T),
                  width=720))
    cards = [(icon_chip, best(ENGINE), 1, w["card_mem"], f"{f['mem_docker']} MiB"),
             (icon_ram, best(CACHE), 0, w["card_cache"], f"{f['cache_docker']} MiB"),
             (icon_disk, best(DISK), 0, w["card_disk"], f"{f['disk_docker']} MiB")]
    for i, (icon, value, decimals, what, docker) in enumerate(cards):
        x = 70 + i * 230
        at = t0 + 0.3 + i * 0.15
        cls = m.rise(at, T)
        o.append(f'<g class="{cls}"><rect x="{x}" y="104" width="200" height="208" rx="14" '
                 f'fill="{C["panel"]}" stroke="{C["line"]}"/>'
                 + icon(x + 78, 122, 44, PODBAG)
                 + counter(m, x + 100, 214,
                           [f"{number(value * k / 8, decimals, lang)} MiB" for k in range(1, 9)],
                           at + 0.2, at + 1.2, T, 26, PODBAG, 800, "middle")
                 + text(x + 100, 242, what, 13.5, C["ink"], None, "middle", width=184)
                 + text(x + 100, 290, w["docker_was"].format(v=docker), 12.5, C["muted"], None,
                        "middle", width=184) + "</g>")
    o.append(logo(318, 344, 40, cls=m.rise(t0 + 1.0, T)))
    o.append(text(368, 372, "podbag.dev", 24, C["ink"], 800, cls=m.rise(t0 + 1.1, T)))
    o.append("</g>")

    return svg_doc(W, H, m, o, label(lang), w["title"], C["bg"], lang)


def main():
    for lang in langs():
        svg = build(lang)
        out = REPO / f"docs/images/{named('kind', lang)}.svg"
        out.write_text(svg)
        print("wrote", out)
        if "--video" in sys.argv:
            render_video(svg, REPO / f"docs/media/{named('kind', lang)}.mp4", W, H, T)


if __name__ == "__main__":
    main()
