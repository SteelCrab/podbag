"""Shared pieces of the animated pictures in docs/images: CSS keyframes on one loop, simple
icons, and the video renderer (frames from headless Chrome, then ffmpeg).

The animations are CSS, so they play where GitHub shows an SVG with <img>. With "reduce
motion", animations stop and each picture shows its last scene.
"""
import base64
import subprocess
import tempfile
import unicodedata
from html import escape
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
LATIN = "ui-sans-serif, -apple-system, 'Segoe UI', Helvetica, Arial"
# Fonts for Chinese, Japanese and Korean text, after the Latin ones: Latin letters keep
# their font, and each language gets its own forms of the characters it shares.
CJK = {"ko": "'Apple SD Gothic Neo', 'Malgun Gothic', 'Noto Sans CJK KR'",
       "ja": "'Hiragino Sans', 'Yu Gothic', Meiryo, 'Noto Sans CJK JP'",
       "zh-CN": "'PingFang SC', 'Microsoft YaHei', 'Noto Sans CJK SC'"}


def sans(lang):
    return ", ".join([LATIN] + ([CJK[lang]] if lang in CJK else []) + ["sans-serif"])


SANS = sans("en")
MONO = "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace"
DARK = {"bg": "#0f1013", "panel": "#1a1b20", "panel2": "#25262c", "line": "#34353c",
        "ink": "#f0efec", "muted": "#a3a29a", "accent": "#b88ae0", "gray": "#6b6a64",
        "again": "#fb923c", "once": "#4ade80"}
EASE_OUT = "animation-timing-function:cubic-bezier(.2,.7,.2,1)"


