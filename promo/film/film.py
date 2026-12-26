"""OpenRoom / Tidal Light. Rebuild from the supplied frames, renders and soundtrack."""

import glob
import subprocess
import sys
from functools import lru_cache
from pathlib import Path

import cv2 as cv
import numpy as np
import soundfile as sf
from PIL import Image, ImageDraw, ImageFont

ROOT = Path("dist/openroom-film")
MEDIA, UI = ROOT / "media", ROOT / "frames"
WORDMARK = cv.imread(
    "desktop/ui/public/branding/openroom-wordmark.png", cv.IMREAD_UNCHANGED
)
assert WORDMARK is not None and WORDMARK.shape[2] == 4
W, H, FPS = 1920, 1080, 24
cv.setNumThreads(4)
JP = glob.glob("/System/Library/Fonts/*角* W6.ttc")[0]
EN = "/System/Library/Fonts/HelveticaNeue.ttc"


def ramp(t, a, b):
    return min(1.0, max(0.0, (t - a) / (b - a)))


def ease(t, a, b):
    x = ramp(t, a, b)
    return x * x * x * (10 + x * (-15 + 6 * x))


def blend(a, b, v):
    return cv.addWeighted(a, 1 - v, b, v, 0)


def dim(im, k):
    return cv.convertScaleAbs(im, alpha=k)


def solid(gray=0):
    return np.full((H, W, 3), gray, np.uint8)


def add(im, layer, x, y, alpha=1):
    x, y = round(x), round(y)
    left, top = max(0, x), max(0, y)
    right, bottom = (
        min(im.shape[1], x + layer.shape[1]),
        min(im.shape[0], y + layer.shape[0]),
    )
    if left >= right or top >= bottom or alpha <= 0:
        return
    patch = layer[top - y : bottom - y, left - x : right - x]
    target = im[top:bottom, left:right]
    if alpha >= 1:
        target[:] = patch
    else:
        cv.addWeighted(target, 1 - alpha, patch, alpha, 0, dst=target)


@lru_cache(160)
def glyph(s, size, face):
    ft = ImageFont.truetype(
        JP if face == "jp" else EN, size, index=0 if face == "jp" else face
    )
    bbox = ft.getbbox(s)
    canvas = Image.new("L", (bbox[2] - bbox[0] + 4, bbox[3] - bbox[1] + 4))
    ImageDraw.Draw(canvas).text((2 - bbox[0], 2 - bbox[1]), s, font=ft, fill=255)
    return np.array(canvas).astype(np.float32)[:, :, None] / 255


def text(im, s, x, y, size, face=1, white=True, center=False, opacity=1):
    mask = glyph(s, size, face)
    h, w = mask.shape[:2]
    x, y = round(x - w / 2 if center else x), round(y - h / 2)
    assert 0 <= x <= W - w and 0 <= y <= H - h, (s, x, y, w, h)
    roi = im[y : y + h, x : x + w]
    roi[:] = roi + (float(255 if white else 16) - roi) * (mask * opacity)


