"""Usage: python3 make_icon.py couch-libs.ico

Draw the Couch Libs icon (two overlapping speech bubbles) and write a multi-size .ico."""
import math, struct, sys, zlib

BACK = (0x3f, 0xa7, 0xff)   # blue bubble, behind
FRONT = (0xff, 0xd2, 0x3f)  # yellow bubble, in front
EDGE = (0x10, 0x18, 0x22)

def in_bubble(px, py, cx, cy, rx, ry, tail_dir):
    """Ellipse with a little triangular tail at the bottom (left or right)."""
    if ((px - cx) / rx) ** 2 + ((py - cy) / ry) ** 2 <= 1:
        return True
    # tail: triangle below the ellipse
    tx = cx + tail_dir * rx * 0.45
    top, bot = cy + ry * 0.6, cy + ry * 1.45
    if top <= py <= bot:
        t = (py - top) / (bot - top)
        w = rx * 0.32 * (1 - t)
        lo = tx - w + tail_dir * t * rx * 0.25
        return lo <= px <= lo + 2 * w
    return False

def shade(px, py, n):
    b = max(1.0, n * 0.045)
    shapes = [  # front last
        (n * 0.40, n * 0.36, n * 0.36, n * 0.27, -1, BACK),
        (n * 0.60, n * 0.60, n * 0.36, n * 0.26, 1, FRONT),
    ]
    c = None
    for cx, cy, rx, ry, d, col in shapes:
        if in_bubble(px, py, cx, cy, rx, ry, d):
            inner = in_bubble(px, py, cx, cy, rx - b, ry - b, d)
            c = col if inner else EDGE
    # three dots on the front bubble
    if c == FRONT:
        for k in (-1, 0, 1):
            if math.hypot(px - (n * 0.60 + k * n * 0.14), py - n * 0.60) < n * 0.05:
                c = EDGE
    return c

def render(n, ss=4):
    rows = []
    for y in range(n):
        row = []
        for x in range(n):
            acc = [0, 0, 0, 0]
            for sy in range(ss):
                for sx in range(ss):
                    c = shade(x + (sx + 0.5) / ss, y + (sy + 0.5) / ss, n)
                    if c:
                        acc[0] += c[0]; acc[1] += c[1]; acc[2] += c[2]; acc[3] += 255
            a = acc[3] // (ss * ss)
            row.append((acc[0] * 255 // acc[3], acc[1] * 255 // acc[3], acc[2] * 255 // acc[3], a) if a else (0, 0, 0, 0))
        rows.append(row)
    return rows

def png(rows):
    n = len(rows)
    raw = b''.join(b'\0' + bytes(v for p in r for v in p) for r in rows)
    chunk = lambda t, d: struct.pack('>I', len(d)) + t + d + struct.pack('>I', zlib.crc32(t + d) & 0xffffffff)
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', n, n, 8, 6, 0, 0, 0)) + chunk(b'IDAT', zlib.compress(raw, 9)) + chunk(b'IEND', b'')

def dib(rows):
    n = len(rows)
    hdr = struct.pack('<IiiHHIIiiII', 40, n, n * 2, 1, 32, 0, 0, 0, 0, 0, 0)
    px = b''.join(bytes(v for (r, g, b, a) in row for v in (b, g, r, a)) for row in reversed(rows))
    mask = b'\0' * (((n + 31) // 32) * 4 * n)
    return hdr + px + mask

sizes = [16, 20, 24, 32, 40, 48, 64, 256]
imgs = []
for n in sizes:
    rows = render(n, 4 if n <= 64 else 2)
    imgs.append((n, png(rows) if n >= 256 else dib(rows)))
out = struct.pack('<HHH', 0, 1, len(imgs))
offset = 6 + 16 * len(imgs)
for n, data in imgs:
    out += struct.pack('<BBBBHHII', n % 256, n % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
out += b''.join(d for _, d in imgs)
open(sys.argv[1], 'wb').write(out)
