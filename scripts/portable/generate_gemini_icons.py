"""Generate Gemini Web Bridge sparkle PNG and multi-frame PNG ICO assets using only Python stdlib."""
import math
import struct
import sys
import zlib
from pathlib import Path

ICONS_DIR = Path(__file__).resolve().parents[2] / "assets" / "icons"


def clamp(v, lo=0.0, hi=1.0):
    return lo if v < lo else (hi if v > hi else v)


def lerp(a, b, t):
    return a + (b - a) * t


def lerp_rgb(c1, c2, t):
    t = clamp(t)
    return (lerp(c1[0], c2[0], t), lerp(c1[1], c2[1], t), lerp(c1[2], c2[2], t))


def gemini_gradient(u, v):
    # Diagonal gradient: top-left blue -> center indigo-violet -> bottom-right cyan
    t = clamp(0.55 * u + 0.45 * v)
    c_blue = (66.0, 133.0, 244.0)     # #4285F4
    c_indigo = (128.0, 118.0, 255.0)  # #8076FF
    c_violet = (176.0, 118.0, 244.0)  # #B076F4
    c_cyan = (46.0, 212.0, 240.0)     # #2ED4F0
    if t < 0.35:
        return lerp_rgb(c_blue, c_indigo, t / 0.35)
    if t < 0.68:
        return lerp_rgb(c_indigo, c_violet, (t - 0.35) / 0.33)
    return lerp_rgb(c_violet, c_cyan, (t - 0.68) / 0.32)


def sparkle_metric(px, py, cx, cy, r, power=0.45):
    dx = abs(px - cx) / r
    dy = abs(py - cy) / r
    return (dx ** power) + (dy ** power)


def rounded_rect_sdf(px, py, cx, cy, half_w, half_h, radius):
    qx = abs(px - cx) - (half_w - radius)
    qy = abs(py - cy) - (half_h - radius)
    mx = max(qx, 0.0)
    my = max(qy, 0.0)
    return math.hypot(mx, my) + min(max(qx, qy), 0.0) - radius


