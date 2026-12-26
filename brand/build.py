#!/usr/bin/env python3
"""Rebuilds every file of the Flingdesk brand: python3 brand/build.py
Needs Google Chrome (to draw the SVGs), Pillow and iconutil (macOS)."""
import pathlib, subprocess, sys, tempfile
from PIL import Image

OUT = pathlib.Path(__file__).resolve().parent
FLAME, INK, PINK, WHITE = "#FF4B1F", "#23101F", "#FFC9DE", "#FFFFFF"
CHROME = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"


def mark(left, right, small=False, uid="m"):
    """The flung window, in a 512x512 box. The vertical cut is the border between the screens."""
    w, h, r, gap, lift = (372, 300, 62, 44, 26) if small else (348, 270, 50, 26, 26)
    x, y, cx = 256 - w / 2, 256 - h / 2, 268
    dots = "" if small else "".join(
        f'<circle cx="{x + 52 + i * 42}" cy="{y + 50}" r="13" fill="black"/>' for i in range(2))
    win = f'<g transform="rotate(-12 256 256)"><rect x="{x}" y="{y}" width="{w}" height="{h}" rx="{r}" fill="white"/>{dots}</g>'
    return (
        f'<defs><mask id="{uid}a" maskUnits="userSpaceOnUse" x="0" y="0" width="512" height="512">{win}</mask></defs>'
        f'<g transform="translate(0 {lift / 2})"><rect x="0" y="0" width="{cx - gap / 2}" height="512" fill="{left}" mask="url(#{uid}a)"/></g>'
        f'<g transform="translate(0 {-lift / 2})"><rect x="{cx + gap / 2}" y="0" width="{512 - cx}" height="512" fill="{right}" mask="url(#{uid}a)"/></g>')


# Letters drawn as strokes: (width, path). Baseline 100, x-height 40.
L = {
    "f": (38, "M36 11H35A17 17 0 0 0 18 28V100M2 43H35"),
    "l": (0, "M0 11V100"),
    "i": (0, "M0 43V100"),
    "n": (54, "M0 43V100M0 70A27 27 0 0 1 54 70V100"),
    "g": (60, "M60 70A30 30 0 1 1 0 70A30 30 0 1 1 60 70M60 43V102A28 28 0 0 1 32 130A32 32 0 0 1 9 121"),
    "d": (60, "M60 70A30 30 0 1 1 0 70A30 30 0 1 1 60 70M60 11V100"),
    "e": (60, "M1 70H60A30 30 0 1 0 47 95"),
    "s": (45, "M42 50C38 43 31 40 23 40C11 40 4 46 4 54C4 73 44 65 44 85C44 94 35 100 23 100C13 100 5 96 1 89"),
    "k": (46, "M0 11V100M43 43L2 78M19 64L46 100"),
}


def word(ink, accent):
    x, s = 10, ""
    for c in "flingdesk":
        w, d = L[c]
        s += f'<path transform="translate({x} 0)" d="{d}"/>'
        if c == "i":  # The dot is the flung window.
            s += f'<rect x="{x - 12}" y="1" width="24" height="20" rx="5" transform="rotate(-12 {x} 11)" fill="{accent}" stroke="none"/>'
        x += w + {"f": 24, "l": 38}.get(c, 34)
    return f'<g fill="none" stroke="{ink}" stroke-width="17" stroke-linecap="round" stroke-linejoin="round">{s}</g>', x - 34 + 10


def svg(w, h, body):
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w:g} {h:g}" width="{w:g}" height="{h:g}">{body}</svg>\n'


def lockup(ink, accent, l, r):
    g, w = word(ink, accent)
    return svg(w + 176, 160, f'<g transform="translate(-14 -2) scale(.32)">{mark(l, r)}</g><g transform="translate(164 12)">{g}</g>')


def icon(kind, small=False):
    k = 1.0 if small else 0.98
    art = lambda s: f'<g transform="translate({512 - 256 * s} {512 - 256 * s}) scale({s})">{mark(WHITE, INK, small)}</g>'
    if kind == "mac":  # Apple's grid: 824 px inside 1024.
        return svg(1024, 1024, f'<rect x="100" y="100" width="824" height="824" rx="185" fill="{FLAME}"/>{art(1.62 * k)}')
    return svg(1024, 1024, f'<rect width="1024" height="1024" rx="{0 if kind == "full" else 210}" fill="{FLAME}"/>{art(2.0 * k)}')


def png(src, w, h, dst):
    with tempfile.TemporaryDirectory() as t:
        p = pathlib.Path(t, "a.html")
        p.write_text(f"<style>*{{margin:0}}svg{{display:block;width:{w}px;height:{h}px}}</style>{src}")
        subprocess.run([CHROME, "--headless=new", f"--user-data-dir={t}/c", "--no-first-run", "--hide-scrollbars",
                        "--force-device-scale-factor=1", "--default-background-color=00000000",
                        f"--window-size={w},{h}", f"--screenshot={dst}", p.as_uri()],
                       check=True, capture_output=True, timeout=40)


def main():
    files = {
        "mark.svg": svg(512, 512, mark(FLAME, INK)), "mark-on-dark.svg": svg(512, 512, mark(FLAME, WHITE)),
        "mark-mono.svg": svg(512, 512, mark("currentColor", "currentColor")),
        "logo.svg": lockup(INK, FLAME, FLAME, INK), "logo-on-dark.svg": lockup(WHITE, FLAME, FLAME, WHITE),
        "logo-on-orange.svg": lockup(INK, WHITE, WHITE, INK),
        "icon-mac.svg": icon("mac"), "icon.svg": icon("win"), "icon-small.svg": icon("win", True),
        "avatar.svg": icon("full"),
    }
    for n, s in files.items():
        (OUT / n).write_text(s)
    with tempfile.TemporaryDirectory() as t:
        t = pathlib.Path(t)
        for n, k, s in (("mac", "mac", False), ("macp", "mac", True), ("win", "win", False), ("winp", "win", True)):
            png(icon(k, s), 1024, 1024, t / f"{n}.png")
        png(icon("full"), 1024, 1024, OUT / "avatar.png")
        im = {p.stem: Image.open(p).convert("RGBA") for p in t.glob("*.png")}
        fit = lambda k, n: im[k + ("p" if n <= 32 else "")].resize((n, n), Image.LANCZOS)
        d = t / "a.iconset"; d.mkdir()
        for n in (16, 32, 128, 256, 512):
            fit("mac", n).save(d / f"icon_{n}x{n}.png")
            im["macp" if n <= 16 else "mac"].resize((2 * n, 2 * n), Image.LANCZOS).save(d / f"icon_{n}x{n}@2x.png")
        # Inside the program: setup window and menu bar (shape only, macOS picks the colour).
        A = OUT.parent / "assets"; A.mkdir(exist_ok=True)
        fit("mac", 256).save(A / "icon.png", optimize=True)
        shape = svg(1024, 1024, mark("#000", "#000", True)).replace('viewBox="0 0 1024 1024"', 'viewBox="46 46 420 420"')
        png(shape, 1024, 1024, t / "menubar.png")
        Image.open(t / "menubar.png").convert("RGBA").resize((36, 36), Image.LANCZOS).save(A / "menubar.png")
        subprocess.run(["iconutil", "-c", "icns", d, "-o", OUT / "flingdesk.icns"], check=True)
        sizes = [256, 128, 64, 48, 32, 24, 16]
        fit("win", 256).save(OUT / "flingdesk.ico", sizes=[(n, n) for n in sizes], append_images=[fit("win", n) for n in sizes[1:]])


if __name__ == "__main__":
    main()