class Motion:
    """Keyframe animations that all run on one loop of `loop` seconds. With `pace`, the loop
    plays that many times slower: the times in a script stay as they are."""

    def __init__(self, loop, pace=1.0):
        self.loop = loop
        self.pace = pace
        self.css = []
        self.count = 0

    def frames(self, stops):
        """A class for (second, declarations) stops; times may only go forward."""
        self.count += 1
        name = f"k{self.count}"
        out, last = [], -1.0
        for sec, decl in stops:
            pct = round(sec / self.loop * 100, 3)
            if pct <= last:
                pct = round(last + 0.001, 3)
            last = pct
            out.append(f"{pct:g}%{{{decl}}}")
        self.css.append(f"@keyframes {name}{{{''.join(out)}}}"
                        f".{name}{{animation:{name} {self.loop * self.pace:g}s linear infinite both}}")
        return f"m {name}"

    def window(self, t0, t1, ramp=0.4):
        """Visible from t0 to t1."""
        return self.frames([(0, "opacity:0"), (t0, "opacity:0"), (t0 + ramp, "opacity:1"),
                            (t1 - ramp, "opacity:1"), (t1, "opacity:0"), (self.loop, "opacity:0")])

    def windows(self, *spans, ramp=0.3):
        """Visible in each (t0, t1) span."""
        stops = [(0, "opacity:0")]
        for t0, t1 in spans:
            stops += [(t0, "opacity:0"), (t0 + ramp, "opacity:1"), (t1 - ramp, "opacity:1"),
                      (t1, "opacity:0")]
        return self.frames(stops + [(self.loop, "opacity:0")])

    def rise(self, t0, t1, dy=14, ramp=0.5):
        """Slides up into place at t0; fades at t1."""
        up, home = f"transform:translateY({dy}px)", "transform:translateY(0px)"
        return self.frames([(0, f"opacity:0;{up}"), (t0, f"opacity:0;{up};{EASE_OUT}"),
                            (t0 + ramp, f"opacity:1;{home}"), (t1 - 0.3, f"opacity:1;{home}"),
                            (t1, f"opacity:0;{home}"), (self.loop, f"opacity:0;{home}")])

    def grow(self, t0, t1, end):
        """scaleX from 0 to 1 between t0 and t1; fades at end. Needs fill-box, origin left."""
        return self.frames([(0, "transform:scaleX(0);opacity:1"),
                            (t0, f"transform:scaleX(0);opacity:1;{EASE_OUT}"),
                            (t1, "transform:scaleX(1);opacity:1"),
                            (end - 0.3, "transform:scaleX(1);opacity:1"),
                            (end, "transform:scaleX(1);opacity:0"),
                            (self.loop, "transform:scaleX(1);opacity:0")])

    def pop(self, t0, end):
        """Scales in with a small overshoot. Needs fill-box, origin centre."""
        spring = "animation-timing-function:cubic-bezier(.2,.9,.3,1.4)"
        return self.frames([(0, "opacity:0;transform:scale(.6)"),
                            (t0, f"opacity:0;transform:scale(.6);{spring}"),
                            (t0 + 0.45, "opacity:1;transform:scale(1)"),
                            (end - 0.3, "opacity:1;transform:scale(1)"),
                            (end, "opacity:0;transform:scale(1)"),
                            (self.loop, "opacity:0;transform:scale(1)")])

    def drop(self, t0, end, dy=-70):
        """Falls into place with a small bounce."""
        return self.frames([(0, f"opacity:0;transform:translateY({dy}px)"),
                            (t0, f"opacity:0;transform:translateY({dy}px);"
                                 "animation-timing-function:cubic-bezier(.4,0,.7,1)"),
                            (t0 + 0.45, "opacity:1;transform:translateY(7px);"
                                        "animation-timing-function:ease-out"),
                            (t0 + 0.7, "opacity:1;transform:translateY(0px)"),
                            (end - 0.3, "opacity:1;transform:translateY(0px)"),
                            (end, "opacity:0;transform:translateY(0px)"),
                            (self.loop, "opacity:0;transform:translateY(0px)")])

    def move(self, dx, dy, t0, t1, vanish):
        """Appears at an offset, glides home, and fades out at vanish."""
        at, home = f"transform:translate({dx:.1f}px,{dy:.1f}px)", "transform:translate(0px,0px)"
        return self.frames([(0, f"opacity:0;{at}"), (t0, f"opacity:0;{at}"),
                            (t0 + 0.15, f"opacity:1;{at};animation-timing-function:"
                                        "cubic-bezier(.45,0,.25,1)"),
                            (t1, f"opacity:1;{home}"), (vanish, f"opacity:0;{home}"),
                            (self.loop, f"opacity:0;{home}")])

    def scene(self, t0, t1, ramp=0.45, dx=36):
        """A whole scene: slides in from the right at t0 and out to the left at t1."""
        out = "animation-timing-function:cubic-bezier(.5,0,.75,0)"
        return self.frames([(0, f"opacity:0;transform:translateX({dx}px)"),
                            (t0, f"opacity:0;transform:translateX({dx}px);{EASE_OUT}"),
                            (t0 + ramp, "opacity:1;transform:translateX(0px)"),
                            (t1 - ramp, f"opacity:1;transform:translateX(0px);{out}"),
                            (t1, f"opacity:0;transform:translateX({-dx}px)"),
                            (self.loop, f"opacity:0;transform:translateX({-dx}px)")])

    def pulse(self, t0, scale=1.06):
        """Swells twice from t0. Needs fill-box, origin centre."""
        swell = "animation-timing-function:ease-in-out"
        return self.frames([(0, "transform:scale(1)"), (t0, f"transform:scale(1);{swell}"),
                            (t0 + 0.25, f"transform:scale({scale});{swell}"),
                            (t0 + 0.5, f"transform:scale(1);{swell}"),
                            (t0 + 0.85, f"transform:scale({scale});{swell}"),
                            (t0 + 1.1, "transform:scale(1)"), (self.loop, "transform:scale(1)")])

    def show(self, t0, t1, ramp=0.0):
        """Visible from t0 to t1, at once (or over ramp seconds)."""
        return self.frames([(0, "opacity:0"), (t0, "opacity:0"), (t0 + max(ramp, 0.001), "opacity:1"),
                            (t1 - max(ramp, 0.001), "opacity:1"), (t1, "opacity:0"),
                            (self.loop, "opacity:0")])

    def uid(self):
        """A name for an element id, unique in this picture."""
        self.count += 1
        return f"u{self.count}"

    def spin(self, t0, t1, turns=1.0):
        """Turns around its transform-origin between t0 and t1."""
        return self.frames([(0, "transform:rotate(0deg)"), (t0, "transform:rotate(0deg)"),
                            (t1, f"transform:rotate({360 * turns:g}deg)"),
                            (self.loop, f"transform:rotate({360 * turns:g}deg)")])

    def style(self):
        return ("<style>" + "".join(self.css) + ".beat{animation:beat 1.2s ease-in-out "
                "infinite}@keyframes beat{50%{opacity:.35}}"
                ".bob{animation:bob 2.4s ease-in-out infinite}"
                "@keyframes bob{50%{transform:translateY(-5px)}}"
                "@media (prefers-reduced-motion: reduce){.m,.beat,.bob{animation:none!important}}"
                "</style>")


