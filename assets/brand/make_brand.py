"""Generate Hitch's logo files: text converted to outlines, so no font is needed to view them."""
import io
import os
import subprocess

import uharfbuzz as hb
from fontTools.pens.svgPathPen import SVGPathPen
from fontTools.pens.transformPen import TransformPen
from fontTools.ttLib import TTFont

OUT = "out"
INK, PAPER, TEAL, WHITE = "#18181B", "#F7F7F5", "#0F766E", "#FFFFFF"
SG = "font/package/files/space-grotesk-latin-{w}-normal.woff2"
INTER = "inter/package/files/inter-latin-{w}-normal.woff2"


def load(path):
    ft = TTFont(path)
    buf = io.BytesIO()
    ft.flavor = None
    ft.save(buf)
    data = buf.getvalue()
    return TTFont(io.BytesIO(data)), data


def text_path(path, text, size, tracking_em=0.0, dot_out=None):
    """Shape text with HarfBuzz (kerning included) and return (svg path d, width, ascent, descent) at `size` px.

    If `dot_out` is a list, the dot of each `i` is drawn into its own path, appended to `dot_out`."""
    ft, data = load(path)
    upem = ft["head"].unitsPerEm
    face = hb.Face(data)
    font = hb.Font(face)
    buf = hb.Buffer()
    buf.add_str(text)
    buf.guess_segment_properties()
    hb.shape(font, buf, {"kern": True, "liga": True})
    gs = ft.getGlyphSet()
    order = ft.getGlyphOrder()
    scale = size / upem
    track = tracking_em * upem
    pen = SVGPathPen(gs)
    x = 0.0
    n = len(buf.glyph_infos)
    for i, (info, pos) in enumerate(zip(buf.glyph_infos, buf.glyph_positions)):
        name = order[info.codepoint]
        # flip y (font units are y-up) and scale to px
        tf = (scale, 0, 0, -scale, (x + pos.x_offset) * scale, -pos.y_offset * scale)
        if dot_out is not None and name == ft.getBestCmap()[ord("i")]:
            draw_i_split(gs[name], pen, dot_out, gs, tf)
        else:
            gs[name].draw(TransformPen(pen, tf))
        x += pos.x_advance + (track if i < n - 1 else 0)
    os2 = ft["OS/2"]
    return pen.getCommands(), x * scale, os2.sTypoAscender * scale, -os2.sTypoDescender * scale


def draw_i_split(glyph, pen, dot_out, gs, tf):
    """Draw the stem of an `i` into `pen` and its dot (the highest contour) into a new path."""
    from fontTools.pens.recordingPen import DecomposingRecordingPen
    from fontTools.pens.boundsPen import BoundsPen
    rec = DecomposingRecordingPen(gs)
    glyph.draw(rec)
    contours, cur = [], []
    for op, args in rec.value:
        cur.append((op, args))
        if op in ("closePath", "endPath"):
            contours.append(cur)
            cur = []
    def top(c):
        bp = BoundsPen(gs)
        for op, args in c:
            getattr(bp, op)(*args)
        return bp.bounds[3]
    dot = max(contours, key=top)
    dpen = SVGPathPen(gs)
    for c in contours:
        target = TransformPen(dpen if c is dot else pen, tf)
        for op, args in c:
            getattr(target, op)(*args)
    dot_out.append(dpen.getCommands())


def glyph_bounds(path, text, size):
    """Tight ink bounds of the shaped text in px (x0, y0, x1, y1), y down, baseline at 0."""
    from fontTools.pens.boundsPen import BoundsPen
    ft, data = load(path)
    upem = ft["head"].unitsPerEm
    gs = ft.getGlyphSet()
    cmap = ft.getBestCmap()
    bp = BoundsPen(gs)
    x = 0
    for ch in text:
        g = cmap[ord(ch)]
        gs[g].draw(TransformPen(bp, (1, 0, 0, 1, x, 0)))
        x += gs[g].width
    x0, y0, x1, y1 = bp.bounds
    s = size / upem
    return x0 * s, -y1 * s, x1 * s, -y0 * s


