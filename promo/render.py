"""Render the 60 second OpenRoom film. All edit points are in seconds."""

import glob
import subprocess
from functools import lru_cache
from pathlib import Path

import cv2 as cv
import numpy as np
from PIL import Image, ImageDraw, ImageFont

ROOT = Path("dist/openroom-pv")
MEDIA, UI = ROOT / "media", ROOT / "frames"
WORDMARK = cv.imread(
    "desktop/ui/public/branding/openroom-wordmark.png", cv.IMREAD_UNCHANGED
)
assert WORDMARK is not None and WORDMARK.shape[2] == 4
W, H, FPS = 1920, 1080, 30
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


@lru_cache(60)
def asset(name):
    path = next(
        (
            p
            for p in (
                MEDIA / name,
                UI / name,
                MEDIA / (name + ".jpg"),
                UI / (name + ".jpg"),
            )
            if p.is_file()
        ),
        None,
    )
    if path is None:
        raise FileNotFoundError(name)
    im = cv.imread(str(path))
    assert im is not None, path
    return im


class Footage:
    def __init__(self, name):
        self.cap = cv.VideoCapture(str(MEDIA / (name + ".mp4")))
        self.i = -1

    def read(self, i):
        i = int(i)
        if self.i != i:
            if i != self.i + 1:
                self.cap.set(cv.CAP_PROP_POS_FRAMES, i)
            ok, self.img = self.cap.read()
            assert ok, i
            self.i = i
        return self.img


intro = Footage("intro")


def camera(im, z=1, x=0.5, y=0.5, w=W, h=H):
    if isinstance(im, str):
        im = asset(im)
    ih, iw = im.shape[:2]
    scale = max(w / iw, h / ih) * z
    # Prefilter large stills before moving a small viewport across them.
    while scale < 0.60:
        im = cv.resize(im, None, fx=0.5, fy=0.5, interpolation=cv.INTER_AREA)
        ih, iw = im.shape[:2]
        scale *= 2
    tx = np.clip(w * 0.5 - iw * scale * x, w - iw * scale, 0)
    ty = np.clip(h * 0.5 - ih * scale * y, h - ih * scale, 0)
    return cv.warpAffine(
        im,
        np.array([[scale, 0, tx], [0, scale, ty]]),
        (w, h),
        flags=cv.INTER_CUBIC if scale > 1 else cv.INTER_LINEAR,
        borderMode=cv.BORDER_REPLICATE,
    )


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


def title(im, s, x, y, size, t, white=True, center=False):
    k = ease(t, 0, 0.44)
    text(im, s, x, y + (1 - k) * 32, size, 1, white, center, k)