# The languages of the pictures, as on podbag.dev. English has the plain names (intro.svg);
# the others add theirs (intro-ko.svg).
LANGS = ["en", "ko", "ja", "zh-CN", "fil", "es", "vi", "ru"]
# Thousands and decimal separators where they are not "," and ".", as on podbag.dev.
SEPARATORS = {"es": (".", ","), "vi": (".", ","), "ru": ("\u00a0", ",")}


def named(stem, lang):
    return stem if lang == "en" else f"{stem}-{lang}"


def number(value, decimals, lang):
    """2,970 and 4.1 in English; 2.970 and 4,1 in Spanish."""
    group, point = SEPARATORS.get(lang, (",", "."))
    whole, _, part = f"{value:,.{decimals}f}".partition(".")
    return whole.replace(",", group) + (point + part if part else "")


def text_width(s, size, mono=False):
    """A rough width, enough to keep text inside its box."""
    em = 0.0
    for ch in s:
        if unicodedata.east_asian_width(ch) in "WF":
            em += 1.0
        elif mono:
            em += 0.6
        elif ch in "il.,:;'|!·":
            em += 0.28
        elif ch == " ":
            em += 0.3
        elif ch in "mwMW":
            em += 0.86
        elif ch.isupper() or ch.isdigit():
            em += 0.64
        else:
            em += 0.54
    return em * size


def fit(s, size, width, mono=False, bold=False):
    """The font size, at most `size`, at which s is no wider than width."""
    w = text_width(s, size, mono) * (1.12 if bold else 1.0)
    return size if w <= width else size * width / w


def clip(s, size, width, mono=False):
    """s, cut with an ellipsis to fit width, as an app cuts a long name."""
    if text_width(s, size, mono) <= width:
        return s
    while s and text_width(s + "…", size, mono) > width:
        s = s[:-1]
    return s.rstrip() + "…"


FILL_BOX_LEFT = "transform-box:fill-box;transform-origin:0 50%"
FILL_BOX_CENTRE = "transform-box:fill-box;transform-origin:50% 50%"


def text(x, y, value, size, color, weight=None, anchor="start", font=SANS, cls=None,
         style=None, width=None):
    """width: the most the text may take; a longer one gets a smaller font size."""
    if width:
        size = round(fit(value, size, width, font == MONO, (weight or 400) >= 600), 1)
    w = f' font-weight="{weight}"' if weight else ""
    c = f' class="{cls}"' if cls else ""
    st = f' style="{style}"' if style else ""
    f = f' font-family="{font}"' if font != SANS else ""
    return (f'<text x="{x:.1f}" y="{y:.1f}" font-size="{size:g}" fill="{color}"{w}{f}'
            f' text-anchor="{anchor}"{c}{st}>{escape(value)}</text>')