def write(name, svg):
    os.makedirs(os.path.dirname(f"{OUT}/{name}") or OUT, exist_ok=True)
    with open(f"{OUT}/{name}", "w") as f:
        f.write(svg)


def png(svg_name, png_name, w, h=None):
    h = h or w
    os.makedirs(os.path.dirname(f"{OUT}/{png_name}"), exist_ok=True)
    subprocess.run(["rsvg-convert", "-w", str(w), "-h", str(h), f"{OUT}/{svg_name}", "-o", f"{OUT}/{png_name}"], check=True)


# ---------------------------------------------------------------- wordmark
WM_SIZE = 200
TRACK = -0.03
DOTS = []
d, width, asc, desc = text_path(SG.format(w=600), "hitch", WM_SIZE, TRACK, dot_out=DOTS)
dot_d = DOTS[0]
bx0, by0, bx1, by1 = glyph_bounds(SG.format(w=600), "hitch", WM_SIZE)
pad = 24
vb_w = width + 2 * pad
top = by0 - pad  # tight to the ascender of h/t
vb_h = (by1 - by0) + 2 * pad


TEAL_ON_DARK = "#2DD4BF"  # the dot on dark backgrounds, where #0F766E would disappear


def wordmark(fill, dot):
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{-pad:.1f} {top:.1f} {vb_w:.1f} {vb_h:.1f}" '
        f'width="{vb_w:.0f}" height="{vb_h:.0f}" role="img" aria-label="hitch">'
        f'<path fill="{fill}" d="{d}"/><path fill="{dot}" d="{dot_d}"/></svg>\n'
    )


write("wordmark/hitch-wordmark-ink.svg", wordmark(INK, TEAL))
write("wordmark/hitch-wordmark-light.svg", wordmark(PAPER, TEAL_ON_DARK))
write("wordmark/hitch-wordmark-mono-ink.svg", wordmark(INK, INK))
write("wordmark/hitch-wordmark-mono-light.svg", wordmark(PAPER, PAPER))
for v in ("ink", "light", "mono-ink", "mono-light"):
    png(f"wordmark/hitch-wordmark-{v}.svg", f"wordmark/hitch-wordmark-{v}@2x.png", int(vb_w * 2), int(vb_h * 2))

# ---------------------------------------------------------------- icon (word on paper, teal dot)
def icon_svg(radius_frac=0.225, word_frac=0.74):
    S = 1024
    dots = []
    gd, gw, _, _ = text_path(SG.format(w=600), "hitch", 1000, TRACK, dot_out=dots)
    x0, y0, x1, y1 = glyph_bounds(SG.format(w=600), "hitch", 1000)
    k = (S * word_frac) / (gw - x0)
    tx = S / 2 - (x0 + (gw - x0) / 2) * k
    ty = S / 2 - (y0 + (y1 - y0) / 2) * k
    tf = f'translate({tx:.2f} {ty:.2f}) scale({k:.5f})'
    if radius_frac > 0:
        bg = (f'<rect width="{S}" height="{S}" rx="{S * radius_frac:.0f}" fill="{PAPER}"/>'
              f'<rect x="4" y="4" width="{S - 8}" height="{S - 8}" rx="{S * radius_frac - 4:.0f}" fill="none" stroke="#E4E4E0" stroke-width="8"/>')
    else:
        bg = f'<rect width="{S}" height="{S}" fill="{PAPER}"/>'
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {S} {S}" width="{S}" height="{S}" role="img" aria-label="hitch">'
        f"{bg}"
        f'<path fill="{INK}" transform="{tf}" d="{gd}"/>'
        f'<path fill="{TEAL}" transform="{tf}" d="{dots[0]}"/></svg>\n'
    )


