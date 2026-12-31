"""Draws every icon: a "w" spoken more and more quietly, then a full stop.

icon.ico has a dark plate, for light Windows; icon-on-dark.ico a light one, for dark Windows.

Run: python app/icons/make.py   (needs Pillow)
"""
from pathlib import Path
from PIL import Image, ImageDraw

HERE = Path(__file__).parent
INK, VOICE, PAPER = "#18201C", "#FF8A5C", "#F3F5F2"
# the same mark on a light plate: a deeper orange stays clear on it
DEEP, PLATE, DOT = "#F26B38", "#EAEAEA", "#183642"

# start point, then cubic curves (control, control, end) on a 1024 grid; stroke width; dot (x, y, radius)
FULL = ([(204, 318), (240, 490, 274, 706, 338, 706), (408, 706, 414, 412, 482, 412),
         (546, 412, 552, 664, 616, 664), (666, 664, 676, 548, 712, 520)], 92, (828, 660, 50))
# 24 px and below: larger, heavier, more air before the dot
SMALL = ([(166, 270), (206, 480, 246, 744, 324, 744), (404, 744, 408, 390, 486, 390),
          (560, 390, 566, 700, 640, 700), (690, 700, 700, 590, 716, 540)], 122, (874, 690, 68))
# the tray has no plate, so the mark fills the square
TRAY = ([(96, 206), (146, 470, 196, 800, 288, 800), (380, 800, 384, 360, 476, 360),
         (564, 360, 570, 736, 656, 736), (712, 736, 724, 610, 744, 548)], 146, (922, 728, 84))


def curve(points):
    x, y = points[0]
    for x1, y1, x2, y2, x3, y3 in points[1:]:
        for i in range(400):
            t, u = i / 399, 1 - i / 399
            yield (u**3 * x + 3 * u * u * t * x1 + 3 * u * t * t * x2 + t**3 * x3,
                   u**3 * y + 3 * u * u * t * y1 + 3 * u * t * t * y2 + t**3 * y3)
        x, y = x3, y3


def png(mark, stroke, dot, plate=None):
    points, width, (dx, dy, dr) = mark
    k = 2
    im = Image.new("RGBA", (1024 * k, 1024 * k), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    if plate:
        d.rounded_rectangle((40 * k, 40 * k, 984 * k, 984 * k), 216 * k, fill=plate)
    for x, y, r, c in [(x, y, width / 2, stroke) for x, y in curve(points)] + [(dx, dy, dr, dot)]:
        d.ellipse(((x - r) * k, (y - r) * k, (x + r) * k, (y + r) * k), fill=c)
    return im


def svg(mark, stroke, dot, plate=None):
    points, width, (dx, dy, dr) = mark
    path = "M{} {}".format(*points[0]) + "".join(" C{} {} {} {} {} {}".format(*c) for c in points[1:])
    back = f'<rect x="40" y="40" width="944" height="944" rx="216" fill="{plate}"/>' if plate else ""
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1024 1024">{back}<path d="{path}" fill="none" '
            f'stroke="{stroke}" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round"/>'
            f'<circle cx="{dx}" cy="{dy}" r="{dr}" fill="{dot}"/></svg>\n')


def at(im, size):
    return im.resize((size, size), Image.LANCZOS)


full, small = png(FULL, VOICE, PAPER, INK), png(SMALL, VOICE, PAPER, INK)
for s in (32, 128, 256, 512):
    at(full, s).save(HERE / f"{s}x{s}.png")
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
on_dark = png(FULL, DEEP, DOT, PLATE), png(SMALL, DEEP, DOT, PLATE)
for name, big, little in (("icon", full, small), ("icon-on-dark", *on_dark)):
    frames = [at(little if s <= 24 else big, s) for s in sizes]
    frames[-1].save(HERE / f"{name}.ico", sizes=[(s, s) for s in sizes], append_images=frames[:-1])
(HERE / "icon.svg").write_text(svg(FULL, VOICE, PAPER, INK))
(HERE / "icon-on-dark.svg").write_text(svg(FULL, DEEP, DOT, PLATE))
for name, colour in (("on-dark", PAPER), ("on-light", INK), ("listening", VOICE)):
    at(png(TRAY, colour, colour), 32).save(HERE / f"tray-{name}.png")
    (HERE / f"tray-{name}.svg").write_text(svg(TRAY, colour, colour))
