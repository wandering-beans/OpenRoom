"""Check the delivered master, the cue sheet and both QR codes."""

from pathlib import Path

import cv2 as cv
import soundfile as sf
from film import FPS, ROOT, H, W, subtitles

rows = Path(__file__).with_name("dialogue.tsv").read_text().splitlines()
assert len(rows) == len(subtitles) == 39
for i, (row, (start, end, caption)) in enumerate(zip(rows, subtitles)):
    t, _, jp = row.split("\t")
    length = sf.info(ROOT / "voice" / f"{i:02}.wav").duration
    assert jp == caption and start <= float(t) < start + 0.09
    assert float(t) + length <= end + 1 / FPS, (i, length, end)
print("Verified all 39 subtitle texts and voice intervals.")

video = cv.VideoCapture(str(ROOT / "OpenRoom-5min.mp4"))
assert video.get(cv.CAP_PROP_FRAME_COUNT) == 300 * FPS
assert video.get(cv.CAP_PROP_FPS) == FPS
video.set(cv.CAP_PROP_POS_FRAMES, 292 * FPS)
detector = cv.QRCodeDetector()
for i in range(8 * FPS):
    ok, frame = video.read()
    assert ok and frame.shape == (H, W, 3)
    widths = [W, 960, 728, 640] if i in (0, 96, 191) else [W]
    for width in widths:
        im = (
            frame
            if width == W
            else cv.resize(frame, (width, width * 9 // 16), interpolation=cv.INTER_AREA)
        )
        for side, url in enumerate(
            ("https://deepdive.boats/", "https://github.com/wandering-beans/OpenRoom")
        ):
            half = im[:, side * width // 2 : (side + 1) * width // 2]
            value = detector.detectAndDecode(half)[0]
            assert value == url, (i, width, side, value)
assert not video.read()[0]
print("Verified both destinations on all 192 closing frames and 9 downscaled frames.")