def ambient(m, w, h):
    """Soft purple light that drifts behind every scene, on the whole loop."""
    out = []
    for cx, cy, r, dx, dy in [(w * 0.18, h * 0.28, 230, 70, 40), (w * 0.82, h * 0.74, 260, -80, -36),
                              (w * 0.62, h * 0.12, 170, -50, 46)]:
        drift = "animation-timing-function:ease-in-out"
        cls = m.frames([(0, f"transform:translate(0px,0px);{drift}"),
                        (m.loop / 2, f"transform:translate({dx}px,{dy}px);{drift}"),
                        (m.loop, "transform:translate(0px,0px)")])
        out.append(f'<circle class="{cls}" cx="{cx:.0f}" cy="{cy:.0f}" r="{r}" fill="url(#glow)"/>')
    # Small lights that rise slowly, each on its own part of the loop.
    seed = 7
    for i in range(18):
        seed = (seed * 1103515245 + 12345) % 2147483648
        x = 20 + seed % (w - 40)
        seed = (seed * 1103515245 + 12345) % 2147483648
        y = 60 + seed % (h - 80)
        rise = 70 + seed % 90
        start = m.loop * (i % 6) / 6
        span = m.loop / 2
        stops = [(0, "opacity:0;transform:translateY(0px)"),
                 (start, "opacity:0;transform:translateY(0px)"),
                 (start + span * 0.2, f"opacity:.5;transform:translateY({-rise * 0.2:.0f}px)"),
                 (start + span * 0.8, f"opacity:.5;transform:translateY({-rise * 0.8:.0f}px)"),
                 (min(start + span, m.loop), f"opacity:0;transform:translateY({-rise}px)"),
                 (m.loop, f"opacity:0;transform:translateY({-rise}px)")]
        stops = [st for n, st in enumerate(stops) if n == 0 or st[0] > stops[n - 1][0] or n == len(stops) - 1]
        out.append(f'<circle class="{m.frames(stops)}" cx="{x}" cy="{y}" r="{1.2 + (seed % 3) * 0.5:.1f}" '
                   f'fill="{DARK["accent"]}"/>')
    return "".join(out)


def ping(m, cx, cy, r, t0, color, times=2):
    """Rings that spread out from a point, from t0."""
    out = []
    for i in range(times):
        at = t0 + i * 0.5
        cls = m.frames([(0, "opacity:0;transform:scale(.4)"), (at - 0.02, "opacity:0;transform:scale(.4)"),
                        (at, f"opacity:.7;transform:scale(.4);{EASE_OUT}"),
                        (at + 0.9, "opacity:0;transform:scale(1.5)"), (m.loop, "opacity:0;transform:scale(1.5)")])
        out.append(f'<circle class="{cls}" cx="{cx:.1f}" cy="{cy:.1f}" r="{r}" fill="none" stroke="{color}" '
                   f'stroke-width="2" style="{FILL_BOX_CENTRE}"/>')
    return "".join(out)


def stroke(m, x1, y1, x2, y2, t0, t1, end, color, width=2, dash=None):
    """A line drawn from its first point to its second between t0 and t1; fades at end."""
    length = ((x2 - x1) ** 2 + (y2 - y1) ** 2) ** 0.5
    cls = m.frames([(0, f"opacity:1;stroke-dashoffset:{length:.1f}"),
                    (t0, f"opacity:1;stroke-dashoffset:{length:.1f};{EASE_OUT}"),
                    (t1, "opacity:1;stroke-dashoffset:0"), (end - 0.3, "opacity:1;stroke-dashoffset:0"),
                    (end, "opacity:0;stroke-dashoffset:0"), (m.loop, "opacity:0;stroke-dashoffset:0")])
    return (f'<line class="{cls}" x1="{x1:.1f}" y1="{y1:.1f}" x2="{x2:.1f}" y2="{y2:.1f}" stroke="{color}" '
            f'stroke-width="{width}" stroke-linecap="round" stroke-dasharray="{length:.1f}"/>')


def flow(m, x1, y1, x2, y2, t0, color, times=3, gap=0.7, took=0.6, r=4):
    """Dots that run from the first point to the second, one after another from t0."""
    out = []
    for i in range(times):
        at = t0 + i * gap
        a, b = f"transform:translate({x1:.1f}px,{y1:.1f}px)", f"transform:translate({x2:.1f}px,{y2:.1f}px)"
        cls = m.frames([(0, f"opacity:0;{a}"), (at - 0.02, f"opacity:0;{a}"),
                        (at, f"opacity:1;{a};animation-timing-function:ease-in-out"),
                        (at + took, f"opacity:1;{b}"), (at + took + 0.1, f"opacity:0;{b}"),
                        (m.loop, f"opacity:0;{b}")])
        out.append(f'<circle class="{cls}" r="{r}" fill="{color}"/>')
    return "".join(out)