def logo(im, k, center_y=H // 2):
    h, w = WORDMARK.shape[:2]
    x, y = (W - w) // 2, center_y - (h + 1) // 2
    area = im[y : y + h, x : x + w]
    alpha = WORDMARK[:, :, 3:].astype(np.float32) * (k / 255)
    area[:] = np.rint(area * (1 - alpha) + WORDMARK[:, :, :3] * alpha)


def parse_srt():
    def seconds(stamp):
        hh, mm, ss = stamp.replace(",", ".").split(":")
        return 3600 * int(hh) + 60 * int(mm) + float(ss)

    end = 0
    for block in (ROOT / "OpenRoom-5min.ja.srt").read_text().strip().split("\n\n"):
        _, timing, s = block.splitlines()
        a, b = map(seconds, timing.split(" --> "))
        assert end <= a < b <= 300 and glyph(s, 50, "jp").shape[1] < W * 0.9
        end = b
        yield a, b, s


subtitles = list(parse_srt())


@lru_cache(2)
def qr_code(url):
    options = cv.QRCodeEncoder_Params()
    options.version = 4
    options.correction_level = cv.QRCodeEncoder_CORRECT_LEVEL_Q
    modules = cv.QRCodeEncoder_create(options).encode(url)
    # OpenCV supplies two blank modules. Keep four clear on all sides.
    padded = np.pad(modules, 2, constant_values=255)
    tile = cv.resize(padded, None, fx=9, fy=9, interpolation=cv.INTER_NEAREST)
    assert cv.QRCodeDetector().detectAndDecode(tile)[0] == url
    return cv.cvtColor(tile, cv.COLOR_GRAY2BGR)


def closing(t):
    im = solid()
    start, _, invitation = subtitles[-1]
    logo(im, 1, 196)
    text(
        im,
        invitation,
        960,
        365,
        54,
        "jp",
        center=True,
        opacity=ease(t, start, start + 0.25),
    )
    # Keep both codes stationary and at full contrast through the last frame.
    for x, label, url, font in [
        (696, "公式サイト", "https://deepdive.boats/", "jp"),
        (1224, "GitHub", "https://github.com/wandering-beans/OpenRoom", 1),
    ]:
        tile = qr_code(url)
        add(im, tile, x - tile.shape[1] // 2, 465)
        text(im, label, x, 908, 46, font, center=True)
    return im


# Keep only the current few high-resolution stills resident.
@lru_cache(8)
def img(key):
    file = key + ".jpg"
    path = MEDIA / file if (MEDIA / file).exists() else UI / file
    a = cv.imread(str(path))
    assert a is not None, path
    return a


@lru_cache(6)
def half(key):
    return cv.resize(img(key), None, fx=0.5, fy=0.5, interpolation=cv.INTER_AREA)


def shot(key, z=1, x=0.5, y=0.5, w=W, h=H):
    im = img(key)
    if max(w / im.shape[1], h / im.shape[0]) * z < 0.48:
        im = half(key)
    ih, iw = im.shape[:2]
    scale = max(w / iw, h / ih) * z
    tx = min(0, max(w - iw * scale, w * 0.5 - x * iw * scale))
    ty = min(0, max(h - ih * scale, h * 0.5 - y * ih * scale))
    return cv.warpAffine(
        im,
        np.array([[scale, 0, tx], [0, scale, ty]]),
        (w, h),
        flags=cv.INTER_LINEAR,
        borderMode=cv.BORDER_REPLICATE,
    )


def move(t, key, a, b, z1, z2, x=0.5, y=0.5, dx=0, dy=0):
    k = ease(t, a, b)
    return shot(key, z1 + (z2 - z1) * k, x + dx * k, y + dy * k)


def tint(im, s, x, y, size, color=(132, 164, 255), font=1):
    m = glyph(s, size, font)
    h, w = m.shape[:2]
    assert 0 <= x <= W - w and 0 <= y <= H - h, (s, x, y)
    patch = im[y : y + h, x : x + w]
    patch[:] = patch + (np.asarray(color, dtype="f") - patch) * m


def tag(im, s, x=78, y=72):
    w = glyph(s, 31, 1).shape[1] + 69
    im[y : y + 68, x : x + w] = dim(im[y : y + 68, x : x + w], 0.13)
    im[y + 17 : y + 51, x + 18 : x + 22] = (124, 153, 255)
    text(im, s, x + 38, y + 34, 31)
    return im


def wipe(a, b, p):
    cut = round(W * (1 - p))
    b[:, :cut] = a[:, :cut]
    if 3 < cut < W - 3:
        b[:, cut - 2 : cut + 2] = 250
    return b


def split_demo(a, b, p=0.5, labels=("Before", "After")):
    im = wipe(a, b, 1 - p)
    if p > 0.22:
        tag(im, labels[0])
    if p < 0.78:
        tag(im, labels[1], W - 147 - glyph(labels[1], 31, 1).shape[1])
    return im


def board(t, start, duration, photo, number, title, sub, x=0.5, y=0.56):
    k = ease(t, start, start + duration)
    im = solid(15)
    add(im, shot(photo, 1.13 - 0.105 * k, x, y, 1036, H), 884, 0)
    tint(im, number, 92, 237, 32)
    for i, row in enumerate(title.split("/")):
        text(
            im,
            row,
            88,
            394 + 123 * i + 25 * (1 - ease(t, start, start + 0.64)),
            108,
            1,
            opacity=ease(t, start, start + 0.48),
        )
    im[647:650, 94 : 94 + round(95 * ease(t, start, start + 0.8))] = (130, 161, 255)
    text(im, sub, 91, 725, 36, "jp", opacity=ease(t, start + 0.15, start + 0.75))
    return im


lines = [
    l.split("\t")
    for l in Path(__file__).with_name("dialogue.tsv").read_text().splitlines()
]
assert len(lines) == len(subtitles)


@lru_cache(6)
def volume(idx):
    a, sr = sf.read(ROOT / "voice" / f"{idx:02}.wav")
    size = sr // 60
    a = a[: len(a) // size * size].reshape(-1, size)
    return np.pad(np.clip(np.std(a, axis=1) * 5, 0, 1), (24, 24))


def assistant(t, idx, until, photo, x=0.5, y=0.5, z=1.07, open_at=None):
    # This is the film's representation of the voice client, separate from the app UI.
    start = float(lines[idx][0])
    begin = start - 0.4 if open_at is None else open_at
    k = ease(t, begin, begin + 0.53) * (1 - ease(t, until - 0.65, until))
    width = round(716 * k)
    im = shot(photo, z, x, y, W - width, H)
    canvas = solid(14)
    canvas[:, width:] = im
    if not width:
        return canvas
    panel = solid(14)
    panel[100:103, 78:632] = 55
    cv.circle(panel, (91, 160), 8, (164, 223, 106), -1, cv.LINE_AA)
    text(panel, "AI assistant", 117, 160, 34)
    text(panel, "MCP", 555, 160, 29, 10, opacity=0.76)
    a = volume(idx)
    base = int((t - start) * 60)
    for j in range(47):
        at = base + j - 23 + 24
        h = round(3 + 43 * (a[at] if 0 <= at < len(a) else 0))
        cv.line(
            panel,
            (83 + 12 * j, 316 - h),
            (83 + 12 * j, 316 + h),
            (119 + 2 * j, 146 + 2 * j, 255 - 2 * j),
            5,
            cv.LINE_AA,
        )
    words = lines[idx][1].split()
    active = int(1 + max(0, t - start) * len(words) / max(1, (len(a) - 48) / 60 - 0.32))
    rows = [""]
    for word in words:
        if glyph((rows[-1] + " " + word).strip(), 50, 1).shape[1] > 561:
            rows.append("")
        rows[-1] = (rows[-1] + " " + word).strip()
    for j, row in enumerate(rows):
        text(panel, row, 76, 454 + j * 68, 50, opacity=0.28)
        n = len(row.split())
        if active > 0:
            text(panel, " ".join(row.split()[:active]), 76, 454 + j * 68, 50)
        active -= n
    text(panel, "OpenRoom", 78, 827, 32)
    tint(panel, " /  MCP demo", 275, 808, 30)
    text(panel, "外部AIアプリとの連携デモ", 78, 882, 27, "jp", opacity=0.75)
    canvas[:, :width] = panel[:, 716 - width : 716]
    return canvas


def compare(t):
    k = ease(t, 22.7, 26.8) * (1 - ease(t, 38.9, 42.6))
    pan = ease(t, 30.5, 36)
    ui = img("compare").copy()
    for x, key in [(544, "base"), (1794, "pier")]:
        tile = shot(
            key,
            1 + 1.52 * k,
            0.5 + 0.063 * pan * k,
            0.5 + (0.127 if key == "base" else -0.086) * k + 0.035 * pan * k,
            1220,
            814,
        )
        add(ui, tile, x, 367)
    return cv.resize(ui[64:1480, 520:3038], (W, H), interpolation=cv.INTER_AREA)


def first(t):
    if t < 4.65:
        return dim(assistant(t, 0, 4.65, "grid", 0.50, 0.48, 1.02, 0), ease(t, 0, 0.4))
    if t < 7.65:
        return tag(
            move(t, "mcp", 4.65, 7.65, 1.44, 1.87, 0.5, 0.47, 0, -0.027),
            "OpenRoom   /   MCP",
        )
    if t < 10.9:
        return move(t, "rated", 7.65, 10.9, 1.02, 1.65, 0.5, 0.5, -0.08, -0.24)
    if t < 15.4:
        return move(t, "two", 10.9, 15.4, 1.93, 2.28, 0.342, 0.264, -0.032, 0)
    if t < 20.6:
        im = move(t, "compare", 15.4, 20.6, 1.01, 1.22, 0.5, 0.5, 0.078, -0.052)
        im[:153] = dim(im[:153], 0.12)
        im[-178:] = dim(im[-178:], 0.12)
        text(im, "OpenRoom   ×   MCP", 960, 83, 51, center=True)
        text(im, "写真管理もRAW現像も、無料で。", 960, 963, 44, "jp", center=True)
        return im
    if t < 43.95:
        return compare(t)
    if t < 46.2:
        return move(t, "compare", 44, 46.2, 1.22, 2.4, 0.578, 0.448, -0.195, 0)
    if t < 51.7:
        return move(t, "base", 46.2, 51.7, 1.32, 1.07, 0.462, 0.58, 0.038, -0.044)
    if t < 55.2:
        return move(t, "loupe", 51.7, 55.2, 1.17, 1, 0.515, 0.454)
    if t < 57.6:
        return shot("develop")
    if t < 65:
        return assistant(t, 9 if t < 61.57 else 10, 65, "base", 0.51, 0.548, 1.02, 57.6)
    if t < 69.4:
        return move(t, "light", 65, 69.4, 1.22, 1.7, 0.591, 0.5, 0.122, 0.085)
    if t < 73.6:
        return tag(move(t, "lift", 69.4, 73.6, 1, 1.052, 0.525, 0.57), "Preview   01")
    if t < 80.9:
        k = ease(t, 73.6, 76.8)
        return split_demo(
            shot("base", 1.12, 0.5, 0.57),
            shot("lift", 1.12, 0.5, 0.57),
            1 - 0.52 * k,
            ("Original", "Preview   01"),
        )
    if t < 88.6:
        k = ease(t, 81, 82.22)
        im = blend(shot("lift", 1.13, 0.5, 0.56), shot("before", 1.13, 0.5, 0.56), k)
        return tag(im, "Preview   02" if k > 0.5 else "Preview   01")
    if t < 94.9:
        return move(t, "adjusted", 88.6, 94.9, 1.36, 1.02, 0.61, 0.49, -0.11, -0.01)
    return move(t, "before", 94.9, 99.98, 1.12, 3.15, 0.50, 0.52, 0.052, 0.153)


def draw(t):
    im = first(t) if t < 100 else denoise(t) if t < 210 else finish(t)
    if t < 292:
        for a, b, s in subtitles:
            if a <= t < b:
                k = ease(t, a, a + 0.11) * (1 - ease(t, b - 0.14, b))
                w = glyph(s, 45, "jp").shape[1] + 80
                assert w < 1840, (s, w)
                strip = im[923:1018, 960 - w // 2 : 960 + (w + 1) // 2]
                strip[:] = dim(strip, 1 - 0.81 * k)
                text(im, s, 960, 970, 45, "jp", center=True, opacity=k)
                break
    return im


def encode(a, b):
    path = ROOT / f"part-{a}.mp4"
    cmd = [
        "ffmpeg",
        "-v",
        "error",
        "-y",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "bgr24",
        "-s",
        "1920x1080",
        "-r",
        str(FPS),
        "-i",
        "pipe:0",
        "-vf",
        "scale=out_color_matrix=bt709,format=yuv420p",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-crf",
        "14",
        "-threads",
        "5",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-colorspace",
        "bt709",
        str(path),
    ]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE) as proc:
        for n in range(a * FPS, b * FPS):
            if n % (10 * FPS) == 0:
                print(n / FPS, flush=True)
            frame = draw(n / FPS)
            assert frame.shape == (H, W, 3)
            proc.stdin.write(frame)
        proc.stdin.close()
        assert proc.wait() == 0


@lru_cache(3)
def sensor(name):
    return cv.imread(str(MEDIA / (name + ".png")))


def pixels(name, x, y, w=W, h=H):
    # The output pixel grid matches the original before/after PNG previews.
    raw = sensor(name)
    i, j = round(x - w / 2), round(y - h / 2)
    patch = raw[j : j + h, i : i + w]
    assert patch.shape[:2] == (h, w)
    return patch.copy()


def microscope(t, a, b, x, y, dx, dy, left, right, names):
    k = ease(t, a, b)
    im = solid(14)
    for i, (key, label) in enumerate(zip((left, right), names)):
        add(im, pixels(key, x + k * dx, y + k * dy, 929, 694), 23 + i * 945, 168)
        text(im, label, 73 + i * 945, 99, 43)
    tint(im, "100%    /    1 : 1", 1577, 83, 29)
    return im


def denoise(t):
    if t < 106.5:
        return assistant(
            t, 15 if t < 102.62 else 16, 106.5, "before", 0.564, 0.683, 2.96, 100
        )
    if t < 111.3:
        return board(
            t,
            106.5,
            4.8,
            "before",
            "02    /    RAW     •     ISO 1250",
            "AI/Denoise",
            "端末内でAIノイズ除去",
            0.504,
            0.60,
        )
    if t < 113.8:
        im = move(t, "denoise", 111.3, 113.8, 1.06, 1.67, 0.5, 0.5)
        text(im, "処理時間を短縮して表示", 960, 968, 36, "jp", center=True)
        return im
    if t < 119.9:
        return move(t, "d100", 113.8, 119.9, 1.02, 1.56, 0.5, 0.50, 0, 0.035)
    if t < 122.15:
        return shot("d100", 1.56, 0.5, 0.535)
    if t < 125.8:
        return shot("d0", 1.56, 0.5, 0.535)
    if t < 132.85:
        k = ease(t, 128, 130.42)
        im = wipe(pixels("before", 3230, 2800), pixels("full", 3230, 2800), k)
        return tag(im, "Original   /   1 : 1" if k < 0.5 else "AI Denoise   /   100%")
    if t < 139.4:
        return assistant(
            t, 20 if t < 136.35 else 21, 139.4, "full", 0.716, 0.685, 3.55, 132.85
        )
    if t < 142.2:
        return move(t, "strength", 139.4, 142.2, 1.32, 1.70, 0.5, 0.5, -0.011, 0)
    if t < 147.9:
        return move(t, "d55", 142.2, 147.9, 1.1, 1.48, 0.5, 0.49, 0.0, 0.02)
    if t < 158.95:
        return microscope(
            t,
            149.5,
            157.8,
            3820,
            2674,
            740,
            143,
            "before",
            "after",
            ("Original", "AI Denoise    55%"),
        )
    if t < 169:
        k = ease(t, 159.1, 162.7)
        x = 4540 + 390 * k
        y = 3005 + 245 * k
        p = 1 - 0.5 * ease(t, 161.4, 163.4) - 0.5 * ease(t, 166.7, 168.9)
        return split_demo(
            pixels("before", x, y),
            pixels("after", x, y),
            p,
            ("Original", "AI Denoise   55%"),
        )
    if t < 173.2:
        return move(t, "d55", 169, 173.2, 1.52, 1.26, 0.5, 0.504, 0.051, 0.047)
    if t < 179.96:
        return board(
            t,
            173.2,
            6.8,
            "after",
            "SAVE    /    NEW FILE",
            "16-bit/DNG",
            "元のRAWを残して別名で保存",
            0.473,
            0.64,
        )
    if t < 190.5:
        im = move(t, "pair", 180, 188.4, 1, 1.19, 0.5, 0.50, 0.074, -0.06)
        if t > 182.5:
            im[:153] = dim(im[:153], 0.11)
            text(im, "Original RAW", 512, 77, 43, center=True)
            text(im, "Denoised DNG", 1444, 77, 43, center=True)
        return im
    if t < 195.3:
        return move(t, "after", 190.5, 195.3, 1.83, 1.015, 0.523, 0.638, -0.023, -0.111)
    if t < 205.5:
        k = ease(t, 195.3, 205.5)
        cut = 1 - 0.5 * ease(t, 195.8, 198.3) - 0.5 * ease(t, 201.75, 204.6)
        return split_demo(
            shot("before", 1.015 + 0.05 * k, 0.5, 0.527),
            shot("after", 1.015 + 0.05 * k, 0.5, 0.527),
            cut,
            ("Original", "AI Denoise   55%"),
        )
    return move(t, "after", 205.5, 210, 1.065, 1.015, 0.50, 0.527)


LOOKS = [
    "TRI-X 400",
    "PRO 400H",
    "PORTRA 400",
    "PROVIA 100F",
    "Velvia 50",
    "ULTRAMAX 400",
    "GOLD 200",
]


def contact(t):
    im = solid(13)
    text(im, "7 Film Looks", 956, 127, 87, center=True)
    for i, name in enumerate(LOOKS):
        k = ease(t, 214.1 + i * 0.53, 214.88 + i * 0.53)
        if k <= 0:
            continue
        x = 25 + 268 * i
        tile = shot(
            "film" + str(i), 1.16 - 0.15 * ease(t, 214, 224), 0.476, 0.574, 260, 554
        )
        add(im, tile, x, round(230 + (1 - k) * 223), k)
        text(im, name, x + 130, 836, 24, 1, center=True, opacity=k)
    return im


def grain(t):
    k = ease(t, 246.2, 249.3)
    zoom = 1.89 + 0.19 * ease(t, 245, 254)
    a, b = [shot(n, zoom, 0.51, 0.647, 1130, H) for n in ("film6", "final")]
    im = solid(14)
    add(im, blend(a, b, k), 790, 0)
    tint(im, "KODAK GOLD 200", 96, 190, 34)
    text(im, "Film grain", 91, 336, 85)
    val = round(35 * (1 - k))
    text(im, f"{val}%", 86, 548, 163)
    im[718:722, 103:654] = 91
    r = round(551 * val / 100)
    im[718:722, 103 : 103 + r] = (122, 175, 255)
    cv.circle(im, (103 + r, 720), 14, (247, 247, 247), -1, cv.LINE_AA)
    text(im, "粒子", 94, 790, 33, "jp")
    return im


def finish(t):
    if t < 213.9:
        return assistant(t, 28, 213.9, "after", 0.516, 0.572, 1.06, 210)
    if t < 223.2:
        return contact(t)
    if t < 226.4:
        return move(t, "bw", 223.2, 226.4, 1, 1.46, 0.50, 0.50, -0.10, -0.034)
    if t < 233.4:
        return tag(
            move(t, "film0", 226.4, 233.4, 1.21, 1.02, 0.47, 0.581, 0.03, -0.05),
            "Kodak   /   TRI-X 400",
        )
    if t < 237.1:
        return move(t, "gold", 233.4, 237.1, 1.28, 1.07, 0.416, 0.464, 0.03, 0.02)
    if t < 241.9:
        k = ease(t, 237.1, 239.13)
        return tag(
            wipe(shot("film0", 1.075, 0.5, 0.554), shot("film6", 1.075, 0.5, 0.554), k),
            "Kodak   /   GOLD 200",
        )
    if t < 245.6:
        return assistant(t, 32, 245.6, "film6", 0.495, 0.56, 1.22, 241.9)
    if t < 252.9:
        return grain(t)
    if t < 256.7:
        return move(t, "grain0", 252.9, 256.7, 1.41, 1.07, 0.391, 0.452, 0.061, 0.038)
    if t < 259.96:
        return move(t, "final", 256.7, 260, 1.07, 1.01, 0.50, 0.56)
    if t < 266.8:
        return assistant(
            t, 34 if t < 263.5 else 35, 266.8, "selection", 0.36, 0.276, 1.73, 260
        )
    if t < 273.7:
        k = ease(t, 267.7, 270.5)
        im = solid(15)
        text(im, "Sync Settings", 960, 141, 75, center=True)
        for i, (left, right) in enumerate(
            [("pier", "pierfinish"), ("rocks", "rocksfinish"), ("after", "final")]
        ):
            tile = blend(
                shot(left, 1.07, 0.5, 0.57, 600, 510),
                shot(right, 1.07, 0.5, 0.57, 600, 510),
                ease(t, 267.2 + i * 0.72, 268.36 + i * 0.72),
            )
            add(im, tile, 48 + 612 * i, 258)
        text(im, "GOLD 200     /     Grain   0%", 960, 857, 43, center=True, opacity=k)
        return im
    if t < 278.6:
        return move(t, "export", 273.7, 278.6, 1.11, 1.54, 0.5, 0.5, 0.077, -0.052)
    if t < 281.65:
        return move(t, "rocksfinish", 278.6, 281.65, 1.07, 1, 0.5, 0.55)
    if t < 284.85:
        return move(t, "pierfinish", 281.65, 284.85, 1.04, 1.11, 0.5, 0.435)
    if t < 292:
        return dim(
            move(t, "final", 284.85, 291.8, 1.14, 1, 0.492, 0.55),
            1 - ease(t, 291.21, 292),
        )
    im = closing(t)
    text(
        im,
        "RAW edits   /   mino · ilia3101 · 7osema     —     PIXLS.US     /     CC BY-SA 4.0",
        960,
        1020,
        26,
        10,
        center=True,
        opacity=0.68,
    )
    return im


PARTS = [(0, 100), (100, 210), (210, 300)]


def join():
    listing = ROOT / "parts.txt"
    listing.write_text("".join(f"file 'part-{a}.mp4'\n" for a, b in PARTS))
    dest = ROOT / "OpenRoom-5min.mp4"
    temp = dest.with_suffix(".part.mp4")
    subprocess.run(
        [
            "ffmpeg",
            "-loglevel",
            "error",
            "-y",
            "-f",
            "concat",
            "-safe",
            "0",
            "-i",
            str(listing),
            "-i",
            str(ROOT / "mix.wav"),
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-af",
            "volume=3dB,aresample=192000,alimiter=limit=0.68:level=false:latency=1,aresample=48000",
            "-c:a",
            "aac",
            "-b:a",
            "320k",
            "-metadata:s:a:0",
            "language=eng",
            "-metadata",
            "title=OpenRoom  /  Tidal Light",
            "-metadata",
            "comment=Developed RAW photographs, cropped and edited, CC BY-SA 4.0 https://creativecommons.org/licenses/by-sa/4.0/ — mino https://discuss.pixls.us/t/60101 · ilia3101 https://discuss.pixls.us/t/31994 · 7osema https://discuss.pixls.us/t/31909",
            "-movflags",
            "+faststart",
            str(temp),
        ],
        check=True,
    )
    temp.replace(dest)


if __name__ == "__main__":
    arg = sys.argv[1] if len(sys.argv) > 1 else "all"
    assert arg in ("all", "join", "0", "100", "210")
    for a, b in PARTS:
        if arg in ("all", str(a)):
            encode(a, b)
    if arg in ("all", "join"):
        join()