def encode_png(size, rgba_bytes):
    def chunk(tag, data):
        body = tag + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)
        raw.extend(rgba_bytes[y * stride:(y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw), level=9)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def render_app_icon(size):
    aa = 6 if size <= 64 else (4 if size <= 128 else 2)
    margin = 0.04 if size <= 24 else 0.07
    half = 0.5 - margin
    corner = 0.22 * (1.0 - 2.0 * margin)
    main_cx, main_cy, main_r = 0.46, 0.52, 0.355
    sub_cx, sub_cy, sub_r = 0.755, 0.245, 0.115
    power = 0.48 if size <= 24 else 0.44

    out = bytearray(size * size * 4)
    inv_aa = 1.0 / (aa * aa)
    for y in range(size):
        for x in range(size):
            ar = ag = ab = aa_sum = 0.0
            for sy in range(aa):
                py = (y + (sy + 0.5) / aa) / size
                for sx in range(aa):
                    px = (x + (sx + 0.5) / aa) / size
                    sd_box = rounded_rect_sdf(px, py, 0.5, 0.5, half, half, corner)
                    if sd_box > 0.008:
                        continue
                    box_cov = clamp(1.0 - sd_box / 0.008) if sd_box > 0.0 else 1.0

                    # Deep midnight backdrop with soft center glow
                    dist_c = math.hypot(px - 0.48, py - 0.50)
                    glow = math.exp(-dist_c * dist_c * 5.5)
                    bg_r = lerp(14.0, 32.0, glow)
                    bg_g = lerp(20.0, 48.0, glow)
                    bg_b = lerp(42.0, 96.0, glow)

                    # Subtle top-left border sheen
                    if -0.018 < sd_box <= 0.0:
                        rim = 0.22 * clamp(1.0 - (px + py) * 0.55)
                        bg_r = lerp(bg_r, 150.0, rim)
                        bg_g = lerp(bg_g, 190.0, rim)
                        bg_b = lerp(bg_b, 255.0, rim)

                    # Soft radial star aura (no axis streak)
                    m_main = sparkle_metric(px, py, main_cx, main_cy, main_r, power)
                    m_sub = sparkle_metric(px, py, sub_cx, sub_cy, sub_r, power)

                    d_main = math.hypot(px - main_cx, py - main_cy) / main_r
                    aura = 0.24 * math.exp(-d_main * d_main * 2.2)
                    su = clamp((px - (main_cx - main_r)) / (2.0 * main_r))
                    sv = clamp((py - (main_cy - main_r)) / (2.0 * main_r))
                    sr, sg, sb = gemini_gradient(su, sv)
                    bg_r = lerp(bg_r, sr, aura)
                    bg_g = lerp(bg_g, sg, aura)
                    bg_b = lerp(bg_b, sb, aura)

                    r, g, b = bg_r, bg_g, bg_b
                    if m_main <= 1.0:
                        core = clamp(1.0 - m_main)
                        r = lerp(sr, 240.0, 0.20 * (core ** 2))
                        g = lerp(sg, 248.0, 0.20 * (core ** 2))
                        b = lerp(sb, 255.0, 0.20 * (core ** 2))
                    elif m_sub <= 1.0:
                        r, g, b = lerp_rgb((66.0, 185.0, 255.0), (146.0, 165.0, 255.0), 1.0 - px)

                    ar += r * box_cov
                    ag += g * box_cov
                    ab += b * box_cov
                    aa_sum += box_cov

            idx = (y * size + x) * 4
            if aa_sum > 0.0:
                out[idx] = int(clamp(ar / aa_sum, 0.0, 255.0))
                out[idx + 1] = int(clamp(ag / aa_sum, 0.0, 255.0))
                out[idx + 2] = int(clamp(ab / aa_sum, 0.0, 255.0))
                out[idx + 3] = int(clamp(aa_sum * inv_aa * 255.0, 0.0, 255.0))
    return bytes(out)


def render_tray_icon(size):
    aa = 6 if size <= 32 else 4
    main_cx, main_cy, main_r = 0.45, 0.53, 0.43
    sub_cx, sub_cy, sub_r = 0.80, 0.20, 0.145
    power = 0.50

    out = bytearray(size * size * 4)
    inv_aa = 1.0 / (aa * aa)
    for y in range(size):
        for x in range(size):
            ar = ag = ab = aa_sum = 0.0
            for sy in range(aa):
                py = (y + (sy + 0.5) / aa) / size
                for sx in range(aa):
                    px = (x + (sx + 0.5) / aa) / size
                    m_main = sparkle_metric(px, py, main_cx, main_cy, main_r, power)
                    m_sub = sparkle_metric(px, py, sub_cx, sub_cy, sub_r, power)

                    if m_main <= 1.0:
                        su = clamp((px - (main_cx - main_r)) / (2.0 * main_r))
                        sv = clamp((py - (main_cy - main_r)) / (2.0 * main_r))
                        sr, sg, sb = gemini_gradient(su, sv)
                        core = clamp(1.0 - m_main)
                        r = lerp(sr, 235.0, 0.25 * (core ** 2))
                        g = lerp(sg, 246.0, 0.25 * (core ** 2))
                        b = lerp(sb, 255.0, 0.25 * (core ** 2))
                        cov = 1.0
                    elif m_sub <= 1.0:
                        r, g, b = lerp_rgb((56.0, 208.0, 248.0), (138.0, 168.0, 255.0), 1.0 - px)
                        cov = 1.0
                    elif m_main <= 1.16 or m_sub <= 1.20:
                        # Subtle dark-navy contrast halo so sparkle stays legible on light taskbars
                        d = min(max(0.0, m_main - 1.0) / 0.16, max(0.0, m_sub - 1.0) / 0.20)
                        cov = 0.55 * (1.0 - clamp(d))
                        r, g, b = 18.0, 28.0, 62.0
                    else:
                        continue

                    ar += r * cov
                    ag += g * cov
                    ab += b * cov
                    aa_sum += cov

            idx = (y * size + x) * 4
            if aa_sum > 0.0:
                out[idx] = int(clamp(ar / aa_sum, 0.0, 255.0))
                out[idx + 1] = int(clamp(ag / aa_sum, 0.0, 255.0))
                out[idx + 2] = int(clamp(ab / aa_sum, 0.0, 255.0))
                out[idx + 3] = int(clamp(aa_sum * inv_aa * 255.0, 0.0, 255.0))
    return bytes(out)


def write_png_ico(dest: Path, frames):
    header = struct.pack("<HHH", 0, 1, len(frames))
    offset = 6 + 16 * len(frames)
    dir_entries = bytearray()
    blobs = bytearray()
    for size, png in frames:
        dim = 0 if size >= 256 else size
        dir_entries.extend(struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(png), offset))
        blobs.extend(png)
        offset += len(png)
    dest.write_bytes(header + bytes(dir_entries) + bytes(blobs))


def ensure_icons(icons_dir: Path = ICONS_DIR, force: bool = True):
    icons_dir.mkdir(parents=True, exist_ok=True)
    png_path = icons_dir / "gemini-web-bridge.png"
    ico_path = icons_dir / "gemini-web-bridge.ico"
    tray_path = icons_dir / "gemini-web-bridge-tray.ico"
    if not force and png_path.exists() and ico_path.exists() and tray_path.exists():
        return

    png_path.write_bytes(encode_png(512, render_app_icon(512)))
    app_frames = [(s, encode_png(s, render_app_icon(s))) for s in (16, 24, 32, 48, 64, 128, 256)]
    write_png_ico(ico_path, app_frames)
    tray_frames = [(s, encode_png(s, render_tray_icon(s))) for s in (16, 20, 24, 32, 48)]
    write_png_ico(tray_path, tray_frames)


def main():
    force = "--if-missing" not in sys.argv[1:]
    ensure_icons(force=force)
    print(f"Gemini Web Bridge icons ready in {ICONS_DIR}")


if __name__ == "__main__":
    main()