def counter(m, x, y, values, t0, t1, end, size, color, weight=None, anchor="start", font=None):
    """Numbers that count up: values[i] shows from t0 + i·(t1 − t0)/len(values), the last one
    until end."""
    out, n = [], len(values)
    for i, value in enumerate(values):
        start = t0 + (t1 - t0) * i / n
        stop = end if i == n - 1 else t0 + (t1 - t0) * (i + 1) / n
        cls = m.show(start, stop, 0.3 if i == n - 1 else 0.0)
        out.append(text(x, y, value, size, color, weight, anchor, font or SANS, cls=cls))
    return "".join(out)


def shine(m, x, y, w, h, rx, t0):
    """A light that sweeps once along a bar from t0."""
    clip = m.uid()
    sweep = m.frames([(0, "opacity:0;transform:translateX(0px)"),
                      (t0 - 0.02, "opacity:0;transform:translateX(0px)"),
                      (t0, f"opacity:1;transform:translateX(0px);{EASE_OUT}"),
                      (t0 + 0.9, f"opacity:1;transform:translateX({w + 60:.1f}px)"),
                      (t0 + 0.95, f"opacity:0;transform:translateX({w + 60:.1f}px)"),
                      (m.loop, f"opacity:0;transform:translateX({w + 60:.1f}px)")])
    return (f'<clipPath id="{clip}"><rect x="{x:.1f}" y="{y}" width="{w:.1f}" height="{h}" rx="{rx}"/>'
            f'</clipPath><g clip-path="url(#{clip})"><rect class="{sweep}" x="{x - 60:.1f}" y="{y}" '
            f'width="60" height="{h}" fill="url(#shine)"/></g>')


def typed(m, x, y, value, size, color, t0, t1, cover, font=MONO, caret_end=None):
    """Text typed from t0 to t1: a cover of the background colour draws back from the left,
    and a cursor runs ahead of it, then blinks until caret_end (the end of the loop)."""
    width = len(value) * size * 0.6 + 2
    reveal = m.frames([(0, "transform:scaleX(1)"), (t0, "transform:scaleX(1)"),
                       (t1, "transform:scaleX(0)"), (m.loop, "transform:scaleX(0)")])
    caret = m.frames([(0, "transform:translateX(0px)"), (t0, "transform:translateX(0px)"),
                      (t1, f"transform:translateX({width:.1f}px)"),
                      (m.loop, f"transform:translateX({width:.1f}px)")])
    return (text(x, y, value, size, color, font=font)
            + f'<rect class="{reveal}" x="{x - 1:.1f}" y="{y - size:.1f}" width="{width + 2:.1f}" '
              f'height="{size * 1.4:.1f}" fill="{cover}" style="transform-box:fill-box;'
              f'transform-origin:100% 50%"/>'
            + f'<g class="{m.show(max(t0 - 0.05, 0.01), caret_end or m.loop)}"><g class="{caret}">'
              f'<rect class="beat" x="{x:.1f}" y="{y - size * 0.85:.1f}" '
              f'width="{size * 0.55:.1f}" height="{size * 1.05:.1f}" fill="{color}"/></g></g>')


def logo(x, y, size, cls=None, style=None):
    data = base64.b64encode((REPO / "docs/images/logo-small.png").read_bytes()).decode()
    c = f' class="{cls}"' if cls else ""
    st = f' style="{style}"' if style else ""
    return (f'<image href="data:image/png;base64,{data}" x="{x:.1f}" y="{y:.1f}" '
            f'width="{size}" height="{size}"{c}{st}/>')


# Icons: line drawings in a size × size box at (x, y).

def _g(color, s, body, cls=None, style=None):
    c = f' class="{cls}"' if cls else ""
    st = f' style="{style}"' if style else ""
    return (f'<g fill="none" stroke="{color}" stroke-width="{max(2.0, s * 0.065):.1f}" '
            f'stroke-linecap="round" stroke-linejoin="round"{c}{st}>{body}</g>')