def logo(im, k, center_y=H // 2):
    h, w = WORDMARK.shape[:2]
    x, y = (W - w) // 2, center_y - (h + 1) // 2
    area = im[y : y + h, x : x + w]
    alpha = WORDMARK[:, :, 3:].astype(np.float32) * (k / 255)
    area[:] = np.rint(area * (1 - alpha) + WORDMARK[:, :, :3] * alpha)


def split(right, s, t, edge=730):
    # The white title panel and the captured controls share a hard vertical edge.
    frame = solid(247)
    add(frame, right, edge, 0)
    for i, line in enumerate(s.split("/")):
        title(
            frame,
            line,
            105,
            510 + (i - (s.count("/") / 2)) * 111,
            104,
            t - i * 0.07,
            False,
        )
    return frame


def parse_srt():
    def seconds(stamp):
        hh, mm, ss = stamp.replace(",", ".").split(":")
        return 3600 * int(hh) + 60 * int(mm) + float(ss)

    end = 0
    for block in (
        Path(__file__).with_name("OpenRoom.ja.srt").read_text().strip().split("\n\n")
    ):
        _, timing, s = block.splitlines()
        a, b = map(seconds, timing.split(" --> "))
        assert end <= a < b <= 60 and glyph(s, 50, "jp").shape[1] < W * 0.9
        end = b
        yield a, b, s


subtitles = list(parse_srt())
shade = np.tile(
    np.interp(np.arange(242), [0, 92, 163, 241], [1, 0.64, 0.27, 0.22]).astype(
        np.float32
    )[:, None, None],
    (1, W, 3),
)


def subtitle(im, t):
    for a, b, s in subtitles:
        if a <= t <= b and s != "OpenRoom" and a < 56:
            k = min(ramp(t, a, a + 0.083), ramp(t, b, b - 0.1))
            im[-242:] = im[-242:] * (1 - k + shade * k)
            text(im, s, 961, 979, 50, "jp", False, center=True, opacity=0.72 * k)
            text(im, s, 960, 976, 50, "jp", center=True, opacity=k)
            break


def opening(t):
    if t < 3.4:
        series = [1.67, 1.9, 2.12, 2.35, 2.57, 2.8, 3.04, 3.32]
        step = sum(t >= v for v in series)
        if not step:
            return dim(intro.read(round(30 * t)), ease(t, 0, 0.42))
        photo = [20, 17, 18, 15, 13, 14, 19, 16][step - 1]
        frame = camera(f"surf{photo}")
        return dim(frame, 0.75 + 0.25 * ease(t - series[step - 1], 0, 0.084))
    if t < 6.1:
        k = ease(t, 3.4, 4.43)
        zoom = 10.66 ** (1 - k)
        travel = (1 - 1 / zoom) / (1 - 1 / 10.66)
        x = 0.5 - 0.155 * travel
        y = 0.5 + 0.127 * travel
        frame = camera("grid", zoom, x, y)
        if k < 0.999:
            width = round(178 * zoom)
            hero = cv.resize(
                asset("surf16"),
                (width, round(width * 9 / 16)),
                interpolation=cv.INTER_AREA,
            )
            add(
                frame,
                hero,
                960 + (0.345 - x) * W * zoom - width / 2,
                540 + (0.627 - y) * H * zoom - hero.shape[0] / 2,
            )
        frame = dim(frame, 1 - ease(t, 4.05, 4.54))
        logo(frame, ease(t, 4.12, 4.64))
        return dim(frame, 1 - ease(t, 5.8, 6.1))
    frame = solid()
    for i, (photo, x, word) in enumerate(
        [
            ("surf8", 0.59, "Library"),
            ("surf15", 0.50, "Develop"),
            ("surf1", 0.61, "Export"),
        ]
    ):
        k = ease(t, 6.1 + i * 0.17, 6.76 + i * 0.17)
        if k <= 0:
            continue
        tile = camera(photo, 1.10 - 0.09 * ease(t, 6.1, 9), x, 0.49, 638, H)
        y = round((1 - k) * H)
        add(frame, dim(tile, 0.74), 640 * i, y)
        title(frame, word, 320 + 640 * i, 553, 76, t - 6.5 - i * 0.16, center=True)
    return frame


def library(t):
    if t < 12:
        # Reveal the five actual star glyphs in lockstep with the click track.
        stars = round(5 * ramp(t, 10.21, 11.46))
        shot = asset("unrated").copy()
        x = (578 + 23 * stars) * 2
        shot[1360:1440, :x] = asset("rated")[1360:1440, :x]
        if stars == 5:
            shot = asset("rated")
        z = 1.02 + 1.6 * ease(t, 9.2, 10.27) - 0.21 * ease(t, 11.3, 12)
        right = camera(shot, z, 0.417, 0.385 + 0.395 * ease(t, 9.2, 10.27), W - 730, H)
        return split(right, "Library", t - 9)
    k = ease(t, 12, 13.96)
    return camera("filtered", 2.06 - 0.99 * k, 0.397 + 0.103 * k, 0.205 + 0.27 * k)


def comparison(t):
    # Keep the UI chrome fixed while both viewports follow the same focal point.
    k = ease(t, 15.09, 16.73)
    pan = ease(t, 16.73, 18.95)
    frame = asset("compare").copy()
    for x, photo in [(272, "surf15"), (897, "surf14")]:
        height = min(440, round(344 * (1 + 1.7 * k)))
        tile = camera(
            photo,
            max(1, 344 * (1 + 1.7 * k) / height),
            0.5 + k * 0.006 + pan * 0.042,
            0.5 - k * 0.075 + pan * 0.089,
            1220,
            height * 2,
        )
        top = 387 - height / 2
        add(frame, tile, 2 * x, top * 2)
    frame = camera(
        frame, 1.02 + 0.195 * ease(t, 14, 15.2), 0.505 + 0.074 * ease(t, 14, 15.2), 0.48
    )
    if t < 15.68:
        v = ease(t, 14, 14.4) * (1 - ease(t, 15.32, 15.68))
        frame[:175] = dim(frame[:175], 1 - 0.95 * v)
        text(frame, "Linked Zoom", 960, 92, 74, center=True, opacity=v)
    if t > 19.34:
        k = ease(t, 19.34, 20)
        return blend(frame, camera("develop", 1.03), k)
    return frame


def develop(t):
    exposure = ease(t, 20.82, 21.67)
    hi = ease(t, 21.67, 22.42)
    shadow = ease(t, 22.42, 23.31)
    if t < 21.67:
        slider = f"exposure{round(13 * exposure) / 20:g}.png"
    elif t < 22.42:
        slider = f"highlights{-3 * round(14 * hi)}.png"
    else:
        slider = f"shadows{3 * round(16 * shadow)}.png"
    ui = asset("develop" if t < 21.28 else "exposure" if t < 22.8 else "shadows").copy()
    add(ui, asset(slider), 2470, 944)
    photo = blend(asset("surf16-small"), asset("light"), exposure)
    photo = blend(photo, asset("tone"), hi * 0.29 + shadow * 0.71)
    add(ui, cv.resize(photo, (1842, 1036)), 568, 224)
    if t < 23.35:
        right = camera(
            ui,
            1.44 + 0.53 * ease(t, 20, 22.6),
            0.883,
            0.54 + 0.064 * ease(t, 21.12, 22.94),
            W - 820,
            H,
        )
        return split(right, "RAW/Development", t - 20, 820)
    k = ease(t, 23.35, 25.95)
    return camera(ui, 1.15 + 0.525 * k, 0.564 - 0.079 * k, 0.46 - 0.031 * k)


def masking(t):
    if t < 27.2:
        shot = camera("tools", 1.1 + 0.29 * ease(t, 26, 27.2), 0.57, 0.43)
        shot[:178] = dim(shot[:178], 0.13)
        title(shot, "Masking", 960, 89, 74, t - 26, center=True)
        return shot
    brush = ease(t, 27.33, 28.62)
    done = ease(t, 28.87, 29.54)
    k = ease(t, 29.35, 30.98)
    view = asset("masked").copy()
    # The red preview follows the path of the brush drawn in the capture.
    end = round(450 + 2100 * brush)
    overlay = asset("mask")
    view[222:1262, 565:end] = overlay[222:1262, 565:end]
    strip = view[222:1262, end : end + 202]
    if strip.size:
        amount = np.linspace(1, 0, 202, dtype="f")[None, :, None]
        strip[:] = strip * (1 - amount) + overlay[222:1262, end : end + 202] * amount
    view[:643, 1966:2456] = overlay[:643, 1966:2456]
    if done:
        final = asset("shadows").copy()
        add(final, cv.resize(asset("detail"), (1842, 1036)), 568, 224)
        view = blend(view, final, done)
    return camera(view, 1.19 + 0.51 * k, 0.54 - 0.055 * k, 0.457 - 0.028 * k)


looks = [
    "TRI-X 400",
    "PRO 400H",
    "PORTRA 400",
    "PROVIA 100F",
    "Velvia 50",
    "ULTRAMAX 400",
    "GOLD 200",
]


def film(t):
    if t < 34.35:
        frame = solid(8)
        for i, label in enumerate(looks):
            k = ease(t, 31.05 + 0.095 * i, 31.8 + 0.095 * i)
            if not k:
                continue
            tile = camera(
                "look" + str(i), 1.16 - 0.15 * ease(t, 31, 34.35), 0.347, 0.48, 266, 560
            )
            add(frame, tile, 11 + 272 * i, round(253 + (1 - k) * 396), k)
            text(frame, label, 144 + 272 * i, 855, 26, 10, center=True, opacity=k)
        title(frame, "7 Film Looks", 960, 129, 96, t - 31, center=True)
        return frame
    k = ease(t, 34.36, 36.98)
    shot = asset("bw" if t < 35.32 else "color").copy()
    mono, color = (
        cv.resize(asset(name), (1842, 1036), interpolation=cv.INTER_AREA)
        for name in ("look0", "look6")
    )
    add(shot, blend(mono, color, ease(t, 35.19, 35.48)), 568, 224)
    return camera(shot, 1.38 - 0.20 * k, 0.36 + 0.083 * k, 0.46 + 0.005 * k)


def grain(t):
    k = ease(t, 38.15, 40.10)
    value = round(35 * (1 - k))
    grainy, clean = (
        camera(name, 1.76 + 0.14 * k, 0.323, 0.40, 1140, H)
        for name in ("look6", "clean")
    )
    shot = solid(12)
    add(shot, blend(grainy, clean, k), 780, 0)
    title(shot, "Grain", 104, 267, 88, t - 37)
    text(shot, str(value) + "%", 95, 491, 189, 1, opacity=ease(t, 37.1, 37.54))
    slider = asset(f"film_grain{value}.png")
    add(
        shot,
        cv.resize(slider, (588, 61), interpolation=cv.INTER_CUBIC),
        102,
        678,
        ease(t, 37.18, 37.58),
    )
    return shot


def before_after(t):
    z = 1.05 + 0.07 * ease(t, 41, 45)
    after = camera("clean", z, 0.5, 0.40)
    before = camera("surf16", z, 0.5, 0.40)
    m = 1 - 0.5 * ease(t, 41.13, 42.24) - 0.50 * ease(t, 43.50, 44.85)
    x = round(W * m)
    after[:, :x] = before[:, :x]
    if 2 < x < W - 2:
        after[:, x - 2 : x + 2] = 255
    text(after, "Before", 105, 946, 70, opacity=1 - ease(t, 43.4, 44.1))
    text(after, "After", 1655, 946, 70, opacity=ease(t, 41.45, 42.1))
    return after


def sync(t):
    if t < 48:
        k = ease(t, 45, 46.45)
        right = camera(
            "group" if t < 46.5 else "sync",
            1.65 + 0.28 * k,
            0.805,
            0.757 - 0.071 * k,
            W - 700,
            H,
        )
        return split(right, "Sync/Settings", t - 45, 700)
    frame = solid(9)
    for i, source in enumerate(range(13, 19)):
        k = ease(t, 48 + 0.14 * i, 48.37 + 0.14 * i)
        zoom = 1.04 + 0.05 * ramp(t, 48, 50)
        base, edited = (
            camera(f"{name}{source}", zoom, 0.50, 0.34, 626, 352)
            for name in ("surf", "series")
        )
        im = blend(base, edited, k)
        add(frame, im, 13 + 634 * (i % 3), 139 + 362 * (i // 3))
    return frame


def export(t):
    if t < 53.47:
        s = 0 if t < 51.8 else 1 if t < 52.6 else 2
        right = camera(
            ["export", "png", "tiff"][s],
            1.95 + 0.108 * ease(t, 50, 53.46),
            0.681,
            0.32,
            W - 730,
            H,
        )
        frame = split(right, "Export", t - 50)
        for i, name in enumerate(["JPEG", "PNG", "TIFF"]):
            text(
                frame,
                name,
                [109, 318, 502][i],
                648,
                53,
                10,
                False,
                opacity=(1 if i == s else 0.28) * ease(t, 50.25, 50.73),
            )
        return frame
    if t < 54.34:
        return camera("surf1", 1 + 0.065 * ramp(t, 53.46, 54.34), 0.34, 0.53)
    if t < 55.03:
        return camera("surf8", 1.08 - 0.05 * ramp(t, 54.34, 55.03))
    return camera("clean", 1.08 - 0.078 * ease(t, 55, 56), 0.5, 0.28)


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


sections = [
    (9, opening),
    (14, library),
    (20, comparison),
    (26, develop),
    (31, masking),
    (37, film),
    (41, grain),
    (45, before_after),
    (50, sync),
    (56, export),
    (60, closing),
]


def scene(t):
    frame = next(fn(t) for end, fn in sections if t < end)
    # A short sliding cut between chapters. Subtitles stay in screen space.
    for start, prev in [
        (9, opening),
        (14, library),
        (20, comparison),
        (26, develop),
        (31, masking),
        (37, film),
        (45, before_after),
        (50, sync),
    ]:
        if start <= t < start + 0.30:
            offset = round(W * ease(t, start, start + 0.30))
            previous = prev(start - 1 / FPS)
            if start in (20, 45, 50):
                frame[:, offset:] = previous[:, offset:]
                return frame
            if start in (26, 37):
                return blend(previous, frame, offset / W)
            width = 1 + 2 * round(24 * np.sin(np.pi * offset / W))
            return cv.blur(
                np.hstack((previous[:, offset:], frame[:, :offset])), (width, 1)
            )
    return frame


def render():
    output = ROOT / "OpenRoom-PV.mp4"
    temp = output.with_suffix(".part.mp4")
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
        "-i",
        str(ROOT / "mix.wav"),
        "-vf",
        "scale=out_color_matrix=bt709,format=yuv420p",
        "-c:v",
        "libx264",
        "-x264-params",
        "colorprim=bt709:transfer=bt709:colormatrix=bt709",
        "-crf",
        "12",
        "-preset",
        "medium",
        "-threads",
        "5",
        "-colorspace",
        "bt709",
        "-color_primaries",
        "bt709",
        "-color_trc",
        "bt709",
        "-c:a",
        "aac",
        "-b:a",
        "320k",
        "-movflags",
        "+faststart",
        "-metadata",
        "title=Introducing OpenRoom",
        "-metadata:s:a:0",
        "language=eng",
        str(temp),
    ]
    with subprocess.Popen(cmd, stdin=subprocess.PIPE) as p:
        try:
            for n in range(60 * FPS):
                t = n / FPS
                im = scene(t)
                subtitle(im, t)
                if n % 150 == 0:
                    print(f"{t:.0f}s", flush=True)
                assert im.shape == (H, W, 3) and im.dtype == np.uint8
                p.stdin.write(im)
        finally:
            p.stdin.close()
        if p.wait():
            raise RuntimeError("Video encoding failed")
    temp.replace(output)


if __name__ == "__main__":
    render()