write("icon/hitch-icon.svg", icon_svg())
write("icon/hitch-icon-square.svg", icon_svg(radius_frac=0))  # for places that round or crop themselves
# Small sizes: the word fills more of the tile so it stays readable at 16-48 px.
write("icon/hitch-icon-small.svg", icon_svg(radius_frac=0.18, word_frac=0.9))
sizes = [16, 24, 32, 48, 64, 128, 256, 512, 1024]
for s in sizes:
    png("icon/hitch-icon-small.svg" if s <= 48 else "icon/hitch-icon.svg", f"icon/png/hitch-{s}.png", s)

# Windows .ico (multi-size) and favicon
subprocess.run(["convert"] + [f"{OUT}/icon/png/hitch-{s}.png" for s in (16, 24, 32, 48, 64, 128, 256)] + [f"{OUT}/icon/hitch.ico"], check=True)
write("web/favicon.svg", icon_svg(radius_frac=0.18, word_frac=0.9))
subprocess.run(["convert"] + [f"{OUT}/icon/png/hitch-{s}.png" for s in (16, 32, 48)] + [f"{OUT}/web/favicon.ico"], check=True)
png("icon/hitch-icon.svg", "web/apple-touch-icon.png", 180)
png("icon/hitch-icon.svg", "web/icon-512.png", 512)

# Linux hicolor theme layout
for s in (16, 24, 32, 48, 64, 128, 256, 512):
    os.makedirs(f"{OUT}/linux/hicolor/{s}x{s}/apps", exist_ok=True)
    png("icon/hitch-icon-small.svg" if s <= 48 else "icon/hitch-icon.svg", f"linux/hicolor/{s}x{s}/apps/hitch-os.png", s)
os.makedirs(f"{OUT}/linux/hicolor/scalable/apps", exist_ok=True)
write("linux/hicolor/scalable/apps/hitch-os.svg", icon_svg())

# ---------------------------------------------------------------- GitHub org avatar (GitHub crops; use full-bleed square)
png("icon/hitch-icon-square.svg", "github/hitch-os-avatar.png", 500)

# ---------------------------------------------------------------- social preview 1280x640
W, H = 1280, 640
sdots = []
wd, ww, _, _ = text_path(SG.format(w=600), "hitch", 220, TRACK, dot_out=sdots)
wb = glyph_bounds(SG.format(w=600), "hitch", 220)
tag1, t1w, _, _ = text_path(INTER.format(w=400), "Full Linux installs on USB and internal drives,", 40)
tag2, t2w, _, _ = text_path(INTER.format(w=400), "one drive or many at once.", 40)
url, uw, _, _ = text_path(INTER.format(w=500), "github.com/hitch-os/hitch", 28)
left = 112
wm_base = 300  # baseline of the wordmark
social = (
    f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" width="{W}" height="{H}">'
    f'<rect width="{W}" height="{H}" fill="{PAPER}"/>'
    f'<path fill="{INK}" transform="translate({left - wb[0]:.1f} {wm_base})" d="{wd}"/>'
    f'<path fill="{TEAL}" transform="translate({left - wb[0]:.1f} {wm_base})" d="{sdots[0]}"/>'
    f'<path fill="#3F3F46" transform="translate({left} {wm_base + 104})" d="{tag1}"/>'
    f'<path fill="#3F3F46" transform="translate({left} {wm_base + 158})" d="{tag2}"/>'
    f'<rect x="{left}" y="{H - 96}" width="48" height="4" rx="2" fill="{TEAL}"/>'
    f'<path fill="{TEAL}" transform="translate({left + 64} {H - 84})" d="{url}"/>'
    f"</svg>\n"
)
write("github/social-preview.svg", social)
png("github/social-preview.svg", "github/social-preview.png", W, H)

print("wordmark viewBox", round(vb_w), "x", round(vb_h))