def icon_stopwatch(x, y, s, color, hand_cls=None, cls=None, style=None):
    cx, cy, r = x + s / 2, y + s * 0.57, s * 0.36
    hand = (f'<line x1="{cx:.1f}" y1="{cy:.1f}" x2="{cx:.1f}" y2="{cy - r * 0.72:.1f}"'
            + (f' class="{hand_cls}"' if hand_cls else "")
            + f' style="transform-origin:{cx:.1f}px {cy:.1f}px"/>')
    body = (f'<circle cx="{cx:.1f}" cy="{cy:.1f}" r="{r:.1f}"/>'
            f'<line x1="{cx:.1f}" y1="{y + s * 0.1:.1f}" x2="{cx:.1f}" y2="{cy - r:.1f}"/>'
            f'<line x1="{cx - s * 0.1:.1f}" y1="{y + s * 0.1:.1f}" x2="{cx + s * 0.1:.1f}" '
            f'y2="{y + s * 0.1:.1f}"/>'
            f'<line x1="{cx + r * 0.78:.1f}" y1="{cy - r * 0.9:.1f}" x2="{cx + r * 0.98:.1f}" '
            f'y2="{cy - r * 1.1:.1f}"/>' + hand)
    return _g(color, s, body, cls, style)


def icon_chip(x, y, s, color, cls=None, style=None):
    a, w = s * 0.25, s * 0.5
    body = (f'<rect x="{x + a:.1f}" y="{y + a:.1f}" width="{w:.1f}" height="{w:.1f}" '
            f'rx="{s * 0.07:.1f}"/><rect x="{x + s * 0.38:.1f}" y="{y + s * 0.38:.1f}" '
            f'width="{s * 0.24:.1f}" height="{s * 0.24:.1f}" rx="{s * 0.03:.1f}"/>')
    for i in range(3):
        p = s * (0.34 + i * 0.16)
        body += (f'<line x1="{x + p:.1f}" y1="{y + s * 0.08:.1f}" x2="{x + p:.1f}" y2="{y + a:.1f}"/>'
                 f'<line x1="{x + p:.1f}" y1="{y + a + w:.1f}" x2="{x + p:.1f}" y2="{y + s * 0.92:.1f}"/>'
                 f'<line x1="{x + s * 0.08:.1f}" y1="{y + p:.1f}" x2="{x + a:.1f}" y2="{y + p:.1f}"/>'
                 f'<line x1="{x + a + w:.1f}" y1="{y + p:.1f}" x2="{x + s * 0.92:.1f}" y2="{y + p:.1f}"/>')
    return _g(color, s, body, cls, style)


def icon_disk(x, y, s, color, cls=None, style=None):
    cx, rx, ry = x + s / 2, s * 0.34, s * 0.11
    t, b = y + s * 0.2, y + s * 0.8
    m = (t + b) / 2
    body = (f'<ellipse cx="{cx:.1f}" cy="{t:.1f}" rx="{rx:.1f}" ry="{ry:.1f}"/>'
            f'<path d="M{cx - rx:.1f},{t:.1f} V{b:.1f} A{rx:.1f},{ry:.1f} 0 0 0 {cx + rx:.1f},{b:.1f} '
            f'V{t:.1f}"/><path d="M{cx - rx:.1f},{m:.1f} A{rx:.1f},{ry:.1f} 0 0 0 {cx + rx:.1f},{m:.1f}"/>')
    return _g(color, s, body, cls, style)


def icon_ram(x, y, s, color, cls=None, style=None):
    top, h = y + s * 0.3, s * 0.34
    body = (f'<rect x="{x + s * 0.06:.1f}" y="{top:.1f}" width="{s * 0.88:.1f}" height="{h:.1f}" '
            f'rx="{s * 0.05:.1f}"/>')
    for i in range(3):
        cx = x + s * (0.16 + i * 0.25)
        body += (f'<rect x="{cx:.1f}" y="{top + h * 0.25:.1f}" width="{s * 0.17:.1f}" '
                 f'height="{h * 0.5:.1f}" rx="{s * 0.02:.1f}"/>')
    for i in range(5):
        px = x + s * (0.16 + i * 0.17)
        body += f'<line x1="{px:.1f}" y1="{top + h:.1f}" x2="{px:.1f}" y2="{top + h + s * 0.12:.1f}"/>'
    return _g(color, s, body, cls, style)


