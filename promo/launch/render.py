"""OpenRoom / In a New Light. 24 fps, twelve frames per beat."""

import glob
import subprocess
import sys
from functools import lru_cache
from pathlib import Path

import cv2 as cv
import numpy as np
from PIL import Image, ImageDraw, ImageFont

ROOT = Path("dist/openroom-launch")
ART = ROOT / "art"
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
    for block in (ROOT / "OpenRoom-Launch.ja.srt").read_text().strip().split("\n\n"):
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
    if (ART / file).exists():
        path = ART / file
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


def draw(t):
    im = (
        launch(t)
        if t < 40
        else mcp(t)
        if t < 120
        else denoise(t)
        if t < 210
        else finish(t)
    )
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
    return cv.imread(
        str((ART if name.startswith(("snow", "cafe")) else MEDIA) / (name + ".png"))
    )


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


LOOKS = [
    "TRI-X 400",
    "PRO 400H",
    "PORTRA 400",
    "PROVIA 100F",
    "Velvia 50",
    "ULTRAMAX 400",
    "GOLD 200",
]


PARTS = [(0, 40), (40, 120), (120, 210), (210, 300)]


def join():
    listing = ROOT / "parts.txt"
    listing.write_text("".join(f"file 'part-{a}.mp4'\n" for a, b in PARTS))
    dest = ROOT / "OpenRoom-Launch.mp4"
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
            str(ROOT / "sound.m4a"),
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-c:v",
            "copy",
            "-c:a",
            "copy",
            "-metadata:s:a:0",
            "language=eng",
            "-metadata",
            "title=OpenRoom  /  In a New Light",
            "-metadata",
            "comment=Developed RAW photographs, cropped and edited, CC BY-SA 4.0 https://creativecommons.org/licenses/by-sa/4.0/ — mino https://discuss.pixls.us/t/60101 · ilia3101 https://discuss.pixls.us/t/31994 · 7osema https://discuss.pixls.us/t/31909 · Ogven https://discuss.pixls.us/t/50923 https://discuss.pixls.us/t/55415 · Antoine https://discuss.pixls.us/t/16715 · AdamFromCanada https://discuss.pixls.us/t/60942 · semperit https://discuss.pixls.us/t/40095",
            "-movflags",
            "+faststart",
            str(temp),
        ],
        check=True,
    )
    temp.replace(dest)


def headline(im, s, w=1600, y=505):
    size = int(170 * w / glyph(s, 170, 1).shape[1])
    text(im, s, 960, y, size, 1, center=True)
    return im


def title(t, start, photo, label, number, sub, x=0.5, y=0.5):
    # Broad masks wipe off the image, leaving the type locked to the beat.
    dt = t - start
    v = ease(dt, 0, 0.6)
    base = move(t, photo, start, start + 4, 1.25, 1.03, x, y)
    im = dim(base, 0.36)
    tint(im, number, 88, 96, 35, (154, 196, 255))
    im[143:146, 89 : 89 + round(v * 1740)] = 210
    text(im, sub, 1836 - glyph(sub, 34, 1).shape[1], 109, 34)
    headline(im, label, 1650, 509 + round((1 - v) * 60))
    im[round(v * 815) : 815] = (
        dim(base[round(v * 815) : 815], 0.36) if v < 0.995 else im[round(v * 815) : 815]
    )
    return im


def triptych(t, start, photos, animated=True):
    im = solid(8)
    for i, key in enumerate(photos):
        k = ease(t, start + 0.12 * i, start + 0.12 * i + 0.52) if animated else 1
        if k == 0:
            continue
        tile = shot(key, 1.15 - 0.12 * ramp(t, start, start + 4), 0.5, 0.55, 634, H)
        add(im, tile, 643 * i, round((1 - k) * H))
    return im


