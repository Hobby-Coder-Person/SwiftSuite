"""Draws icon.ico: a folder with a swift in flight. Needs Pillow.
Every size is drawn on its own, so that the small ones stay crisp."""
import io, os, struct
from PIL import Image, ImageDraw

HERE = os.path.dirname(os.path.abspath(__file__))

def mix(a, b, t): return tuple(round(x + (y - x) * t) for x, y in zip(a, b))

def curve(p0, p1, p2, p3, n=40):
    return [tuple((1-t)**3*a + 3*(1-t)**2*t*b + 3*(1-t)*t*t*c + t**3*d for a, b, c, d in zip(p0, p1, p2, p3)) for t in (i / n for i in range(n + 1))]

def draw(size):
    k = 16 if size < 64 else 8 if size < 200 else 4
    s = size * k
    u = lambda v: v * s / 256
    im = Image.new("RGBA", (s, s))
    def shape(top, bottom, paint):
        m = Image.new("L", (s, s)); paint(ImageDraw.Draw(m))
        g = Image.new("RGBA", (1, s))
        for y in range(s): g.putpixel((0, y), mix(top, bottom, y / s) + (255,))
        im.paste(g.resize((s, s)), (0, 0), m)
    def back(d):
        d.rounded_rectangle([u(14), u(34), u(130), u(120)], u(20), fill=255)
        d.rounded_rectangle([u(14), u(56), u(242), u(200)], u(20), fill=255)
    def front(d): d.rounded_rectangle([u(14), u(84), u(242), u(226)], u(22), fill=255)
    shape((10, 92, 156), (6, 70, 128), back)
    shape((74, 222, 214), (18, 118, 214), front)
    # The bird: two long wings sweeping back from the head, and a forked tail.
    big = size >= 40
    grow = 1.0 if big else 1.18
    at = lambda x, y: (u(128 + (x - 128) * grow), u(155 + (y - 155) * grow))
    P = lambda *q: [at(*p) for p in curve(*q)]
    body = (P((206, 128), (176, 128), (150, 134), (136, 146)) + P((136, 146), (112, 128), (84, 112), (44, 108))
          + P((44, 108), (80, 124), (98, 142), (108, 163)) + P((108, 163), (92, 172), (78, 184), (62, 202))
          + P((62, 202), (84, 194), (94, 191), (104, 190)) + P((104, 190), (128, 186), (146, 178), (158, 166))
          + P((158, 166), (172, 176), (180, 190), (184, 210)) + P((184, 210), (190, 184), (188, 164), (178, 148))
          + P((178, 148), (186, 140), (196, 134), (206, 128)))
    ImageDraw.Draw(im).polygon(body, fill=(255, 255, 255, 255))
    return im.resize((size, size), Image.LANCZOS)

SIZES = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
images = [draw(n) for n in SIZES]
head, body, at = struct.pack("<HHH", 0, 1, len(SIZES)), b"", 6 + 16 * len(SIZES)
for n, im in zip(SIZES, images):
    if n >= 96:
        b = io.BytesIO(); im.save(b, "PNG", optimize=True); d = b.getvalue()
    else:  # plain bitmaps: some old programs cannot read small PNG icons
        px = im.transpose(Image.FLIP_TOP_BOTTOM).tobytes("raw", "BGRA")
        d = struct.pack("<IiiHHIIiiII", 40, n, n * 2, 1, 32, 0, 0, 0, 0, 0, 0) + px + bytes(((n + 31) // 32 * 4) * n)
    head += struct.pack("<BBBBHHII", n % 256, n % 256, 0, 0, 1, 32, len(d), at + len(body)); body += d
open(os.path.join(HERE, "icon.ico"), "wb").write(head + body)
images[-1].save(os.path.join(HERE, "icon.png"))
if __name__ == "__main__":
    sheet = Image.new("RGB", (900, 560), (243, 243, 243)); sheet.paste((32, 32, 32), (0, 280, 900, 560))
    for row in (0, 280):
        x = 10
        for im in images[::-1]:
            if im.width in (256, 128, 64, 48, 32, 24, 16):
                sheet.paste(im, (x, row + 12), im); x += im.width + 12
        z = images[0].resize((128, 128), Image.NEAREST); sheet.paste(z, (430, row + 145), z)
        z = images[3].resize((128, 128), Image.NEAREST); sheet.paste(z, (580, row + 145), z)
    sheet.save(os.path.join(os.environ.get("SHEET", HERE), "sheet.png")) if "SHEET" in os.environ else None