def icon_moon(x, y, s, color, cls=None, style=None):
    cx, cy, r = x + s * 0.44, y + s * 0.56, s * 0.32
    body = (f'<path d="M{cx + r * 0.35:.1f},{cy - r:.1f} A{r:.1f},{r:.1f} 0 1 0 {cx + r:.1f},'
            f'{cy + r * 0.45:.1f} A{r * 0.8:.1f},{r * 0.8:.1f} 0 0 1 {cx + r * 0.35:.1f},{cy - r:.1f} Z"/>'
            f'<path d="M{x + s * 0.66:.1f},{y + s * 0.12:.1f} h{s * 0.16:.1f} l-{s * 0.16:.1f},'
            f'{s * 0.16:.1f} h{s * 0.16:.1f}"/>')
    return _g(color, s, body, cls, style)


def icon_layers(x, y, s, color, cls=None, style=None):
    body = ""
    for i in range(3):
        yy = y + s * (0.3 + i * 0.17)
        body += (f'<path d="M{x + s * 0.5:.1f},{yy - s * 0.12:.1f} L{x + s * 0.9:.1f},{yy:.1f} '
                 f'L{x + s * 0.5:.1f},{yy + s * 0.12:.1f} L{x + s * 0.1:.1f},{yy:.1f} Z"/>')
    return _g(color, s, body, cls, style)


def icon_file(x, y, s, color, cls=None, style=None):
    body = (f'<path d="M{x + s * 0.26:.1f},{y + s * 0.1:.1f} H{x + s * 0.6:.1f} L{x + s * 0.76:.1f},'
            f'{y + s * 0.26:.1f} V{y + s * 0.9:.1f} H{x + s * 0.26:.1f} Z"/>'
            f'<path d="M{x + s * 0.6:.1f},{y + s * 0.1:.1f} V{y + s * 0.26:.1f} H{x + s * 0.76:.1f}"/>')
    return _g(color, s, body, cls, style)


def svg_doc(w, h, motion, body, label, title, bg, lang="en"):
    """lang also picks the right glyphs for Chinese and Japanese text."""
    light = ambient(motion, w, h)  # before style(), which writes out every animation
    return (f'<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}" '
            f'role="img" aria-label="{escape(label)}" font-family="{sans(lang)}" lang="{lang}">\n'
            f'<title>{escape(title)}</title>\n{motion.style()}\n'
            f'<defs><radialGradient id="glow"><stop offset="0" stop-color="{DARK["accent"]}" '
            f'stop-opacity=".16"/><stop offset="1" stop-color="{DARK["accent"]}" stop-opacity="0"/>'
            f'</radialGradient><linearGradient id="shine"><stop offset="0" stop-color="#fff" '
            f'stop-opacity="0"/><stop offset=".5" stop-color="#fff" stop-opacity=".55"/>'
            f'<stop offset="1" stop-color="#fff" stop-opacity="0"/></linearGradient>'
            f'<clipPath id="frame"><rect width="{w}" height="{h}" rx="14"/></clipPath></defs>\n'
            f'<rect width="{w}" height="{h}" rx="14" fill="{bg}"/>\n'
            f'<g clip-path="url(#frame)">{light}</g>\n'
            + "\n".join(body) + "\n</svg>\n")


def render_video(svg_text, out, w, h, seconds, fps=24, scale=1.6):
    """Frames of the SVG at each moment, from one headless Chrome, then an H.264 MP4."""
    with tempfile.TemporaryDirectory() as d:
        page = Path(d) / "page.html"
        page.write_text('<!doctype html><html><body style="margin:0;background:#000">'
                        + svg_text + "</body></html>")
        subprocess.run(["node", str(REPO / "dev/docs/frames.mjs"), page.as_uri(), d, str(w),
                        str(h), str(scale), str(fps), str(seconds)], check=True)
        out.parent.mkdir(parents=True, exist_ok=True)
        subprocess.run(["ffmpeg", "-y", "-loglevel", "error", "-framerate", str(fps), "-i",
                        f"{d}/f%05d.png", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "22",
                        "-preset", "slow", "-movflags", "+faststart", str(out)], check=True)
    print("wrote", out)