def gallery(t, start, duration):
    keys = [
        "city",
        "road",
        "cafe1",
        "snow1",
        "peak",
        "pierfinish",
        "rocksfinish",
        "final",
        "look0",
    ]
    im = solid(10)
    for i, key in enumerate(keys):
        k = ease(t - start, i * 0.055, i * 0.055 + 0.42)
        if k > 0:
            add(
                im,
                shot(
                    key,
                    1.1 - 0.09 * ramp(t, start, start + duration),
                    0.5,
                    0.55,
                    632,
                    352,
                ),
                4 + 640 * (i % 3),
                4 + 360 * (i // 3) + round(40 * (1 - k)),
                k,
            )
    return im


def launch(t):
    if t < 1.5:
        return dim(
            move(t, "city", 0, 1.5, 1.02, 1.25, 0.54, 0.6),
            0.42 + 0.58 * ease(t, 0, 0.46),
        )
    if t < 2.25:
        return move(t, "cafe0", 1.5, 2.25, 1, 1.15, 0.45, 0.42)
    if t < 4.5:
        a = pixels("cafe0", 1440, 844)
        b = pixels("cafe1", 1440, 844)
        return wipe(a, b, ease(t, 2.8, 3.55))
    if t < 5.5:
        return move(t, "cafe1", 4.5, 5.5, 1.15, 1, 0.46, 0.46)
    if t < 8:
        return shot("look" + str([0, 4, 1, 2, 6][int(2 * (t - 5.5))]), 1.05, 0.5, 0.46)
    if t < 10:
        return triptych(t, 8, ["road", "peak", "city"])
    if t < 12:
        k = int((t - 10) * 2)
        return triptych(
            t,
            10,
            [
                pair[int(i < k)]
                for i, pair in enumerate(
                    [
                        ("pier", "pierfinish"),
                        ("rocks", "rocksfinish"),
                        ("base", "final"),
                    ]
                )
            ],
            False,
        )
    if t < 14:
        return gallery(t, 12, 2)
    if t < 18:
        im = solid(2)
        logo(im, ease(t, 14, 14.46), 540)
        return im
    if t < 20:
        return move(t, "peak", 18, 20, 1.1, 1.02, 0.5, 0.52)
    if t < 23.5:
        im = dim(move(t, "peak", 20, 23.5, 1.02, 1.07, 0.5, 0.52), 0.39)
        text(im, "FREE", 960, 362, 283, 1, center=True)
        if t >= 20.65:
            text(
                im,
                "OPEN SOURCE",
                960,
                631,
                178,
                1,
                center=True,
                opacity=ease(t, 20.65, 20.96),
            )
        return im
    if t < 26:
        return move(t, "grid", 23.5, 26, 1.08, 1, 0.5, 0.45)
    if t < 28:
        return move(t, "grid", 26, 28, 1, 2.25, 0.5, 0.5, -0.079, 0.002)
    if t < 29.5:
        return shot("loupe")
    if t < 32:
        return move(t, "base", 29.5, 32, 1.03, 1.12, 0.5, 0.55)
    if t < 34:
        return move(t, "develop", 32, 34, 1.15, 1)
    if t < 36:
        return move(t, "adjusted", 34, 36, 1.22, 1.69, 0.63, 0.4, 0.115, -0.08)
    if t < 38:
        return wipe(shot("base"), shot("before"), ease(t, 36, 37.23))
    if t < 39:
        return shot("final")
    return shot("road", 1.17, 0.5, 0.55)


def link(t):
    im = dim(move(t, "road", 44, 51, 1.3, 1.05, 0.49, 0.52), 0.26)
    k = ease(t, 44, 44.6)
    text(im, "AI app", 320, 520, 96, center=True, opacity=k)
    text(im, "OpenRoom", 1556, 520, 90, center=True, opacity=ease(t, 44.75, 45.5))
    for x1, x2, off in [(534, 821, 0), (1099, 1250, 0.5)]:
        im[521:523, x1 : x1 + round((x2 - x1) * ease(t, 44.25 + off, 45 + off))] = 185
    if t > 44.55:
        text(im, "MCP", 960, 520, 85, center=True, opacity=ease(t, 44.55, 45.06))
    if t > 45.6:
        for x1, x2 in [(534, 821), (1099, 1250)]:
            p = (t - 45.6) % 2
            cv.circle(
                im,
                (round(x1 + (x2 - x1) * (1 - abs(p - 1))), 521),
                10,
                (151, 196, 255),
                -1,
                cv.LINE_AA,
            )
        for i, s in enumerate(["SEARCH", "PREVIEW", "APPLY"]):
            if t > 46 + i * 1.25:
                text(
                    im,
                    s,
                    [320, 960, 1556][i],
                    691,
                    36,
                    center=True,
                    opacity=ease(t, 46 + i * 1.25, 46.4 + i * 1.25),
                )
    return im


def ribbon(t, a, b, one, two, labels, z1=1, z2=1.2, y=0.52):
    im = solid(10)
    k = ease(t, a, b)
    for i, name in enumerate((one, two)):
        tile = shot(name, z1 + (z2 - z1) * k, 0.5, y, 945, 748)
        add(im, tile, 10 + i * 955, 149)
        text(im, labels[i], 478 + i * 955, 79, 41, center=True)
    return im


def mcp(t):
    if t < 44:
        return title(
            t, 40, "road", "AI  ×  MCP", "01    /    OPENROOM", "AI INTEGRATION"
        )
    if t < 50.5:
        return link(t)
    if t < 52:
        return move(t, "grid", 50.5, 52, 1.21, 1)
    if t < 55.4:
        return move(
            t, "off" if t < 54 else "mcp", 52, 55.4, 1.25, 2.45, 0.5, 0.5, 0.065, -0.061
        )
    if t < 59.5:
        return move(t, "mcp", 55.4, 59.5, 2.45, 2.21, 0.565, 0.439, -0.028, 0.132)
    if t < 62:
        im = dim(move(t, "pierfinish", 59.5, 62, 1.18, 1, 0.56, 0.53), 0.46)
        text(im, "MCP   /   DEMO", 960, 498, 145, center=True)
        text(im, "外部AIアプリとの連携例", 960, 688, 47, "jp", center=True)
        return im
    if t < 64:
        return shot("grid")
    if t < 66:
        return tag(
            move(t, "grid", 64, 66, 1, 1.56, 0.5, 0.5, 0.065, -0.038),
            "MCP    /    search_photos",
        )
    if t < 68:
        return tag(
            move(t, "rated", 66, 68, 1.13, 1.76, 0.5, 0.5, -0.092, -0.22), "4 stars"
        )
    if t < 70:
        return move(t, "two", 68, 70, 1.76, 2.05, 0.408, 0.28, -0.075, 0)
    if t < 72:
        return shot("compare")
    if t < 74:
        return tag(
            move(t, "compare", 72, 74, 1, 1.14, 0.5, 0.5, 0, -0.055),
            "MCP    /    compare_action",
        )
    if t < 78:
        return ribbon(
            t,
            74,
            77.6,
            "base",
            "pier",
            ("01    /    RAW", "02    /    RAW"),
            1,
            1.8,
            0.57,
        )
    if t < 80.5:
        return move(t, "pier", 78, 80.5, 1.55, 1.81, 0.58, 0.55, -0.032, 0.09)
    if t < 82.5:
        return move(t, "base", 80.5, 82.5, 1.72, 1.22, 0.51, 0.635, 0.0, -0.09)
    if t < 84:
        return shot("loupe")
    if t < 86:
        return move(t, "develop", 84, 86, 1, 1.24, 0.5, 0.5, 0.065, 0.0)
    if t < 89:
        return tag(
            move(t, "base", 86, 89, 1.01, 1.08, 0.5, 0.544), "MCP    /    preview_photo"
        )
    if t < 92:
        return tag(
            move(t, "light", 89, 92, 1.1, 1.89, 0.5, 0.5, 0.222, -0.14),
            "Preview    /    +1.15 EV",
        )
    if t < 96:
        im = wipe(shot("base"), shot("lift"), ease(t, 92, 93.3))
        return tag(im, "01    /    Exposure   +1.15")
    if t < 99:
        return move(t, "adjusted", 96, 99, 1.66, 1.95, 0.731, 0.332, 0.032, 0.099)
    if t < 102:
        return tag(
            blend(shot("lift"), shot("before"), ease(t, 99, 100.3)),
            "02    /    Shadows   +52      Highlights   -48",
        )
    if t < 106:
        return ribbon(
            t,
            102,
            106,
            "lift",
            "before",
            ("01    /    Exposure", "02    /    Shadows  +  Highlights"),
            1,
            1.10,
            0.54,
        )
    if t < 109:
        return tag(
            move(t, "before", 106, 109, 1.12, 1, 0.47, 0.54),
            "MCP    /    update_develop_settings",
        )
    if t < 112:
        return move(t, "adjusted", 109, 112, 1, 1.53, 0.5, 0.5, 0.15, -0.082)
    if t < 115.5:
        return move(t, "adjusted", 112, 115.5, 2.32, 2.36, 0.821, 0.267, 0, 0.144)
    if t < 118:
        return split_demo(
            shot("base"),
            shot("before"),
            0.55 - 0.55 * ease(t, 116, 118),
            ("Original", "Edited"),
        )
    if t < 119:
        return shot("city")
    return shot("road", 1.32, 0.52, 0.39)


def denoise(t):
    if t < 124:
        return title(t, 120, "cafe1", "AI DENOISE", "02    /    OPENROOM", "ON DEVICE")
    if t < 126:
        return tag(
            move(t, "cafe0", 124, 126, 1, 1.07, 0.47, 0.445), "RAW    /    ISO 3200"
        )
    if t < 128:
        return move(t, "night-loupe", 126, 128, 1.08, 1)
    if t < 130:
        return move(t, "night-develop", 128, 130, 1, 1.32, 0.5, 0.5, -0.028, -0.052)
    if t < 133:
        return tag(pixels("cafe0", 1410, 849), "Original    /    1 : 1")
    if t < 135:
        return move(
            t, "night-detail", 133, 135, 1.55, 1.17, 0.691, 0.591, -0.113, -0.057
        )
    if t < 138:
        im = move(t, "night-denoise", 135, 138, 1.09, 1.79, 0.5, 0.5)
        text(im, "処理時間を短縮して表示", 960, 833, 33, "jp", center=True)
        return im
    if t < 141:
        return move(t, "night-d0", 138, 141, 1, 1.56, 0.5, 0.5, 0.0, -0.02)
    if t < 151:
        k = ease(t, 145.55, 146.73)
        im = wipe(pixels("cafe0", 1420, 829), pixels("cafe1", 1420, 829), k)
        tag(im, "Original    /    1 : 1" if k < 0.5 else "AI Denoise    /    1 : 1")
        return im
    if t < 159.5:
        return microscope(
            t,
            151,
            155.6,
            1210,
            765,
            436,
            119,
            "cafe0",
            "cafe1",
            ("Original", "AI Denoise"),
        )
    if t < 162:
        return move(t, "cafe1", 159.5, 162, 1.56, 1, 0.434, 0.452, 0.066, 0.02)
    if t < 165:
        return tag(
            move(t, "snow0", 162, 165, 1, 1.62, 0.5, 0.5, -0.058, -0.185),
            "RAW    /    ISO 3200",
        )
    if t < 169:
        k = ease(t, 165.62, 167.75)
        return split_demo(
            pixels("snow0", 1660, 689),
            pixels("snow1", 1660, 689),
            1 - k,
            ("Original", "AI Denoise"),
        )
    if t < 173:
        return microscope(
            t,
            169,
            172,
            1540,
            455,
            396,
            360,
            "snow0",
            "snow1",
            ("Original", "AI Denoise"),
        )
    if t < 174:
        return shot("snow1", 1, 0.5, 0.407)
    if t < 177.5:
        return tag(
            move(t, "before", 174, 177.5, 1, 1.49, 0.5, 0.5, 0.06, 0.1),
            "RAW    /    ISO 1250",
        )
    if t < 179.5:
        return move(t, "denoise", 177.5, 179.5, 1.18, 1.79)
    if t < 181:
        return shot("d100", 1.43, 0.5, 0.465)
    if t < 184.5:
        return split_demo(
            pixels("before", 3230, 2800),
            pixels("full", 3230, 2800),
            1 - ease(t, 181.4, 182.65),
            ("Original", "Strength    100%"),
        )
    if t < 186:
        return move(t, "strength", 184.5, 186, 1.34, 1.79, 0.5, 0.5, 0, 0)
    if t < 188:
        return move(t, "d55", 186, 188, 1.18, 1.46, 0.5, 0.51, 0.012, 0)
    if t < 192:
        return split_demo(
            pixels("full", 3840, 2680),
            pixels("after", 3840, 2680),
            1 - ease(t, 188.33, 189.75),
            ("Strength    100%", "Strength    55%"),
        )
    if t < 198:
        return microscope(
            t,
            192,
            195.7,
            4020,
            2820,
            541,
            175,
            "full",
            "after",
            ("Strength    100%", "Strength    55%"),
        )
    if t < 201:
        return move(t, "d55", 198, 201, 1.14, 1.84, 0.5, 0.52, 0.175, 0.206)
    if t < 203.5:
        return title(t, 201, "after", "16-BIT DNG", "OUTPUT    /    01", "NEW FILE")
    if t < 207:
        im = move(t, "pair", 203.5, 207, 1, 1.2, 0.5, 0.5, 0, -0.058)
        im[:155] = dim(im[:155], 0.19)
        text(im, "Original RAW", 505, 82, 44, center=True)
        text(im, "Denoised DNG", 1440, 82, 44, center=True)
        return im
    if t < 208:
        return shot("snow1")
    if t < 209:
        return shot("cafe1", 1.09, 0.5, 0.48)
    return shot("after", 1.02, 0.5, 0.54)


def finish(t):
    if t < 214:
        return title(
            t, 210, "look6", "7 FILM LOOKS", "03    /    OPENROOM", "COLOR   +   GRAIN"
        )
    if t < 217:
        return move(t, "gold", 214, 217, 1.16, 2.21, 0.5, 0.5, -0.322, 0.135)
    if t < 224:
        i = int(t - 217)
        im = shot("look" + str(i), 1.06, 0.5, 0.442)
        return tag(im, f"0{i + 1}     /     " + LOOKS[i])
    if t < 226:
        return move(t, "bw", 224, 226, 1.28, 1, 0.41, 0.51, 0.09, 0)
    if t < 228:
        return move(t, "film0", 226, 228, 1.22, 1.04, 0.464, 0.53, 0.03, 0)
    if t < 230:
        return tag(move(t, "look0", 228, 230, 1.14, 1.05, 0.5, 0.45), "TRI-X 400")
    if t < 232:
        return wipe(
            shot("look0", 1.05, 0.5, 0.45),
            shot("look6", 1.05, 0.5, 0.45),
            ease(t, 230, 231.18),
        )
    if t < 234:
        return tag(move(t, "look6", 232, 234, 1.05, 1.16, 0.5, 0.45), "GOLD 200")
    if t < 236:
        return tag(move(t, "film6", 234, 236, 1, 1.06, 0.5, 0.557), "GOLD 200")
    if t < 239:
        return move(t, "gold", 236, 239, 1.14, 2.34, 0.5, 0.5, -0.325, 0.193)
    if t < 241:
        return shot("grain0", 2.34, 0.175, 0.693)
    if t < 246:
        x, y = 0.49, 0.4
        return split_demo(
            shot("film6", 2, x, y),
            shot("final", 2, x, y),
            1 - 0.5 * ease(t, 241.2, 242.14) - 0.5 * ease(t, 244.85, 245.95),
            ("Grain    35%", "Grain    0%"),
        )
    if t < 248:
        return move(t, "grain0", 246, 248, 1.24, 1)
    if t < 251:
        return move(t, "final", 248, 251, 1.12, 1, 0.525, 0.56)
    if t < 253:
        return shot("rocks")
    if t < 255:
        return shot("pier")
    if t < 258:
        return move(t, "selection", 255, 258, 1, 1.95, 0.5, 0.5, -0.1, -0.237)
    if t < 260:
        return shot("unsynced")
    if t < 264.5:
        im = solid(11)
        text(im, "GOLD 200    /    Grain    0%", 960, 98, 50, center=True)
        for i, (raw, processed) in enumerate(
            [("pier", "pierfinish"), ("rocks", "rocksfinish"), ("after", "final")]
        ):
            k = ease(t, 260 + i, 260.64 + i)
            a, b = [shot(n, 1.04, 0.5, 0.55, 618, 728) for n in (raw, processed)]
            add(im, wipe(a, b, k), 17 + 634 * i, 162)
        return im
    if t < 267:
        return move(t, "survey", 264.5, 267, 1.07, 1)
    if t < 270:
        return move(t, "export", 267, 270, 1.15, 1.91, 0.5, 0.5, 0.152, -0.189)
    if t < 272:
        return move(t, "export", 270, 272, 1.91, 1.29, 0.652, 0.311, -0.145, 0.171)
    if t < 276:
        im = dim(move(t, "city", 272, 276, 1.09, 1, 0.52, 0.548), 0.32)
        for i, s in enumerate(["JPEG", "PNG", "TIFF"]):
            text(
                im,
                s,
                365 + 594 * i,
                534,
                138,
                center=True,
                opacity=ease(t, 272 + 0.44 * i, 272.29 + 0.44 * i),
            )
        return im
    if t < 278:
        return move(t, "rocksfinish", 276, 278, 1.06, 1, 0.49, 0.51)
    if t < 280:
        return move(t, "pierfinish", 278, 280, 1, 1.12, 0.57, 0.545)
    if t < 281:
        return shot("final")
    if t < 283:
        return move(t, "peak", 281, 283, 1.11, 1, 0.5, 0.52)
    if t < 284:
        return shot("snow1")
    if t < 285:
        return shot("look0")
    if t < 287:
        return move(t, "cafe1", 285, 287, 1.12, 1, 0.5, 0.47)
    if t < 292:
        im = dim(
            move(t, "city", 287, 292, 1.22, 1, 0.535, 0.55),
            0.72 * (1 - ease(t, 291.28, 292)),
        )
        text(
            im,
            "FREE   /   OPEN SOURCE",
            960,
            254,
            94,
            center=True,
            opacity=ease(t, 287, 287.45) * (1 - ease(t, 290.7, 291.5)),
        )
        return im
    im = closing(t)
    text(
        im,
        "RAW edits    /    PIXLS.US    ·    CC BY-SA 4.0",
        960,
        983,
        25,
        center=True,
        opacity=0.72,
    )
    text(
        im,
        "Ogven   ·   semperit   ·   AdamFromCanada   ·   Antoine   ·   mino   ·   ilia3101   ·   7osema",
        960,
        1022,
        26,
        center=True,
        opacity=0.72,
    )
    return im


if __name__ == "__main__":
    arg = sys.argv[1] if len(sys.argv) > 1 else "all"
    assert arg in ("all", "join", "0", "40", "120", "210")
    for a, b in PARTS:
        if arg in ("all", str(a)):
            encode(a, b)
    if arg in ("all", "join"):
        join()
