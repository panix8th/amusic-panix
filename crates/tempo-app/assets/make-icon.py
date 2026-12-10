#!/usr/bin/env python3
"""Draws Tempo's icon (gradient tile with four equalizer bars) as PNGs and an
ICO, with the standard library only. Run from this folder to regenerate."""
import struct, zlib

def lerp(a, b, t):
    return a + (b - a) * t

def render(size, ss=4):
    n = size * ss
    top, bottom = (0xff, 0x4d, 0x6d), (0x8a, 0x5c, 0xff)
    r = 0.225 * n
    bars = [(0.25, 0.45), (0.41, 0.85), (0.57, 0.62), (0.73, 0.33)]  # (x centre, height)
    bw = 0.105 * n
    base = 0.76 * n
    acc = [[0.0, 0.0, 0.0, 0.0] for _ in range(size * size)]
    for py in range(n):
        for px in range(n):
            x, y = px + 0.5, py + 0.5
            # rounded square coverage (inside test with corner circles)
            cx = min(max(x, r), n - r)
            cy = min(max(y, r), n - r)
            if (x - cx) ** 2 + (y - cy) ** 2 > r * r:
                continue
            t = (x + y) / (2 * n)
            col = [lerp(top[i], bottom[i], t) for i in range(3)]
            for bx, bh in bars:
                left, right = bx * n - bw / 2, bx * n + bw / 2
                h = bh * 0.56 * n
                y0 = base - h
                rr = bw / 2
                if left <= x <= right and y0 <= y <= base:
                    ccy = min(max(y, y0 + rr), base - rr)
                    ccx = (left + right) / 2
                    if (x - ccx) ** 2 + (y - ccy) ** 2 <= rr * rr or (y0 + rr <= y <= base - rr):
                        col = [255.0, 255.0, 255.0]
            a = acc[(py // ss) * size + px // ss]
            a[0] += col[0]; a[1] += col[1]; a[2] += col[2]; a[3] += 255.0
    k = ss * ss
    out = bytearray()
    for py in range(size):
        out.append(0)
        for px in range(size):
            a = acc[py * size + px]
            alpha = a[3] / k
            if a[3] > 0:
                out += bytes([round(a[0] / (a[3] / 255)), round(a[1] / (a[3] / 255)), round(a[2] / (a[3] / 255)), round(alpha)])
            else:
                out += b"\0\0\0\0"
    return bytes(out)

def png(size):
    raw = render(size)
    def chunk(tag, data):
        c = tag + data
        return struct.pack(">I", len(data)) + c + struct.pack(">I", zlib.crc32(c) & 0xffffffff)
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")

sizes = [16, 24, 32, 48, 64, 256]
images = {s: png(s) for s in sizes}
with open("tempo-64.png", "wb") as f:
    f.write(images[64])
with open("tempo-256.png", "wb") as f:
    f.write(images[256])
# ICO with PNG-compressed entries (Windows Vista and later).
header = struct.pack("<HHH", 0, 1, len(sizes))
offset = 6 + 16 * len(sizes)
entries, blobs = b"", b""
for s in sizes:
    data = images[s]
    entries += struct.pack("<BBBBHHII", s % 256, s % 256, 0, 0, 1, 32, len(data), offset)
    blobs += data
    offset += len(data)
with open("tempo.ico", "wb") as f:
    f.write(header + entries + blobs)
print("wrote tempo.ico, tempo-64.png, tempo-256.png")
